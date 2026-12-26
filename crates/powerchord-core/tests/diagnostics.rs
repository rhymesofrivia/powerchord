//! The diagnostics report must stay read-only, complete and free of identifiers.

mod common;

use common::{Tree, DGPU, FAN_SPEED};
use powerchord_core::{DiagnosticsReport, SampleStatus};
use std::fs;
use std::path::Path;

/// Path, content and modification time of every file below `dir`.
fn state(dir: &Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let meta = fs::symlink_metadata(entry.path()).unwrap();
        if meta.is_dir() {
            found.extend(state(&entry.path()));
        } else if meta.is_file() {
            let path = entry.path();
            let content = fs::read(&path).unwrap();
            found.push((path.display().to_string(), content, meta.modified().unwrap()));
        }
    }
    found.sort();
    found
}

#[test]
fn reports_everything_and_changes_nothing() {
    let tree = Tree::acer().with_dgpu("suspended");
    tree.write(FAN_SPEED, "45,0\n");
    let ec = [("fan1_input", "2100"), ("temp2_input", "0")];
    tree.hwmon(3, "acer", "devices/platform/acer-wmi", &ec);
    tree.hwmon(4, "nouveau", DGPU, &[("temp1_input", "50000")]);
    tree.write("class/dmi/id/product_serial", "SECRET123\n");
    tree.write("class/power_supply/BAT0/serial_number", "SECRET456\n");
    let before = state(&tree.sys());

    let report = DiagnosticsReport::collect(&tree.sys());

    assert_eq!(state(&tree.sys()), before);
    assert_eq!(report.cpu_temp.value, Some(62.0));
    assert_eq!(report.cpu_fan.value, Some(2100.0));
    assert_eq!(report.gpu_fan.status, SampleStatus::Missing);
    let fan = report.fan_interface.as_ref().unwrap();
    assert_eq!((fan.cpu_duty_pct, fan.gpu_duty_pct), (Some(45), None));
    assert_eq!(report.gpus.len(), 1);
    assert_eq!(report.gpus[0].runtime_status.as_deref(), Some("suspended"));
    for id in ["nouveau@pci0000:00/0000:00:01.1/0000:01:00.0/temp1", "acer@platform/acer-wmi/temp2"] {
        let gpu = report.sensors.iter().find(|r| r.id == id).unwrap();
        assert_eq!((gpu.status, gpu.value), (SampleStatus::Suspended, None), "{id}");
    }

    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("SECRET"));
    assert!(!json.contains(&tree.sys().display().to_string()), "no absolute paths");
    assert_eq!(serde_json::from_str::<DiagnosticsReport>(&json).unwrap(), report);
}

#[test]
fn works_without_any_sensor() {
    let report = DiagnosticsReport::collect(&Tree::new().sys());
    assert!(report.sensors.is_empty() && report.gpus.is_empty());
    assert_eq!(report.fan_interface, None);
}
