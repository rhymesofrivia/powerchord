//! End-to-end tests of the power paths through the public backend interface, against a fake
//! NVML driver and temporary sysfs/procfs trees.

use super::*;
use crate::control::fault;
use crate::control::ControlValue;
use crate::gpu_power::{PowerLimitError, PowerLimits};
use crate::testutil::{add_card, write_file, TempTree};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct DriverState {
    limits: BTreeMap<String, PowerLimits>,
    /// Every board has its own, unless a test takes it away.
    uuids: BTreeMap<String, String>,
    set_error: Option<PowerLimitError>,
    writes: Vec<(String, u32)>,
    loads: u32,
    open: u32,
    clock_resets: u32,
    polls: u32,
    limit_reads: u32,
    /// Must name the value before it is written.
    record: Option<PathBuf>,
    /// The GPU suspends right after this many limit reads.
    suspend_after_reads: Option<u32>,
    /// Runtime status files that must read `active` whenever the driver is touched.
    sysfs: PathBuf,
    telemetry_processes: Vec<(u32, u32)>,
    telemetry_gpu_usage_pct: Option<f32>,
    max_clock_mhz: Option<u32>,
    clock_locks: Vec<(String, u32, u32)>,
}

#[derive(Clone, Default)]
struct FakeDriver(Arc<Mutex<DriverState>>);

struct FakeNvml(FakeDriver);

impl FakeDriver {
    fn with_gpu(self, t: &TempTree, bdf: &str, min_w: u32, max_w: u32, default_w: u32) -> Self {
        let mut s = self.0.lock().unwrap();
        s.sysfs = t.sys.clone();
        s.uuids.insert(bdf.to_string(), format!("GPU-{bdf}"));
        s.limits.insert(
            bdf.to_string(),
            PowerLimits {
                min_mw: Some(min_w * 1000),
                max_mw: Some(max_w * 1000),
                default_mw: Some(default_w * 1000),
                current_mw: Some(default_w * 1000),
                ..PowerLimits::default()
            },
        );
        drop(s);
        self
    }

    fn loader(&self) -> NvmlLoader {
        let driver = self.clone();
        Box::new(move || {
            let mut s = driver.0.lock().unwrap();
            s.loads += 1;
            s.open += 1;
            Some(Box::new(FakeNvml(driver.clone())) as Box<dyn NvmlApi>)
        })
    }

    /// Puts another board in the slot, or one without an identifier.
    fn set_uuid(&self, bdf: &str, uuid: Option<&str>) {
        let uuids = &mut self.0.lock().unwrap().uuids;
        match uuid {
            Some(uuid) => uuids.insert(bdf.to_string(), uuid.to_string()),
            None => uuids.remove(bdf),
        };
    }

    fn current_w(&self, bdf: &str) -> u32 {
        self.0.lock().unwrap().limits[bdf].current_mw.unwrap() / 1000
    }

    fn update(&self, bdf: &str, f: impl FnOnce(&mut PowerLimits)) {
        f(self.0.lock().unwrap().limits.get_mut(bdf).unwrap());
    }

    fn writes(&self) -> Vec<(String, u32)> {
        self.0.lock().unwrap().writes.clone()
    }
}

impl FakeNvml {
    fn touch(&self, bdf: &str) {
        let s = self.0 .0.lock().unwrap();
        let status = read_trimmed(&pci_dir(&s.sysfs, bdf).join("power/runtime_status"));
        drop(s);
        // A second panic while unwinding would abort the whole test run.
        if !std::thread::panicking() {
            let awake = Some("active");
            assert_eq!(status.as_deref(), awake, "driver touched while {bdf} was not awake");
        }
    }
}

impl NvmlApi for FakeNvml {
    fn query_telemetry(&self, bdf: &str) -> Option<NvmlTelemetry> {
        self.touch(bdf);
        let mut s = self.0 .0.lock().unwrap();
        s.polls += 1;
        Some(NvmlTelemetry {
            temp_c: Some(41.0),
            gpu_usage_pct: s.telemetry_gpu_usage_pct,
            processes: s.telemetry_processes.clone(),
            ..NvmlTelemetry::default()
        })
    }
    fn uuid(&self, bdf: &str) -> Option<String> {
        self.touch(bdf);
        self.0 .0.lock().unwrap().uuids.get(bdf).cloned()
    }
    fn power_limits(&self, bdf: &str) -> Result<PowerLimits, PowerLimitError> {
        self.touch(bdf);
        let mut s = self.0 .0.lock().unwrap();
        s.limit_reads += 1;
        s.suspend_after_reads = match s.suspend_after_reads {
            Some(1) => {
                let status = pci_dir(&s.sysfs, bdf).join("power/runtime_status");
                fs::write(status, "suspended").unwrap();
                None
            }
            Some(n) => Some(n - 1),
            None => None,
        };
        Ok(s.limits[bdf])
    }
    fn set_power_limit_mw(&self, bdf: &str, mw: u32) -> Result<(), PowerLimitError> {
        self.touch(bdf);
        let mut s = self.0 .0.lock().unwrap();
        s.writes.push((bdf.to_string(), mw));
        if let Some(path) = &s.record {
            let current = s.limits[bdf].current_mw;
            let record = fs::read_to_string(path).unwrap_or_default();
            assert!(
                current == Some(mw)
                    || record.contains(&format!("\"last_set\":{mw}000"))
                    || record.contains(&format!("\"original\":{mw}000")),
                "{mw} mW written without a record: {record}"
            );
        }
        if let Some(err) = s.set_error.clone() {
            return Err(err);
        }
        let l = s.limits.get_mut(bdf).unwrap();
        assert!((l.min_mw.unwrap()..=l.max_mw.unwrap()).contains(&mw), "out-of-range write {mw}");
        l.current_mw = Some(mw);
        Ok(())
    }
    fn reset_locked_clocks(&self, bdf: &str) -> Result<(), PowerLimitError> {
        self.touch(bdf);
        self.0 .0.lock().unwrap().clock_resets += 1;
        Ok(())
    }
    fn max_graphics_clock_mhz(&self, bdf: &str) -> Result<u32, PowerLimitError> {
        self.touch(bdf);
        self.0
             .0
            .lock()
            .unwrap()
            .max_clock_mhz
            .ok_or(PowerLimitError::NotSupported)
    }
    fn set_locked_clocks_mhz(
        &self,
        bdf: &str,
        min_mhz: u32,
        max_mhz: u32,
    ) -> Result<(), PowerLimitError> {
        self.touch(bdf);
        self.0 .0.lock().unwrap().clock_locks.push((bdf.to_string(), min_mhz, max_mhz));
        Ok(())
    }
}

impl Drop for FakeNvml {
    fn drop(&mut self) {
        self.0 .0.lock().unwrap().open -= 1;
    }
}

/// Time only passes while suspended.
struct SleepClock(Arc<Mutex<Duration>>);

impl Clock for SleepClock {
    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
    fn boottime(&self) -> Duration {
        *self.0.lock().unwrap()
    }
}

const GPU: &str = "0000:01:00.0";

fn nvidia_tree(label: &str, runtime_status: &str) -> (TempTree, PathBuf) {
    let t = TempTree::new(label);
    let pci = add_card(&t.sys, "card1", GPU, VENDOR_NVIDIA, &[("HDMI-A-1", false)]);
    write_file(&pci.join("power/runtime_status"), runtime_status);
    write_file(&pci.join("power/control"), "auto");
    (t, pci)
}

fn backend(
    t: &TempTree,
    driver: &FakeDriver,
    config: Option<PathBuf>,
    read_only: bool,
) -> LinuxStandardBackend {
    LinuxStandardBackend::with_parts(
        t.sys.clone(),
        t.proc.clone(),
        config,
        read_only,
        true,
        Box::new(SystemClock),
        driver.loader(),
    )
}

#[test]
fn on_demand_gpu_driving_a_display_reuses_nvml_until_the_output_is_disabled() {
    let (t, pci) = nvidia_tree("e2e-nvml-display-lifetime", "active");
    let connector = t.sys.join("class/drm/card1-HDMI-A-1");
    write_file(&connector.join("status"), "connected");
    write_file(&connector.join("enabled"), "enabled");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    let initial_loads = driver.0.lock().unwrap().loads;

    for _ in 0..2400 {
        b.tick();
    }
    let (polls, loads, open) = {
        let driver = driver.0.lock().unwrap();
        (driver.polls, driver.loads, driver.open)
    };
    assert!(polls >= 2400);
    assert!(loads <= initial_loads + 1, "reinitialized NVML {loads} times");
    assert_eq!(open, 1);

    write_file(&connector.join("enabled"), "disabled");
    b.tick();
    assert_eq!(driver.0.lock().unwrap().open, 0);
    let loads = driver.0.lock().unwrap().loads;
    write_file(&pci.join("power/runtime_status"), "suspended");
    for _ in 0..10 {
        b.tick();
    }
    assert_eq!(driver.0.lock().unwrap().loads, loads);
}

/// A fan driver that a curve can be written to.
fn add_fan_interface(t: &TempTree, b: &mut LinuxStandardBackend) {
    write_file(&t.sys.join("devices/platform/acer-wmi/nitro_sense/fan_speed"), "0,0");
    b.vendor = probe_vendor(&t.sys);
}

fn control(b: &LinuxStandardBackend, id: &str) -> ControlState {
    b.snapshot().controls.control(id).cloned().unwrap_or_else(|| panic!("no {id} state"))
}

fn save_config(t: &TempTree, edit: impl FnOnce(&mut PowerChordConfig)) -> PathBuf {
    let mut config = PowerChordConfig::default();
    edit(&mut config);
    let path = t.base.join("config.toml");
    config.save_to_path(&path).unwrap();
    path
}

#[test]
fn old_140w_profile_file_on_80w_gpu_keeps_firmware_default_and_preference() {
    let (t, _) = nvidia_tree("e2e-old", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let path = save_config(&t, |c| {
        c.active_chord = ChordId::Max;
        c.profile_mut(ChordId::MaxLlm).dgpu_tgp_limit_w = 120;
    });
    // As written by a version that did not know the marker.
    let old: String = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("dgpu_tgp_user_set"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&path, old).unwrap();

    let mut b = backend(&t, &driver, Some(path.clone()), false);
    let snap = b.snapshot();
    assert_eq!((snap.device.dgpu_min_tgp_w, snap.device.dgpu_max_tgp_w), (35, 80));
    assert!(snap.capabilities.has_dgpu_tgp_control);
    let state = control(&b, control_id::GPU_POWER_LIMIT);
    assert_eq!(state.status, ControlStatus::Rejected);
    assert_eq!(state.requested, Some(ControlValue::Number(140_000)));

    b.set_chord(ChordId::MaxLlm).unwrap();
    b.tick();
    assert_eq!(driver.current_w(GPU), 80);
    assert!(b.snapshot().telemetry.warnings.iter().any(|w| w.contains("120 W")));
    // The stored preference survives on disk.
    let saved = PowerChordConfig::load_from_path(&path).unwrap();
    assert_eq!(saved.profile(ChordId::MaxLlm).dgpu_tgp_limit_w, 120);
    assert_eq!(saved.profile(ChordId::Max).dgpu_tgp_limit_w, 140);
}

#[test]
fn explicit_requests_are_validated_applied_read_back_and_restored_on_shutdown() {
    let (t, _) = nvidia_tree("e2e-set", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 60, 175, 170);
    let mut b = backend(&t, &driver, None, false);
    let stored = b.config.active_profile().dgpu_tgp_limit_w;
    for watts in [59, 176, u16::MAX] {
        assert!(b.set_dgpu_tgp_limit(watts).is_err());
        assert_eq!(b.config.active_profile().dgpu_tgp_limit_w, stored);
    }
    b.set_dgpu_tgp_limit(160).unwrap();
    assert_eq!(driver.current_w(GPU), 160);
    let state = control(&b, control_id::GPU_POWER_LIMIT);
    assert_eq!(state.status, ControlStatus::Applied);
    assert_eq!(state.observed, Some(ControlValue::Number(160_000)));

    // The other profile has no chosen target, so its switch returns to the original limit.
    b.set_chord(ChordId::Max).unwrap();
    assert_eq!(driver.current_w(GPU), 170);
    b.set_chord(ChordId::Medium).unwrap();
    assert_eq!(driver.current_w(GPU), 160);
    b.set_dgpu_tgp_limit(0).unwrap();
    assert_eq!(driver.current_w(GPU), 170);

    b.set_dgpu_tgp_limit(100).unwrap();
    drop(b);
    assert_eq!(driver.current_w(GPU), 170);
    assert_eq!(driver.0.lock().unwrap().open, 0);
}

#[test]
fn suspended_gpu_defers_and_applies_only_after_waking_on_its_own() {
    let (t, pci) = nvidia_tree("e2e-sleep", "suspended");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    let snap = b.snapshot();
    assert!(snap.capabilities.has_dgpu && !snap.capabilities.has_dgpu_tgp_control);
    assert_eq!((snap.device.dgpu_min_tgp_w, snap.device.dgpu_max_tgp_w), (0, 0));

    b.set_dgpu_tgp_limit(50).unwrap();
    b.tick();
    assert_eq!(control(&b, control_id::GPU_POWER_LIMIT).status, ControlStatus::Deferred);
    assert_eq!(driver.0.lock().unwrap().loads, 0, "a sleeping GPU must not be touched");

    write_file(&pci.join("power/runtime_status"), "active");
    b.tick();
    assert_eq!(driver.current_w(GPU), 50);
    assert!(b.snapshot().capabilities.has_dgpu_tgp_control);
    assert_eq!(driver.0.lock().unwrap().open, 0, "on-demand policy closes the driver again");

    write_file(&pci.join("power/runtime_status"), "suspended");
    b.tick();
    // Cached bounds still reject nonsense without waking the device.
    assert!(b.set_dgpu_tgp_limit(140).is_err());
    assert_eq!(b.config.active_profile().dgpu_tgp_limit_w, 50);
}

#[test]
fn mobile_gpu_that_refuses_limits_is_unsupported_without_clock_substitution() {
    let (t, _) = nvidia_tree("e2e-mobile", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 5, 140, 140);
    driver.0.lock().unwrap().set_error = Some(PowerLimitError::NotSupported);
    let mut b = backend(&t, &driver, None, false);
    assert!(!b.snapshot().capabilities.has_dgpu_tgp_control);
    assert!(b.set_dgpu_tgp_limit(90).is_err());
    b.set_chord(ChordId::MaxLlm).unwrap();
    for _ in 0..3 {
        b.tick();
    }
    assert_eq!(control(&b, control_id::GPU_POWER_LIMIT).status, ControlStatus::Unsupported);
    // Only the explicit request reached the driver, and it is not retried.
    assert_eq!(driver.writes(), [(GPU.to_string(), 90_000)]);
    assert_eq!(driver.0.lock().unwrap().clock_resets, 0);

    b.reset_gpu_clocks().unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_resets, 1);
}

#[test]
fn unplugging_revalidates_against_the_new_limits_and_replugging_restores_the_request() {
    let (t, _) = nvidia_tree("e2e-ac", "active");
    let online = t.sys.join("class/power_supply/AC/online");
    write_file(&t.sys.join("class/power_supply/AC/type"), "Mains");
    write_file(&online, "1");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    b.config.automation.auto_low_on_battery = false;
    b.set_dgpu_tgp_limit(70).unwrap();

    write_file(&online, "0");
    driver.update(GPU, |l| {
        l.max_mw = Some(55_000);
        l.current_mw = Some(55_000);
    });
    b.tick();
    let state = control(&b, control_id::GPU_POWER_LIMIT);
    assert_eq!(state.status, ControlStatus::Rejected);
    assert_eq!(b.snapshot().device.dgpu_max_tgp_w, 55);
    assert_eq!(b.config.active_profile().dgpu_tgp_limit_w, 70, "preference kept");

    write_file(&online, "1");
    driver.update(GPU, |l| l.max_mw = Some(80_000));
    b.tick();
    assert_eq!(driver.current_w(GPU), 70);
}

#[test]
fn resume_reapplies_a_limit_the_firmware_forgot() {
    let (t, _) = nvidia_tree("e2e-resume", "active");
    // An attached screen: the GPU is in use and looked at on every tick.
    write_file(&t.sys.join("class/drm/card1-HDMI-A-1/status"), "connected");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    let asleep = Arc::new(Mutex::new(Duration::ZERO));
    let clock = Arc::clone(&asleep);
    b.clock = Box::new(SleepClock(clock));
    b.resume = ResumeDetector::new(b.clock.as_ref());
    b.set_dgpu_tgp_limit(50).unwrap();
    b.tick();

    driver.update(GPU, |l| l.current_mw = Some(80_000));
    b.tick();
    assert_eq!(control(&b, control_id::GPU_POWER_LIMIT).status, ControlStatus::Mismatch);
    assert_eq!(driver.current_w(GPU), 80, "drift is reported, not fought every second");
    *asleep.lock().unwrap() = Duration::from_secs(3600);
    b.tick();
    assert_eq!(driver.current_w(GPU), 50);
}

#[test]
fn read_only_backend_never_writes_anywhere() {
    let (t, _) = nvidia_tree("e2e-ro", "active");
    write_file(&t.sys.join("firmware/acpi/platform_profile_choices"), "low-power balanced");
    write_file(&t.sys.join("firmware/acpi/platform_profile"), "low-power");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, true);
    b.set_dgpu_tgp_limit(50).unwrap();
    assert!(b.set_dgpu_tgp_limit(140).is_err());
    b.set_chord(ChordId::Max).unwrap();
    b.tick();
    assert!(b.reset_gpu_clocks().is_err());
    assert!(!b.snapshot().capabilities.has_dgpu_tgp_control, "writability is unproven");
    assert_eq!(control(&b, control_id::PLATFORM_PROFILE).status, ControlStatus::ReadOnly);
    drop(b);
    assert!(driver.writes().is_empty());
    assert_eq!(fault::write_count(), 0);
}

#[test]
fn only_the_selected_gpu_of_several_is_controlled() {
    let (t, _) = nvidia_tree("e2e-multi", "active");
    let other = add_card(&t.sys, "card0", "0000:41:00.0", VENDOR_NVIDIA, &[]);
    write_file(&other.join("power/runtime_status"), "suspended");
    let driver = FakeDriver::default()
        .with_gpu(&t, GPU, 100, 450, 450)
        .with_gpu(&t, "0000:41:00.0", 100, 300, 300);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(400).unwrap();
    assert!(driver.writes().iter().all(|(bdf, _)| bdf == GPU));
    assert_eq!(b.snapshot().controls.gpus.len(), 2);
    assert!(control(&b, control_id::GPU_POWER_LIMIT).device.contains(GPU));
}

#[test]
fn no_dgpu_rejects_requests_and_reports_no_range() {
    let t = TempTree::new("e2e-none");
    let driver = FakeDriver::default();
    let mut b = backend(&t, &driver, None, false);
    let snap = b.snapshot();
    assert!(!snap.capabilities.has_dgpu && !snap.capabilities.has_dgpu_tgp_control);
    assert_eq!(snap.device.dgpu_max_tgp_w, 0);
    assert_eq!(snap.device.battery_design_wh, 0.0);
    assert!(b.set_dgpu_tgp_limit(60).is_err());
    let mut profile = b.config.active_profile().clone();
    profile.dgpu_tgp_limit_w = 60;
    assert!(b.update_chord_profile(profile).is_err());
    assert_eq!(driver.0.lock().unwrap().loads, 0);
}

#[test]
fn amd_dgpu_power_cap_uses_its_own_bounds_and_survives_hwmon_renumbering() {
    let t = TempTree::new("e2e-amd");
    let igpu = add_card(&t.sys, "card0", "0000:c5:00.0", VENDOR_AMD, &[("eDP-1", true)]);
    write_file(&igpu.join("boot_vga"), "1");
    write_file(&igpu.join("hwmon/hwmon1/power1_cap"), "15000000");
    let dgpu = add_card(&t.sys, "card1", "0000:03:00.0", VENDOR_AMD, &[]);
    write_file(&dgpu.join("mem_info_vram_total"), "8573157376");
    write_file(&dgpu.join("power/runtime_status"), "active");
    let hwmon = dgpu.join("hwmon/hwmon5");
    for (name, value) in [
        ("power1_cap", "100000000"),
        ("power1_cap_default", "100000000"),
        ("power1_cap_min", "45000000"),
        ("power1_cap_max", "120000000"),
    ] {
        write_file(&hwmon.join(name), value);
    }
    let driver = FakeDriver::default();
    let mut b = backend(&t, &driver, None, false);
    assert_eq!(b.snapshot().device.dgpu_max_tgp_w, 120);
    assert!(b.set_dgpu_tgp_limit(140).is_err());
    fs::rename(&hwmon, dgpu.join("hwmon/hwmon9")).unwrap();
    b.set_dgpu_tgp_limit(80).unwrap();
    let cap = |p: &Path| read_trimmed(&p.join("power1_cap")).unwrap();
    assert_eq!(cap(&dgpu.join("hwmon/hwmon9")), "80000000");
    assert_eq!(cap(&igpu.join("hwmon/hwmon1")), "15000000", "iGPU untouched");
    assert_eq!(driver.0.lock().unwrap().loads, 0, "NVML is not for AMD");
    drop(b);
    assert_eq!(cap(&dgpu.join("hwmon/hwmon9")), "100000000");
}

#[test]
fn hotplugged_gpu_is_adopted_and_a_removed_one_is_dropped() {
    let t = TempTree::new("e2e-hotplug");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    b.tick();
    let pci = add_card(&t.sys, "card1", GPU, VENDOR_NVIDIA, &[("DP-1", true)]);
    write_file(&pci.join("power/runtime_status"), "active");
    b.tick();
    let snap = b.snapshot();
    assert!(snap.capabilities.has_dgpu && snap.capabilities.has_dgpu_tgp_control);
    assert_eq!(snap.capabilities.dgpu_wired_outputs, ["DP-1"]);

    for path in ["class/drm/card1", "class/drm/card1-DP-1", "bus/pci/devices/0000:01:00.0"] {
        fs::remove_dir_all(t.sys.join(path)).unwrap();
    }
    b.tick();
    let snap = b.snapshot();
    assert!(!snap.capabilities.has_dgpu && !snap.capabilities.has_dgpu_tgp_control);
    assert_eq!(snap.device.dgpu_max_tgp_w, 0);
}

#[test]
fn muxed_panel_is_not_an_external_output_and_blocks_pci_removal() {
    let (t, pci) = nvidia_tree("e2e-mux", "active");
    write_file(&t.sys.join("class/drm/card1-eDP-2/status"), "connected");
    write_file(&pci.join("remove"), "");
    fs::create_dir_all(pci.join("drm/card1")).unwrap();
    fs::create_dir_all(t.proc.join("50/fd")).unwrap();
    let path = save_config(&t, |c| c.allow_pcie_remove = true);
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, Some(path), false);
    b.set_chord(ChordId::Low).unwrap();
    let snap = b.snapshot();
    assert_eq!(snap.capabilities.dgpu_wired_outputs, ["HDMI-A-1"]);
    assert!(!snap.sim.hdmi_connected);
    assert!(snap.telemetry.dgpu_wake_reasons.iter().any(|r| r.contains("eDP-2")));
    assert!(!snap.telemetry.warnings.iter().any(|w| w.contains("eDP-2")));
    assert!(fault::writes("remove").is_empty());

    write_file(&t.sys.join("class/drm/card1-eDP-2/status"), "disconnected");
    b.tick();
    b.set_chord(ChordId::Low).unwrap();
    assert_eq!(fault::writes("remove"), ["1"]);
}

#[test]
fn profile_updates_validate_changed_fields_only() {
    let (t, _) = nvidia_tree("e2e-update", "active");
    write_file(&t.sys.join("firmware/acpi/platform_profile_choices"), "low-power balanced");
    write_file(&t.sys.join("firmware/acpi/platform_profile"), "balanced");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);

    // Editing an unrelated field of a profile holding an unusable 140 W target must work.
    let mut max = b.config.profile(ChordId::Max).clone();
    max.display_refresh_hz = 120;
    b.update_chord_profile(max.clone()).unwrap();
    assert_eq!(b.config.profile(ChordId::Max).dgpu_tgp_limit_w, 140);
    assert!(!b.config.profile(ChordId::Max).has_chosen_gpu_power());

    for bad in [
        ChordProfile { dgpu_tgp_limit_w: 90, ..max.clone() },
        ChordProfile { brightness_pct: Some(50), ..max.clone() },
        ChordProfile { cpu_boost: false, ..max.clone() },
        ChordProfile { cpu_epp: crate::chord::CpuEpp::Power, ..max.clone() },
    ] {
        assert!(b.update_chord_profile(bad).is_err());
        assert_eq!(*b.config.profile(ChordId::Max), max);
    }
    b.update_chord_profile(ChordProfile { dgpu_tgp_limit_w: 60, ..max }).unwrap();
    assert!(b.config.profile(ChordId::Max).has_chosen_gpu_power());
    b.set_chord(ChordId::Max).unwrap();
    assert_eq!(driver.current_w(GPU), 60);
}

#[test]
fn unknown_ac_state_triggers_nothing_and_is_not_reported_as_ac_loss() {
    let t = TempTree::new("e2e-acunknown");
    let bat = t.sys.join("class/power_supply/BAT0");
    write_file(&bat.join("type"), "Battery");
    write_file(&bat.join("status"), "Unknown");
    let mut b = backend(&t, &FakeDriver::default(), None, true);
    assert!(b.snapshot().telemetry.on_ac_power);
    assert_eq!(b.snapshot().controls.battery.external_power, None);

    // The first real reading is judged like the state at startup.
    write_file(&bat.join("status"), "Discharging");
    b.tick();
    assert_eq!(b.snapshot().active_chord, ChordId::Low);
    write_file(&bat.join("status"), "Charging");
    b.tick();
    write_file(&bat.join("status"), "Unknown");
    b.tick();
    assert!(b.snapshot().telemetry.on_ac_power);
    assert_eq!(b.snapshot().active_chord, ChordId::Medium);
    write_file(&bat.join("status"), "Discharging");
    b.tick();
    assert_eq!(b.snapshot().active_chord, ChordId::Low);
}

#[test]
fn saved_charge_limit_preference_is_not_replaced_by_hardware_state() {
    let t = TempTree::new("e2e-limit");
    let bat = t.sys.join("class/power_supply/BAT0");
    let threshold = bat.join("charge_control_end_threshold");
    write_file(&bat.join("type"), "Battery");
    write_file(&threshold, "100");
    let path = save_config(&t, |c| c.battery_charge_limit_80 = true);
    let mut b = backend(&t, &FakeDriver::default(), Some(path.clone()), false);
    b.set_chord(ChordId::Low).unwrap();
    assert!(PowerChordConfig::load_from_path(&path).unwrap().battery_charge_limit_80);
    assert_eq!(read_trimmed(&threshold).as_deref(), Some("100"), "not switched on silently");
    let state = control(&b, control_id::BATTERY_CHARGE_LIMIT);
    assert_eq!(state.status, ControlStatus::Deferred);
    assert_eq!(state.source, "percent-threshold");
    assert_eq!(state.observed, Some("off".into()));

    fault::inject(&threshold, fault::Fault::Errno(libc::EINVAL));
    b.set_battery_charge_limit_80(true).unwrap_err();
    fault::clear();
    b.set_battery_charge_limit_80(true).unwrap();
    assert_eq!(control(&b, control_id::BATTERY_CHARGE_LIMIT).status, ControlStatus::Applied);

    // Never saved: adopt what the machine is doing.
    write_file(&threshold, "100");
    let fresh = backend(&t, &FakeDriver::default(), Some(t.base.join("new.toml")), false);
    assert!(!fresh.config.battery_charge_limit_80);
}

#[test]
fn unsupported_controls_are_refused_and_not_saved() {
    let t = TempTree::new("e2e-unsupported");
    let mut b = backend(&t, &FakeDriver::default(), None, false);
    let before = b.config.clone();
    assert!(b.set_battery_charge_limit_80(false).is_err());
    assert!(b.set_usb_off_charging(UsbOffCharging::Limit30).is_err());
    assert!(b.set_boot_sound(true).is_err());
    assert!(b.set_lcd_overdrive(true).is_err());
    assert!(b.set_keyboard(KeyboardConfig::default()).is_err());
    assert_eq!(b.config, before);
}

#[test]
fn stopped_charging_is_called_out() {
    let t = TempTree::new("e2e-inhibit");
    let bat = t.sys.join("class/power_supply/BAT0");
    write_file(&bat.join("type"), "Battery");
    write_file(&bat.join("charge_behaviour"), "auto [inhibit-charge] force-discharge");
    let b = backend(&t, &FakeDriver::default(), None, false);
    let snap = b.snapshot();
    assert!(!snap.capabilities.has_battery_charge_limit);
    assert!(snap.telemetry.warnings.iter().any(|w| w.contains("inhibit-charge")));
}

#[test]
fn releasing_a_listed_process_requires_the_same_process() {
    let (t, _) = nvidia_tree("e2e-proc", "active");
    let dir = t.proc.join("4000000");
    let stat = |start: u32| format!("4000000 (game) S {} {start} 0 0", vec!["0"; 18].join(" "));
    write_file(&dir.join("comm"), "game");
    write_file(&dir.join("stat"), &stat(500));
    fs::create_dir_all(dir.join("fd")).unwrap();
    std::os::unix::fs::symlink("/dev/nvidia0", dir.join("fd/3")).unwrap();
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    let listed = b.snapshot().telemetry.dgpu_processes;
    let seen = listed.iter().find(|p| p.pid == 4_000_000).unwrap().start_time;
    assert_eq!(seen, Some(500));
    // Same PID and name, different process.
    write_file(&dir.join("stat"), &stat(900));
    assert!(matches!(
        b.release_dgpu_process(4_000_000),
        Err(CoreError::ProcessNotFound(4_000_000))
    ));

    // After the next refresh the daemon knows the new process, but the user chose the old one.
    b.confirm_dgpu_process(4_000_000, seen).unwrap();
    b.tick();
    assert!(b.confirm_dgpu_process(4_000_000, seen).is_err());
    b.confirm_dgpu_process(4_000_000, Some(900)).unwrap();
    // A client that cannot say which process it means.
    assert!(b.confirm_dgpu_process(4_000_000, None).is_err());
}

#[test]
fn missing_nvml_is_unsupported_and_picked_up_once_the_driver_loads() {
    let (t, _) = nvidia_tree("e2e-nolib", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let installed = Arc::new(Mutex::new(false));
    let (flag, load) = (Arc::clone(&installed), driver.loader());
    let mut b = LinuxStandardBackend::with_parts(
        t.sys.clone(),
        t.proc.clone(),
        None,
        false,
        true,
        Box::new(SystemClock),
        Box::new(move || flag.lock().unwrap().then(&load).flatten()),
    );
    assert_eq!(control(&b, control_id::GPU_POWER_LIMIT).status, ControlStatus::Unsupported);
    assert!(b.set_dgpu_tgp_limit(60).is_err());
    let profile = ChordProfile { dgpu_tgp_limit_w: 60, ..b.config.active_profile().clone() };
    assert!(b.update_chord_profile(profile).is_err());

    *installed.lock().unwrap() = true;
    for _ in 0..30 {
        b.tick();
    }
    b.set_dgpu_tgp_limit(60).unwrap();
    assert_eq!(driver.current_w(GPU), 60);
}

#[test]
fn preferences_for_other_hardware_are_reported_but_never_rewritten() {
    let t = TempTree::new("e2e-prefs");
    let policy = t.sys.join("devices/system/cpu/cpu0/cpufreq");
    write_file(&policy.join("scaling_available_governors"), "ondemand powersave performance");
    write_file(&policy.join("scaling_governor"), "ondemand");
    let mut b = backend(&t, &FakeDriver::default(), None, false);
    for chord in ChordId::ALL {
        b.set_chord(chord).unwrap();
        assert_eq!(control(&b, control_id::CPU_EPP).status, ControlStatus::Unsupported);
        assert_eq!(control(&b, control_id::PLATFORM_PROFILE).status, ControlStatus::Unsupported);
    }
    assert!(!fault::writes("scaling_governor").contains(&"powersave".to_string()));
    assert_eq!(b.config.profiles, PowerChordConfig::default().profiles);
}

#[test]
fn a_denied_reset_is_an_error_and_keeps_the_preference() {
    let (t, _) = nvidia_tree("e2e-denied", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();
    driver.0.lock().unwrap().set_error = Some(PowerLimitError::PermissionDenied);
    assert!(b.set_dgpu_tgp_limit(0).is_err());
    assert_eq!(b.config.active_profile().dgpu_tgp_limit_w, 50);
    assert!(b.config.active_profile().has_chosen_gpu_power());
}

#[test]
fn profile_edits_are_checked_against_fresh_limits() {
    let (t, _) = nvidia_tree("e2e-fresh", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    driver.update(GPU, |l| l.max_mw = Some(55_000));
    let max = b.config.profile(ChordId::Max).clone();
    assert!(b.update_chord_profile(ChordProfile { dgpu_tgp_limit_w: 70, ..max }).is_err());
    assert_eq!(b.config.profile(ChordId::Max).dgpu_tgp_limit_w, 140);
}

#[test]
fn amd_bounds_round_inwards_and_the_original_is_restored_exactly() {
    let t = TempTree::new("e2e-amd-units");
    let dgpu = add_card(&t.sys, "card1", "0000:03:00.0", VENDOR_AMD, &[]);
    write_file(&dgpu.join("removable"), "removable");
    write_file(&dgpu.join("power/runtime_status"), "active");
    let hwmon = dgpu.join("hwmon/hwmon5");
    for (name, value) in [
        ("power1_cap", "99999999"),
        ("power1_cap_default", "99999999"),
        ("power1_cap_min", "45000001"),
        ("power1_cap_max", "120000999"),
    ] {
        write_file(&hwmon.join(name), value);
    }
    let mut b = backend(&t, &FakeDriver::default(), None, false);
    assert!(b.set_dgpu_tgp_limit(45).is_err(), "45 W is 1 uW below the minimum");
    b.set_dgpu_tgp_limit(46).unwrap();
    let range = control(&b, control_id::GPU_POWER_LIMIT).range.unwrap();
    assert_eq!((range.min, range.max), (45_001, 120_000));
    drop(b);
    assert_eq!(read_trimmed(&hwmon.join("power1_cap")).as_deref(), Some("99999999"));
    assert!(!fault::writes("power1_cap").contains(&"45000000".to_string()));
}

#[test]
fn another_gpu_at_the_same_address_inherits_nothing() {
    let (t, pci) = nvidia_tree("e2e-swap", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();
    let before = driver.writes().len();

    // Swapped between two ticks: same address, other device, own limit already at 50 W.
    write_file(&pci.join("device"), "0x2222");
    let _ = driver.clone().with_gpu(&t, GPU, 30, 100, 50);
    b.set_dgpu_tgp_limit(0).unwrap();
    b.tick();
    drop(b);
    assert_eq!(driver.current_w(GPU), 50, "foreign limit must not be 'restored' to 80 W");
    assert!(driver.writes()[before..].iter().all(|(_, mw)| *mw == 50_000));
}

#[test]
fn a_gpu_falling_asleep_midway_is_not_touched_again() {
    let (t, pci) = nvidia_tree("e2e-midway", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    driver.0.lock().unwrap().suspend_after_reads = Some(1);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();
    // `FakeNvml::touch` panics on any access after the suspend.
    assert_eq!(control(&b, control_id::GPU_POWER_LIMIT).status, ControlStatus::Deferred);
    assert_eq!(driver.0.lock().unwrap().open, 0);
    write_file(&pci.join("power/runtime_status"), "active");
    b.tick();
    assert_eq!(driver.current_w(GPU), 50);
}

#[test]
fn a_swap_is_noticed_while_the_new_gpu_sleeps_even_if_only_the_board_differs() {
    let (t, pci) = nvidia_tree("e2e-board", "active");
    write_file(&pci.join("subsystem_vendor"), "0x1025");
    write_file(&pci.join("subsystem_device"), "0x1111");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();
    assert!(b.snapshot().capabilities.has_dgpu_tgp_control);

    write_file(&pci.join("power/runtime_status"), "suspended");
    write_file(&pci.join("subsystem_device"), "0x2222");
    b.tick();
    let snap = b.snapshot();
    assert!(!snap.capabilities.has_dgpu_tgp_control);
    assert_eq!(snap.device.dgpu_max_tgp_w, 0, "the old bounds are forgotten");
    assert!(!b.power.gpu_power.owns_limit());
    assert!(control(&b, control_id::GPU_POWER_LIMIT).device.ends_with("1025:2222"));
}

#[test]
fn idle_gpu_is_polled_less_often_unless_something_needs_it() {
    let polls = |driver: &FakeDriver| driver.0.lock().unwrap().polls;
    let (t, pci) = nvidia_tree("e2e-backoff", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    let start = polls(&driver);
    for _ in 0..60 {
        b.tick();
    }
    assert!(polls(&driver) - start <= 5, "{} polls", polls(&driver) - start);
    assert_eq!(b.snapshot().telemetry.gpu_temp_c, 41.0, "last sample stays visible");

    // A client appears with real VRAM activity: every tick again.
    let fd = t.proc.join("4000001/fd");
    fs::create_dir_all(&fd).unwrap();
    write_file(&t.proc.join("4000001/comm"), "game");
    std::os::unix::fs::symlink("/dev/nvidia0", fd.join("3")).unwrap();
    driver.0.lock().unwrap().telemetry_processes = vec![(4000001, 256)];
    b.tick();
    b.tick();
    let start = polls(&driver);
    for _ in 0..10 {
        b.tick();
    }
    assert_eq!(polls(&driver) - start, 10);

    // No client, but a custom fan curve depends on the temperature.
    driver.0.lock().unwrap().telemetry_processes.clear();
    fs::remove_dir_all(t.proc.join("4000001")).unwrap();
    add_fan_interface(&t, &mut b);
    b.config.active_profile_mut().fan_mode = FanMode::Custom;
    b.tick();
    let start = polls(&driver);
    for _ in 0..10 {
        b.tick();
    }
    assert_eq!(polls(&driver) - start, 10);

    // Waking up is always looked at immediately.
    b.config.active_profile_mut().fan_mode = FanMode::Auto;
    write_file(&pci.join("power/runtime_status"), "suspended");
    b.tick();
    write_file(&pci.join("power/runtime_status"), "active");
    let start = polls(&driver);
    b.tick();
    assert_eq!(polls(&driver) - start, 1);
}

#[test]
fn idle_fd_only_process_backs_off_while_active_gpu_workloads_poll() {
    let polls = |driver: &FakeDriver| driver.0.lock().unwrap().polls;
    let (t, _) = nvidia_tree("e2e-fd-only", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);

    // Let initial poll settle into backoff.
    for _ in 0..5 {
        b.tick();
    }

    // Idle 0 MB fd-only client (like discord-phoenix) holding /dev/nvidia0.
    let fd = t.proc.join("4000099/fd");
    fs::create_dir_all(&fd).unwrap();
    write_file(&t.proc.join("4000099/comm"), "discord-phoenix");
    std::os::unix::fs::symlink("/dev/nvidia0", fd.join("3")).unwrap();
    let start = polls(&driver);
    for _ in 0..60 {
        b.tick();
    }
    // At most one immediate check when it appears (on the tick after discovery), then backoff.
    assert!(
        polls(&driver) - start <= 6,
        "idle fd-only process polled {} times in 60 ticks",
        polls(&driver) - start
    );
    assert!(
        b.snapshot().telemetry.dgpu_processes.iter().any(|p| p.pid == 4000099 && p.releasable),
        "idle fd-only process remains visible and releasable"
    );

    // Process appears in NVML running list (even with 0 reported VRAM): resumes 1 Hz polling
    // on the next scheduled poll (at most BACKOFF_TICKS.last() = 60 ticks away).
    driver.0.lock().unwrap().telemetry_processes = vec![(4000099, 0)];
    let start = polls(&driver);
    for _ in 0..65 {
        b.tick();
    }
    assert!(polls(&driver) - start >= 2, "NVML-reported process did not resume 1 Hz polling");
    let start = polls(&driver);
    for _ in 0..10 {
        b.tick();
    }
    assert_eq!(polls(&driver) - start, 10);

    // High GPU utilization alone also keeps 1 Hz polling.
    driver.0.lock().unwrap().telemetry_processes.clear();
    driver.0.lock().unwrap().telemetry_gpu_usage_pct = Some(15.0);
    b.tick();
    let start = polls(&driver);
    for _ in 0..10 {
        b.tick();
    }
    assert_eq!(polls(&driver) - start, 10);
}

/// Time passes while awake.
struct AwakeClock(Arc<Mutex<Duration>>);

impl Clock for AwakeClock {
    fn monotonic(&self) -> Duration {
        *self.0.lock().unwrap()
    }
    fn boottime(&self) -> Duration {
        *self.0.lock().unwrap()
    }
}

#[test]
fn a_cached_gpu_temperature_is_stale_until_a_custom_curve_needs_it() {
    let (t, _) = nvidia_tree("e2e-cached-temp", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    let now = Arc::new(Mutex::new(Duration::from_secs(100)));
    b.clock = Box::new(AwakeClock(now.clone()));
    b.resume = ResumeDetector::new(b.clock.as_ref());
    b.power.gpu_poll.reset();
    b.tick();
    let status = |b: &LinuxStandardBackend| b.telemetry.sensors.as_ref().unwrap().gpu_temp.status;
    assert_eq!(status(&b), SampleStatus::Valid);

    *now.lock().unwrap() += Duration::from_secs(10);
    b.tick();
    assert_eq!(status(&b), SampleStatus::Stale);
    assert_eq!(b.telemetry.gpu_temp_c, 41.0);

    add_fan_interface(&t, &mut b);
    b.config.active_profile_mut().fan_mode = FanMode::Custom;
    b.tick();
    assert_eq!(status(&b), SampleStatus::Valid);
}

#[test]
fn capability_probe_does_not_disturb_an_idle_gpu_meant_to_sleep() {
    let (t, _) = nvidia_tree("e2e-noprobe", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    b.tick();
    assert!(driver.writes().is_empty());
    b.set_chord(ChordId::Max).unwrap();
    assert_eq!(driver.writes(), [(GPU.to_string(), 80_000)]);
    assert!(b.snapshot().capabilities.has_dgpu_tgp_control);
}

#[test]
fn pci_removal_is_refused_while_a_drm_node_is_open_or_usage_is_unknown() {
    for (label, setup) in [
        ("drm", Some("/dev/dri/renderD129")),
        ("unknown", None),
    ] {
        let t = TempTree::new("e2e-remove");
        let dgpu = add_card(&t.sys, "card1", "0000:03:00.0", VENDOR_AMD, &[]);
        write_file(&dgpu.join("removable"), "removable");
        write_file(&dgpu.join("power/runtime_status"), "active");
        write_file(&dgpu.join("power/control"), "auto");
        write_file(&dgpu.join("remove"), "");
        for node in ["card1", "renderD129"] {
            fs::create_dir_all(dgpu.join("drm").join(node)).unwrap();
        }
        write_file(&t.proc.join("50/comm"), "app");
        if let Some(node) = setup {
            fs::create_dir_all(t.proc.join("50/fd")).unwrap();
            std::os::unix::fs::symlink(node, t.proc.join("50/fd/3")).unwrap();
        } else {
            // A process whose descriptors cannot be listed.
            write_file(&t.proc.join("50/fd"), "");
        }
        let path = save_config(&t, |c| c.allow_pcie_remove = true);
        let mut b = backend(&t, &FakeDriver::default(), Some(path), false);
        b.set_chord(ChordId::Low).unwrap();
        assert!(fault::writes("remove").is_empty(), "{label}");
        let state = control(&b, control_id::GPU_RUNTIME_PM);
        assert_eq!(state.status, ControlStatus::Applied, "{label}");
        assert!(state.reason.unwrap().contains("PID 50"), "{label}");
    }
}

#[test]
fn idle_battery_without_adapter_data_does_not_switch_profiles() {
    let t = TempTree::new("e2e-idle");
    let bat = t.sys.join("class/power_supply/BAT0");
    write_file(&bat.join("type"), "Battery");
    write_file(&bat.join("status"), "Discharging");
    let mut b = backend(&t, &FakeDriver::default(), None, true);
    b.set_chord(ChordId::Low).unwrap();
    write_file(&bat.join("status"), "Not charging");
    b.tick();
    assert_eq!(b.snapshot().active_chord, ChordId::Low);
    assert!(!b.snapshot().telemetry.on_ac_power);
}

#[test]
fn vendor_switch_without_a_usable_readback_is_unverified() {
    for answer in ["-1", ""] {
        let t = TempTree::new("e2e-unverified");
        let lcd = t.sys.join("devices/platform/acer-wmi/nitro_sense/lcd_override");
        write_file(&lcd, answer);
        fault::inject(&lcd, fault::Fault::Ignore);
        let mut b = backend(&t, &FakeDriver::default(), None, false);
        b.set_chord(ChordId::Max).unwrap();
        let state = control(&b, control_id::LCD_OVERDRIVE);
        assert_eq!(state.status, ControlStatus::Unverified);
        assert_eq!(state.applied, None);
        assert!(!b.snapshot().telemetry.warnings.iter().any(|w| w.contains("lcd")));

        // A driver that does answer is believed again.
        fault::clear();
        b.set_lcd_overdrive(true).unwrap();
        assert_eq!(control(&b, control_id::LCD_OVERDRIVE).status, ControlStatus::Applied);
    }
}

#[test]
fn every_vendor_control_reports_whether_it_was_confirmed() {
    let t = TempTree::new("e2e-vendor");
    let acer = t.sys.join("devices/platform/acer-wmi");
    write_file(&acer.join("nitro_sense/usb_charging"), "0");
    write_file(&acer.join("nitro_sense/boot_animation_sound"), "-1");
    let limiter = acer.join("nitro_sense/battery_limiter");
    write_file(&limiter, "-1");
    write_file(&acer.join("four_zoned_kb/per_zone_mode"), "");
    let mut b = backend(&t, &FakeDriver::default(), None, false);
    fault::inject(&acer.join("nitro_sense/boot_animation_sound"), fault::Fault::Ignore);
    fault::inject(&limiter, fault::Fault::Ignore);
    b.set_usb_off_charging(UsbOffCharging::Limit30).unwrap();
    b.set_boot_sound(true).unwrap();
    b.set_keyboard(KeyboardConfig::default()).unwrap();
    b.set_battery_charge_limit_80(true).unwrap();
    let usb = control(&b, control_id::USB_OFF_CHARGING);
    assert_eq!((usb.status, usb.applied), (ControlStatus::Applied, Some("limit30".into())));
    for id in [control_id::BOOT_SOUND, control_id::KEYBOARD, control_id::BATTERY_CHARGE_LIMIT] {
        let state = control(&b, id);
        assert_eq!((state.status, state.applied), (ControlStatus::Unverified, None), "{id}");
    }
}

#[test]
fn keyboard_preferences_reload_and_read_only_requests_leave_them_alone() {
    let t = TempTree::new("keyboard-persist");
    let acer = t.sys.join("devices/platform/acer-wmi");
    let rgb = acer.join("four_zoned_kb/per_zone_mode");
    let timeout = acer.join("nitro_sense/backlight_timeout");
    write_file(&rgb, "");
    write_file(&timeout, "1");
    let path = t.base.join("config.toml");
    let mut b = backend(&t, &FakeDriver::default(), Some(path.clone()), false);
    let mut keyboard = KeyboardConfig {
        zones: [
            "FE0123".into(),
            "#0000FF".into(),
            "#010203".into(),
            "#FFFFFF".into(),
        ],
        brightness: 255,
        timeout_30s: false,
        ..KeyboardConfig::default()
    };
    b.set_keyboard(keyboard.clone()).unwrap();
    assert_eq!(
        fault::writes("per_zone_mode"),
        ["fe0123,0000ff,010203,ffffff,100"]
    );
    assert_eq!(fault::writes("backlight_timeout"), ["0"]);
    assert_eq!(
        control(&b, control_id::KEYBOARD).status,
        ControlStatus::Unverified
    );
    let saved = PowerChordConfig::load_from_path(&path).unwrap().keyboard;
    assert_eq!(saved.zones, ["#fe0123", "#0000ff", "#010203", "#ffffff"]);
    assert_eq!(saved.brightness, 100);
    assert!(!saved.timeout_30s);
    assert_eq!(b.snapshot().config.keyboard, saved);
    drop(b);

    fault::clear();
    let persisted = fs::read(&path).unwrap();
    let mut b = backend(&t, &FakeDriver::default(), Some(path.clone()), true);
    assert_eq!(b.snapshot().config.keyboard, saved);
    keyboard.brightness = 50;
    keyboard.timeout_30s = true;
    assert!(matches!(
        b.set_keyboard(keyboard),
        Err(CoreError::ReadOnly(_))
    ));
    assert_eq!(
        control(&b, control_id::KEYBOARD).status,
        ControlStatus::ReadOnly
    );
    assert_eq!(fault::write_count(), 0);
    assert_eq!(fs::read(&path).unwrap(), persisted);
    assert_eq!(b.snapshot().config.keyboard, saved);
}

#[test]
fn missing_or_read_only_keyboard_attributes_are_reported_independently() {
    use crate::config::RgbEffect;
    use std::os::unix::fs::PermissionsExt;

    let t = TempTree::new("keyboard-caps");
    let acer = t.sys.join("devices/platform/acer-wmi");
    let rgb = acer.join("four_zoned_kb/per_zone_mode");
    let timeout = acer.join("predator_sense/backlight_timeout");
    write_file(&rgb, "");
    write_file(&timeout, "-1");
    fs::set_permissions(&timeout, fs::Permissions::from_mode(0o444)).unwrap();
    let mut b = backend(&t, &FakeDriver::default(), None, false);
    assert!(b.capabilities().has_four_zone_rgb);
    assert_eq!(b.capabilities().has_keyboard_effects, Some(false));
    assert_eq!(b.capabilities().has_keyboard_timeout, Some(false));
    let mut keyboard = b.snapshot().config.keyboard;
    assert!(
        keyboard.timeout_30s,
        "an unknown firmware value should keep the default"
    );

    keyboard.effect = RgbEffect::Wave;
    assert!(matches!(
        b.set_keyboard(keyboard.clone()),
        Err(CoreError::Unsupported(_))
    ));
    assert_eq!(
        control(&b, control_id::KEYBOARD).status,
        ControlStatus::Unsupported
    );
    keyboard.effect = RgbEffect::Static;
    keyboard.timeout_30s = false;
    assert!(matches!(
        b.set_keyboard(keyboard.clone()),
        Err(CoreError::Unsupported(_))
    ));
    assert!(fault::writes("per_zone_mode").is_empty());

    keyboard.timeout_30s = true;
    keyboard.brightness = 0;
    b.set_keyboard(keyboard).unwrap();
    assert_eq!(
        fault::writes("per_zone_mode"),
        ["38bdf8,38bdf8,60a5fa,38bdf8,0"]
    );
    assert!(fault::writes("backlight_timeout").is_empty());
}

#[test]
fn keyboard_write_failures_keep_saved_preferences_and_allow_retry() {
    let t = TempTree::new("keyboard-failure");
    let acer = t.sys.join("devices/platform/acer-wmi");
    let rgb = acer.join("four_zoned_kb/per_zone_mode");
    let timeout = acer.join("nitro_sense/backlight_timeout");
    write_file(&rgb, "");
    write_file(&timeout, "1");
    let path = t.base.join("config.toml");
    let mut b = backend(&t, &FakeDriver::default(), Some(path.clone()), false);
    let original = b.snapshot().config.keyboard;
    let keyboard = KeyboardConfig {
        brightness: 45,
        timeout_30s: false,
        ..original.clone()
    };

    fault::inject(&rgb, fault::Fault::Errno(libc::EACCES));
    assert!(matches!(
        b.set_keyboard(keyboard.clone()),
        Err(CoreError::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied
    ));
    assert_eq!(
        control(&b, control_id::KEYBOARD).status,
        ControlStatus::Failed
    );
    assert!(fault::writes("backlight_timeout").is_empty());
    assert!(!path.exists());

    fault::clear();
    let disappearing = rgb.clone();
    fault::inject(
        &rgb,
        fault::Fault::Also(std::rc::Rc::new(move || {
            fs::remove_file(&disappearing).unwrap();
        })),
    );
    assert!(matches!(
        b.set_keyboard(keyboard.clone()),
        Err(CoreError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound
    ));
    assert!(
        !rgb.exists(),
        "a failed write must not recreate the attribute"
    );
    write_file(&rgb, "");

    fault::clear();
    fault::inject(&timeout, fault::Fault::Ignore);
    assert!(matches!(
        b.set_keyboard(keyboard.clone()),
        Err(CoreError::KeyboardTimeoutAfterRgb(_))
    ));
    assert_eq!(fault::writes("per_zone_mode").len(), 1);
    assert_eq!(
        control(&b, control_id::KEYBOARD).status,
        ControlStatus::Failed
    );
    assert_eq!(b.snapshot().config.keyboard, original);
    assert!(!path.exists());

    fault::clear();
    b.set_keyboard(keyboard.clone()).unwrap();
    assert_eq!(
        PowerChordConfig::load_from_path(&path).unwrap().keyboard,
        keyboard
    );
}

#[test]
fn an_idle_gpu_is_left_alone_when_nothing_can_be_written_anyway() {
    // Read-only, and a driver that refuses every limit: neither may defeat the pauses.
    for read_only in [true, false] {
        let (t, _) = nvidia_tree("e2e-idle-nowrite", "active");
        let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
        driver.0.lock().unwrap().set_error = Some(PowerLimitError::NotSupported);
        let mut b = backend(&t, &driver, None, read_only);
        let _ = b.set_dgpu_tgp_limit(50);
        if read_only {
            // The daemon does not drive the fans, so its curve needs no temperature.
            add_fan_interface(&t, &mut b);
            b.config.active_profile_mut().fan_mode = FanMode::Custom;
        }
        b.tick();
        let count = |driver: &FakeDriver| {
            let s = driver.0.lock().unwrap();
            (s.polls, s.limit_reads)
        };
        let start = count(&driver);
        for _ in 0..60 {
            b.tick();
        }
        let now = count(&driver);
        assert!(now.0 - start.0 <= 5, "read-only {read_only}: {} polls", now.0 - start.0);
        assert!(now.1 - start.1 <= 5, "read-only {read_only}: {} limit reads", now.1 - start.1);
    }
}

const OTHER: &str = "0000:41:00.0";

fn add_nvidia(t: &TempTree, card: &str, bdf: &str, status: &str) -> PathBuf {
    let pci = add_card(&t.sys, card, bdf, VENDOR_NVIDIA, &[]);
    write_file(&pci.join("removable"), "removable");
    write_file(&pci.join("power/runtime_status"), status);
    write_file(&pci.join("power/control"), "auto");
    pci
}

fn unplug(t: &TempTree, card: &str, bdf: &str) {
    fs::remove_dir_all(t.sys.join("class/drm").join(card)).unwrap();
    fs::remove_dir_all(pci_dir(&t.sys, bdf)).unwrap();
}

#[test]
fn a_working_gpu_stays_selected_when_another_one_appears() {
    let t = TempTree::new("e2e-stay");
    add_nvidia(&t, "card5", OTHER, "active");
    let driver = FakeDriver::default()
        .with_gpu(&t, OTHER, 35, 80, 80)
        .with_gpu(&t, GPU, 60, 175, 175);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();

    // Lower address and built in: it would win the first selection.
    let pci = add_card(&t.sys, "card1", GPU, VENDOR_NVIDIA, &[]);
    write_file(&pci.join("power/runtime_status"), "active");
    b.tick();
    assert!(control(&b, control_id::GPU_POWER_LIMIT).device.contains(OTHER));
    assert_eq!(b.dgpu_bdf.as_deref(), Some(OTHER));
    let selected: Vec<String> = b.snapshot().controls.gpus.into_iter()
        .filter(|g| g.selected).map(|g| g.bdf).collect();
    assert_eq!(selected, [OTHER]);
    drop(b);
    assert_eq!(driver.current_w(OTHER), 80);
    assert_eq!(driver.current_w(GPU), 175);
}

#[test]
fn a_limit_on_a_gpu_that_left_is_restored_once_it_is_back_and_awake() {
    let t = TempTree::new("e2e-former");
    let pci = add_nvidia(&t, "card5", OTHER, "active");
    let driver = FakeDriver::default()
        .with_gpu(&t, OTHER, 35, 80, 80)
        .with_gpu(&t, GPU, 60, 175, 175);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();
    // It drops off the bus without losing its state, and another GPU takes its place.
    let status = pci.join("power/runtime_status");
    unplug(&t, "card5", OTHER);
    let _ = add_nvidia(&t, "card1", GPU, "active");
    b.tick();
    assert_eq!(b.dgpu_bdf.as_deref(), Some(GPU));
    assert_eq!(driver.current_w(OTHER), 50);

    add_nvidia(&t, "card5", OTHER, "suspended");
    b.tick();
    b.tick();
    assert_eq!(b.dgpu_bdf.as_deref(), Some(GPU));
    assert_eq!(driver.current_w(OTHER), 50, "not woken for this");
    write_file(&status, "active");
    b.tick();
    assert_eq!(driver.current_w(OTHER), 80);
    assert!(b.power.former_gpus.is_empty());
    let writes = driver.writes().len();
    b.tick();
    assert_eq!(driver.writes().len(), writes);
}

#[test]
fn a_former_gpu_replaced_by_another_device_is_not_touched() {
    let t = TempTree::new("e2e-former-swap");
    add_nvidia(&t, "card5", OTHER, "active");
    let driver = FakeDriver::default()
        .with_gpu(&t, OTHER, 35, 80, 80)
        .with_gpu(&t, GPU, 60, 175, 175);
    let mut b = backend(&t, &driver, None, false);
    b.set_dgpu_tgp_limit(50).unwrap();
    unplug(&t, "card5", OTHER);
    let _ = add_nvidia(&t, "card1", GPU, "active");
    b.tick();
    let pci = add_nvidia(&t, "card5", OTHER, "active");
    write_file(&pci.join("device"), "0x2222");
    b.tick();
    drop(b);
    assert_eq!(driver.current_w(OTHER), 50);
}

fn recording(t: &TempTree, driver: &FakeDriver, config: &Path) -> LinuxStandardBackend {
    let places = Places {
        sysfs_root: t.sys.clone(),
        proc_root: t.proc.clone(),
        config_path: Some(config.to_path_buf()),
        runtime_dir: Some(t.base.clone()),
    };
    let clock = Box::new(SystemClock);
    LinuxStandardBackend::with_places(places, false, true, clock, driver.loader())
}

/// A backend with 50 W in force on an 80 W GPU, whose process is then killed.
fn killed(label: &str) -> (TempTree, PathBuf, FakeDriver, PathBuf, PathBuf) {
    let (t, pci) = nvidia_tree(label, "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let record = t.base.join("gpu-power-limits.json");
    driver.0.lock().unwrap().record = Some(record.clone());
    let config = t.base.join("config.toml");
    let mut b = recording(&t, &driver, &config);
    b.set_dgpu_tgp_limit(50).unwrap();
    assert!(record.exists());
    std::mem::forget(b);
    // The request is gone from the configuration, so nothing asks for a limit any more.
    fs::remove_file(&config).unwrap();
    (t, pci, driver, record, config)
}

#[test]
fn a_killed_daemon_leaves_enough_behind_to_restore_the_limit() {
    let (t, _, driver, record, config) = killed("e2e-killed");
    let b = recording(&t, &driver, &config);
    assert_eq!(driver.current_w(GPU), 80);
    assert!(!record.exists());
    drop(b);

    // Still wanted: the same request keeps the first original.
    let (t, _, driver, record, config) = killed("e2e-killed-again");
    save_config(&t, |c| {
        let profile = c.active_profile_mut();
        (profile.dgpu_tgp_limit_w, profile.dgpu_tgp_user_set) = (60, true);
    });
    let b = recording(&t, &driver, &config);
    assert_eq!(driver.current_w(GPU), 60);
    drop(b);
    assert_eq!(driver.current_w(GPU), 80);
    assert!(!record.exists());
}

#[test]
fn an_identical_board_inherits_no_limit_across_a_restart() {
    // (identifier when recorded, identifier found, removable) and the limit after the next run.
    for (before, after, removable, expected) in [
        (Some("GPU-a"), Some("GPU-a"), true, 80),
        (Some("GPU-a"), Some("GPU-b"), false, 50),
        (Some("GPU-a"), Some("GPU-b"), true, 50),
        // Cannot be told apart, now or then.
        (Some("GPU-a"), None, false, 50),
        (None, Some("GPU-b"), false, 50),
        (None, None, true, 50),
        // Built in, so it is still the same one.
        (None, None, false, 80),
    ] {
        let case = format!("{before:?} {after:?} {removable}");
        let (t, pci) = nvidia_tree("e2e-twin-restart", "active");
        write_file(&pci.join("removable"), if removable { "removable" } else { "fixed" });
        let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
        driver.set_uuid(GPU, before);
        let config = t.base.join("config.toml");
        let mut b = recording(&t, &driver, &config);
        b.set_dgpu_tgp_limit(50).unwrap();
        std::mem::forget(b);
        fs::remove_file(&config).unwrap();

        driver.set_uuid(GPU, after);
        drop(recording(&t, &driver, &config));
        assert_eq!(driver.current_w(GPU), expected, "{case}");
    }
}

#[test]
fn an_identical_board_inherits_no_limit_while_running() {
    for (before, after, noticed, expected) in [
        (Some("GPU-a"), Some("GPU-a"), true, 80),
        (Some("GPU-a"), Some("GPU-b"), true, 50),
        // Exchanged between two looks at the bus.
        (Some("GPU-a"), Some("GPU-b"), false, 50),
        (None, None, true, 50),
    ] {
        let t = TempTree::new("e2e-twin");
        add_nvidia(&t, "card5", OTHER, "active");
        let driver = FakeDriver::default().with_gpu(&t, OTHER, 35, 80, 80);
        driver.set_uuid(OTHER, before);
        let config = t.base.join("config.toml");
        let mut b = recording(&t, &driver, &config);
        b.set_dgpu_tgp_limit(50).unwrap();
        unplug(&t, "card5", OTHER);
        if noticed {
            b.tick();
        }
        driver.set_uuid(OTHER, after);
        add_nvidia(&t, "card5", OTHER, "active");
        if noticed {
            b.tick();
        }
        b.set_dgpu_tgp_limit(0).unwrap();
        b.tick();
        drop(b);
        assert_eq!(driver.current_w(OTHER), expected, "{before:?} {after:?} {noticed}");
        assert!(!t.base.join("gpu-power-limits.json").exists());
    }
}

#[test]
fn amd_boards_are_told_apart_by_their_unique_id() {
    for (before, after, expected) in [
        ("1f2e3d4c5b6a7988", "1f2e3d4c5b6a7988", "100000000"),
        ("1f2e3d4c5b6a7988", "8897a6b5c4d3e2f1", "50000000"),
        // Zero is no identifier, and this GPU is removable.
        ("0000000000000000", "0000000000000000", "50000000"),
    ] {
        let (t, pci, _) = amd_with_sensors("e2e-amd-twin", "active");
        let cap = pci.join("hwmon/hwmon3/power1_cap");
        write_file(&cap, "100000000");
        write_file(&pci.join("hwmon/hwmon3/power1_cap_min"), "45000000");
        write_file(&pci.join("hwmon/hwmon3/power1_cap_max"), "120000000");
        write_file(&pci.join("unique_id"), before);
        let config = t.base.join("config.toml");
        let mut b = recording(&t, &FakeDriver::default(), &config);
        b.set_dgpu_tgp_limit(50).unwrap();
        std::mem::forget(b);
        fs::remove_file(&config).unwrap();

        write_file(&pci.join("unique_id"), after);
        drop(recording(&t, &FakeDriver::default(), &config));
        assert_eq!(read_trimmed(&cap).as_deref(), Some(expected), "{before} {after}");
    }
}

#[test]
fn a_gpu_asleep_at_shutdown_is_restored_by_the_next_run_when_it_wakes() {
    let (t, pci) = nvidia_tree("e2e-asleep-stop", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let config = t.base.join("config.toml");
    let mut b = recording(&t, &driver, &config);
    b.set_dgpu_tgp_limit(50).unwrap();
    write_file(&pci.join("power/runtime_status"), "suspended");
    b.shutdown().unwrap();
    assert!(b.shutdown_notes()[0].contains("uyanık değil"), "{:?}", b.shutdown_notes());
    drop(b);
    fs::remove_file(&config).unwrap();

    // One run that never sees it awake does not lose the record either.
    drop(recording(&t, &driver, &config));
    let mut b = recording(&t, &driver, &config);
    assert_eq!(control(&b, control_id::GPU_POWER_LIMIT).status, ControlStatus::Deferred);
    assert_eq!(driver.current_w(GPU), 50);
    write_file(&pci.join("power/runtime_status"), "active");
    b.tick();
    assert_eq!(driver.current_w(GPU), 80);
    b.shutdown().unwrap();
    assert!(b.shutdown_notes().is_empty());
}

#[test]
fn a_record_that_no_longer_fits_is_dropped() {
    // Somebody else set another limit since.
    let (t, _, driver, record, config) = killed("e2e-foreign");
    driver.update(GPU, |l| l.current_mw = Some(62_000));
    drop(recording(&t, &driver, &config));
    assert_eq!(driver.current_w(GPU), 62);
    assert!(!record.exists());

    // Another device at the same address, by chance at the same value.
    let (t, pci, driver, _, config) = killed("e2e-other-device");
    write_file(&pci.join("device"), "0x2222");
    drop(recording(&t, &driver, &config));
    assert_eq!(driver.current_w(GPU), 50);

    // Read-only and without a runtime directory nothing is adopted.
    let (t, _, driver, record, config) = killed("e2e-no-dir");
    drop(backend(&t, &driver, Some(config), false));
    assert_eq!(driver.current_w(GPU), 50);
    assert!(record.exists());
}

#[test]
fn a_failed_restore_at_shutdown_is_reported_without_failing_the_shutdown() {
    let (t, _) = nvidia_tree("e2e-stop-denied", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = recording(&t, &driver, &t.base.join("config.toml"));
    b.set_dgpu_tgp_limit(50).unwrap();
    driver.0.lock().unwrap().set_error = Some(PowerLimitError::PermissionDenied);
    b.shutdown().unwrap();
    assert!(b.shutdown_notes()[0].contains("yetki"), "{:?}", b.shutdown_notes());
    assert!(t.base.join("gpu-power-limits.json").exists());
    driver.0.lock().unwrap().set_error = None;
    b.shutdown().unwrap();
    assert!(b.shutdown_notes().is_empty());
    assert_eq!(driver.current_w(GPU), 80);
}

/// An AMD dGPU with its own temperature and fan, next to a CPU sensor.
fn amd_with_sensors(label: &str, status: &str) -> (TempTree, PathBuf, PathBuf) {
    let t = TempTree::new(label);
    let pci = add_card(&t.sys, "card1", "0000:03:00.0", VENDOR_AMD, &[("DP-1", false)]);
    write_file(&pci.join("removable"), "removable");
    write_file(&pci.join("power/runtime_status"), status);
    let hwmon = t.sys.join("class/hwmon/hwmon3");
    write_file(&hwmon.join("name"), "amdgpu");
    write_file(&hwmon.join("temp1_input"), "41000");
    write_file(&hwmon.join("temp1_label"), "edge");
    write_file(&hwmon.join("fan1_input"), "1200");
    std::os::unix::fs::symlink(&pci, hwmon.join("device")).unwrap();
    (t, pci, hwmon)
}

fn gpu_samples(b: &LinuxStandardBackend) -> (sensors::SensorSample, sensors::SensorReading) {
    let samples = b.snapshot().telemetry.sensors.unwrap();
    let fan = samples.readings.iter().find(|r| r.channel == "fan1").cloned();
    (samples.gpu_temp, fan.expect("the fan stays listed"))
}

#[test]
fn sensors_on_an_idle_gpu_are_read_as_rarely_as_its_driver() {
    let (t, _, hwmon) = amd_with_sensors("e2e-hwmon-idle", "active");
    let mut b = backend(&t, &FakeDriver::default(), None, false);
    let (temp, fan) = gpu_samples(&b);
    assert_eq!((temp.status, temp.value), (SampleStatus::Valid, Some(41.0)));
    assert_eq!((fan.status, fan.value), (SampleStatus::Valid, Some(1200.0)));

    write_file(&hwmon.join("temp1_input"), "60000");
    write_file(&hwmon.join("fan1_input"), "3000");
    let mut fresh = 0;
    for _ in 0..60 {
        b.tick();
        let (temp, fan) = gpu_samples(&b);
        assert_eq!(temp.status, fan.status);
        fresh += u32::from(temp.status == SampleStatus::Valid);
        // The legacy field has no status and keeps the last value.
        assert_eq!(Some(b.snapshot().telemetry.gpu_temp_c), temp.value);
    }
    assert!((1..=5).contains(&fresh), "{fresh} looks");
    assert_eq!(gpu_samples(&b).0.value, Some(60.0));

    // A screen on it keeps it awake anyway.
    write_file(&t.sys.join("class/drm/card1-DP-1/status"), "connected");
    b.tick();
    b.tick();
    assert_eq!(gpu_samples(&b).0.status, SampleStatus::Valid);
}

#[test]
fn the_fan_of_every_idle_gpu_is_read_rarely() {
    let (t, pci, hwmon) = amd_with_sensors("e2e-other-idle", "active");
    write_file(&pci.join("mem_info_vram_total"), &(8u64 << 30).to_string());
    // Built in, so it is the selected one and has a pace of its own.
    let selected = add_card(&t.sys, "card2", GPU, VENDOR_NVIDIA, &[]);
    write_file(&selected.join("power/runtime_status"), "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 35, 80, 80);
    let mut b = backend(&t, &driver, None, false);
    assert_eq!(b.dgpu_bdf.as_deref(), Some(GPU));
    let looks = |b: &mut LinuxStandardBackend, ticks: u32| {
        let look = |n: u32| {
            write_file(&hwmon.join("fan1_input"), &(1000 + n).to_string());
            b.tick();
            // It must not pass for the fan of the selected GPU either.
            assert_eq!(b.snapshot().telemetry.gpu_fan_rpm, 0);
            let fan = gpu_samples(b).1;
            assert_eq!(fan.status == SampleStatus::Valid, fan.value == Some(1000.0 + n as f32));
            fan.status == SampleStatus::Valid
        };
        (0..ticks).map(look).filter(|fresh| *fresh).count()
    };
    let idle = looks(&mut b, 60);
    assert!((1..=5).contains(&idle), "{idle} looks");
    // The selected one being in use is no reason to look at the other.
    b.config.active_profile_mut().dgpu_policy = DgpuPolicy::Active;
    let idle = looks(&mut b, 60);
    assert!((1..=2).contains(&idle), "{idle} looks");

    // Any change of the GPUs starts over.
    add_nvidia(&t, "card5", OTHER, "suspended");
    assert_eq!(looks(&mut b, 5), 1);

    let status = pci.join("power/runtime_status");
    write_file(&status, "suspended");
    assert_eq!(looks(&mut b, 5), 0);
    write_file(&status, "active");
    assert_eq!(looks(&mut b, 5), 1, "waking up is worth a look");
    write_file(&t.sys.join("class/drm/card1-DP-1/status"), "connected");
    assert_eq!(looks(&mut b, 5), 5, "a screen keeps it awake anyway");
}

#[test]
fn a_gpu_is_only_touched_with_evidence_that_it_runs() {
    for (status, expected) in [
        (None, SampleStatus::Missing),
        (Some("error"), SampleStatus::Missing),
        (Some("suspended"), SampleStatus::Suspended),
        // No runtime power management: always on.
        (Some("unsupported"), SampleStatus::Valid),
    ] {
        let (t, pci, _) = amd_with_sensors("e2e-evidence", "active");
        write_file(&t.sys.join("class/drm/card1-DP-1/status"), "connected");
        match status {
            Some(status) => write_file(&pci.join("power/runtime_status"), status),
            None => fs::remove_file(pci.join("power/runtime_status")).unwrap(),
        }
        let cap = pci.join("hwmon/hwmon3");
        for (name, value) in [
            ("power1_cap", "100000000"),
            ("power1_cap_min", "45000000"),
            ("power1_cap_max", "120000000"),
        ] {
            write_file(&cap.join(name), value);
        }
        let mut b = backend(&t, &FakeDriver::default(), None, false);
        b.set_dgpu_tgp_limit(80).unwrap();
        b.tick();
        let (temp, fan) = gpu_samples(&b);
        assert_eq!((temp.status, fan.status), (expected, expected), "{status:?}");
        let runs = expected == SampleStatus::Valid;
        assert_eq!(!fault::writes("power1_cap").is_empty(), runs, "{status:?}");
        let state = b.snapshot().telemetry.dgpu_power_state;
        assert_eq!(state == DgpuPowerState::D0Active, runs, "{status:?}");
    }
}

#[test]
fn charge_thresholds_are_compared_exactly_and_per_battery() {
    use ControlStatus::{Applied, Deferred, Mismatch, Partial, Unverified};
    for (first, second, wanted, status, observed) in [
        ("80", "80", true, Applied, Some("on")),
        ("100", "100", false, Applied, Some("off")),
        ("65", "70", true, Mismatch, Some("BAT0 %65, BAT1 %70")),
        ("80", "70", true, Partial, Some("BAT0 %80, BAT1 %70")),
        ("100", "80", false, Partial, Some("BAT0 %100, BAT1 %80")),
        // Set to one other value on purpose, for example by another tool: not a fault.
        ("60", "60", true, Deferred, Some("BAT0 %60, BAT1 %60")),
        ("80", "", true, Unverified, None),
    ] {
        let t = TempTree::new("e2e-thresholds");
        for (name, value) in [("BAT0", first), ("BAT1", second)] {
            let bat = t.sys.join("class/power_supply").join(name);
            write_file(&bat.join("type"), "Battery");
            write_file(&bat.join("charge_control_end_threshold"), value);
        }
        let path = save_config(&t, |c| c.battery_charge_limit_80 = wanted);
        let b = backend(&t, &FakeDriver::default(), Some(path), false);
        let state = control(&b, control_id::BATTERY_CHARGE_LIMIT);
        let case = format!("{first}/{second}");
        assert_eq!((state.status, state.observed), (status, observed.map(Into::into)), "{case}");
        assert_eq!(state.applied.is_some(), status == Applied, "{case}");
        let info = b.snapshot().controls.battery.charge_limit.unwrap();
        let seen: Vec<_> = info.observations.iter().map(|o| (&*o.device, o.percent)).collect();
        assert_eq!(seen, [("BAT0", first.parse().ok()), ("BAT1", second.parse().ok())], "{case}");
    }
}

#[test]
fn opt_in_gpu_clock_cap_applies_once_resets_on_switch_and_shutdown() {
    let (t, _) = nvidia_tree("e2e-clock-cap", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 5, 140, 80);
    driver.0.lock().unwrap().max_clock_mhz = Some(3105);
    let mut b = backend(&t, &driver, None, false);

    let mut profile = b.snapshot().config.profiles[&ChordId::Medium].clone();
    profile.dgpu_clock_cap_mhz = Some(2100);
    b.update_chord_profile(profile.clone()).unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_locks.last(), Some(&(GPU.to_string(), 0, 2100)));
    let state = control(&b, control_id::GPU_CLOCK_LIMIT);
    assert_eq!(state.status, ControlStatus::Applied);
    assert_eq!(state.applied, Some(ControlValue::Number(2100)));

    // Subsequent ticks do not re-issue the clock lock.
    let locks_before = driver.0.lock().unwrap().clock_locks.len();
    for _ in 0..5 {
        b.tick();
    }
    assert_eq!(driver.0.lock().unwrap().clock_locks.len(), locks_before);

    // Switching to another profile without a cap resets locked clocks.
    b.set_chord(ChordId::Max).unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_resets, 1);
    assert_eq!(control(&b, control_id::GPU_CLOCK_LIMIT).status, ControlStatus::FirmwareDefault);

    // Re-applying on Medium and shutting down resets clocks automatically.
    b.set_chord(ChordId::Medium).unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_locks.len(), locks_before + 1);
    b.shutdown().unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_resets, 2);
}

#[test]
fn opt_in_gpu_clock_cap_defers_while_gpu_is_suspended_and_applies_on_wake() {
    let (t, pci) = nvidia_tree("e2e-clock-cap-sleep", "suspended");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 5, 140, 80);
    driver.0.lock().unwrap().max_clock_mhz = Some(3105);
    let mut b = backend(&t, &driver, None, false);

    let mut profile = b.snapshot().config.profiles[&ChordId::Medium].clone();
    profile.dgpu_clock_cap_mhz = Some(2100);
    b.update_chord_profile(profile).unwrap();
    assert!(driver.0.lock().unwrap().clock_locks.is_empty());
    assert_eq!(control(&b, control_id::GPU_CLOCK_LIMIT).status, ControlStatus::Deferred);

    write_file(&pci.join("power/runtime_status"), "active");
    b.tick();
    assert_eq!(driver.0.lock().unwrap().clock_locks, vec![(GPU.to_string(), 0, 2100)]);
    assert_eq!(control(&b, control_id::GPU_CLOCK_LIMIT).status, ControlStatus::Applied);
}

#[test]
fn universal_profile_clock_pacing_scales_per_gpu_and_respects_thermals() {
    let med = profile_clock_target(ChordId::Medium).unwrap();
    let eff = profile_clock_target(ChordId::MaxLlm).unwrap();
    assert!(profile_clock_target(ChordId::Max).is_none());
    assert!(profile_clock_target(ChordId::Low).is_none());

    // Scales proportionally to each GPU's own max clock (e.g. RTX 3050 vs RTX 4060).
    let rtx3050_med = compute_paced_clock_mhz(1950, med, None, Some(60.0));
    let rtx4060_med = compute_paced_clock_mhz(3105, med, None, Some(60.0));
    assert_eq!(rtx3050_med, 1215);
    assert_eq!(rtx4060_med, 1920);
    assert!(rtx4060_med > rtx3050_med);

    // Steps down gently when above target temperature, recovers when cool, never exceeds base.
    let hot = compute_paced_clock_mhz(3105, med, Some(rtx4060_med), Some(76.0));
    assert_eq!(hot, rtx4060_med - 45);
    let cool = compute_paced_clock_mhz(3105, med, Some(hot), Some(70.0));
    assert_eq!(cool, hot + 30);
    assert_eq!(compute_paced_clock_mhz(3105, med, Some(rtx4060_med), Some(50.0)), rtx4060_med);

    // Verimli Yüksek caps at ~80% and begins stepping down at 84 °C to stay under 86 °C.
    let eff_base = compute_paced_clock_mhz(3105, eff, None, Some(70.0));
    assert_eq!(eff_base, 2490);
    assert_eq!(compute_paced_clock_mhz(3105, eff, Some(eff_base), Some(85.0)), eff_base - 45);
}

#[test]
fn profile_switching_paces_medium_and_max_llm_and_resets_for_max() {
    let (t, _) = nvidia_tree("e2e-auto-pace", "active");
    let driver = FakeDriver::default().with_gpu(&t, GPU, 5, 140, 80);
    driver.update(GPU, |l| {
        l.current_mw = None;
        l.enforced_mw = Some(115_000);
    });
    driver.0.lock().unwrap().max_clock_mhz = Some(3105);
    let mut b = backend(&t, &driver, None, false);

    b.set_chord(ChordId::Medium).unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_locks.last(), Some(&(GPU.to_string(), 0, 1920)));
    b.set_chord(ChordId::MaxLlm).unwrap();
    assert_eq!(driver.0.lock().unwrap().clock_locks.last(), Some(&(GPU.to_string(), 0, 2490)));
    b.set_chord(ChordId::Max).unwrap();
    assert!(driver.0.lock().unwrap().clock_resets >= 1);
    assert_eq!(control(&b, control_id::GPU_CLOCK_LIMIT).status, ControlStatus::FirmwareDefault);
}
