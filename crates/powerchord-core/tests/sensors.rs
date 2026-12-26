//! Sensor identity, classification and validity on temporary sysfs trees.

mod common;

use common::{Tree, DGPU, K10TEMP};
use powerchord_core::sensors::{
    select_cpu_temp, select_fan, select_gpu_temp, GpuPower, SampleScope, SensorTracker,
    NVML_FRESH_FOR, STALE_RETENTION,
};
use powerchord_core::{HardwareBackend, SampleStatus, SensorClass, SensorReading};
use std::fs;
use std::time::Duration;

const NOW: Duration = Duration::from_secs(1000);

fn all(tree: &Tree) -> Vec<powerchord_core::sensors::SensorChannel> {
    SensorTracker::new().sample(&tree.sys(), SampleScope::All, NOW)
}

fn readings(tree: &Tree) -> Vec<SensorReading> {
    all(tree).into_iter().map(|c| c.reading).collect()
}

fn class_of(readings: &[SensorReading], driver: &str, channel: &str) -> SensorClass {
    readings
        .iter()
        .find(|r| r.driver == driver && r.channel == channel)
        .unwrap_or_else(|| panic!("{driver}/{channel} not found"))
        .class
}

/// Modelled on a real AMD + NVIDIA Lenovo. The fan channels have no documented CPU/GPU meaning.
fn lenovo(numbers: [u32; 6]) -> Tree {
    let tree = Tree::new();
    let [acpi, nvme, cpu, mem, ec, gpu] = numbers;
    tree.write("devices/virtual/thermal/thermal_zone0/type", "acpitz\n");
    tree.write("devices/virtual/thermal/thermal_zone0/temp", "48000\n");
    tree.link("devices/virtual/thermal/thermal_zone0", "class/thermal/thermal_zone0");
    tree.hwmon(acpi, "acpitz", "devices/virtual/thermal/thermal_zone0", &[("temp1_input", "48000")]);
    tree.hwmon(
        nvme,
        "nvme",
        "devices/pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme0",
        &[("temp1_input", "39850"), ("temp1_label", "Composite")],
    );
    tree.hwmon(
        cpu,
        "k10temp",
        K10TEMP,
        &[
            ("temp1_input", "55125"),
            ("temp1_label", "Tctl"),
            ("temp3_input", "51000"),
            ("temp3_label", "Tccd1"),
        ],
    );
    tree.hwmon(
        mem,
        "spd5118",
        "devices/pci0000:00/0000:00:14.0/i2c-3/3-0050",
        &[("temp1_input", "44250")],
    );
    tree.write("devices/pci0000:00/0000:00:14.0/class", "0x0c0500\n");
    tree.write("devices/pci0000:00/0000:00:14.0/power/runtime_status", "suspended\n");
    tree.hwmon(
        ec,
        "lenovo_wmi_other",
        "devices/platform/PNP0C14:03",
        &[
            ("fan1_input", "2100"),
            ("fan1_max", "5400"),
            ("fan2_input", "0"),
        ],
    );
    let igpu = "devices/pci0000:00/0000:00:08.1/0000:05:00.0";
    tree.hwmon(gpu, "amdgpu", igpu, &[("temp1_input", "46000"), ("temp1_label", "edge")]);
    tree
}

#[test]
fn classifies_components_and_keeps_undocumented_fans_unassigned() {
    let tree = lenovo([1, 3, 4, 5, 7, 8]);
    let found = readings(&tree);
    assert_eq!(found.len(), 8, "the ACPI zone must not be listed twice");
    for (driver, channel, class) in [
        ("acpitz", "temp1", SensorClass::Board),
        ("nvme", "temp1", SensorClass::Storage),
        ("k10temp", "temp1", SensorClass::CpuPackage),
        ("k10temp", "temp3", SensorClass::CpuCore),
        ("spd5118", "temp1", SensorClass::Memory),
        ("lenovo_wmi_other", "fan1", SensorClass::Unassigned),
        ("lenovo_wmi_other", "fan2", SensorClass::Unassigned),
        ("amdgpu", "temp1", SensorClass::Gpu),
    ] {
        assert_eq!(class_of(&found, driver, channel), class, "{driver}/{channel}");
    }
    assert!(found.iter().all(|r| r.status == SampleStatus::Valid), "{found:#?}");

    let telemetry = tree.backend().snapshot().telemetry;
    assert_eq!(telemetry.cpu_temp_c, 55.1);
    assert_eq!((telemetry.cpu_fan_rpm, telemetry.gpu_fan_rpm), (0, 0));
    assert_eq!((telemetry.cpu_fan_pct, telemetry.gpu_fan_pct), (0, 0));
    let sensors = telemetry.sensors.unwrap();
    assert_eq!(sensors.cpu_fan.status, SampleStatus::Missing);
    let fans: Vec<_> = sensors.readings.iter().filter(|r| r.unit == "RPM").collect();
    assert_eq!(fans.len(), 2);
    assert_eq!(fans[1].value, Some(0.0));
    assert_eq!(fans[1].status, SampleStatus::Valid, "a stopped fan is a valid reading");
    assert!(
        sensors.readings.iter().all(|r| r.class != SensorClass::Storage),
        "the daemon must not poll drives"
    );
}

#[test]
fn registration_order_does_not_change_identity_or_order() {
    assert_eq!(readings(&lenovo([1, 3, 4, 5, 7, 8])), readings(&lenovo([12, 8, 0, 2, 10, 3])));
}

#[test]
fn channels_sort_numerically() {
    let tree = Tree::new();
    let attrs = ["fan10_input", "fan2_input", "fan1_input"].map(|a| (a, "1000"));
    tree.hwmon(0, "nct6775", "devices/platform/nct6775.656", &attrs);
    let channels: Vec<_> = readings(&tree).into_iter().map(|r| r.channel).collect();
    assert_eq!(channels, ["fan1", "fan2", "fan10"]);
}

#[test]
fn duplicate_driver_names_stay_distinct() {
    let tree = Tree::new();
    for (n, slot) in [(6, "0051"), (5, "0050")] {
        let device = format!("devices/pci0000:00/0000:00:14.0/i2c-3/3-{slot}");
        tree.hwmon(n, "spd5118", &device, &[("temp1_input", &format!("4{n}000"))]);
    }
    // Two twins without any device information.
    for n in [1, 2] {
        tree.write(&format!("class/hwmon/hwmon{n}/name"), "mystery\n");
        tree.write(&format!("class/hwmon/hwmon{n}/temp1_input"), "30000\n");
    }
    let found = readings(&tree);
    let ids: std::collections::BTreeSet<_> = found.iter().map(|r| &r.id).collect();
    assert_eq!(ids.len(), 4, "{ids:?}");
    let memory: Vec<_> = found.iter().filter(|r| r.driver == "spd5118").collect();
    assert_eq!(memory[0].device, "pci0000:00/0000:00:14.0/i2c-3/3-0050");
    assert_eq!(memory[0].value, Some(45.0));
}

#[test]
fn missing_labels_fall_back_to_what_the_driver_defines() {
    let tree = Tree::new();
    tree.hwmon(0, "k10temp", K10TEMP, &[("temp1_input", "50000"), ("temp4_input", "49000")]);
    tree.hwmon(1, "coretemp", "devices/platform/coretemp.0", &[("temp1_input", "50000")]);
    tree.hwmon(2, "mystery", "devices/platform/x", &[("temp1_input", "50000"), ("fan1_input", "900")]);
    let found = readings(&tree);
    assert_eq!(class_of(&found, "k10temp", "temp1"), SensorClass::CpuPackage);
    assert_eq!(class_of(&found, "k10temp", "temp4"), SensorClass::CpuCore);
    assert_eq!(class_of(&found, "coretemp", "temp1"), SensorClass::CpuCore);
    assert_eq!(class_of(&found, "mystery", "temp1"), SensorClass::Unassigned);
    assert_eq!(class_of(&found, "mystery", "fan1"), SensorClass::Unassigned);
}

#[test]
fn intel_package_wins_over_cores_and_cores_use_the_hottest() {
    let tree = Tree::new();
    let device = "devices/platform/coretemp.0";
    let cores = [
        ("temp2_input", "61000"),
        ("temp2_label", "Core 0"),
        ("temp3_input", "72000"),
        ("temp3_label", "Core 1"),
    ];
    tree.hwmon(3, "coretemp", device, &cores);
    assert_eq!(select_cpu_temp(&all(&tree)).value, Some(72.0));
    // The hottest core may be the one that cannot be read.
    tree.write(&format!("{device}/hwmon/hwmon3/temp3_input"), "x");
    assert_eq!(select_cpu_temp(&all(&tree)).status, SampleStatus::Invalid);

    tree.write(&format!("{device}/hwmon/hwmon3/temp1_input"), "70000");
    tree.write(&format!("{device}/hwmon/hwmon3/temp1_label"), "Package id 0");
    let package = select_cpu_temp(&all(&tree));
    assert_eq!(package.value, Some(70.0));
    assert_eq!(package.source.as_deref(), Some("coretemp@platform/coretemp.0/temp1"));
}

#[test]
fn labels_identify_fans_and_temperatures() {
    let tree = Tree::new();
    tree.hwmon(
        0,
        "dell_smm",
        "devices/platform/dell_smm_hwmon",
        &[
            ("fan1_input", "2500"),
            ("fan1_label", "Processor Fan"),
            ("fan2_input", "2700"),
            ("fan2_label", "Video Fan"),
            ("fan3_input", "900"),
            ("fan3_label", "CPU/GPU Fan"),
            ("temp1_input", "60000"),
            ("temp1_label", "CPU"),
            ("temp2_input", "50000"),
            ("temp2_label", "CPU VRM"),
            ("temp3_input", "40000"),
            ("temp3_label", "SODIMM"),
        ],
    );
    let found = readings(&tree);
    for (channel, class) in [
        ("fan1", SensorClass::CpuFan),
        ("fan2", SensorClass::GpuFan),
        ("fan3", SensorClass::Unassigned),
        ("temp1", SensorClass::CpuPackage),
        ("temp2", SensorClass::Board),
        ("temp3", SensorClass::Memory),
    ] {
        assert_eq!(class_of(&found, "dell_smm", channel), class, "{channel}");
    }
}

#[test]
fn vendor_channel_meaning_applies_to_that_vendors_driver_only() {
    let fans = [("fan1_input", "2200"), ("fan2_input", "2300")];
    let acer = Tree::new();
    acer.hwmon(3, "acer", "devices/platform/acer-wmi", &fans);
    let telemetry = acer.backend().snapshot().telemetry;
    assert_eq!((telemetry.cpu_fan_rpm, telemetry.gpu_fan_rpm), (2200, 2300));
    assert_eq!(telemetry.cpu_fan_pct, 0, "no known maximum, so no percentage");
    assert_eq!(telemetry.sensors.unwrap().cpu_fan.percent, None);

    let other = Tree::new();
    other.hwmon(3, "msi_wmi_platform", "devices/platform/msi", &fans);
    let telemetry = other.backend().snapshot().telemetry;
    assert_eq!((telemetry.cpu_fan_rpm, telemetry.gpu_fan_rpm), (0, 0));
}

#[test]
fn fan_percentage_needs_a_plausible_driver_maximum() {
    for (max, expected) in [("5000", Some(50)), ("2000", Some(100)), ("0", None), ("65535", None)] {
        let tree = Tree::new();
        let attrs = [("fan1_input", "2500"), ("fan1_label", "cpu_fan"), ("fan1_max", max)];
        tree.hwmon(0, "asus", "devices/platform/asus-nb-wmi", &attrs);
        let sample = select_fan(&all(&tree), SensorClass::CpuFan);
        assert_eq!((sample.value, sample.percent), (Some(2500.0), expected), "max {max}");
    }
}

#[test]
fn fan_readings_distinguish_stopped_from_broken() {
    for (raw, status) in [
        ("0", SampleStatus::Valid),
        ("20000", SampleStatus::Valid),
        ("-1", SampleStatus::Invalid),
        ("65535", SampleStatus::Invalid),
        ("fast", SampleStatus::Invalid),
    ] {
        let tree = Tree::new();
        tree.hwmon(0, "acer", "devices/platform/acer-wmi", &[("fan1_input", raw)]);
        assert_eq!(readings(&tree)[0].status, status, "reading {raw}");
    }
    for (fault, status) in [
        ("0", SampleStatus::Valid),
        ("1", SampleStatus::Invalid),
        ("2", SampleStatus::Invalid),
        ("", SampleStatus::Invalid),
        ("ok", SampleStatus::Invalid),
    ] {
        let tree = Tree::new();
        let attrs = [("fan1_input", "1200"), ("fan1_fault", fault)];
        tree.hwmon(0, "acer", "devices/platform/acer-wmi", &attrs);
        assert_eq!(readings(&tree)[0].status, status, "fault {fault:?}");
        // Exists but cannot be read.
        let path = tree.path("devices/platform/acer-wmi/hwmon/hwmon0/fan1_fault");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(readings(&tree)[0].status, SampleStatus::Invalid);
    }
}

#[test]
fn an_unreadable_sensor_is_stale_then_missing() {
    let tree = Tree::new();
    tree.hwmon(0, "k10temp", K10TEMP, &[("temp1_input", "50000")]);
    let input = tree.path(&format!("{K10TEMP}/hwmon/hwmon0/temp1_input"));
    let mut tracker = SensorTracker::new();
    let mut sample = |after: Duration| {
        select_cpu_temp(&tracker.sample(&tree.sys(), SampleScope::All, NOW + after))
    };
    assert_eq!(sample(Duration::ZERO).age_ms, Some(0));
    // A directory still exists but fails to read, like an attribute returning EIO.
    fs::remove_file(&input).unwrap();
    fs::create_dir(&input).unwrap();
    let stale = sample(Duration::from_secs(2));
    assert_eq!((stale.status, stale.value), (SampleStatus::Stale, Some(50.0)));
    assert_eq!(stale.age_ms, Some(2000));
    assert_eq!(stale.valid_value(), None);
    let gone = sample(STALE_RETENTION + Duration::from_secs(1));
    assert_eq!((gone.status, gone.value), (SampleStatus::Missing, None));
}

#[test]
fn known_thermal_zones_are_a_fallback_only() {
    let tree = Tree::new();
    for (n, kind, temp) in [(0, "acpitz", "27800"), (1, "x86_pkg_temp", "64000"), (2, "INT3400 Thermal", "20000")] {
        tree.write(&format!("class/thermal/thermal_zone{n}/type"), kind);
        tree.write(&format!("class/thermal/thermal_zone{n}/temp"), temp);
    }
    assert_eq!(readings(&tree).len(), 2);
    assert_eq!(select_cpu_temp(&all(&tree)).value, Some(64.0));
    tree.hwmon(0, "k10temp", K10TEMP, &[("temp1_input", "50000")]);
    assert_eq!(select_cpu_temp(&all(&tree)).value, Some(50.0));

    let arm = Tree::new();
    for (n, kind) in [(0, "cpu0-thermal"), (1, "cpu1-thermal"), (2, "gpu-thermal")] {
        arm.write(&format!("class/thermal/thermal_zone{n}/type"), kind);
        arm.write(&format!("class/thermal/thermal_zone{n}/temp"), &format!("4{n}000"));
    }
    assert_eq!(select_cpu_temp(&all(&arm)).value, Some(41.0));
}

#[test]
fn a_machine_with_only_an_acpi_zone_has_no_cpu_temperature() {
    let tree = Tree::new();
    tree.write("class/thermal/thermal_zone0/type", "acpitz\n");
    tree.write("class/thermal/thermal_zone0/temp", "27800\n");
    let telemetry = tree.backend().snapshot().telemetry;
    assert_eq!(telemetry.cpu_temp_c, 0.0);
    assert_eq!(telemetry.sensors.unwrap().cpu_temp.status, SampleStatus::Missing);
}

#[test]
fn a_fanless_machine_without_hwmon_works() {
    let tree = Tree::new();
    let mut backend = tree.backend();
    backend.tick();
    let sensors = backend.snapshot().telemetry.sensors.unwrap();
    assert!(sensors.readings.is_empty());
    assert_eq!(sensors.cpu_fan.status, SampleStatus::Missing);
}

#[test]
fn the_discrete_gpu_temperature_comes_from_that_gpu() {
    let bdf = Some("0000:01:00.0");
    let tree = lenovo([1, 3, 4, 5, 7, 8]);
    let gpu_temp = |channels: &[_], power, nvml| {
        select_gpu_temp(channels, power, bdf, nvml, NVML_FRESH_FOR)
    };
    let integrated_only = gpu_temp(&all(&tree), GpuPower::Active, None);
    assert_eq!(integrated_only.status, SampleStatus::Missing);

    tree.hwmon(9, "amdgpu", DGPU, &[("temp1_input", "71000"), ("temp2_input", "83000")]);
    let channels = all(&tree);
    assert_eq!(gpu_temp(&channels, GpuPower::Active, None).value, Some(71.0));
    let nvml_at = |temp: f32, secs| Some((temp, Duration::from_secs(secs)));
    let nvml = gpu_temp(&channels, GpuPower::Active, nvml_at(68.0, 0));
    assert_eq!((nvml.value, nvml.source.as_deref()), (Some(68.0), Some("nvml")));
    assert_eq!(
        gpu_temp(&channels, GpuPower::Suspended, nvml_at(68.0, 0)).status,
        SampleStatus::Suspended
    );
    // NVML's error value is not a temperature.
    assert_eq!(gpu_temp(&channels, GpuPower::Active, nvml_at(0.0, 0)).value, Some(71.0));
    // Good enough to display is not good enough to control a fan.
    let second_old = nvml_at(40.0, 1);
    assert_eq!(gpu_temp(&[], GpuPower::Active, second_old).valid_value(), Some(40.0));
    let control = select_gpu_temp(&[], GpuPower::Active, bdf, second_old, Duration::ZERO);
    assert_eq!(control.status, SampleStatus::Stale);
    // An old driver reading must not hide a live sensor, and alone it is only stale.
    let live = gpu_temp(&channels, GpuPower::Active, nvml_at(40.0, 30));
    assert_eq!(live.valid_value(), Some(71.0));
    let old = gpu_temp(&[], GpuPower::Active, nvml_at(40.0, 30));
    assert_eq!((old.status, old.age_ms), (SampleStatus::Stale, Some(30_000)));
    assert_eq!(old.valid_value(), None);
}

#[test]
fn a_suspended_device_is_not_read() {
    let tree = Tree::new();
    for (n, device) in [(1, "devices/platform/ec"), (2, "devices/pci0000:00/0000:02:00.0/nvme/nvme0")] {
        tree.hwmon(n, "x", device, &[("temp1_input", "50000"), ("fan1_input", "900")]);
    }
    tree.write("devices/platform/ec/power/runtime_status", "suspended\n");
    tree.write("devices/pci0000:00/0000:02:00.0/power/runtime_status", "suspended\n");
    let found = readings(&tree);
    assert_eq!(found.len(), 4);
    assert!(found.iter().all(|r| r.status == SampleStatus::Suspended && r.value.is_none()));
}

#[test]
fn identifiers_in_names_paths_and_labels_are_not_published() {
    let tree = Tree::new();
    // Names from the power supply class carry the peripheral's address or serial number.
    tree.write(
        "devices/virtual/misc/uhid/0005:046D:B342.0004/power_supply/x/hwmon/hwmon0/name",
        "hid_dc_2c_26_aa_bb_cc_battery\n",
    );
    let uhid = "devices/virtual/misc/uhid/0005:046D:B342.0004/power_supply/x/hwmon/hwmon0";
    tree.write(&format!("{uhid}/temp1_input"), "30000");
    tree.link(uhid, "class/hwmon/hwmon0");
    let labels = [
        ("temp1_input", "50000"),
        ("temp1_label", "alice-laptop CPU"),
        ("temp2_input", "50000"),
        ("temp2_label", "SN12345678"),
        ("temp3_input", "50000"),
        ("temp3_label", "Core 12"),
    ];
    for (n, serial) in [(1, "SER1ALA"), (2, "SER1ALB")] {
        let device = format!("devices/platform/ec-{serial}/usb1/1-2/{serial}");
        tree.hwmon(n, "corsairpsu", &device, &labels);
    }
    tree.write("class/thermal/thermal_zone0/type", "alice-zone\n");
    tree.write("class/thermal/thermal_zone0/temp", "30000\n");
    let found = readings(&tree);
    assert_eq!(found.len(), 8);
    let json = serde_json::to_string(&found).unwrap().to_lowercase();
    for secret in ["ser1al", "alice", "12345", "2c_26", "046d", "battery"] {
        assert!(!json.contains(secret), "{secret} in {json}");
    }
    assert!(json.contains("core 12") && json.contains("corsairpsu"));
    let ids: std::collections::BTreeSet<_> = found.iter().map(|r| &r.id).collect();
    assert_eq!(ids.len(), found.len(), "ids stay unique");
}

#[test]
fn a_public_id_is_never_passed_on_to_another_device() {
    let tree = Tree::new();
    let device = |s: &str| format!("devices/platform/serial-{s}");
    tree.hwmon(1, "corsairpsu", &device("a"), &[("temp1_input", "50000")]);
    tree.hwmon(2, "corsairpsu", &device("b"), &[("temp1_input", "50000")]);
    let mut tracker = SensorTracker::new();
    let mut ids = || -> Vec<String> {
        let sampled = tracker.sample(&tree.sys(), SampleScope::All, NOW);
        sampled.into_iter().map(|c| c.reading.id).collect()
    };
    let before = ids();
    tree.remove_hwmon(1, &device("a"));
    assert_eq!(ids(), before[1..]);
}

#[test]
fn snapshots_from_an_older_daemon_still_parse() {
    let tree = Tree::acer();
    let mut json = serde_json::to_value(tree.backend().snapshot()).unwrap();
    json["telemetry"].as_object_mut().unwrap().remove("sensors").unwrap();
    let old: powerchord_core::SystemSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(old.telemetry.sensors, None);
    assert_eq!(old.telemetry.cpu_temp_c, 62.0);
}
