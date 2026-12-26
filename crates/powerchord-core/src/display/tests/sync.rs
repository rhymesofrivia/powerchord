use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::fake::*;
use crate::display::sync::{DrmTopology, Topology};
use crate::display::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "powerchord-display-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Default)]
struct FakeTopology(Arc<Mutex<Topology>>);

impl TopologySource for FakeTopology {
    fn read(&mut self) -> Topology {
        self.0.lock().unwrap().clone()
    }
}

struct Rig {
    sync: SessionSync,
    desktop: FakeDesktop,
    topology: FakeTopology,
    now: Instant,
    request: SyncRequest,
    dir: Arc<TempDir>,
}

const MODES: [(u32, u32, u32); 3] = [
    (1920, 1200, 165_000),
    (1920, 1200, 60_000),
    (1920, 1200, 120_000),
];

impl Rig {
    fn new(outputs: Vec<FakeOutput>) -> Self {
        Self::sharing(Arc::new(TempDir::new()), outputs)
    }

    fn sharing(dir: Arc<TempDir>, outputs: Vec<FakeOutput>) -> Self {
        let desktop = FakeDesktop::new(DisplayBackendKind::Sway, outputs);
        let topology = FakeTopology::default();
        Self {
            sync: SessionSync::new(
                DesktopSession::Supported(desktop.kind),
                Box::new(desktop.clone()),
                Box::new(topology.clone()),
                WriterLock::in_dir(&dir.0),
            ),
            desktop,
            topology,
            now: Instant::now(),
            request: SyncRequest {
                target_hz: 60,
                config: DisplayConfig::default(),
                may_switch: true,
            },
            dir,
        }
    }

    fn poll(&mut self) -> Option<DisplayReport> {
        let report = self.sync.poll(self.now, &self.request)?;
        // The daemon must accept whatever this session says.
        assert!(report.validate().is_ok(), "{report:?}");
        Some(report)
    }

    /// Polls every 1.5 s like the real loop and returns the last report.
    fn run(&mut self, seconds: u64) -> Option<DisplayReport> {
        let mut last = None;
        for _ in 0..(seconds * 2 / 3) {
            self.now += Duration::from_millis(1500);
            last = self.poll().or(last);
        }
        last
    }

    fn set_panel_mode(&self, index: usize) {
        self.desktop.edit(|s| s.outputs[0].current = index);
    }

    fn resume(&self) {
        self.topology.0.lock().unwrap().suspended += Duration::from_secs(60);
    }

    fn replug(&self, state: &str) {
        self.topology.0.lock().unwrap().connectors =
            vec![("card1-HDMI-A-1".to_string(), state.to_string())];
    }
}

fn panel() -> Vec<FakeOutput> {
    vec![output("eDP-1", &MODES, 0)]
}

#[test]
fn applies_once_then_only_observes() {
    let mut rig = Rig::new(panel());
    let report = rig.poll().unwrap();
    assert_eq!(report.status, DisplaySyncStatus::Applied);
    assert_eq!(report.observed.unwrap().refresh_mhz, 60_000);
    let queries = rig.desktop.edit(|s| s.queries);

    // 30 minutes of polling: about one read-only query per 30 s and not a single switch.
    let report = rig.run(1800).unwrap();
    assert_eq!(report.status, DisplaySyncStatus::AlreadyActive);
    assert_eq!(rig.desktop.switches(), 1);
    let spent = rig.desktop.edit(|s| s.queries) - queries;
    assert!((55..=62).contains(&spent), "{spent}");
}

#[test]
fn profile_changes_are_followed_immediately() {
    let mut rig = Rig::new(panel());
    rig.poll();
    rig.request.target_hz = 165;
    assert_eq!(rig.poll().unwrap().status, DisplaySyncStatus::Applied);
    assert_eq!(rig.desktop.mhz("eDP-1"), 165_000);
}

#[test]
fn redetects_after_docking_with_an_unchanged_request() {
    let mut rig = Rig::new(panel());
    rig.poll();
    for docking in [true, false] {
        // The compositor loads the settings of the new setup, with its own panel mode.
        rig.desktop.edit(|s| {
            s.outputs = if docking { docked() } else { panel() };
        });
        rig.replug(if docking { "connected enabled" } else { "disconnected disabled" });
        assert_eq!(rig.poll(), None, "waits for the compositor to settle");
        let report = rig.run(4).unwrap();
        assert_eq!(report.status, DisplaySyncStatus::Applied);
        assert_eq!(rig.desktop.mhz("eDP-1"), 60_000);
    }
}

/// The last regular look was before the change, so only the event brings it to light.
#[test]
fn a_manual_change_right_before_resume_is_kept() {
    for replug in [false, true] {
        let mut rig = Rig::new(panel());
        rig.poll();
        rig.now += Duration::from_secs(3);
        assert_eq!(rig.poll(), None);
        rig.set_panel_mode(2);
        rig.resume();
        if replug {
            rig.replug("connected enabled"); // came back with the same outputs
        }
        let report = rig.run(60).unwrap();
        assert_eq!(report.status, DisplaySyncStatus::UserOverride);
        assert_eq!((rig.desktop.switches(), rig.desktop.mhz("eDP-1")), (1, 120_000));

        rig.request.target_hz = 165;
        assert_eq!(rig.poll().unwrap().status, DisplaySyncStatus::Applied);
    }
}

#[test]
fn a_resume_retries_a_switch_that_failed_before() {
    let mut rig = Rig::new(panel());
    rig.desktop.edit(|s| s.reaction = Reaction::Reject);
    rig.poll();
    rig.desktop.edit(|s| s.reaction = Reaction::Obey);
    rig.resume();
    assert_eq!(rig.run(4).unwrap().status, DisplaySyncStatus::Applied);
}

#[test]
fn a_manual_change_is_kept_until_the_request_changes() {
    let mut rig = Rig::new(panel());
    rig.poll();
    rig.set_panel_mode(2);
    let report = rig.run(60).unwrap();
    assert_eq!(report.status, DisplaySyncStatus::UserOverride);
    assert_eq!(report.observed.unwrap().refresh_mhz, 120_000);

    // Neither time nor resume nor docking takes it away.
    rig.resume();
    assert_eq!(rig.run(60).unwrap().status, DisplaySyncStatus::UserOverride);
    rig.replug("connected enabled");
    assert_eq!(rig.run(60).unwrap().status, DisplaySyncStatus::UserOverride);
    assert_eq!((rig.desktop.switches(), rig.desktop.mhz("eDP-1")), (1, 120_000));

    rig.request.target_hz = 165;
    assert_eq!(rig.poll().unwrap().status, DisplaySyncStatus::Applied);
    assert_eq!(rig.desktop.mhz("eDP-1"), 165_000);
}

#[test]
fn choosing_the_requested_rate_by_hand_ends_the_override() {
    let mut rig = Rig::new(panel());
    rig.poll();
    rig.set_panel_mode(2);
    rig.run(60);
    rig.set_panel_mode(1);
    assert_eq!(rig.run(60).unwrap().status, DisplaySyncStatus::AlreadyActive);
    rig.desktop.edit(|s| s.outputs = docked());
    rig.run(60);
    assert_eq!(rig.desktop.mhz("eDP-1"), 60_000);
}

#[test]
fn a_rejected_mode_is_not_retried_until_something_changes() {
    let mut rig = Rig::new(panel());
    rig.desktop.edit(|s| s.reaction = Reaction::Reject);
    assert_eq!(rig.poll().unwrap().status, DisplaySyncStatus::Failed);
    let report = rig.run(3600).unwrap();
    assert_eq!(report.status, DisplaySyncStatus::Failed);
    assert!(report.reason.unwrap().contains("rejected"));
    assert_eq!(rig.desktop.switches(), 1);

    rig.replug("connected enabled");
    rig.run(10);
    assert_eq!(rig.desktop.switches(), 2);
}

/// Panel next to an external monitor.
fn docked() -> Vec<FakeOutput> {
    let mut outputs = panel();
    outputs.push(output("HDMI-A-1", &[(2560, 1440, 143_856)], 0));
    outputs[1].x = 1920;
    outputs
}

/// The desktop stops answering right after setter number `after`.
fn silent_rig(reaction: Reaction, after: u32) -> Rig {
    let mut rig = Rig::new(docked());
    rig.desktop.edit(|s| (s.reaction, s.break_after) = (reaction, Some(after)));
    let report = rig.poll().unwrap();
    assert_eq!((report.status, &report.observed), (DisplaySyncStatus::Failed, &None));
    rig
}

#[test]
fn an_unverified_switch_is_settled_when_the_desktop_answers_again() {
    for (reaction, after, status, setters) in [
        (Reaction::Obey, 1, DisplaySyncStatus::Applied, 1),
        (Reaction::Ignore, 1, DisplaySyncStatus::Failed, 1),
        (Reaction::DisplaceOther, 1, DisplaySyncStatus::Reverted, 2),
        (Reaction::Disable, 1, DisplaySyncStatus::Reverted, 2),
    ] {
        let mut rig = silent_rig(reaction, after);
        let before = rig.desktop.edit(|s| s.commands.len());
        rig.run(600);
        let attempts = rig.desktop.edit(|s| s.commands.len()) - before;
        assert!((3..=30).contains(&attempts), "backoff: {attempts}");

        rig.desktop.edit(|s| s.break_after = None);
        let report = rig.run(400).unwrap();
        let first = if status == DisplaySyncStatus::Applied {
            DisplaySyncStatus::AlreadyActive // reported again 30 s later
        } else {
            status
        };
        assert_eq!(report.status, first, "{reaction:?} {:?}", report.reason);
        assert_eq!(rig.desktop.switches(), setters, "{reaction:?}");
        let mut expected = docked();
        if status == DisplaySyncStatus::Applied {
            expected[0].current = 1;
        }
        assert_eq!(rig.desktop.outputs(), expected, "{reaction:?}");
    }
}

#[test]
fn without_permission_only_the_open_switch_is_settled() {
    // One setter when it is confirmed, a second one when it is undone.
    for (reaction, setters) in [(Reaction::Obey, 1), (Reaction::DisplaceOther, 2)] {
        let mut rig = silent_rig(reaction, 1);
        rig.request.may_switch = false;
        rig.desktop.edit(|s| s.break_after = None);
        let report = rig.run(60).unwrap();
        assert_eq!(report.status, DisplaySyncStatus::ObservedOnly);
        assert_eq!(rig.desktop.switches(), setters, "{reaction:?}");
        let settled = rig.desktop.outputs();
        assert_eq!(settled == docked(), setters == 2, "{reaction:?}");

        // Everything that otherwise leads to a switch.
        rig.request.target_hz = 120;
        rig.run(60);
        rig.set_panel_mode(0);
        rig.run(60);
        rig.resume();
        rig.replug("connected");
        rig.run(600);
        assert_eq!(rig.desktop.switches(), setters, "{reaction:?}");
    }
}

#[test]
fn an_undo_is_not_sent_twice() {
    let mut rig = silent_rig(Reaction::PinOther, 2);
    rig.desktop.edit(|s| s.break_after = None);
    let report = rig.run(60).unwrap();
    assert_eq!(report.status, DisplaySyncStatus::Failed);
    assert!(report.reason.unwrap().contains("HDMI-A-1: konum"));
    assert_eq!(rig.desktop.switches(), 2);
}

#[test]
fn an_unverified_switch_is_dropped_when_the_connections_changed() {
    let mut rig = silent_rig(Reaction::DisplaceOther, 1);
    rig.desktop.edit(|s| {
        s.break_after = None;
        s.outputs.truncate(1);
    });
    let report = rig.run(10).unwrap();
    assert!(report.reason.unwrap().contains("bağlantıları değişti"));
    assert_eq!(rig.desktop.switches(), 1);
}

#[test]
fn an_unverified_external_switch_is_settled_too() {
    let mut rig = Rig::new(docked());
    rig.request.config.external_connectors = vec!["HDMI-A-1".to_string()];
    rig.desktop.edit(|s| {
        s.outputs[1].modes.push((2560, 1440, 60_000));
        (s.outputs[0].current, s.reaction, s.break_after) = (1, Reaction::Disable, Some(1));
    });
    rig.poll();
    rig.desktop.edit(|s| s.break_after = None);
    let report = rig.run(10).unwrap();
    assert_eq!(report.status, DisplaySyncStatus::AlreadyActive);
    assert!(report.reason.unwrap().contains("HDMI-A-1: "));
    assert!(rig.desktop.outputs()[1].enabled);
    assert_eq!(rig.desktop.mhz("HDMI-A-1"), 143_856);
}

#[test]
fn an_unverified_switch_is_settled_without_the_daemon() {
    let mut rig = silent_rig(Reaction::Disable, 1);
    rig.desktop.edit(|s| s.break_after = None);
    rig.sync.finish_pending(rig.now + Duration::from_secs(1));
    assert_eq!(rig.desktop.switches(), 1, "backoff ignored");
    rig.sync.finish_pending(rig.now + Duration::from_secs(10));
    assert_eq!(rig.desktop.outputs(), docked());
}

#[test]
fn lasting_layout_damage_is_not_repeated() {
    let mut rig = Rig::new(docked());
    rig.desktop.edit(|s| s.reaction = Reaction::PinOther);
    let report = rig.poll().unwrap();
    assert_eq!(report.status, DisplaySyncStatus::Failed);
    assert!(report.reason.unwrap().contains("HDMI-A-1: konum"));
    rig.run(3600);
    assert_eq!(rig.desktop.switches(), 2, "one switch and one undo");
}

#[test]
fn an_unreadable_desktop_is_retried_with_backoff() {
    let mut rig = Rig::new(panel());
    rig.desktop.edit(|s| s.broken = true);
    let report = rig.poll().unwrap();
    assert_eq!((report.status, &report.observed), (DisplaySyncStatus::Failed, &None));
    rig.run(3600);
    let attempts = rig.desktop.edit(|s| s.commands.len());
    assert!((10..=20).contains(&attempts), "{attempts}");

    rig.desktop.edit(|s| s.broken = false);
    assert_eq!(rig.run(400).unwrap().status, DisplaySyncStatus::AlreadyActive);
    assert_eq!(rig.desktop.mhz("eDP-1"), 60_000);
}

#[test]
fn an_outdated_success_is_not_reported_again() {
    let mut outputs = panel();
    outputs.push(output("HDMI-A-1", &[(2560, 1440, 143_856)], 0));
    outputs[1].x = 1920;
    outputs[1].enabled = false;
    let mut rig = Rig::new(outputs);
    assert_eq!(rig.poll().unwrap().status, DisplaySyncStatus::Applied);
    // The compositor lays the outputs out again and picks another panel mode on the way.
    rig.desktop.edit(|s| {
        s.outputs[1].enabled = true;
        s.outputs[0].current = 0;
    });
    rig.now += Duration::from_secs(31);
    let report = rig.poll().unwrap();
    assert_eq!(report.status, DisplaySyncStatus::ObservedOnly);
    assert_eq!(report.observed.unwrap().refresh_mhz, 165_000);
}

#[test]
fn a_closed_lid_is_reported_and_reopening_reapplies() {
    let mut external = output("HDMI-A-1", &[(2560, 1440, 143_856)], 0);
    external.x = 1920;
    let mut outputs = panel();
    outputs.push(external);
    let mut rig = Rig::new(outputs);
    rig.poll();

    // No sysfs event here: the change is only visible in the desktop's own list.
    rig.desktop.edit(|s| s.outputs[0].enabled = false);
    let report = rig.run(60).unwrap();
    assert_eq!((report.status, report.observed), (DisplaySyncStatus::Kept, None));
    assert_eq!(rig.desktop.switches(), 1);

    rig.desktop.edit(|s| {
        s.outputs[0].enabled = true;
        s.outputs[0].current = 0;
    });
    rig.run(60);
    assert_eq!(rig.desktop.mhz("eDP-1"), 60_000);
    assert_eq!(rig.desktop.mhz("HDMI-A-1"), 143_856);
}

#[test]
fn read_only_daemon_and_missing_target_only_observe() {
    for (target_hz, may_switch) in [(60, false), (0, true)] {
        let mut rig = Rig::new(panel());
        rig.request.target_hz = target_hz;
        rig.request.may_switch = may_switch;
        let report = rig.poll().unwrap();
        assert_eq!(report.status, DisplaySyncStatus::ObservedOnly);
        assert_eq!(report.observed.unwrap().refresh_mhz, 165_000);
        rig.run(120);
        rig.resume();
        rig.run(120);
        assert_eq!(rig.desktop.switches(), 0);
    }
}

#[test]
fn unsupported_desktops_report_without_running_anything() {
    let mut rig = Rig::new(panel());
    rig.sync = SessionSync::new(
        DesktopSession::Unsupported("GNOME".to_string()),
        Box::new(rig.desktop.clone()),
        Box::new(rig.topology.clone()),
        WriterLock::in_dir(&rig.dir.0),
    );
    let report = rig.poll().unwrap();
    assert_eq!(report.status, DisplaySyncStatus::Unsupported);
    assert!(report.reason.as_ref().unwrap().contains("GNOME"));
    assert!(report.validate().is_ok());
    rig.run(120);
    assert_eq!(rig.desktop.edit(|s| s.commands.len()), 0);
}

#[test]
fn only_one_client_writes_and_the_other_takes_over() {
    let mut app = Rig::new(panel());
    let mut agent = Rig::sharing(Arc::clone(&app.dir), panel());
    assert!(app.poll().is_some());
    assert_eq!(agent.run(120), None);
    assert_eq!(agent.desktop.edit(|s| s.commands.len()), 0);

    let Rig { sync, .. } = app;
    drop(sync); // exits or crashes; the file stays behind
    assert_eq!(agent.poll().unwrap().status, DisplaySyncStatus::Applied);
}

#[test]
fn a_session_without_displays_does_not_block_the_real_one() {
    let mut headless = Rig::new(panel());
    headless.sync = SessionSync::new(
        DesktopSession::Unsupported(String::new()),
        Box::new(headless.desktop.clone()),
        Box::new(headless.topology.clone()),
        WriterLock::in_dir(&headless.dir.0),
    );
    assert_eq!(headless.poll().unwrap().status, DisplaySyncStatus::Unsupported);
    assert!(headless.run(60).is_some(), "keeps reporting while alone");

    let mut desktop = Rig::sharing(Arc::clone(&headless.dir), panel());
    assert_eq!(desktop.poll().unwrap().status, DisplaySyncStatus::Applied);
    assert_eq!(headless.run(120), None, "talks over the real writer");
}

#[test]
fn a_writer_that_cannot_read_the_desktop_steps_back() {
    let mut app = Rig::new(panel());
    let mut agent = Rig::sharing(Arc::clone(&app.dir), panel());
    app.desktop.edit(|s| s.broken = true);
    app.poll();
    assert_eq!(agent.poll(), None, "one failure is not persistent");
    app.run(60);
    assert_eq!(agent.poll().unwrap().status, DisplaySyncStatus::Applied);

    app.desktop.edit(|s| s.broken = false);
    assert_eq!(app.run(600), None);
    assert_eq!(app.desktop.switches(), 0);
    drop(agent);
    assert_eq!(app.poll().unwrap().status, DisplaySyncStatus::Applied);
}

#[test]
fn two_blind_clients_do_not_defeat_the_backoff() {
    let app = Rig::new(panel());
    let agent = Rig::sharing(Arc::clone(&app.dir), panel());
    let mut both = [app, agent];
    for rig in &both {
        rig.desktop.edit(|s| s.broken = true);
    }
    for _ in 0..2400 {
        for rig in &mut both {
            rig.now += Duration::from_millis(1500);
            rig.poll();
        }
    }
    let attempts: usize = both.iter().map(|r| r.desktop.edit(|s| s.commands.len())).sum();
    assert!(attempts <= 45, "{attempts} queries in an hour");
}

#[test]
fn a_request_change_is_followed_at_once_after_stepping_back() {
    let mut rig = Rig::new(panel());
    rig.desktop.edit(|s| s.broken = true);
    rig.poll();
    rig.run(600);
    rig.desktop.edit(|s| s.broken = false);
    rig.request.target_hz = 120;
    assert_eq!(rig.poll().unwrap().status, DisplaySyncStatus::Applied);
}

#[test]
fn an_open_switch_is_not_handed_over() {
    let mut rig = silent_rig(Reaction::Disable, 1);
    let mut other = Rig::sharing(Arc::clone(&rig.dir), docked());
    rig.run(600);
    assert_eq!(other.poll(), None);
    rig.desktop.edit(|s| s.break_after = None);
    rig.run(400);
    assert_eq!(rig.desktop.outputs(), docked());
}

#[test]
fn lock_survives_stale_files_and_notices_replacement() {
    let dir = TempDir::new();
    let path = dir.0.join("powerchord-display.lock");
    fs::write(&path, "stale").unwrap();
    let mut first = WriterLock::in_dir(&dir.0);
    let mut second = WriterLock::in_dir(&dir.0);
    assert!(first.hold() && first.hold() && !second.hold());

    fs::remove_file(&path).unwrap();
    assert!(second.hold());
    assert!(!first.hold(), "two writers after the lock file was replaced");

    drop(second);
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(dir.0.join("elsewhere"), &path).unwrap();
    assert!(!first.hold(), "followed a symlink");
}

#[test]
fn lock_directory_must_be_private() {
    let dir = TempDir::new();
    let uid = fs::metadata(&dir.0).map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap();
    let runtime = dir.0.join("runtime");
    let temp = dir.0.join("tmp");
    let no_logind = dir.0.join("run-user");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&temp).unwrap();
    let find = |runtime: Option<&Path>| {
        sync::lock_dir(runtime.map(Into::into), &no_logind, &temp, uid)
    };
    let fallback = temp.join(format!("powerchord-{uid}"));

    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(find(Some(&runtime)), Some(runtime.clone()));
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(find(Some(&runtime)), Some(fallback.clone()));
    assert_eq!(find(None), Some(fallback.clone()));
    assert_eq!(find(Some(Path::new(""))), Some(fallback.clone()));

    // Prepared by somebody else: a symlink or a world-writable directory.
    fs::set_permissions(&fallback, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(find(None), None);
    fs::remove_dir(&fallback).unwrap();
    std::os::unix::fs::symlink(&runtime, &fallback).unwrap();
    assert_eq!(find(None), None);
}

#[test]
fn drm_topology_reads_connector_state_only() {
    let dir = TempDir::new();
    let connector = dir.0.join("class/drm/card1-eDP-1");
    fs::create_dir_all(&connector).unwrap();
    fs::create_dir_all(dir.0.join("class/drm/card1")).unwrap();
    fs::write(connector.join("status"), "connected\n").unwrap();
    fs::write(connector.join("enabled"), "enabled\n").unwrap();
    let mut source = DrmTopology::new(&dir.0);
    let expected = [("card1-eDP-1".to_string(), "connected enabled".to_string())];
    assert_eq!(source.read().connectors, expected);
    fs::write(connector.join("enabled"), "disabled\n").unwrap();
    assert_eq!(source.read().connectors[0].1, "connected disabled");
    assert!(DrmTopology::new(&dir.0.join("none")).read().connectors.is_empty());
}
