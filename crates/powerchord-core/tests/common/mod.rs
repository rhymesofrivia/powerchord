//! Temporary sysfs trees shaped like the real one, and a manual clock.
#![allow(dead_code)]

use powerchord_core::{
    ChordId, Clock, CoreError, FanMode, HardwareBackend, LinuxStandardBackend, UsbOffCharging,
};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

static NEXT: AtomicU32 = AtomicU32::new(0);

pub const FAN_SPEED: &str = "devices/platform/acer-wmi/nitro_sense/fan_speed";
pub const K10TEMP: &str = "devices/pci0000:00/0000:00:18.3";
pub const DGPU: &str = "devices/pci0000:00/0000:00:01.1/0000:01:00.0";

pub struct Tree(PathBuf);

impl Tree {
    pub fn new() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("powerchord-test-{}-{id}", std::process::id()));
        fs::create_dir_all(base.join("proc")).unwrap();
        fs::create_dir_all(base.join("sys")).unwrap();
        Self(base)
    }

    /// AMD laptop with the Acer fan interface, `k10temp` at 62 °C and AC power.
    pub fn acer() -> Self {
        let tree = Self::new();
        tree.write(FAN_SPEED, "0,0\n");
        tree.hwmon(1, "k10temp", K10TEMP, &[("temp1_input", "62000"), ("temp1_label", "Tctl")]);
        tree.write("class/power_supply/ACAD/type", "Mains\n");
        tree.write("class/power_supply/ACAD/online", "1\n");
        tree
    }

    /// Adds an NVIDIA GPU with the given runtime PM status.
    pub fn with_dgpu(self, status: &str) -> Self {
        self.write(&format!("{DGPU}/vendor"), "0x10de\n");
        self.write(&format!("{DGPU}/class"), "0x030000\n");
        self.write(&format!("{DGPU}/power/control"), "auto\n");
        self.dgpu_status(status);
        self.link(DGPU, "bus/pci/devices/0000:01:00.0");
        self.link(DGPU, "class/drm/card1/device");
        self
    }

    pub fn dgpu_status(&self, status: &str) {
        self.write(&format!("{DGPU}/power/runtime_status"), &format!("{status}\n"));
    }

    pub fn sys(&self) -> PathBuf {
        self.0.join("sys")
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.sys().join(path)
    }

    pub fn write(&self, path: &str, content: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn link(&self, target: &str, link: &str) {
        let link = self.path(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(self.path(target), link).unwrap();
    }

    /// Registers `hwmonN` on `device`, laid out and linked like the kernel does it.
    pub fn hwmon(&self, n: u32, driver: &str, device: &str, attrs: &[(&str, &str)]) {
        let dir = format!("{device}/hwmon/hwmon{n}");
        self.write(&format!("{dir}/name"), &format!("{driver}\n"));
        for (attr, value) in attrs {
            self.write(&format!("{dir}/{attr}"), &format!("{value}\n"));
        }
        // Real drivers show up here, which is what makes their name safe to publish.
        fs::create_dir_all(self.path(&format!("module/{driver}"))).unwrap();
        self.link(device, &format!("{dir}/device"));
        self.link(&dir, &format!("class/hwmon/hwmon{n}"));
    }

    pub fn remove_hwmon(&self, n: u32, device: &str) {
        fs::remove_file(self.path(&format!("class/hwmon/hwmon{n}"))).unwrap();
        fs::remove_dir_all(self.path(&format!("{device}/hwmon/hwmon{n}"))).unwrap();
    }

    pub fn cpu_temp(&self, millidegrees: &str) {
        self.write(&format!("{K10TEMP}/hwmon/hwmon1/temp1_input"), millidegrees);
    }

    pub fn fan(&self) -> String {
        fs::read_to_string(self.path(FAN_SPEED)).unwrap().trim().to_string()
    }

    /// Makes every access to the fan attribute fail, also for root, and later undoes that.
    pub fn break_fan(&self) {
        fs::remove_file(self.path(FAN_SPEED)).unwrap();
        fs::create_dir(self.path(FAN_SPEED)).unwrap();
    }

    pub fn repair_fan(&self, content: &str) {
        fs::remove_dir(self.path(FAN_SPEED)).unwrap();
        self.write(FAN_SPEED, content);
    }

    pub fn backend(&self) -> LinuxStandardBackend {
        self.backend_with(false, &TestClock::default())
    }

    pub fn backend_with(&self, read_only: bool, clock: &TestClock) -> LinuxStandardBackend {
        LinuxStandardBackend::with_roots_and_clock(
            self.sys(),
            self.0.join("proc"),
            None,
            read_only,
            false,
            Box::new(clock.clone()),
        )
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(Path::new(&self.0));
    }
}

/// Runs `hook` with the number of the current `boottime` read, then adds the returned seconds.
pub struct HookClock<F>(pub AtomicU64, pub AtomicU64, pub F);

impl<F: Fn(u64) -> u64 + Send> Clock for HookClock<F> {
    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
    fn boottime(&self) -> Duration {
        let read = self.0.fetch_add(1, Ordering::Relaxed);
        let step = (self.2)(read);
        Duration::from_secs(self.1.fetch_add(step, Ordering::Relaxed) + step)
    }
}

#[derive(Clone, Default)]
pub struct TestClock {
    monotonic: Arc<AtomicU64>,
    boottime: Arc<AtomicU64>,
}

impl TestClock {
    pub fn advance(&self, seconds: u64) {
        self.monotonic.fetch_add(seconds, Ordering::Relaxed);
        self.boottime.fetch_add(seconds, Ordering::Relaxed);
    }
    pub fn suspend(&self, seconds: u64) {
        self.boottime.fetch_add(seconds, Ordering::Relaxed);
    }
}

impl Clock for TestClock {
    fn monotonic(&self) -> Duration {
        Duration::from_secs(self.monotonic.load(Ordering::Relaxed))
    }
    fn boottime(&self) -> Duration {
        Duration::from_secs(self.boottime.load(Ordering::Relaxed))
    }
}

/// Every request of the backend trait must fail and leave state and file `config` as they are.
pub fn refuses_every_change(backend: &mut dyn HardwareBackend, config: &Path) {
    let before = (serde_json::to_value(backend.snapshot()).unwrap(), fs::read(config).unwrap());
    let is_mock = backend.snapshot().is_mock;
    let current = backend.snapshot().config;
    let mut profile = current.active_profile().clone();
    profile.lcd_overdrive = !profile.lcd_overdrive;
    let (cpu, gpu) = (profile.cpu_fan_curve.clone(), profile.gpu_fan_curve.clone());
    let report = r#"{"backend":"unknown","requested_hz":60,"status":"applied"}"#;
    let report = serde_json::from_str(report).unwrap();
    let results = [
        ("set_chord", backend.set_chord(ChordId::MaxLlm)),
        ("set_chord_hold", backend.set_chord_hold(Some(ChordId::Low))),
        ("end of a hold", backend.set_chord_hold(None)),
        ("set_fan_mode", backend.set_fan_mode(FanMode::Max)),
        ("set_dgpu_tgp_limit", backend.set_dgpu_tgp_limit(60)),
        ("update_chord_profile", backend.update_chord_profile(profile)),
        ("set_fan_curves", backend.set_fan_curves(ChordId::Low, cpu, gpu)),
        ("charge limit", backend.set_battery_charge_limit_80(!current.battery_charge_limit_80)),
        ("set_automation", backend.set_automation(current.automation.clone())),
        ("set_keyboard", backend.set_keyboard(current.keyboard.clone())),
        ("set_usb_off_charging", backend.set_usb_off_charging(UsbOffCharging::Limit30)),
        ("set_lcd_overdrive", backend.set_lcd_overdrive(!current.lcd_overdrive)),
        ("set_boot_sound", backend.set_boot_sound(!current.boot_sound)),
        ("set_theme", backend.set_theme(current.theme)),
        ("reset_gpu_clocks", backend.reset_gpu_clocks()),
        ("release_dgpu_process", backend.release_dgpu_process(1939)),
        ("release_dgpu_process_for", backend.release_dgpu_process_for(1939, 1000)),
        ("report_display", backend.report_display(report)),
    ];
    for (name, result) in results {
        let refused = matches!(result, Err(CoreError::ShuttingDown));
        let never_supported = is_mock && name == "reset_gpu_clocks" && result.is_err();
        assert!(refused || never_supported, "{name}: {result:?}");
    }
    backend.tick();
    let after = (serde_json::to_value(backend.snapshot()).unwrap(), fs::read(config).unwrap());
    assert_eq!(before, after);
}
