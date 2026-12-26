//! Session-side state machine shared by the desktop app and `powerchord session-agent`.
//!
//! The requested rate is applied when a writer starts, when the request changes and after the
//! screen topology changes (docking, lid, hotplug, resume). Between those events the desktop is
//! only observed.
//!
//! *Manual changes win.* When the panel's mode changes while the set of active outputs stays the
//! same, the user (or a compositor reload) did it. That mode is kept, across docking and resume
//! too, until the requested rate changes, e.g. by switching to a profile with another rate. The
//! exception is a change made after the last observation and followed by docking: it cannot be
//! told from the mode the compositor picked for the new setup.
//!
//! A rejected switch is not repeated before the request or the topology changes. Only failures
//! to *read* the desktop are retried, with exponential backoff. If the desktop stops answering
//! right after a switch, that switch is confirmed or undone before anything else happens.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{
    apply_refresh, internal_panel, is_internal_panel_name, matches_nominal, query_outputs,
    settle_switch, ApplyOutcome, CommandRunner, DesktopSession, DisplayBackendKind, DisplayConfig,
    DisplayOutput, DisplayReport, DisplaySyncStatus, PendingSwitch,
};
use crate::telemetry::SystemSnapshot;

/// How often the real mode is read again while nothing changes. One short process each time.
pub const OBSERVE_INTERVAL: Duration = Duration::from_secs(30);
/// Quiet time after a topology change, so that the compositor finishes its own setup first.
const SETTLE: Duration = Duration::from_millis(1500);
/// Second look after a topology change, in case the compositor took longer than `SETTLE`.
const RECHECK: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(300);
/// Failed looks at the desktop in a row before another client may try instead.
const MAX_WRITER_FAILURES: u32 = 3;

/// Cheap fingerprint of everything that requires the display to be looked at again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Topology {
    /// `card1-eDP-1` with its connection and enable state.
    pub connectors: Vec<(String, String)>,
    /// Total time spent in suspend; grows on resume.
    pub suspended: Duration,
}

impl Topology {
    fn differs(&self, other: &Self) -> bool {
        self.connectors != other.connectors
            || self.suspended.abs_diff(other.suspended) > Duration::from_millis(500)
    }
}

pub trait TopologySource {
    fn read(&mut self) -> Topology;
}

/// Reads cached connector state from sysfs. This neither probes displays nor wakes a GPU.
pub struct DrmTopology {
    drm_dir: PathBuf,
}

impl DrmTopology {
    pub fn new(sysfs_root: &Path) -> Self {
        Self {
            drm_dir: sysfs_root.join("class/drm"),
        }
    }
}

fn clock(id: libc::clockid_t) -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid, exclusively borrowed timespec for the whole call.
    if unsafe { libc::clock_gettime(id, &mut time) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

impl TopologySource for DrmTopology {
    fn read(&mut self) -> Topology {
        let mut connectors: Vec<(String, String)> = fs::read_dir(&self.drm_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let read = |file| fs::read_to_string(entry.path().join(file)).ok();
                let status = read("status")?;
                let enabled = read("enabled").unwrap_or_default();
                Some((name, format!("{} {}", status.trim(), enabled.trim())))
            })
            .collect();
        connectors.sort();
        let monotonic = clock(libc::CLOCK_MONOTONIC);
        Topology {
            connectors,
            suspended: clock(libc::CLOCK_BOOTTIME).saturating_sub(monotonic),
        }
    }
}

/// Exclusive right to change and report displays, one holder per user. A session that cannot do
/// either does not keep it. An open [`PendingSwitch`] does: only this client can settle it.
///
/// This is an advisory `flock`: the kernel drops it when the holder exits or crashes, so a
/// leftover file never blocks anyone. The other client keeps polling and takes over.
pub struct WriterLock {
    dir: Option<PathBuf>,
    held: Option<File>,
}

const LOCK_FILE: &str = "powerchord-display.lock";

impl WriterLock {
    pub fn for_current_user() -> Self {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        Self {
            dir: lock_dir(
                std::env::var_os("XDG_RUNTIME_DIR"),
                Path::new("/run/user"),
                &std::env::temp_dir(),
                uid,
            ),
            held: None,
        }
    }

    pub fn in_dir(dir: &Path) -> Self {
        Self {
            dir: Some(dir.to_path_buf()),
            held: None,
        }
    }

    /// Acquires or re-validates the lock without blocking.
    pub fn hold(&mut self) -> bool {
        let Some(path) = self.dir.as_ref().map(|dir| dir.join(LOCK_FILE)) else {
            return false;
        };
        if let Some(file) = &self.held {
            if is_same_file(file, &path) {
                return true;
            }
            // The file was removed; somebody else may have locked its replacement.
            self.held = None;
        }
        let Ok(file) = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        else {
            return false;
        };
        // SAFETY: the descriptor is owned by `file`, which outlives the call.
        let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if locked && is_same_file(&file, &path) {
            self.held = Some(file);
        }
        self.held.is_some()
    }

    /// Lets another client take over.
    pub fn release(&mut self) {
        if let Some(file) = self.held.take() {
            // Closing is not enough while a child between fork and exec still has a copy.
            // SAFETY: the descriptor is owned by `file`, which outlives the call.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        self.release();
    }
}

fn is_same_file(file: &File, path: &Path) -> bool {
    match (file.metadata(), fs::symlink_metadata(path)) {
        (Ok(open), Ok(named)) => (open.dev(), open.ino()) == (named.dev(), named.ino()),
        _ => false,
    }
}

/// A real directory that only `uid` can modify.
fn is_private_dir(dir: &Path, uid: u32) -> bool {
    dir.is_absolute()
        && fs::symlink_metadata(dir)
            .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid && meta.mode() & 0o022 == 0)
}

pub(super) fn lock_dir(
    runtime_dir: Option<OsString>,
    run_user: &Path,
    temp_dir: &Path,
    uid: u32,
) -> Option<PathBuf> {
    let logind = run_user.join(uid.to_string());
    if let Some(dir) = runtime_dir
        .map(PathBuf::from)
        .into_iter()
        .chain([logind])
        .find(|dir| is_private_dir(dir, uid))
    {
        return Some(dir);
    }
    let dir = temp_dir.join(format!("powerchord-{uid}"));
    let _ = DirBuilder::new().mode(0o700).create(&dir);
    is_private_dir(&dir, uid).then_some(dir)
}

/// What the daemon asks this session to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRequest {
    pub target_hz: u16,
    pub config: DisplayConfig,
    /// `false` turns the session into a pure observer.
    pub may_switch: bool,
}

impl SyncRequest {
    /// The target is the active profile's request. `telemetry.active_refresh_hz` is what a
    /// session observed and must never be fed back as a target.
    pub fn from_snapshot(snapshot: &SystemSnapshot) -> Option<Self> {
        if snapshot.is_mock {
            return None;
        }
        Some(Self {
            target_hz: snapshot.config.active_profile().display_refresh_hz,
            config: snapshot.config.display.clone(),
            may_switch: !snapshot.read_only,
        })
    }
}

fn wants_switch(request: &SyncRequest) -> bool {
    request.may_switch && request.target_hz > 0
}

type ConnectedOutputs = Vec<(String, bool)>;

fn connected_outputs(outputs: &[DisplayOutput]) -> ConnectedOutputs {
    let mut list: ConnectedOutputs = outputs
        .iter()
        .filter(|o| o.connected)
        .map(|o| (o.name.clone(), o.enabled))
        .collect();
    list.sort();
    list
}

/// Panel mode at the previous look, to notice changes made by somebody else.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    outputs: ConnectedOutputs,
    panel: Option<DisplayOutput>,
}

impl Seen {
    fn new(outputs: &[DisplayOutput]) -> Self {
        Self {
            outputs: connected_outputs(outputs),
            panel: internal_panel(outputs).ok().cloned(),
        }
    }

    fn runs(&self, target_hz: u16) -> bool {
        let mode = self.panel.as_ref().and_then(|panel| panel.current.as_ref());
        mode.is_some_and(|mode| matches_nominal(mode.refresh_mhz, target_hz))
    }
}

pub struct SessionSync {
    session: DesktopSession,
    runner: Box<dyn CommandRunner + Send>,
    topology: Box<dyn TopologySource + Send>,
    lock: WriterLock,
    request: Option<SyncRequest>,
    /// The request was not acted on yet; it overrules a manual change.
    request_changed: bool,
    last_topology: Option<Topology>,
    apply_at: Option<Instant>,
    observe_at: Option<Instant>,
    recheck: bool,
    failures: u32,
    /// The lock was given up because the desktop cannot be read; taken again for each retry.
    stepped_back: bool,
    user_override: bool,
    seen: Option<Seen>,
    /// Outcome of the last attempt; stays valid while the mode does not change.
    last: Option<ApplyOutcome>,
    /// Rate `last` was about.
    last_target: u16,
    /// Switch that still has to be confirmed or undone, and when to try.
    pending: Option<(PendingSwitch, Instant)>,
}

impl SessionSync {
    pub fn new(
        session: DesktopSession,
        runner: Box<dyn CommandRunner + Send>,
        topology: Box<dyn TopologySource + Send>,
        lock: WriterLock,
    ) -> Self {
        Self {
            session,
            runner,
            topology,
            lock,
            request: None,
            request_changed: false,
            last_topology: None,
            apply_at: None,
            observe_at: None,
            recheck: false,
            failures: 0,
            stepped_back: false,
            user_override: false,
            seen: None,
            last: None,
            last_target: 0,
            pending: None,
        }
    }

    /// Asks for a fresh observation, e.g. because a restarted daemon has lost the last one.
    pub fn observe_soon(&mut self) {
        self.observe_at = None;
    }

    /// Settles an open switch while there is no request, e.g. because the daemon is gone.
    /// [`Self::poll`] does the same by itself.
    pub fn finish_pending(&mut self, now: Instant) {
        if self.pending.is_none() {
            return;
        }
        if !self.lock.hold() {
            self.start_over();
        } else if self.settle(now).is_some() {
            self.observe_at = None;
        }
    }

    fn start_over(&mut self) {
        self.request = None;
        self.last_topology = None;
        self.stepped_back = false;
        // The new writer has looked at the desktop since; the old state is not ours to restore.
        self.pending = None;
    }

    fn next_retry(&mut self, now: Instant) -> Instant {
        let delay = Duration::from_secs(5 << self.failures.min(6)).min(MAX_RETRY_DELAY);
        self.failures += 1;
        now + delay
    }

    /// One cheap step; call it every second or two. Returns a report whenever the desktop was
    /// looked at, and `None` when there was nothing to do or another client is the writer.
    pub fn poll(&mut self, now: Instant, request: &SyncRequest) -> Option<DisplayReport> {
        let DesktopSession::Supported(backend) = self.session else {
            return self.poll_unsupported(now, request);
        };
        if self.stepped_back {
            self.note_changes(now, request);
            if !self.is_due(now) {
                return None;
            }
        }
        if !self.lock.hold() {
            // Start over if the lock becomes available: the state below would be outdated.
            self.start_over();
            return None;
        }
        self.stepped_back = false;
        self.note_changes(now, request);
        if self.pending.is_some() {
            // Also without permission to switch: this only confirms our own switch or restores what
            // it changed, which must not stay half done. All other switches need `wants_switch`.
            return self.settle(now);
        }
        if !self.is_due(now) {
            return None;
        }
        let apply = self.apply_at.take().is_some();
        let result = if apply && wants_switch(request) && !self.user_override {
            self.apply(backend, now, request)
        } else {
            self.observe(backend, now, request)
        };
        match result {
            Ok(report) if self.pending.is_some() => Some(report),
            Ok(report) => {
                self.failures = 0;
                let recheck = std::mem::take(&mut self.recheck);
                self.observe_at = Some(now + if recheck { RECHECK } else { OBSERVE_INTERVAL });
                Some(report)
            }
            Err(reason) => {
                let retry = self.next_retry(now);
                self.observe_at = Some(retry);
                if apply {
                    self.apply_at = Some(retry);
                }
                if self.failures >= MAX_WRITER_FAILURES {
                    self.lock.release();
                    self.stepped_back = true;
                }
                Some(DisplayReport::new(
                    backend,
                    request.target_hz,
                    DisplaySyncStatus::Failed,
                    Some(&reason),
                ))
            }
        }
    }

    fn is_due(&self, now: Instant) -> bool {
        match (self.apply_at, self.observe_at) {
            (Some(at), _) | (None, Some(at)) => now >= at,
            (None, None) => true,
        }
    }

    /// Without displays to manage, the lock is only taken to make sure that no other client is
    /// at work, and given back at once.
    fn poll_unsupported(&mut self, now: Instant, request: &SyncRequest) -> Option<DisplayReport> {
        if self.request.as_ref() == Some(request) && self.observe_at.is_some_and(|at| now < at) {
            return None;
        }
        self.request = Some(request.clone());
        self.observe_at = Some(now + OBSERVE_INTERVAL);
        let alone = self.lock.hold();
        self.lock.release();
        alone.then(|| self.unsupported_report(request))
    }

    fn note_changes(&mut self, now: Instant, request: &SyncRequest) {
        if self.request.as_ref() != Some(request) {
            self.request = Some(request.clone());
            self.request_changed = true;
            self.user_override = false;
            self.failures = 0;
            self.apply_at = Some(now);
        }
        let topology = self.topology.read();
        if self
            .last_topology
            .as_ref()
            .is_some_and(|last| last.differs(&topology))
        {
            self.apply_at = Some(now + SETTLE);
            self.recheck = true;
            self.failures = 0;
            if let Some((_, at)) = &mut self.pending {
                *at = now + SETTLE;
            }
        }
        self.last_topology = Some(topology);
    }

    /// Tries to confirm or undo the open switch, if it is time.
    fn settle(&mut self, now: Instant) -> Option<DisplayReport> {
        let backend = self.session.backend();
        let (switch, _) = self.pending.take_if(|(_, at)| now >= *at)?;
        let name = switch.name.clone();
        let mut outcome = settle_switch(backend, self.runner.as_ref(), switch);
        if let Some(panel) = self.last.as_ref().filter(|_| !is_internal_panel_name(&name)) {
            // About an external connector; the panel's own result stands.
            outcome = ApplyOutcome {
                status: panel.status,
                reason: panel.reason.clone(),
                selected: panel.selected.clone(),
                external: vec![(name, outcome.status, outcome.reason)],
                ..outcome
            };
        }
        let report = self.conclude(backend, now, outcome);
        if self.pending.is_none() {
            self.failures = 0;
            self.observe_at = Some(now + OBSERVE_INTERVAL);
        }
        Some(report)
    }

    fn apply(
        &mut self,
        backend: DisplayBackendKind,
        now: Instant,
        request: &SyncRequest,
    ) -> Result<DisplayReport, String> {
        if !self.request_changed {
            // Only the topology changed. Look for a manual change since the last observation.
            let seen = Seen::new(&query_outputs(backend, self.runner.as_ref())?);
            if self.seen.as_ref().is_some_and(|before| chosen_by_user(before, &seen, request)) {
                return self.observe(backend, now, request);
            }
        }
        let outcome = apply_refresh(
            backend,
            self.runner.as_ref(),
            request.target_hz,
            &request.config,
        )?;
        self.request_changed = false;
        self.last_target = request.target_hz;
        Ok(self.conclude(backend, now, outcome))
    }

    /// Remembers what was done and what is still open, and puts it into a report.
    fn conclude(
        &mut self,
        backend: DisplayBackendKind,
        now: Instant,
        mut outcome: ApplyOutcome,
    ) -> DisplayReport {
        self.pending = outcome
            .pending
            .take()
            .map(|switch| (switch, self.next_retry(now)));
        let mut report = DisplayReport::from_outcome(backend, self.last_target, &outcome);
        self.seen = None;
        if !outcome.outputs.is_empty() {
            if let Ok(panel) = internal_panel(&outcome.outputs) {
                report = report.with_panel(panel);
            }
            self.seen = Some(Seen::new(&outcome.outputs));
        }
        self.last = Some(outcome);
        report.reconciled()
    }

    fn observe(
        &mut self,
        backend: DisplayBackendKind,
        now: Instant,
        request: &SyncRequest,
    ) -> Result<DisplayReport, String> {
        let outputs = query_outputs(backend, self.runner.as_ref())?;
        let panel = internal_panel(&outputs);
        let seen = Seen::new(&outputs);
        if let Some(before) = self.seen.replace(seen.clone()) {
            if before.outputs != seen.outputs {
                // Not visible in sysfs, or the compositor finished after the settle time.
                self.apply_at = Some(now + SETTLE);
            } else if wants_switch(request) && chosen_by_user(&before, &seen, request) {
                self.user_override = true;
            }
        }
        let running_target = seen.runs(request.target_hz);

        let new = |status, reason: Option<&str>| {
            DisplayReport::new(backend, request.target_hz, status, reason)
        };
        let panel = match panel {
            Ok(panel) => panel,
            Err(reason) => return Ok(new(DisplaySyncStatus::Kept, Some(&reason.to_string()))),
        };
        let report = if !request.may_switch {
            new(
                DisplaySyncStatus::ObservedOnly,
                Some("servis salt-okunur; ekran modu değiştirilmez"),
            )
        } else if request.target_hz == 0 {
            new(
                DisplaySyncStatus::ObservedOnly,
                Some("profil bir ekran hızı istemiyor"),
            )
        } else if running_target {
            self.user_override = false;
            new(DisplaySyncStatus::AlreadyActive, None)
        } else if self.user_override {
            new(
                DisplaySyncStatus::UserOverride,
                Some("elle seçilen mod korunuyor; profilin ekran hızı değişince yeniden uygulanır"),
            )
        } else if let Some(last) = &self.last {
            DisplayReport::from_outcome(backend, request.target_hz, last)
        } else {
            new(DisplaySyncStatus::ObservedOnly, None)
        };
        Ok(report.with_panel(panel).reconciled())
    }

    fn unsupported_report(&self, request: &SyncRequest) -> DisplayReport {
        DisplayReport::new(
            DisplayBackendKind::Unknown,
            request.target_hz,
            DisplaySyncStatus::Unsupported,
            Some(&self.session.unsupported_reason()),
        )
    }
}

/// With the same outputs as before, another panel mode counts as a manual change, even if a
/// resume or a reconnected cable makes the compositor a suspect too. With other outputs the
/// compositor has just arranged a new setup.
fn chosen_by_user(before: &Seen, after: &Seen, request: &SyncRequest) -> bool {
    before.outputs == after.outputs
        && panel_mode_changed(before, after)
        && !after.runs(request.target_hz)
}

fn panel_mode_changed(before: &Seen, after: &Seen) -> bool {
    match (&before.panel, &after.panel) {
        (Some(old), Some(new)) if old.name == new.name => match (&old.current, &new.current) {
            (Some(old), Some(new)) => !old.same_timing(new),
            _ => false,
        },
        _ => false,
    }
}
