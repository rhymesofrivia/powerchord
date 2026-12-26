use std::time::{Duration, Instant};

use crate::chord::ChordId;
use crate::display::report::REPORT_TTL;
use crate::display::*;
use crate::telemetry::{SystemSnapshot, TelemetrySnapshot};
use crate::{HardwareBackend, LinuxStandardBackend, MockNitro16Backend, PowerChordConfig};

fn report(refresh_mhz: u32) -> DisplayReport {
    DisplayReport {
        backend: DisplayBackendKind::Sway,
        requested_hz: 60,
        status: DisplaySyncStatus::Applied,
        reason: None,
        selected_mhz: Some(refresh_mhz),
        observed: Some(ObservedMode {
            connector: "eDP-1".to_string(),
            mode_id: "1920x1200@59.940Hz".to_string(),
            width: 1920,
            height: 1200,
            refresh_mhz,
        }),
        variable_refresh: Some(VariableRefresh::Off),
        available_mhz: vec![59_940, 165_000],
    }
}

#[test]
fn reports_are_validated_and_bounded() {
    assert!(report(59_940).validate().is_ok());
    let broken: [fn(&mut DisplayReport); 10] = [
        |r| r.observed.as_mut().unwrap().connector = "eDP-1\n".into(),
        |r| r.observed.as_mut().unwrap().connector = "x".repeat(33),
        |r| r.observed.as_mut().unwrap().mode_id = "x".repeat(65),
        |r| r.observed.as_mut().unwrap().mode_id = String::new(),
        |r| r.observed.as_mut().unwrap().width = 0,
        |r| r.observed.as_mut().unwrap().refresh_mhz = u32::MAX,
        |r| r.selected_mhz = Some(0),
        |r| r.available_mhz = vec![60_000; 65],
        |r| r.reason = Some("x".repeat(241)),
        |r| r.reason = Some("\u{1b}[31m".into()),
    ];
    let mut slot = DisplayReportSlot::default();
    for (i, change) in broken.iter().enumerate() {
        let mut bad = report(59_940);
        change(&mut bad);
        assert!(slot.store(bad, Instant::now()).is_err(), "case {i}");
    }
    assert_eq!(slot.telemetry(60, Instant::now()).report, None);
}

#[test]
fn a_status_needs_matching_evidence() {
    use DisplaySyncStatus::*;
    let check = |change: &dyn Fn(&mut DisplayReport)| {
        let mut report = report(59_940);
        change(&mut report);
        report.validate().is_ok()
    };
    // Observations are about the internal panel only.
    assert!(!check(&|r| r.observed.as_mut().unwrap().connector = "HDMI-A-1".into()));
    for status in [Applied, AlreadyActive, UserOverride, Reverted] {
        assert!(check(&|r| r.status = status), "{status:?}");
        assert!(!check(&|r| (r.status, r.observed) = (status, None)), "{status:?}");
    }
    for status in [Kept, Failed] {
        assert!(check(&|r| (r.status, r.observed, r.selected_mhz) = (status, None, None)));
    }
    assert!(!check(&|r| r.selected_mhz = None));
    assert!(!check(&|r| r.selected_mhz = Some(165_000)));
    assert!(!check(&|r| (r.status, r.requested_hz) = (AlreadyActive, 165)));

    assert!(!check(&|r| r.status = Unsupported));
    assert!(!check(&|r| (r.status, r.observed) = (Unsupported, None)));
    assert!(!check(&|r| r.backend = DisplayBackendKind::Unknown));
    assert!(check(&|r| {
        *r = DisplayReport { reason: None, ..r.clone() };
        (r.backend, r.status) = (DisplayBackendKind::Unknown, Unsupported);
        (r.observed, r.selected_mhz) = (None, None);
        r.variable_refresh = None;
        r.available_mhz.clear();
    }));
}

#[test]
fn reports_expire() {
    let start = Instant::now();
    let mut slot = DisplayReportSlot::default();
    assert_eq!(slot.telemetry(165, start).observed_hz(), None);
    slot.store(report(59_940), start).unwrap();

    let telemetry = slot.telemetry(165, start + REPORT_TTL);
    assert_eq!((telemetry.requested_hz, telemetry.observed_hz()), (165, Some(60)));
    assert_eq!(telemetry.report_age_s, Some(90));

    let telemetry = slot.telemetry(165, start + REPORT_TTL + Duration::from_millis(1));
    assert_eq!((telemetry.report.as_ref(), telemetry.observed_hz()), (None, None));
}

/// Session agents from before phase 7 switch to whatever `active_refresh_hz` says, and take 0
/// as "the lowest rate". On the wire it therefore keeps its old meaning.
#[test]
fn legacy_field_stays_the_request_and_the_truth_is_separate() {
    let root = std::env::temp_dir().join(format!("powerchord-display-none-{}", std::process::id()));
    let mut linux =
        LinuxStandardBackend::with_roots(root.join("sys"), root.join("proc"), None, true, false);
    let mut mock = MockNitro16Backend::in_memory();
    for backend in [&mut linux as &mut dyn HardwareBackend, &mut mock] {
        backend.set_chord(ChordId::Max).unwrap();
        let telemetry = backend.snapshot().telemetry;
        assert_eq!(telemetry.active_refresh_hz, 165);
        let display = telemetry.display.unwrap();
        assert_eq!((display.requested_hz, display.observed_hz()), (165, None));

        backend.report_display(report(59_940)).unwrap();
        backend.tick();
        let telemetry = backend.snapshot().telemetry;
        assert_eq!(telemetry.active_refresh_hz, 165);
        let display = telemetry.display.unwrap();
        assert_eq!((display.requested_hz, display.observed_hz()), (165, Some(60)));
        assert_eq!(display.report.unwrap().observed.unwrap().refresh_mhz, 59_940);
    }
}

#[test]
fn sync_target_comes_from_the_profile_and_simulation_is_ignored() {
    let mut mock = MockNitro16Backend::in_memory();
    mock.set_chord(ChordId::Low).unwrap();
    let mut snapshot = mock.snapshot();
    assert_eq!(snapshot.telemetry.active_refresh_hz, 60);
    assert_eq!(SyncRequest::from_snapshot(&snapshot), None);

    snapshot.is_mock = false;
    snapshot.telemetry.active_refresh_hz = 144; // not a source for new clients
    let request = SyncRequest::from_snapshot(&snapshot).unwrap();
    assert_eq!((request.target_hz, request.may_switch), (60, true));
    snapshot.read_only = true;
    assert!(!SyncRequest::from_snapshot(&snapshot).unwrap().may_switch);
}

#[test]
fn old_snapshots_and_old_configuration_stay_readable() {
    let snapshot = MockNitro16Backend::in_memory().snapshot();
    let mut json = serde_json::to_value(&snapshot).unwrap();
    json["telemetry"].as_object_mut().unwrap().remove("display");
    json["config"].as_object_mut().unwrap().remove("display");
    let old: SystemSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(old.telemetry.display, None);
    assert_eq!(old.config.display, DisplayConfig::default());

    // A phase 5 client ignores the additions but still needs every field it knows.
    let telemetry = serde_json::to_value(&snapshot.telemetry).unwrap();
    assert!(telemetry["active_refresh_hz"].is_u64());
    let _: TelemetrySnapshot = serde_json::from_value(telemetry).unwrap();

    let mut config = PowerChordConfig::default();
    config.display.external_connectors = vec!["DP-1".to_string()];
    let text = toml::to_string_pretty(&config).unwrap();
    assert_eq!(toml::from_str::<PowerChordConfig>(&text).unwrap(), config);
    let without: String = toml::to_string_pretty(&PowerChordConfig::default())
        .unwrap()
        .replace("[display]\nallow_nearest_rate = false\nexternal_connectors = []\n", "");
    assert!(!without.contains("[display]"));
    assert_eq!(
        toml::from_str::<PowerChordConfig>(&without).unwrap(),
        PowerChordConfig::default()
    );
}
