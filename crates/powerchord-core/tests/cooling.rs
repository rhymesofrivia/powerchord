//! Fan safety, driven through the public backend API on temporary sysfs trees.

mod common;

use common::{HookClock, TestClock, Tree, DGPU, FAN_SPEED, K10TEMP};
use powerchord_core::cooling::{REASSERT_INTERVAL_TICKS, REASSERT_TICKS, RECOVERY_TICKS};
use powerchord_core::{
    restore_firmware_fans, ChordId, FanControlState, FanControlStatus, FanMode, FanRestoreOutcome,
    HardwareBackend, LinuxStandardBackend, PowerChordConfig, SampleStatus, SensorTelemetry,
};
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

fn sensors(backend: &LinuxStandardBackend) -> SensorTelemetry {
    backend.snapshot().telemetry.sensors.unwrap()
}

fn status(backend: &LinuxStandardBackend) -> FanControlStatus {
    sensors(backend).fan_control
}

/// Backend with the default custom-curve profile, already controlling the fans.
fn custom(tree: &Tree) -> LinuxStandardBackend {
    let mut backend = tree.backend();
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Custom);
    assert_ne!(tree.fan(), "0,0");
    backend
}

#[test]
fn losing_the_cpu_sensor_returns_fans_to_firmware() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    fs::remove_file(tree.path(&format!("{K10TEMP}/hwmon/hwmon1/temp1_input"))).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(status(&backend).state, FanControlState::Fallback);
    let telemetry = backend.snapshot().telemetry;
    assert_eq!(telemetry.cpu_temp_c, 0.0);
    assert!(telemetry.warnings[0].contains("CPU sıcaklığı"), "{:?}", telemetry.warnings);
}

#[test]
fn implausible_cpu_readings_return_fans_to_firmware() {
    for bad in ["", "n/a", "-5000", "0", "48", "255000", "99999999999999999999"] {
        let tree = Tree::acer();
        let mut backend = custom(&tree);
        tree.cpu_temp(bad);
        backend.tick();
        assert_eq!(tree.fan(), "0,0", "reading {bad:?}");
        assert_eq!(sensors(&backend).cpu_temp.status, SampleStatus::Invalid);
    }
}

#[test]
fn a_failing_cpu_sensor_is_not_replaced_by_an_acpi_zone() {
    let tree = Tree::acer();
    tree.write("class/thermal/thermal_zone0/type", "acpitz\n");
    tree.write("class/thermal/thermal_zone0/temp", "27800\n");
    let mut backend = custom(&tree);
    tree.remove_hwmon(1, K10TEMP);
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(sensors(&backend).cpu_temp.status, SampleStatus::Missing);
}

#[test]
fn switching_to_another_cpu_source_goes_through_firmware_control() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    tree.write("class/thermal/thermal_zone0/type", "x86_pkg_temp\n");
    tree.write("class/thermal/thermal_zone0/temp", "45000\n");
    tree.remove_hwmon(1, K10TEMP);
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    for _ in 0..RECOVERY_TICKS {
        backend.tick();
    }
    assert_ne!(tree.fan(), "0,0");
}

#[test]
fn custom_control_resumes_only_after_consecutive_good_ticks() {
    let tree = Tree::acer();
    tree.cpu_temp("86000");
    let mut backend = custom(&tree);
    let hot = tree.fan();
    tree.cpu_temp("bad");
    backend.tick();
    tree.cpu_temp("40000");
    for _ in 1..RECOVERY_TICKS {
        backend.tick();
        assert_eq!(tree.fan(), "0,0");
    }
    // One more glitch starts the count again.
    tree.cpu_temp("bad");
    backend.tick();
    tree.cpu_temp("40000");
    for _ in 1..RECOVERY_TICKS {
        backend.tick();
        assert_eq!(tree.fan(), "0,0");
    }
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Custom);
    assert_eq!(status(&backend).reason, None);
    assert_ne!(tree.fan(), hot, "hysteresis must not remember the old temperature");
    assert_eq!(status(&backend).cpu_duty_pct, Some(22));
}

#[test]
fn switching_profiles_does_not_skip_the_recovery_period() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    tree.cpu_temp("bad");
    backend.tick();
    tree.cpu_temp("62000");
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "0,0");

    // However often a profile is chosen, only ticks count.
    for _ in 2..RECOVERY_TICKS {
        for _ in 0..RECOVERY_TICKS {
            backend.set_chord(ChordId::MaxLlm).unwrap();
        }
        backend.tick();
        assert_eq!(tree.fan(), "0,0");
    }
    backend.set_chord(ChordId::MaxLlm).unwrap();
    assert_eq!(tree.fan(), "0,0");
    backend.tick();
    assert_eq!(tree.fan(), "41,0");
}

#[test]
fn a_failed_restore_is_reported_and_retried_until_it_succeeds() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    let manual = tree.fan();
    tree.cpu_temp("bad");
    tree.break_fan();
    for _ in 0..3 {
        backend.tick();
        assert_eq!(status(&backend).state, FanControlState::Failed);
        assert_eq!(status(&backend).cpu_duty_pct, None);
        assert_eq!(backend.snapshot().telemetry.warnings.len(), 2);
    }
    // The sensor is back, but manual speeds are still in the hardware.
    tree.cpu_temp("62000");
    for _ in 0..RECOVERY_TICKS * 2 {
        backend.tick();
        assert_eq!(status(&backend).state, FanControlState::Failed);
    }
    tree.repair_fan(&manual);
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(status(&backend).state, FanControlState::Fallback);
    for _ in 0..RECOVERY_TICKS {
        backend.tick();
    }
    assert_eq!(tree.fan(), manual);
}

#[test]
fn a_failed_write_in_auto_mode_is_retried() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    let manual = tree.fan();
    tree.break_fan();
    assert!(backend.set_fan_mode(FanMode::Auto).is_err());
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Failed);
    tree.repair_fan(&manual);
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    assert!(backend.snapshot().telemetry.warnings.is_empty());
}

#[test]
fn a_write_that_does_not_take_effect_is_a_failure() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    // Accepts every write but never reads it back.
    fs::remove_file(tree.path(FAN_SPEED)).unwrap();
    std::os::unix::fs::symlink("/dev/null", tree.path(FAN_SPEED)).unwrap();
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Failed);
    assert!(backend.shutdown().is_err());
}

#[test]
fn a_vanished_fan_driver_is_a_failure_until_it_returns() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    fs::remove_file(tree.path(FAN_SPEED)).unwrap();
    backend.set_fan_mode(FanMode::Auto).unwrap_err();
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Failed);
    assert!(!tree.path(FAN_SPEED).exists(), "must not create the attribute");
    tree.write(FAN_SPEED, "60,60\n");
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn a_suspended_gpu_leaves_only_its_own_fan_to_firmware() {
    let tree = Tree::acer().with_dgpu("suspended");
    let mut backend = custom(&tree);
    assert_eq!(tree.fan(), "41,0");
    assert_eq!(sensors(&backend).gpu_temp.status, SampleStatus::Suspended);
    assert!(backend.snapshot().telemetry.warnings.is_empty());

    // The GPU wakes up and reports through the vendor's own sensor.
    tree.hwmon(4, "acer", "devices/platform/acer-wmi", &[("temp2_input", "66000")]);
    tree.dgpu_status("active");
    backend.tick();
    assert_eq!(tree.fan(), "41,56");
    tree.dgpu_status("suspended");
    backend.tick();
    assert_eq!(tree.fan(), "41,0");
}

#[test]
fn a_running_gpu_without_temperature_is_a_failure() {
    for state in ["active", "unsupported", "error"] {
        let tree = Tree::acer().with_dgpu("suspended");
        let mut backend = custom(&tree);
        tree.dgpu_status(state);
        backend.tick();
        assert_eq!(tree.fan(), "0,0", "runtime status {state}");
        assert_eq!(status(&backend).state, FanControlState::Fallback);
        assert!(backend.snapshot().telemetry.warnings[0].contains("GPU sıcaklığı"));
    }
}

#[test]
fn a_gpu_removed_from_the_bus_counts_as_off() {
    let tree = Tree::acer().with_dgpu("suspended");
    let mut backend = custom(&tree);
    fs::remove_file(tree.path("bus/pci/devices/0000:01:00.0")).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "41,0");
}

#[test]
fn the_hwmon_sensors_of_a_suspended_gpu_are_not_read() {
    let tree = Tree::acer().with_dgpu("suspended");
    tree.hwmon(7, "amdgpu", DGPU, &[("temp1_input", "55000"), ("temp1_label", "edge")]);
    let backend = tree.backend();
    let sensors = sensors(&backend);
    let reading = sensors.readings.iter().find(|r| r.driver == "amdgpu").unwrap();
    assert_eq!(reading.status, SampleStatus::Suspended);
    assert_eq!((reading.value, reading.label.as_deref()), (None, None));
}

#[test]
fn speeds_restored_by_the_driver_or_other_tools_are_corrected() {
    let tree = Tree::acer();
    let mut backend = tree.backend();
    // The driver restores its saved pair on AC changes, here while the profile says auto.
    tree.write(FAN_SPEED, "30,30\n");
    backend.tick();
    assert_eq!(tree.fan(), "0,0");

    let mut backend = custom(&tree);
    let expected = tree.fan();
    tree.write(FAN_SPEED, "0,0\n");
    backend.tick();
    assert_eq!(tree.fan(), expected);
}

/// The driver prints a trailing newline and we do not write one, so the raw content shows whether
/// a tick wrote to the attribute.
fn wrote(tree: &Tree, backend: &mut LinuxStandardBackend) -> bool {
    let content = tree.fan();
    tree.write(FAN_SPEED, &format!("{content}\n"));
    backend.tick();
    assert_eq!(tree.fan(), content);
    !fs::read_to_string(tree.path(FAN_SPEED)).unwrap().ends_with('\n')
}

#[test]
fn fan_state_is_reasserted_after_resume_and_ac_changes_despite_matching_readback() {
    let tree = Tree::acer();
    let clock = TestClock::default();
    let mut backend = tree.backend_with(false, &clock);
    let mut automation = backend.snapshot().config.automation;
    automation.auto_low_on_battery = false;
    backend.set_automation(automation).unwrap();
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();

    clock.advance(30);
    assert!(!wrote(&tree, &mut backend), "a slow tick is not a resume");

    clock.suspend(3600);
    for _ in 0..REASSERT_TICKS {
        assert!(wrote(&tree, &mut backend));
    }
    assert!(!wrote(&tree, &mut backend));

    for online in ["0\n", "1\n"] {
        tree.write("class/power_supply/ACAD/online", online);
        for _ in 0..REASSERT_TICKS {
            assert!(wrote(&tree, &mut backend));
        }
        assert!(!wrote(&tree, &mut backend));
    }
}

#[test]
fn renumbered_hwmon_devices_after_resume_keep_custom_control() {
    let tree = Tree::acer();
    let clock = TestClock::default();
    let mut backend = tree.backend_with(false, &clock);
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();
    let before = (tree.fan(), sensors(&backend).cpu_temp.source);

    clock.suspend(600);
    tree.remove_hwmon(1, K10TEMP);
    tree.hwmon(1, "nvme", "devices/pci0000:00/0000:02:00.0/nvme/nvme0", &[("temp1_input", "35000")]);
    tree.hwmon(9, "k10temp", K10TEMP, &[("temp1_input", "62000"), ("temp1_label", "Tctl")]);
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Custom);
    assert_eq!((tree.fan(), sensors(&backend).cpu_temp.source), before);
}

#[test]
fn a_snapshot_from_before_suspend_is_stale() {
    let tree = Tree::acer();
    let clock = TestClock::default();
    let mut backend = tree.backend_with(false, &clock);
    assert_eq!(sensors(&backend).cpu_temp.status, SampleStatus::Valid);
    clock.suspend(60);
    assert_eq!(sensors(&backend).cpu_temp.status, SampleStatus::Stale);
    assert_eq!(sensors(&backend).cpu_temp.age_ms, Some(60_000));
    backend.tick();
    assert_eq!(sensors(&backend).cpu_temp.status, SampleStatus::Valid);
}

#[test]
fn leftover_manual_speeds_are_cleared_at_startup() {
    let tree = Tree::acer();
    tree.write(FAN_SPEED, "20,20\n");
    let backend = tree.backend();
    assert_eq!(tree.fan(), "0,0");
    drop(backend);

    // Also when that first write fails.
    tree.break_fan();
    let mut backend = tree.backend();
    tree.repair_fan("20,20\n");
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn max_mode_does_not_depend_on_temperatures() {
    let tree = Tree::acer();
    let mut backend = tree.backend();
    tree.cpu_temp("bad");
    backend.set_fan_mode(FanMode::Max).unwrap();
    assert_eq!(tree.fan(), "100,100");
    backend.tick();
    assert_eq!(tree.fan(), "100,100");
    assert_eq!(status(&backend).state, FanControlState::Max);
}

#[test]
fn choosing_max_during_a_sensor_failure_takes_effect() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    tree.cpu_temp("bad");
    backend.tick();
    backend.set_fan_mode(FanMode::Max).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "100,100");
}

#[test]
fn shutdown_restores_firmware_control_and_ends_all_fan_writes() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    backend.shutdown().unwrap();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(status(&backend).state, FanControlState::Firmware);
    backend.shutdown().unwrap();
    // A client request or tick that was already queued must not take the fans back.
    backend.set_fan_mode(FanMode::Max).unwrap_err();
    backend.set_chord(ChordId::MaxLlm).unwrap_err();
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn a_failed_shutdown_is_an_error_and_drop_tries_again() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    tree.break_fan();
    assert!(backend.shutdown().is_err());
    tree.repair_fan("50,50\n");
    drop(backend);
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn dropping_the_backend_restores_firmware_control() {
    let tree = Tree::acer();
    drop(custom(&tree));
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn read_only_mode_never_writes() {
    let tree = Tree::acer();
    tree.write(FAN_SPEED, "20,30\n");
    let clock = TestClock::default();
    let mut backend = tree.backend_with(true, &clock);
    for mode in [FanMode::Auto, FanMode::Max, FanMode::Custom] {
        backend.set_fan_mode(mode).unwrap();
        backend.tick();
        tree.cpu_temp("bad");
        clock.suspend(100);
        backend.tick();
    }
    assert_eq!(status(&backend).state, FanControlState::ReadOnly);
    backend.shutdown().unwrap();
    drop(backend);
    assert_eq!(fs::read_to_string(tree.path(FAN_SPEED)).unwrap(), "20,30\n");
}

#[test]
fn one_shot_restore_recovers_from_a_killed_daemon() {
    let tree = Tree::acer();
    // SIGKILL: no shutdown, no drop.
    std::mem::forget(custom(&tree));
    assert_ne!(tree.fan(), "0,0");
    for _ in 0..2 {
        assert!(matches!(
            restore_firmware_fans(&tree.sys()).unwrap(),
            FanRestoreOutcome::Restored { .. }
        ));
        assert_eq!(tree.fan(), "0,0");
    }
    tree.break_fan();
    assert!(restore_firmware_fans(&tree.sys()).is_err());
}

#[test]
fn machines_without_a_fan_interface_are_left_alone() {
    let tree = Tree::new();
    tree.hwmon(1, "k10temp", K10TEMP, &[("temp1_input", "50000")]);
    tree.hwmon(
        2,
        "thinkpad",
        "devices/platform/thinkpad_hwmon",
        &[("fan1_input", "2400"), ("pwm1", "120"), ("pwm1_enable", "2")],
    );
    assert_eq!(restore_firmware_fans(&tree.sys()).unwrap(), FanRestoreOutcome::NoInterface);
    let mut backend = tree.backend();
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();
    backend.shutdown().unwrap();
    assert_eq!(status(&backend), FanControlStatus::default());
    let pwm = |name| tree.path(&format!("devices/platform/thinkpad_hwmon/hwmon/hwmon2/{name}"));
    assert_eq!(fs::read_to_string(pwm("pwm1")).unwrap(), "120\n");
    assert_eq!(fs::read_to_string(pwm("pwm1_enable")).unwrap(), "2\n");
}

/// Configuration file with the custom-curve profile active.
fn custom_config(tree: &Tree) -> std::path::PathBuf {
    let mut config = powerchord_core::PowerChordConfig::default();
    config.active_chord = ChordId::MaxLlm;
    let path = tree.path("../config.toml");
    config.save_to_path(&path).unwrap();
    path
}

#[test]
fn leftover_manual_speeds_are_cleared_at_startup_with_a_custom_profile() {
    let tree = Tree::acer();
    tree.write(FAN_SPEED, "20,20\n");
    let config = custom_config(&tree);
    let start = |tree: &Tree| {
        LinuxStandardBackend::with_roots(
            tree.sys(),
            tree.path("../proc"),
            Some(config.clone()),
            false,
            false,
        )
    };
    let mut backend = start(&tree);
    assert_eq!(tree.fan(), "0,0", "before the first tick");
    assert_eq!(status(&backend).state, FanControlState::Firmware);
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Custom);
    drop(backend);

    tree.break_fan();
    let backend = start(&tree);
    assert_eq!(status(&backend).state, FanControlState::Failed, "never claim an unconfirmed state");
    tree.repair_fan("20,20\n");
}

#[test]
fn losing_one_channel_of_a_sensor_group_is_a_sensor_loss() {
    let tree = Tree::acer();
    tree.remove_hwmon(1, K10TEMP);
    let device = "devices/platform/coretemp.0";
    let cores = [
        ("temp2_input", "40000"),
        ("temp2_label", "Core 0"),
        ("temp3_input", "88000"),
        ("temp3_label", "Core 1"),
        ("temp4_input", "41000"),
        ("temp4_label", "Core 2"),
    ];
    tree.hwmon(2, "coretemp", device, &cores);
    let mut backend = custom(&tree);
    assert_eq!(tree.fan(), "92,0");
    fs::remove_file(tree.path(&format!("{device}/hwmon/hwmon2/temp3_input"))).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn a_generic_gpu_zone_does_not_stand_in_for_the_discrete_gpu() {
    let tree = Tree::acer().with_dgpu("active");
    tree.write("class/thermal/thermal_zone0/type", "gpu-thermal\n");
    tree.write("class/thermal/thermal_zone0/temp", "41000\n");
    let mut backend = tree.backend();
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(sensors(&backend).gpu_temp.status, SampleStatus::Missing);
}

#[test]
fn a_fan_driver_loaded_later_is_found_and_reset() {
    for (delay, hwmon) in [(3, false), (500, false), (500, true)] {
        let tree = Tree::acer();
        fs::remove_dir_all(tree.path("devices/platform/acer-wmi")).unwrap();
        let mut backend = tree.backend();
        assert!(!backend.snapshot().capabilities.has_custom_fan_curve);
        for _ in 0..delay {
            backend.tick();
        }
        tree.write(FAN_SPEED, "20,20\n");
        if hwmon {
            tree.hwmon(5, "acer", "devices/platform/acer-wmi", &[("fan1_input", "2000")]);
        }
        let limit = if hwmon { 1 } else { 30 };
        let ticks = (1..=limit).find(|_| {
            backend.tick();
            tree.fan() == "0,0"
        });
        assert!(ticks.is_some(), "not found within {limit} ticks after {delay}");
        assert!(backend.snapshot().capabilities.has_custom_fan_curve);
        assert_eq!(status(&backend).state, FanControlState::Firmware);
    }
}

#[test]
fn a_driver_loaded_later_does_not_replace_saved_preferences() {
    let limiter = "devices/platform/acer-wmi/nitro_sense/battery_limiter";
    for saved in [true, false] {
        let tree = Tree::acer();
        fs::remove_dir_all(tree.path("devices/platform/acer-wmi")).unwrap();
        let path = tree.path("config.toml");
        if saved {
            let mut config = PowerChordConfig::default();
            config.battery_charge_limit_80 = false;
            config.save_to_path(&path).unwrap();
        }
        let mut backend = LinuxStandardBackend::with_roots(
            tree.sys(),
            tree.path("no-proc"),
            Some(path),
            false,
            false,
        );
        if !saved {
            // The default asks for the limit; the hardware below has it off.
            assert!(backend.snapshot().config.battery_charge_limit_80);
        }
        tree.write(FAN_SPEED, "0,0\n");
        tree.write(limiter, if saved { "1\n" } else { "0\n" });
        for _ in 0..30 {
            backend.tick();
        }
        assert!(backend.snapshot().capabilities.has_battery_charge_limit);
        assert!(!backend.snapshot().config.battery_charge_limit_80, "saved: {saved}");
    }
}

#[test]
fn a_fan_driver_loaded_during_suspend_is_found_at_once() {
    let tree = Tree::acer();
    fs::remove_dir_all(tree.path("devices/platform/acer-wmi")).unwrap();
    let clock = TestClock::default();
    let mut backend = tree.backend_with(false, &clock);
    for _ in 0..500 {
        backend.tick();
    }
    clock.suspend(60);
    tree.write(FAN_SPEED, "20,20\n");
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn a_recreated_fan_attribute_is_written_despite_matching_readback() {
    let tree = Tree::acer();
    let mut backend = tree.backend();
    backend.tick();
    // Driver reload between two ticks: it reports auto, but the hardware may still be manual.
    fs::rename(tree.path(FAN_SPEED), tree.path("old")).unwrap();
    tree.write(FAN_SPEED, "0,0\n");
    assert!(wrote(&tree, &mut backend));
    assert!(!wrote(&tree, &mut backend));
}

#[test]
fn a_vanished_interface_is_not_offered_as_a_capability() {
    let tree = Tree::acer();
    let mut backend = tree.backend();
    fs::remove_file(tree.path(FAN_SPEED)).unwrap();
    backend.tick();
    assert!(!backend.snapshot().capabilities.has_custom_fan_curve);
    tree.write(FAN_SPEED, "0,0\n");
    backend.tick();
    assert!(backend.snapshot().capabilities.has_custom_fan_curve);
}

/// Backend whose clock calls `hook` with the running number of each `boottime` read.
fn hooked_backend(
    tree: &Tree,
    hook: impl Fn(u64) -> u64 + Send + 'static,
) -> LinuxStandardBackend {
    LinuxStandardBackend::with_roots_and_clock(
        tree.sys(),
        tree.path("../proc"),
        None,
        false,
        false,
        Box::new(HookClock(0.into(), 0.into(), hook)),
    )
}

#[test]
fn samples_from_before_a_suspend_are_taken_again_before_commanding_fans() {
    // The machine sleeps for an hour in the middle of a tick and is hot afterwards. The first
    // three clock reads of a tick are: resume check, start of sampling, age check.
    for gap in 0..3 {
        let tree = Tree::acer();
        tree.cpu_temp("40000");
        let input = tree.path(&format!("{K10TEMP}/hwmon/hwmon1/temp1_input"));
        let reads = Arc::new(AtomicU64::new(0));
        let sleep_at = Arc::new(AtomicU64::new(u64::MAX));
        let (counter, at) = (reads.clone(), sleep_at.clone());
        let mut backend = hooked_backend(&tree, move |read| {
            counter.store(read + 1, Ordering::Relaxed);
            if read != at.load(Ordering::Relaxed) {
                return 0;
            }
            fs::write(&input, "88000").unwrap();
            3600
        });
        backend.set_chord(ChordId::MaxLlm).unwrap();
        sleep_at.store(reads.load(Ordering::Relaxed) + gap, Ordering::Relaxed);
        backend.tick();
        assert_eq!(tree.fan(), "92,0", "suspended at clock read {gap}");
    }
}

#[test]
fn startup_resets_the_fans_before_doing_anything_else() {
    let tree = Tree::acer();
    tree.write(FAN_SPEED, "20,20\n");
    let fan = tree.path(FAN_SPEED);
    let _backend = hooked_backend(&tree, move |_| {
        assert_eq!(fs::read_to_string(&fan).unwrap(), "0,0");
        0
    });
}

#[test]
fn a_loop_that_cannot_keep_up_leaves_the_fans_to_firmware() {
    let tree = Tree::acer();
    // Every clock read is an hour apart, so no sample is ever fresh.
    let mut backend = hooked_backend(&tree, |_| 3600);
    backend.set_chord(ChordId::MaxLlm).unwrap();
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(status(&backend).state, FanControlState::Fallback);
}

#[test]
fn manual_speeds_are_rewritten_periodically() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    let writes = (0..REASSERT_INTERVAL_TICKS * 3)
        .filter(|_| wrote(&tree, &mut backend))
        .count();
    assert_eq!(writes, 3);
    backend.set_fan_mode(FanMode::Auto).unwrap();
    assert!((0..REASSERT_INTERVAL_TICKS * 2).all(|_| !wrote(&tree, &mut backend)));
}

#[test]
fn switching_profiles_reports_a_broken_fan_interface() {
    for chord in [ChordId::Low, ChordId::MaxLlm] {
        let tree = Tree::acer();
        tree.write("devices/system/cpu/cpufreq/boost", "1\n");
        let mut backend = tree.backend();
        tree.break_fan();
        assert!(backend.set_chord(chord).is_err());
        let snapshot = backend.snapshot();
        assert_eq!(snapshot.active_chord, chord);
        assert_eq!(snapshot.telemetry.cpu_temp_c, 62.0);
        let boost = fs::read_to_string(tree.path("devices/system/cpu/cpufreq/boost")).unwrap();
        assert_eq!(boost.trim(), "0", "the rest of the profile is applied");
        assert_eq!(status(&backend).state, FanControlState::Failed);
        let profile = snapshot.config.active_profile().clone();
        assert!(backend.update_chord_profile(profile).is_err());
        tree.repair_fan("20,20\n");
        backend.tick();
        assert_ne!(tree.fan(), "20,20");
    }
}

#[test]
fn full_speed_from_the_turbo_key_is_kept_until_it_is_cleared() {
    for mode in [FanMode::Auto, FanMode::Custom] {
        let tree = Tree::acer();
        let mut backend = custom(&tree);
        backend.set_fan_mode(mode).unwrap();
        backend.tick();
        let ours = tree.fan();
        assert_ne!(ours, "100,100");

        tree.write(FAN_SPEED, "100,100\n");
        for _ in 0..70 {
            backend.tick();
        }
        assert_eq!(tree.fan(), "100,100", "the overclock stays on, so the fans must too");
        assert_eq!(status(&backend).state, FanControlState::Max);
        assert!(status(&backend).reason.is_some());

        tree.write(FAN_SPEED, "0,0\n");
        backend.tick();
        assert_eq!(tree.fan(), ours);

        // An explicit request here wins over the key.
        tree.write(FAN_SPEED, "100,100\n");
        backend.tick();
        backend.set_fan_mode(FanMode::Auto).unwrap();
        assert_eq!(tree.fan(), "0,0");
    }
}

#[test]
fn an_interface_that_cannot_be_read_is_not_offered_as_a_capability() {
    let tree = Tree::acer();
    tree.break_fan();
    let mut backend = tree.backend();
    let offered = |b: &LinuxStandardBackend| {
        let caps = b.snapshot().capabilities;
        assert_eq!(caps.has_custom_fan_curve, caps.has_independent_fans);
        caps.has_custom_fan_curve
    };
    assert!(!offered(&backend), "at startup");
    backend.tick();
    assert!(!offered(&backend));
    tree.repair_fan("30,30\n");
    backend.tick();
    assert_eq!(tree.fan(), "0,0", "restoring does not depend on the capability");
    assert!(offered(&backend));

    tree.write(FAN_SPEED, "another protocol\n");
    backend.tick();
    assert!(!offered(&backend));

    // Without any write that could fail.
    tree.write(FAN_SPEED, "0,0\n");
    let mut backend = tree.backend_with(true, &TestClock::default());
    assert!(offered(&backend));
    tree.break_fan();
    backend.tick();
    assert!(!offered(&backend));
}


#[test]
fn a_profile_switch_never_brings_back_a_speed_without_valid_temperatures() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    tree.cpu_temp("bad");
    // Also before a tick has noticed the loss.
    backend.set_chord(ChordId::MaxLlm).unwrap();
    assert_eq!(tree.fan(), "0,0");
    assert_eq!(status(&backend).state, FanControlState::Fallback);
    backend.tick();
    backend.set_chord(ChordId::MaxLlm).unwrap();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn choosing_a_custom_profile_applies_its_curve_to_the_current_temperature() {
    let tree = Tree::acer();
    let clock = TestClock::default();
    let mut backend = tree.backend_with(false, &clock);
    clock.suspend(3600);
    tree.cpu_temp("88000");
    backend.set_chord(ChordId::MaxLlm).unwrap();
    assert_eq!(tree.fan(), "92,0");
}

/// Turns the turbo key on, as the driver reports it.
fn press_turbo(tree: &Tree) {
    tree.write(FAN_SPEED, "100,100\n");
}

#[test]
fn only_an_explicit_choice_ends_full_speed_from_the_turbo_key() {
    // Noticed by a tick before the automatic change, or not yet.
    for noticed in [true, false] {
        let tree = Tree::acer();
        let clock = TestClock::default();
        let mut backend = tree.backend_with(false, &clock);
        backend.set_chord(ChordId::MaxLlm).unwrap();
        backend.tick();
        let mut kept = |what: &str, change: &mut dyn FnMut(&mut LinuxStandardBackend)| {
            press_turbo(&tree);
            if noticed {
                backend.tick();
            }
            change(&mut backend);
            assert_eq!(tree.fan(), "100,100", "{what}, noticed: {noticed}");
            for _ in 0..5 {
                backend.tick();
            }
            assert_eq!(tree.fan(), "100,100", "{what}, noticed: {noticed}");
            assert_eq!(status(&backend).state, FanControlState::Max);
        };
        kept("hold", &mut |b| b.set_chord_hold(Some(ChordId::Low)).unwrap());
        kept("release", &mut |b| b.set_chord_hold(None).unwrap());
        kept("resume", &mut |b| {
            clock.suspend(3600);
            b.tick();
        });
        for online in ["0\n", "1\n"] {
            kept("AC automation", &mut |b| {
                tree.write("class/power_supply/ACAD/online", online);
                b.tick();
            });
        }
        kept("unrelated edit", &mut |b| {
            let mut profile = b.snapshot().config.active_profile().clone();
            profile.lcd_overdrive = !profile.lcd_overdrive;
            b.update_chord_profile(profile).unwrap();
        });
        assert_eq!(backend.snapshot().active_chord, ChordId::MaxLlm);

        type Choice = fn(&mut LinuxStandardBackend);
        let choices: [Choice; 4] = [
            |b| b.set_chord(ChordId::MaxLlm).unwrap(),
            |b| b.set_fan_mode(FanMode::Custom).unwrap(),
            |b| {
                let mut profile = b.snapshot().config.active_profile().clone();
                profile.cpu_fan_curve.points[0].speed_pct += 1;
                b.update_chord_profile(profile).unwrap();
            },
            |b| {
                let profile = b.snapshot().config.active_profile().clone();
                b.set_fan_curves(profile.id, profile.cpu_fan_curve, profile.gpu_fan_curve).unwrap();
            },
        ];
        for choose in choices {
            press_turbo(&tree);
            if noticed {
                backend.tick();
            }
            choose(&mut backend);
            backend.tick();
            assert_eq!(tree.fan(), "41,0", "noticed: {noticed}");
        }
    }
}

#[test]
fn full_speed_from_the_turbo_key_survives_failed_reads_and_writes() {
    let tree = Tree::acer();
    let mut backend = custom(&tree);
    press_turbo(&tree);
    backend.tick();
    tree.break_fan();
    backend.tick();
    assert_eq!(status(&backend).state, FanControlState::Failed);
    assert_eq!(status(&backend).cpu_duty_pct, None);
    tree.repair_fan("100,100\n");
    backend.tick();
    assert_eq!(tree.fan(), "100,100");
    assert_eq!(status(&backend).state, FanControlState::Max);
    assert!(backend.snapshot().telemetry.warnings.is_empty());

    // Our own write failed just before the key was pressed.
    tree.write(FAN_SPEED, "0,0\n");
    backend.tick();
    tree.break_fan();
    backend.tick();
    tree.repair_fan("100,100\n");
    backend.tick();
    assert_eq!(tree.fan(), "100,100");

    backend.shutdown().unwrap();
    assert_eq!((tree.fan().as_str(), status(&backend).state), ("0,0", FanControlState::Firmware));
}

#[test]
fn our_own_full_speed_is_never_mistaken_for_the_turbo_key() {
    let tree = Tree::acer();
    let mut backend = tree.backend();
    let mut profile = backend.snapshot().config.profile(ChordId::Max).clone();
    profile.fan_mode = FanMode::Max;
    backend.update_chord_profile(profile).unwrap();
    backend.set_chord_hold(Some(ChordId::Max)).unwrap();
    assert_eq!(tree.fan(), "100,100");
    // Leaving full speed fails once, so the readback still shows it afterwards.
    tree.break_fan();
    backend.set_chord_hold(None).unwrap_err();
    tree.repair_fan("100,100\n");
    backend.tick();
    assert_eq!(tree.fan(), "0,0");
}

#[test]
fn a_backend_that_was_shut_down_refuses_every_change() {
    let tree = Tree::acer();
    tree.write("devices/system/cpu/cpufreq/boost", "1\n");
    for toggle in ["usb_charging", "lcd_override", "boot_animation_sound", "battery_limiter"] {
        tree.write(&format!("devices/platform/acer-wmi/nitro_sense/{toggle}"), "0\n");
    }
    let path = tree.path("../config.toml");
    PowerChordConfig::default().save_to_path(&path).unwrap();
    let mut backend = LinuxStandardBackend::with_roots_and_clock(
        tree.sys(),
        tree.path("../proc"),
        Some(path.clone()),
        false,
        false,
        Box::new(TestClock::default()),
    );
    backend.shutdown().unwrap();
    common::refuses_every_change(&mut backend, &path);
    backend.shutdown().unwrap();
}

#[test]
fn a_mock_backend_that_was_shut_down_refuses_every_change() {
    let tree = Tree::new();
    let path = tree.path("config.toml");
    PowerChordConfig::default().save_to_path(&path).unwrap();
    let mut backend = powerchord_core::MockNitro16Backend::new(Some(path.clone()));
    backend.shutdown().unwrap();
    common::refuses_every_change(&mut backend, &path);
    assert!(backend.set_sim_hdmi(true).is_err());
    assert!(backend.set_sim_discord_hog(true).is_err());
    assert!(backend.set_sim_ac_power(false).is_err());
    assert!(backend.set_sim_workload(powerchord_core::MockWorkload::Gaming).is_err());
}
