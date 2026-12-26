use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::acer::{unsupported, AcerNitroExtension, GenericLaptopExtension, VendorExtension};
use crate::backend::{CoreError, HardwareBackend};
use crate::chord::{ChordId, ChordProfile, DgpuPolicy, FanMode};
use crate::clock::{Clock, ResumeDetector, SystemClock};
use crate::config::{AutomationConfig, KeyboardConfig, PowerChordConfig, ThemeId, UsbOffCharging};
use crate::control::control_id;
use crate::device::{DeviceCapabilities, DeviceInfo};
use crate::cooling::{CoolingController, CoolingInputs};
use crate::display::{is_internal_panel_name, DisplayReport, DisplayReportSlot};
use crate::fan::FanCurve;
use crate::gpu::{enumerate_gpus, GpuDevice, GpuRole};
use crate::nvml::{NvmlApi, NvmlClient, NvmlLoader, NvmlTelemetry};
use crate::sensors::{
    self, GpuPower, SampleScope, SampleStatus, SensorClass, SensorTelemetry, SensorTracker,
};
use crate::telemetry::{
    DgpuPowerState, DgpuProcess, MockWorkload, SimScenarioState, SystemSnapshot, TelemetrySnapshot,
};

mod power;

use power::{
    dgpu_model_label, external_outputs, find_dgpu_audio, on_off, setting_name, PowerRuntime,
};

const NON_RELEASABLE_PROCESS_NAMES: &[&str] = &[
    "kwin_wayland",
    "xorg",
    "xwayland",
    "gnome-shell",
    "hyprland",
    "sway",
    "nvidia-powerd",
    "systemd",
    "powerchordd",
    "powerchord-gui",
];

const LLM_PROCESS_NAMES: &[&str] = &[
    "ollama",
    "ollama_llama_server",
    "llama-server",
    "llama-cli",
    "vllm",
    "koboldcpp",
    "lmstudio",
    "mistralrs",
    "tabby",
];

const LLM_INFERENCE_CHILD_NAMES: &[&str] = &["ollama_llama_server", "llama-server", "llama-cli"];

const GAME_HELPER_NAMES: &[&str] = &["gamemoded", "gamescope"];

const NON_GAME_DGPU_NAMES: &[&str] = &[
    "xorg",
    "xwayland",
    "kwin_wayland",
    "gnome-shell",
    "hyprland",
    "sway",
    "discord",
    "firefox",
    "chromium",
    "brave",
    "chrome",
    "steamwebhelper",
    "powerchordd",
    "powerchord-gui",
    "nvidia-powerd",
    "systemd",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectedWorkload {
    None,
    Gaming,
    LocalLlm,
}

#[derive(Debug, Clone, Copy, Default)]
struct CpuStatTotals {
    total: u64,
    idle: u64,
}

/// Oldest samples (measured before the first read) that may decide a fan speed. A tick takes a few
/// milliseconds, so exceeding this means a suspend or a stall in between.
const MAX_COMMAND_AGE: Duration = Duration::from_secs(2);

fn probe_vendor(sysfs_root: &Path) -> Option<Box<dyn VendorExtension>> {
    AcerNitroExtension::probe(sysfs_root)
        .map(|ext| Box::new(ext) as Box<dyn VendorExtension>)
        .or_else(|| {
            GenericLaptopExtension::probe(sysfs_root)
                .map(|ext| Box::new(ext) as Box<dyn VendorExtension>)
        })
}

/// Paces the search for a fan driver that was not loaded at startup: after 1, 2, 4, ... ticks, at
/// most 30 apart, starting over when the hardware changed. A probe is a handful of `stat` calls.
#[derive(Debug)]
struct ProbeSchedule {
    wait: u32,
    interval: u32,
}

impl ProbeSchedule {
    const MAX_INTERVAL: u32 = 30;

    fn new() -> Self {
        Self {
            wait: 0,
            interval: 1,
        }
    }

    fn due(&mut self, hardware_changed: bool) -> bool {
        if hardware_changed {
            *self = Self::new();
        }
        if self.wait > 0 {
            self.wait -= 1;
            return false;
        }
        self.wait = self.interval - 1;
        self.interval = (self.interval * 2).min(Self::MAX_INTERVAL);
        true
    }
}

/// Standard Linux hardware backend reading/writing sysfs, procfs, and dynamic NVML.
///
/// Works safely in `read_only` mode when unprivileged (`uid != 0`) or explicitly requested.
/// Accepts injectable `sysfs_root` and `proc_root` for deterministic unit testing.
pub struct LinuxStandardBackend {
    sysfs_root: PathBuf,
    proc_root: PathBuf,
    config_path: Option<PathBuf>,
    config: PowerChordConfig,
    read_only: bool,
    enable_nvml: bool,
    device: DeviceInfo,
    capabilities: DeviceCapabilities,
    dgpu_bdf: Option<String>,
    dgpu_audio_bdf: Option<String>,
    dgpu_card_name: Option<String>,
    nvml: Option<Box<dyn NvmlApi>>,
    nvml_loader: NvmlLoader,
    nvml_load_attempted: bool,
    prev_cpu_stat: Option<CpuStatTotals>,
    clock: Box<dyn Clock>,
    resume: ResumeDetector,
    sensor_tracker: SensorTracker,
    gpu_power: GpuPower,
    /// `Clock::boottime` of the last telemetry refresh.
    sampled_at: Duration,
    cooling: CoolingController,
    vendor_probe: ProbeSchedule,
    vendor: Option<Box<dyn VendorExtension>>,
    telemetry: TelemetrySnapshot,
    power: PowerRuntime,
    prev_on_ac: Option<bool>,
    chord_before_battery: Option<ChordId>,
    chord_before_workload: Option<ChordId>,
    detected_workload_kind: DetectedWorkload,
    detected_workload_ticks: u32,
    idle_workload_ticks: u32,
    manual_override: bool,
    last_note: Option<String>,
    display_report: DisplayReportSlot,
    tick_count: u64,
}

impl LinuxStandardBackend {
    /// Creates a backend targeting real `/sys` and `/proc`.
    /// Automatically enforces `read_only = true` if the current process is not root (`uid != 0`).
    pub fn new(config_path: Option<PathBuf>, requested_read_only: bool) -> Self {
        let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000);
        let read_only = requested_read_only || uid != 0;
        Self::with_roots(
            PathBuf::from("/sys"),
            PathBuf::from("/proc"),
            config_path,
            read_only,
            true,
        )
    }

    /// Creates a backend with explicit sysfs/procfs roots (used by fake-tree unit tests).
    pub fn with_roots(
        sysfs_root: PathBuf,
        proc_root: PathBuf,
        config_path: Option<PathBuf>,
        read_only: bool,
        enable_nvml: bool,
    ) -> Self {
        Self::with_roots_and_clock(
            sysfs_root,
            proc_root,
            config_path,
            read_only,
            enable_nvml,
            Box::new(SystemClock),
        )
    }

    /// Like [`with_roots`](Self::with_roots), with an injectable time source.
    pub fn with_roots_and_clock(
        sysfs_root: PathBuf,
        proc_root: PathBuf,
        config_path: Option<PathBuf>,
        read_only: bool,
        enable_nvml: bool,
        clock: Box<dyn Clock>,
    ) -> Self {
        let loader: NvmlLoader =
            Box::new(|| NvmlClient::try_load().map(|c| Box::new(c) as Box<dyn NvmlApi>));
        Self::with_parts(sysfs_root, proc_root, config_path, read_only, enable_nvml, clock, loader)
    }

    pub(crate) fn with_parts(
        sysfs_root: PathBuf,
        proc_root: PathBuf,
        config_path: Option<PathBuf>,
        read_only: bool,
        enable_nvml: bool,
        clock: Box<dyn Clock>,
        nvml_loader: NvmlLoader,
    ) -> Self {
        // Before anything slower: a crashed run may have left manual fan speeds behind.
        let mut vendor = probe_vendor(&sysfs_root);
        let mut cooling = CoolingController::new();
        if let Some(ext) = vendor.as_deref_mut() {
            cooling.start(ext, read_only);
        }

        // Hardware state may fill in a configuration that was never saved, but must not replace
        // a stored preference.
        let has_saved_config = config_path.as_ref().is_some_and(|path| path.exists());
        let config = match &config_path {
            Some(path) => PowerChordConfig::load_from_path(path).unwrap_or_default(),
            None => PowerChordConfig::default(),
        };

        let mut discovery = discover_hardware(&sysfs_root, &proc_root);
        let mut config = config;
        if let Some(ref ext) = vendor {
            ext.augment_capabilities(&mut discovery.capabilities);
            if !has_saved_config {
                ext.sync_initial_config(&mut config);
            }
        }

        let initial_telemetry = TelemetrySnapshot {
            cpu_temp_c: 0.0,
            gpu_temp_c: 0.0,
            cpu_usage_pct: 0.0,
            gpu_usage_pct: 0.0,
            cpu_fan_rpm: 0,
            gpu_fan_rpm: 0,
            cpu_fan_pct: 0,
            gpu_fan_pct: 0,
            dgpu_power_state: DgpuPowerState::D3Cold,
            dgpu_power_w: 0.0,
            dgpu_wake_reasons: Vec::new(),
            dgpu_processes: Vec::new(),
            battery_pct: 0.0,
            battery_power_w: 0.0,
            estimated_hours_remaining: None,
            on_ac_power: true,
            active_refresh_hz: config.active_profile().display_refresh_hz,
            display: None,
            warnings: Vec::new(),
            sensors: None,
        };

        let power = PowerRuntime::new(&sysfs_root, discovery.gpus);
        let mut backend = Self {
            sysfs_root,
            proc_root,
            config_path,
            config,
            read_only,
            enable_nvml,
            device: discovery.device,
            capabilities: discovery.capabilities,
            dgpu_bdf: discovery.dgpu_bdf,
            dgpu_audio_bdf: discovery.dgpu_audio_bdf,
            dgpu_card_name: discovery.dgpu_card_name,
            nvml: None,
            nvml_loader,
            nvml_load_attempted: false,
            prev_cpu_stat: None,
            resume: ResumeDetector::new(clock.as_ref()),
            clock,
            sensor_tracker: SensorTracker::new(),
            gpu_power: GpuPower::Unknown,
            sampled_at: Duration::ZERO,
            cooling,
            vendor_probe: ProbeSchedule::new(),
            vendor,
            telemetry: initial_telemetry,
            power,
            prev_on_ac: None,
            chord_before_battery: None,
            chord_before_workload: None,
            detected_workload_kind: DetectedWorkload::None,
            detected_workload_ticks: 0,
            idle_workload_ticks: 0,
            manual_override: false,
            last_note: None,
            display_report: DisplayReportSlot::default(),
            tick_count: 0,
        };

        backend.prev_cpu_stat = read_cpu_stat(&backend.proc_root);
        backend.refresh_telemetry();
        backend.prev_on_ac = backend.power.external_power();
        backend.init_power();
        // A fan failure is surfaced in the snapshot and retried by the next tick.
        let _ = backend.apply_active_profile();
        backend
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn last_note(&self) -> Option<&str> {
        self.last_note.as_deref()
    }

    fn persist_config(&self) {
        if let Some(path) = &self.config_path {
            let _ = self.config.save_to_path(path);
        }
    }

    /// Opens NVML if the selected GPU is an NVIDIA device that is awake right now.
    fn ensure_nvml(&mut self) -> Option<&dyn NvmlApi> {
        if !self.enable_nvml
            || !self.power.is_nvidia()
            || self.read_dgpu_runtime_status().as_deref() != Some("active")
        {
            return None;
        }
        if !self.nvml_load_attempted {
            self.nvml_load_attempted = true;
            self.nvml = (self.nvml_loader)();
        }
        self.nvml.as_deref()
    }

    /// Drops `NvmlClient` so `/dev/nvidiactl` is closed when RTD3 sleep or on-demand is desired.
    fn release_nvml_if_idle_policy(&mut self) {
        if matches!(
            self.config.active_profile().dgpu_policy,
            DgpuPolicy::Sleep | DgpuPolicy::OnDemand
        ) && self.nvml.is_some()
        {
            self.close_nvml();
        }
    }

    fn read_dgpu_runtime_status(&self) -> Option<String> {
        let bdf = self.dgpu_bdf.as_deref()?;
        let path = self
            .sysfs_root
            .join("bus/pci/devices")
            .join(bdf)
            .join("power/runtime_status");
        read_trimmed(&path)
    }

    fn scan_proc_nvidia_processes(&self) -> Vec<DgpuProcess> {
        let self_pid = std::process::id();
        let Ok(entries) = fs::read_dir(&self.proc_root) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let pid_str = entry.file_name().to_string_lossy().into_owned();
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            let fd_dir = entry.path().join("fd");
            let Ok(fds) = fs::read_dir(fd_dir) else {
                continue;
            };
            let mut uses_nvidia = false;
            for fd in fds.flatten() {
                if let Ok(target) = fs::read_link(fd.path()) {
                    if target.to_string_lossy().starts_with("/dev/nvidia") {
                        uses_nvidia = true;
                        break;
                    }
                }
            }
            if !uses_nvidia {
                continue;
            }
            let name =
                read_trimmed(&entry.path().join("comm")).unwrap_or_else(|| format!("pid-{pid}"));
            let releasable = is_releasable_process(&name);
            found.push(DgpuProcess {
                pid,
                name,
                vram_mb: 0,
                note: if releasable {
                    "Kullanıcı uygulaması (/dev/nvidia*)".to_string()
                } else {
                    "Sistem / masaüstü bileşeni".to_string()
                },
                releasable,
            });
        }
        found
    }

    fn merge_dgpu_processes(&self, nvml_telemetry: Option<&NvmlTelemetry>) -> Vec<DgpuProcess> {
        let self_pid = std::process::id();
        let mut by_pid: BTreeMap<u32, DgpuProcess> = BTreeMap::new();
        for proc_info in self.scan_proc_nvidia_processes() {
            if proc_info.pid != self_pid {
                by_pid.insert(proc_info.pid, proc_info);
            }
        }
        if let Some(tel) = nvml_telemetry {
            for (pid, vram_mb) in &tel.processes {
                if *pid == self_pid {
                    continue;
                }
                if let Some(existing) = by_pid.get_mut(pid) {
                    existing.vram_mb = existing.vram_mb.max(*vram_mb);
                } else {
                    let name = read_trimmed(&self.proc_root.join(pid.to_string()).join("comm"))
                        .unwrap_or_else(|| format!("pid-{pid}"));
                    let releasable = is_releasable_process(&name);
                    by_pid.insert(
                        *pid,
                        DgpuProcess {
                            pid: *pid,
                            name,
                            vram_mb: *vram_mb,
                            note: if releasable {
                                "NVML GPU süreci".to_string()
                            } else {
                                "Sistem / masaüstü bileşeni".to_string()
                            },
                            releasable,
                        },
                    );
                }
            }
        }
        by_pid.into_values().collect()
    }

    /// Applies everything it can. An error means that the fan interface is broken; it is also
    /// surfaced in the snapshot and retried by the next tick.
    fn apply_active_profile(&mut self) -> Result<(), CoreError> {
        let profile = self.config.active_profile().clone();
        self.config.lcd_overdrive = profile.lcd_overdrive;
        self.apply_power_controls(&profile);
        self.apply_brightness(&profile);
        if self.read_only {
            self.last_note = Some(
                "Salt-okunur mod aktif: profil bellekte güncellendi, /sys yazımı yapılmadı"
                    .to_string(),
            );
            return Ok(());
        }
        let fans = self.apply_fan_mode(profile.fan_mode);
        if let Some(ref mut ext) = self.vendor {
            if self.capabilities.has_lcd_overdrive {
                let result = ext.set_lcd_overdrive(profile.lcd_overdrive, self.read_only);
                self.record_vendor_control(
                    control_id::LCD_OVERDRIVE,
                    on_off(profile.lcd_overdrive),
                    &result,
                );
            }
        }
        fans
    }

    /// Looks for a fan driver that was loaded after startup and takes it over.
    fn find_late_vendor(&mut self, hardware_changed: bool) {
        if self.vendor.as_deref().is_some_and(|v| v.has_fan_control())
            || !self.vendor_probe.due(hardware_changed)
        {
            return;
        }
        let Some(mut ext) = probe_vendor(&self.sysfs_root) else {
            return;
        };
        if self.vendor.is_some() && !ext.has_fan_control() {
            return;
        }
        self.cooling.start(ext.as_mut(), self.read_only);
        ext.augment_capabilities(&mut self.capabilities);
        // As at startup: hardware state must not replace a stored preference.
        if !self.config_path.as_ref().is_some_and(|path| path.exists()) {
            ext.sync_initial_config(&mut self.config);
        }
        self.vendor = Some(ext);
        self.refresh_charge_limit();
    }

    fn sample_age(&self) -> Duration {
        self.clock.boottime().saturating_sub(self.sampled_at)
    }

    fn apply_fan_mode(&mut self, mode: FanMode) -> Result<(), CoreError> {
        match self.vendor.as_deref_mut() {
            Some(ext) => self.cooling.request_mode(mode, ext, self.read_only),
            None => Ok(()),
        }
    }

    /// Runs the fan policy on fresh samples. If the system slept or stalled since they were taken,
    /// they are taken again, and if that does not help the firmware gets the fans.
    fn step_cooling(&mut self) {
        if self.vendor.is_none() {
            return;
        }
        if self.sample_age() > MAX_COMMAND_AGE {
            self.cooling.power_event();
            self.refresh_telemetry();
        }
        let too_old = self.sample_age() > MAX_COMMAND_AGE;
        let (Some(ext), Some(samples)) = (self.vendor.as_deref_mut(), &self.telemetry.sensors)
        else {
            return;
        };
        let mut cpu_temp = samples.cpu_temp.clone();
        if too_old && cpu_temp.status == SampleStatus::Valid {
            cpu_temp.status = SampleStatus::Stale;
        }
        let inputs = CoolingInputs {
            cpu_temp: &cpu_temp,
            gpu_temp: &samples.gpu_temp,
            gpu_power: self.gpu_power,
        };
        let profile = self.config.active_profile();
        self.cooling.step(profile, inputs, ext, self.read_only);
        // The driver can be unloaded and loaded again at any time.
        let present = ext.fan_interface_present();
        self.capabilities.has_custom_fan_curve = present;
        self.capabilities.has_independent_fans = present;
    }

    fn sample_sensors(&mut self, nvml_temp: Option<(f32, Duration)>) -> SensorTelemetry {
        let bdf = self.dgpu_bdf.as_deref();
        let mut channels = self.sensor_tracker.sample(
            &self.sysfs_root,
            SampleScope::Control { gpu: bdf },
            self.sampled_at,
        );
        if self.gpu_power == GpuPower::Suspended {
            sensors::mark_gpu_suspended(&mut channels);
        }
        SensorTelemetry {
            cpu_temp: sensors::select_cpu_temp(&channels),
            gpu_temp: sensors::select_gpu_temp(&channels, self.gpu_power, bdf, nvml_temp),
            cpu_fan: sensors::select_fan(&channels, SensorClass::CpuFan),
            gpu_fan: sensors::select_fan(&channels, SensorClass::GpuFan),
            readings: channels.into_iter().map(|c| c.reading).collect(),
            fan_control: Default::default(),
        }
    }

    fn switch_chord_internal(
        &mut self,
        chord: ChordId,
        is_manual: bool,
    ) -> Result<(), CoreError> {
        self.config.active_chord = chord;
        self.cooling.reset_curves();
        if is_manual && self.detected_workload_kind != DetectedWorkload::None {
            self.manual_override = true;
        }
        self.persist_config();
        let applied = self.apply_active_profile();
        self.refresh_telemetry();
        applied
    }

    fn detect_active_workload(&self) -> DetectedWorkload {
        let proc_names = scan_proc_comm_names(&self.proc_root);

        // 1. LLM check (VRAM-guarded so idle `ollama serve` does NOT trigger `MaxLlm`).
        let llm_present = proc_names
            .iter()
            .any(|n| LLM_PROCESS_NAMES.iter().any(|p| n == *p || n.starts_with(p)));
        if llm_present {
            let inference_child = proc_names
                .iter()
                .any(|n| LLM_INFERENCE_CHILD_NAMES.iter().any(|p| n == *p || n.starts_with(p)));
            let llm_vram_active = self.telemetry.dgpu_processes.iter().any(|p| {
                let lower = p.name.to_ascii_lowercase();
                LLM_PROCESS_NAMES
                    .iter()
                    .any(|m| lower == *m || lower.starts_with(m))
                    && p.vram_mb >= 256
            });
            if llm_vram_active || inference_child || self.telemetry.cpu_usage_pct >= 45.0 {
                return DetectedWorkload::LocalLlm;
            }
        }

        // 2. Gaming check (when LLM is not active).
        let game_helper = proc_names
            .iter()
            .any(|n| GAME_HELPER_NAMES.iter().any(|g| n == *g || n.starts_with(g)));
        let heavy_3d_app = self.telemetry.dgpu_processes.iter().any(|p| {
            let lower = p.name.to_ascii_lowercase();
            let ignored = NON_GAME_DGPU_NAMES
                .iter()
                .any(|b| lower == *b || lower.starts_with(b));
            !ignored && p.vram_mb >= 512
        });
        if game_helper || heavy_3d_app {
            return DetectedWorkload::Gaming;
        }

        DetectedWorkload::None
    }

    fn run_automation(&mut self) {
        let auto = self.config.automation.clone();
        let on_ac = self.telemetry.on_ac_power;

        // AC <-> Battery transition with remembered chord. Missing AC data is not a transition.
        let known_ac = self.power.external_power();
        if let (Some(prev_ac), Some(on_ac)) = (self.prev_on_ac, known_ac) {
            if prev_ac && !on_ac && auto.auto_low_on_battery {
                if self.config.active_chord != ChordId::Low {
                    self.chord_before_battery = Some(self.config.active_chord);
                }
                let _ = self.switch_chord_internal(ChordId::Low, false);
            } else if !prev_ac && on_ac && auto.auto_low_on_battery {
                if self.config.active_chord == ChordId::Low {
                    let restore = self.chord_before_battery.take().unwrap_or(ChordId::Medium);
                    let _ = self.switch_chord_internal(restore, false);
                } else {
                    self.chord_before_battery = None;
                }
            }
        }
        self.prev_on_ac = known_ac.or(self.prev_on_ac);

        // Workload detection with 2-tick enter / 8-tick exit hysteresis & manual override respect.
        let detected = self.detect_active_workload();
        match detected {
            DetectedWorkload::None => {
                self.detected_workload_ticks = 0;
                if self.detected_workload_kind != DetectedWorkload::None {
                    self.idle_workload_ticks += 1;
                    if self.idle_workload_ticks >= 8 {
                        let base = self.chord_before_workload.take();
                        self.detected_workload_kind = DetectedWorkload::None;
                        self.idle_workload_ticks = 0;
                        let was_manual = self.manual_override;
                        self.manual_override = false;
                        if !was_manual {
                            let target = if !on_ac && auto.auto_low_on_battery {
                                ChordId::Low
                            } else {
                                base.unwrap_or(ChordId::Medium)
                            };
                            if self.config.active_chord != target {
                                let _ = self.switch_chord_internal(target, false);
                            }
                        }
                    }
                }
            }
            kind => {
                self.idle_workload_ticks = 0;
                let enabled = match kind {
                    DetectedWorkload::LocalLlm => auto.auto_max_llm_on_llm,
                    DetectedWorkload::Gaming => auto.auto_max_on_gaming,
                    DetectedWorkload::None => false,
                };
                if !enabled {
                    return;
                }
                if self.detected_workload_kind != kind {
                    self.detected_workload_ticks += 1;
                    if self.detected_workload_ticks >= 2 {
                        let target_chord = match kind {
                            DetectedWorkload::LocalLlm => ChordId::MaxLlm,
                            DetectedWorkload::Gaming => ChordId::Max,
                            DetectedWorkload::None => self.config.active_chord,
                        };
                        if self.detected_workload_kind == DetectedWorkload::None {
                            self.chord_before_workload = Some(self.config.active_chord);
                        }
                        self.detected_workload_kind = kind;
                        self.detected_workload_ticks = 0;
                        if !self.manual_override && self.config.active_chord != target_chord {
                            let _ = self.switch_chord_internal(target_chord, false);
                        }
                    }
                }
            }
        }
    }

    fn refresh_telemetry(&mut self) {
        // Taken before the first read, so that a slow read counts towards the age.
        self.sampled_at = self.clock.boottime();
        let current_cpu = read_cpu_stat(&self.proc_root);
        let cpu_usage_pct = match (self.prev_cpu_stat, current_cpu) {
            (Some(prev), Some(curr)) => {
                let d_total = curr.total.saturating_sub(prev.total);
                let d_idle = curr.idle.saturating_sub(prev.idle);
                if d_total > 0 {
                    (((d_total.saturating_sub(d_idle)) as f32 / d_total as f32) * 100.0)
                        .clamp(0.0, 100.0)
                } else {
                    self.telemetry.cpu_usage_pct
                }
            }
            _ => 0.0,
        };
        if current_cpu.is_some() {
            self.prev_cpu_stat = current_cpu;
        }

        self.refresh_battery();
        self.refresh_gpu_facts();

        let connected_outputs = self.connected_dgpu_outputs(false);
        let mut dgpu_wake_reasons = Vec::new();
        let mut warnings = Vec::new();

        for output in &connected_outputs {
            dgpu_wake_reasons.push(format!("{output} çıkışı doğrudan dGPU hattına bağlı"));
            if self.config.active_chord == ChordId::Low {
                warnings.push(format!(
                    "{output} takılı olduğu için {} uyuyamaz (D3cold engellendi).",
                    self.device.dgpu_model
                ));
            } else {
                warnings.push(format!("{output} bağlantısı dGPU çıkışını aktif tutuyor."));
            }
        }

        for panel in self.connected_dgpu_outputs(true) {
            dgpu_wake_reasons.push(format!(
                "{panel} dahili paneli ekran anahtarı (mux) ile dGPU'ya bağlı"
            ));
        }

        // GOLDEN RULE: Check runtime_status FIRST. Never call NVML when suspended!
        let runtime_status = self.read_dgpu_runtime_status();
        self.gpu_power = match self.dgpu_bdf.as_deref() {
            Some(bdf) => GpuPower::from_runtime_status(
                runtime_status.as_deref(),
                self.sysfs_root.join("bus/pci/devices").join(bdf).exists(),
            ),
            None => GpuPower::Absent,
        };
        let (dgpu_power_state, gpu_temp_c, gpu_usage_pct, dgpu_power_w, dgpu_processes) =
            match runtime_status.as_deref() {
                Some("active") => {
                    let nvml_tel = self.poll_gpu_telemetry();
                    if let Some(ref tel) = nvml_tel {
                        if let Some(ref name) = tel.name {
                            self.device.dgpu_model = name.clone();
                        }
                    }
                    let processes = self.merge_dgpu_processes(nvml_tel.as_ref());
                    self.remember_dgpu_processes(&processes);
                    for proc_info in &processes {
                        dgpu_wake_reasons.push(format!(
                            "{} (PID {}, {} MB VRAM) dGPU'yu açık tutuyor",
                            proc_info.name, proc_info.pid, proc_info.vram_mb
                        ));
                    }
                    let (t, u, w) = match nvml_tel {
                        Some(tel) => (
                            tel.temp_c,
                            tel.gpu_usage_pct.unwrap_or(0.0),
                            tel.power_w.unwrap_or(0.0),
                        ),
                        None => (None, 0.0, 0.0),
                    };
                    self.observe_gpu_power();
                    self.release_nvml_if_idle_policy();
                    (DgpuPowerState::D0Active, t, u, w, processes)
                }
                // "suspended", missing PCI device (removed), or no dGPU -> D3Cold, ZERO NVML calls.
                _ => {
                    self.close_nvml();
                    self.reconcile_gpu_power();
                    (DgpuPowerState::D3Cold, None, 0.0, 0.0, Vec::new())
                }
            };

        let gpu_temp_age = self.gpu_telemetry_age();
        let samples = self.sample_sensors(gpu_temp_c.map(|t| (t, gpu_temp_age)));
        let legacy = |sample: &sensors::SensorSample| sample.valid_value().unwrap_or(0.0);
        // The legacy field has no status. Between two looks at an idle GPU it keeps the last value.
        let gpu_temp_legacy = match samples.gpu_temp.valid_value() {
            Some(temp) => temp,
            None => gpu_temp_c.unwrap_or(0.0),
        };

        warnings.extend(self.control_warnings());
        if self.read_only {
            warnings.push(
                "Salt-okunur kullanıcı modu: gerçek donanım sensörleri okunuyor, yazma işlemleri devre dışı."
                    .to_string(),
            );
        }

        let battery = self.battery();
        // The legacy flag has no "unknown": keep the last known value instead of implying AC loss.
        let on_ac_power = battery.external_power.unwrap_or(self.telemetry.on_ac_power);
        self.telemetry = TelemetrySnapshot {
            cpu_temp_c: (legacy(&samples.cpu_temp) * 10.0).round() / 10.0,
            gpu_temp_c: (gpu_temp_legacy * 10.0).round() / 10.0,
            cpu_usage_pct: (cpu_usage_pct * 10.0).round() / 10.0,
            gpu_usage_pct: (gpu_usage_pct * 10.0).round() / 10.0,
            cpu_fan_rpm: legacy(&samples.cpu_fan) as u16,
            gpu_fan_rpm: legacy(&samples.gpu_fan) as u16,
            cpu_fan_pct: samples.cpu_fan.percent.unwrap_or(0),
            gpu_fan_pct: samples.gpu_fan.percent.unwrap_or(0),
            dgpu_power_state,
            dgpu_power_w: (dgpu_power_w * 10.0).round() / 10.0,
            dgpu_wake_reasons,
            dgpu_processes,
            battery_pct: (battery.pct.unwrap_or(0.0) * 10.0).round() / 10.0,
            battery_power_w: (battery.power_w.unwrap_or(0.0).abs() * 10.0).round() / 10.0,
            estimated_hours_remaining: battery
                .hours_remaining
                .map(|h| (h * 10.0).round() / 10.0),
            on_ac_power,
            active_refresh_hz: self.config.active_profile().display_refresh_hz,
            display: None, // filled in by `snapshot`
            warnings,
            sensors: Some(samples),
        };
    }
}

struct DiscoveredHardware {
    device: DeviceInfo,
    capabilities: DeviceCapabilities,
    dgpu_bdf: Option<String>,
    dgpu_audio_bdf: Option<String>,
    dgpu_card_name: Option<String>,
    gpus: Vec<GpuDevice>,
}

fn discover_hardware(sysfs_root: &Path, proc_root: &Path) -> DiscoveredHardware {
    let vendor = read_trimmed(&sysfs_root.join("class/dmi/id/sys_vendor"))
        .unwrap_or_else(|| "Linux".to_string());
    let model = read_trimmed(&sysfs_root.join("class/dmi/id/product_name"))
        .unwrap_or_else(|| "Laptop".to_string());
    let cpu_model =
        read_cpu_model(proc_root).unwrap_or_else(|| "Unknown CPU".to_string());

    let gpus = enumerate_gpus(sysfs_root);
    let igpu_model = gpus
        .iter()
        .find(|g| g.role == GpuRole::Integrated)
        .map_or("Entegre Grafik", GpuDevice::model_label)
        .to_string();
    let dgpu = gpus.iter().find(|g| g.selected);
    let dgpu_bdf = dgpu.map(|g| g.bdf.clone());
    let dgpu_card_name = dgpu.and_then(|g| g.card.clone());
    let dgpu_model = dgpu_model_label(dgpu);
    let dgpu_audio_bdf = find_dgpu_audio(sysfs_root, dgpu_bdf.as_deref());
    let dgpu_wired_outputs = external_outputs(dgpu);

    let mut has_internal_panel = false;
    if let Ok(entries) = fs::read_dir(sysfs_root.join("class/drm")) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if let Some((_, conn)) = fname.split_once('-') {
                if is_internal_panel_name(conn) {
                    has_internal_panel = true;
                }
            }
        }
    }

    let has_dgpu = dgpu_bdf.is_some();

    DiscoveredHardware {
        device: DeviceInfo {
            vendor,
            model,
            cpu_model,
            igpu_model,
            dgpu_model,
            // Unknown until the device itself has been asked.
            dgpu_min_tgp_w: 0,
            dgpu_max_tgp_w: 0,
            battery_design_wh: 0.0,
        },
        capabilities: DeviceCapabilities {
            has_dgpu,
            has_dgpu_tgp_control: false,
            dgpu_wired_outputs,
            // Phase 3 Acer WMI unlocks hardware fan curves, battery limit, RGB, USB charging, overdrive & boot sound.
            has_independent_fans: false,
            has_custom_fan_curve: false,
            has_battery_charge_limit: false,
            has_four_zone_rgb: false,
            has_usb_off_charging: false,
            has_lcd_overdrive: false,
            has_boot_sound: false,
            has_display_hz_control: has_internal_panel,
        },
        dgpu_bdf,
        dgpu_audio_bdf,
        dgpu_card_name,
        gpus,
    }
}

fn scan_proc_comm_names(proc_root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let pid_str = entry.file_name().to_string_lossy().into_owned();
        if pid_str.parse::<u32>().is_err() {
            continue;
        }
        if let Some(comm) = read_trimmed(&entry.path().join("comm")) {
            names.push(comm.to_ascii_lowercase());
        }
    }
    names
}

fn is_releasable_process(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    !NON_RELEASABLE_PROCESS_NAMES
        .iter()
        .any(|blocked| lower == *blocked || lower.starts_with(blocked))
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_cpu_model(proc_root: &Path) -> Option<String> {
    let content = fs::read_to_string(proc_root.join("cpuinfo")).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            if let Some((_, val)) = rest.split_once(':') {
                return Some(val.trim().to_string());
            }
        }
    }
    None
}

fn read_cpu_stat(proc_root: &Path) -> Option<CpuStatTotals> {
    let content = fs::read_to_string(proc_root.join("stat")).ok()?;
    let line = content.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if fields.len() < 4 {
        return None;
    }
    let total: u64 = fields.iter().sum();
    let idle = fields[3].saturating_add(fields.get(4).copied().unwrap_or(0));
    Some(CpuStatTotals { total, idle })
}

impl HardwareBackend for LinuxStandardBackend {
    fn device_info(&self) -> &DeviceInfo {
        &self.device
    }

    fn capabilities(&self) -> &DeviceCapabilities {
        &self.capabilities
    }

    fn snapshot(&self) -> SystemSnapshot {
        let requested_hz = self.config.active_profile().display_refresh_hz;
        let mut telemetry = self.telemetry.clone();
        telemetry.active_refresh_hz = requested_hz;
        telemetry.display = Some(self.display_report.telemetry(requested_hz, Instant::now()));
        if let Some(samples) = &mut telemetry.sensors {
            samples.age_by(self.sample_age());
            samples.fan_control = self.cooling.status(
                self.config.active_profile().fan_mode,
                self.vendor.as_deref(),
                self.read_only,
            );
        }
        // First, because clients may show only one warning.
        telemetry.warnings.splice(0..0, self.cooling.warnings());
        SystemSnapshot {
            device: self.device.clone(),
            capabilities: self.capabilities.clone(),
            config: self.config.clone(),
            active_chord: self.config.active_chord,
            telemetry,
            sim: SimScenarioState {
                hdmi_connected: !self.connected_dgpu_outputs(false).is_empty(),
                discord_gpu_hog: false,
                on_ac_power: self.telemetry.on_ac_power,
                workload: MockWorkload::Idle,
            },
            backend_name: "LinuxStandardBackend".to_string(),
            is_mock: false,
            read_only: self.read_only,
            tick_count: self.tick_count,
            controls: self.control_report(),
        }
    }

    fn tick(&mut self) {
        self.tick_count += 1;
        let resumed = self.resume.poll(self.clock.as_ref());
        self.refresh_telemetry();
        let hardware_changed = self.sensor_tracker.take_device_change();
        self.find_late_vendor(resumed || hardware_changed);
        // The driver swaps in its saved fan speeds on AC changes, and firmware may reset them
        // during suspend.
        if resumed || self.prev_on_ac.is_some_and(|ac| ac != self.telemetry.on_ac_power) {
            self.cooling.power_event();
        }
        self.run_automation();
        self.revalidate_controls(resumed);
        // Last, so that the fan setting survives platform profile and driver side effects.
        self.step_cooling();
    }

    fn shutdown(&mut self) -> Result<(), CoreError> {
        let fans = match self.vendor.as_deref_mut() {
            Some(ext) => self.cooling.shutdown(ext, self.read_only),
            None => Ok(()),
        };
        self.restore_gpu_power();
        fans
    }

    fn set_chord(&mut self, chord: ChordId) -> Result<(), CoreError> {
        self.switch_chord_internal(chord, true)
    }

    fn set_fan_mode(&mut self, mode: FanMode) -> Result<(), CoreError> {
        self.config.active_profile_mut().fan_mode = mode;
        self.persist_config();
        self.apply_fan_mode(mode)
    }

    fn set_dgpu_tgp_limit(&mut self, watts: u16) -> Result<(), CoreError> {
        self.request_gpu_power(watts)
    }

    fn update_chord_profile(&mut self, mut profile: ChordProfile) -> Result<(), CoreError> {
        self.validate_profile_update(&mut profile)?;
        profile.cpu_fan_curve.normalize();
        profile.gpu_fan_curve.normalize();
        let id = profile.id;
        self.config.profiles.insert(id, profile);
        self.persist_config();
        let applied = if id == self.config.active_chord {
            self.apply_active_profile()
        } else {
            Ok(())
        };
        self.refresh_telemetry();
        applied
    }

    fn set_fan_curves(
        &mut self,
        chord: ChordId,
        cpu_curve: FanCurve,
        gpu_curve: FanCurve,
    ) -> Result<(), CoreError> {
        let profile = self.config.profile_mut(chord);
        profile.cpu_fan_curve = cpu_curve.normalized();
        profile.gpu_fan_curve = gpu_curve.normalized();
        profile.fan_mode = FanMode::Custom;
        self.persist_config();
        Ok(())
    }

    fn set_battery_charge_limit_80(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.request_charge_limit(enabled)
    }

    fn set_automation(&mut self, automation: AutomationConfig) -> Result<(), CoreError> {
        self.config.automation = automation;
        self.persist_config();
        Ok(())
    }

    fn set_keyboard(&mut self, keyboard: KeyboardConfig) -> Result<(), CoreError> {
        let mut kb = keyboard;
        kb.brightness = kb.brightness.min(100);
        let ext = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = ext.set_keyboard(&kb, self.read_only);
        self.record_vendor_control(control_id::KEYBOARD, &setting_name(&kb.effect), &result);
        result?;
        self.config.keyboard = kb;
        self.persist_config();
        Ok(())
    }

    fn set_usb_off_charging(&mut self, mode: UsbOffCharging) -> Result<(), CoreError> {
        let ext = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = ext.set_usb_off_charging(mode, self.read_only);
        self.record_vendor_control(control_id::USB_OFF_CHARGING, &setting_name(&mode), &result);
        result?;
        self.config.usb_off_charging = mode;
        self.persist_config();
        Ok(())
    }

    fn set_lcd_overdrive(&mut self, enabled: bool) -> Result<(), CoreError> {
        let ext = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = ext.set_lcd_overdrive(enabled, self.read_only);
        self.record_vendor_control(control_id::LCD_OVERDRIVE, on_off(enabled), &result);
        result?;
        self.config.lcd_overdrive = enabled;
        self.config.active_profile_mut().lcd_overdrive = enabled;
        self.persist_config();
        Ok(())
    }

    fn set_boot_sound(&mut self, enabled: bool) -> Result<(), CoreError> {
        let ext = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = ext.set_boot_sound(enabled, self.read_only);
        self.record_vendor_control(control_id::BOOT_SOUND, on_off(enabled), &result);
        result?;
        self.config.boot_sound = enabled;
        self.persist_config();
        Ok(())
    }

    fn set_theme(&mut self, theme: ThemeId) -> Result<(), CoreError> {
        self.config.theme = theme;
        self.persist_config();
        Ok(())
    }

    fn reset_gpu_clocks(&mut self) -> Result<(), CoreError> {
        self.reset_gpu_clock_lock()
    }

    fn release_dgpu_process(&mut self, pid: u32) -> Result<(), CoreError> {
        let proc_info = self
            .telemetry
            .dgpu_processes
            .iter()
            .find(|p| p.pid == pid)
            .cloned()
            .ok_or(CoreError::ProcessNotFound(pid))?;

        if !proc_info.releasable {
            return Err(CoreError::InvalidParameter(format!(
                "{} (PID {pid}) sistem süreci olduğu için sonlandırılamaz",
                proc_info.name
            )));
        }

        if self.read_only {
            return Err(CoreError::InvalidParameter(
                "Salt-okunur modda süreç sonlandırma devre dışı".to_string(),
            ));
        }

        self.terminate_dgpu_process(pid)?;
        self.refresh_telemetry();
        Ok(())
    }

    fn report_display(&mut self, report: DisplayReport) -> Result<(), CoreError> {
        self.display_report.store(report, Instant::now())
    }

    fn set_sim_hdmi(&mut self, _connected: bool) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "Simülasyon komutları yalnızca mock backend üzerinde çalışır".to_string(),
        ))
    }

    fn set_sim_discord_hog(&mut self, _enabled: bool) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "Simülasyon komutları yalnızca mock backend üzerinde çalışır".to_string(),
        ))
    }

    fn set_sim_ac_power(&mut self, _on_ac: bool) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "Simülasyon komutları yalnızca mock backend üzerinde çalışır".to_string(),
        ))
    }

    fn set_sim_workload(&mut self, _workload: MockWorkload) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "Simülasyon komutları yalnızca mock backend üzerinde çalışır".to_string(),
        ))
    }
}

impl Drop for LinuxStandardBackend {
    fn drop(&mut self) {
        // Backstop for exits that skip an explicit shutdown, such as a startup error.
        if !self.cooling.is_shut_down() {
            let _ = self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_roots(label: &str) -> (PathBuf, PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("powerchord-linux-{label}-{nanos}"));
        let sysfs = base.join("sys");
        let procfs = base.join("proc");
        fs::create_dir_all(&sysfs).unwrap();
        fs::create_dir_all(&procfs).unwrap();
        (base, sysfs, procfs)
    }

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn generic_battery_limits_follow_sysfs_and_respect_read_only() {
        for (attr, on, off) in [
            ("class/power_supply/BAT1/charge_control_end_threshold", "80", "100"),
            ("bus/platform/drivers/ideapad_acpi/VPC2004:00/conservation_mode", "1", "0"),
        ] {
            let (base, sysfs, procfs) = make_temp_roots("battery-limit");
            let path = sysfs.join(attr);
            write_file(&path, on);
            write_file(&sysfs.join("class/power_supply/BAT1/charge_behaviour"), "[auto]");
            let mut backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, true, false);
            assert!(backend.capabilities.has_battery_charge_limit);
            assert!(backend.config.battery_charge_limit_80);
            backend.set_battery_charge_limit_80(false).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), on);
            backend.read_only = false;
            backend.set_battery_charge_limit_80(false).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), off);
            backend.set_battery_charge_limit_80(true).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), on);
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn amd_pstate_epp_writes_governor_before_epp_and_handles_boost() {
        let (base, sysfs, procfs) = make_temp_roots("epp");
        let cpu0 = sysfs.join("devices/system/cpu/cpu0/cpufreq");
        write_file(&cpu0.join("scaling_governor"), "performance\n");
        write_file(&cpu0.join("scaling_available_governors"), "performance powersave\n");
        write_file(&cpu0.join("energy_performance_preference"), "performance\n");
        write_file(
            &cpu0.join("energy_performance_available_preferences"),
            "default performance balance_performance balance_power power\n",
        );
        write_file(&sysfs.join("devices/system/cpu/cpufreq/boost"), "1\n");
        write_file(&sysfs.join("devices/system/cpu/intel_pstate/no_turbo"), "0\n");
        write_file(
            &sysfs.join("firmware/acpi/platform_profile_choices"),
            "low-power balanced performance\n",
        );
        write_file(&sysfs.join("firmware/acpi/platform_profile"), "balanced\n");

        let mut backend = LinuxStandardBackend::with_roots(sysfs.clone(), procfs, None, false, false);
        backend.set_chord(ChordId::Low).unwrap();

        assert_eq!(read_trimmed(&cpu0.join("scaling_governor")).as_deref(), Some("powersave"));
        assert_eq!(
            read_trimmed(&cpu0.join("energy_performance_preference")).as_deref(),
            Some("power")
        );
        // AMD boost off -> 0; Intel no_turbo inverted -> 1.
        assert_eq!(
            read_trimmed(&sysfs.join("devices/system/cpu/cpufreq/boost")).as_deref(),
            Some("0")
        );
        assert_eq!(
            read_trimmed(&sysfs.join("devices/system/cpu/intel_pstate/no_turbo")).as_deref(),
            Some("1")
        );
        assert_eq!(
            read_trimmed(&sysfs.join("firmware/acpi/platform_profile")).as_deref(),
            Some("low-power")
        );

        backend.set_chord(ChordId::Max).unwrap();
        assert_eq!(
            read_trimmed(&cpu0.join("scaling_governor")).as_deref(),
            Some("performance")
        );
        assert_eq!(
            read_trimmed(&cpu0.join("energy_performance_preference")).as_deref(),
            Some("performance")
        );
        assert_eq!(
            read_trimmed(&sysfs.join("devices/system/cpu/cpufreq/boost")).as_deref(),
            Some("1")
        );
        assert_eq!(
            read_trimmed(&sysfs.join("devices/system/cpu/intel_pstate/no_turbo")).as_deref(),
            Some("0")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn battery_skips_headset_and_computes_watts_from_current_and_voltage() {
        let (base, sysfs, procfs) = make_temp_roots("batt");
        let ps = sysfs.join("class/power_supply");

        // Wireless headset battery (must be skipped!)
        let headset = ps.join("steelseries_headset_battery_0003:1038:22A1.0002");
        write_file(&headset.join("type"), "Battery\n");
        write_file(&headset.join("scope"), "Device\n");
        write_file(&headset.join("capacity"), "56\n");
        write_file(&headset.join("status"), "Discharging\n");

        // System AC offline
        let ac = ps.join("ACAD");
        write_file(&ac.join("type"), "Mains\n");
        write_file(&ac.join("online"), "0\n");

        // System BAT1 with current_now/charge_now/voltage_now (no power_now/energy_now)
        let bat = ps.join("BAT1");
        write_file(&bat.join("type"), "Battery\n");
        write_file(&bat.join("capacity"), "80\n");
        write_file(&bat.join("status"), "Discharging\n");
        write_file(&bat.join("voltage_now"), "15000000\n"); // 15V
        write_file(&bat.join("current_now"), "1000000\n"); // 1A -> 15W
        write_file(&bat.join("charge_now"), "4000000\n"); // 4Ah -> 60Wh
        write_file(&bat.join("charge_full_design"), "6000000\n"); // 6Ah * 15V -> 90Wh

        let backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, true, false);
        let snap = backend.snapshot();
        assert_eq!(snap.telemetry.battery_pct, 80.0);
        assert!(!snap.telemetry.on_ac_power);
        assert!((snap.telemetry.battery_power_w - 15.0).abs() < 0.05);
        assert!((snap.telemetry.estimated_hours_remaining.unwrap() - 4.0).abs() < 0.05);
        assert!((snap.device.battery_design_wh - 90.0).abs() < 0.1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_hdmi_connected_and_keeps_suspended_dgpu_d3cold_without_nvml() {
        let (base, sysfs, procfs) = make_temp_roots("dgpu");
        let dgpu_pci = sysfs.join("bus/pci/devices/0000:01:00.0");
        write_file(&dgpu_pci.join("vendor"), "0x10de\n");
        write_file(&dgpu_pci.join("power/runtime_status"), "suspended\n");
        write_file(&dgpu_pci.join("power/control"), "auto\n");

        let card2 = sysfs.join("class/drm/card2");
        fs::create_dir_all(&card2).unwrap();
        symlink(&dgpu_pci, card2.join("device")).unwrap();

        let hdmi = sysfs.join("class/drm/card2-HDMI-A-2");
        write_file(&hdmi.join("status"), "connected\n");

        // HWMON k10temp sensor
        write_file(&sysfs.join("class/hwmon/hwmon6/name"), "k10temp\n");
        write_file(&sysfs.join("class/hwmon/hwmon6/temp1_input"), "48500\n");

        let mut backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, true, true);
        backend.set_chord(ChordId::Low).unwrap();
        let snap = backend.snapshot();

        assert!(snap.capabilities.dgpu_wired_outputs.contains(&"HDMI-A-2".to_string()));
        assert_eq!(snap.telemetry.dgpu_power_state, DgpuPowerState::D3Cold);
        assert_eq!(snap.telemetry.dgpu_power_w, 0.0);
        assert_eq!(snap.telemetry.cpu_temp_c, 48.5);
        assert!(backend.nvml.is_none(), "NVML must NEVER be loaded when runtime_status is suspended");
        assert!(snap
            .telemetry
            .warnings
            .iter()
            .any(|w| w.contains("HDMI-A-2")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn excludes_self_pid_from_dgpu_process_scan() {
        let (base, sysfs, procfs) = make_temp_roots("selfpid");
        let self_pid = std::process::id();
        let self_fd_dir = procfs.join(self_pid.to_string()).join("fd");
        fs::create_dir_all(&self_fd_dir).unwrap();
        symlink("/dev/nvidiactl", self_fd_dir.join("3")).unwrap();
        write_file(&procfs.join(self_pid.to_string()).join("comm"), "powerchordd\n");

        let other_fd_dir = procfs.join("42424").join("fd");
        fs::create_dir_all(&other_fd_dir).unwrap();
        symlink("/dev/nvidia0", other_fd_dir.join("4")).unwrap();
        write_file(&procfs.join("42424").join("comm"), "blender\n");

        let backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, true, false);
        let procs = backend.scan_proc_nvidia_processes();
        assert!(!procs.iter().any(|p| p.pid == self_pid));
        assert!(procs.iter().any(|p| p.pid == 42424 && p.releasable));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn switching_from_max_llm_to_low_resets_fan_to_auto_and_disables_overdrive() {
        let (base, sysfs, procfs) = make_temp_roots("fan-reset");
        let sense = sysfs.join("devices/platform/acer-wmi/nitro_sense");
        write_file(&sense.join("fan_speed"), "0,0");
        write_file(&sense.join("lcd_override"), "1");
        write_file(&sense.join("battery_limiter"), "1");
        write_file(&sysfs.join("class/hwmon/hwmon1/name"), "k10temp\n");
        write_file(&sysfs.join("class/hwmon/hwmon1/temp1_input"), "62000\n");

        let mut backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, false, false);
        backend.set_chord(ChordId::MaxLlm).unwrap();
        backend.tick();
        assert_ne!(read_trimmed(&sense.join("fan_speed")).as_deref(), Some("0,0"));

        backend.set_chord(ChordId::Low).unwrap();
        assert_eq!(read_trimmed(&sense.join("fan_speed")).as_deref(), Some("0,0"));
        assert_eq!(read_trimmed(&sense.join("lcd_override")).as_deref(), Some("0"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backlight_conversion_and_write_works_for_amdgpu_bl1() {
        use crate::platform::pct_to_raw_backlight;
        assert_eq!(pct_to_raw_backlight(5, 65535), 3277);
        assert_eq!(pct_to_raw_backlight(50, 65535), 32768);
        assert_eq!(pct_to_raw_backlight(100, 65535), 65535);
        assert_eq!(pct_to_raw_backlight(0, 65535), 3277); // clamped to 5%

        let (base, sysfs, procfs) = make_temp_roots("backlight");
        let bl = sysfs.join("class/backlight/amdgpu_bl1");
        write_file(&bl.join("max_brightness"), "65535\n");
        write_file(&bl.join("brightness"), "19661\n");

        let mut backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, false, false);
        backend.config.active_profile_mut().brightness_pct = Some(50);
        backend.apply_active_profile().unwrap();
        assert_eq!(read_trimmed(&bl.join("brightness")).as_deref(), Some("32768"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn automation_ac_battery_memory_and_vram_guarded_llm_hysteresis() {
        let (base, sysfs, procfs) = make_temp_roots("auto");
        let ac = sysfs.join("class/power_supply/ACAD");
        write_file(&ac.join("type"), "Mains\n");
        write_file(&ac.join("online"), "1\n");

        let mut backend = LinuxStandardBackend::with_roots(sysfs.clone(), procfs.clone(), None, true, false);
        backend.set_chord(ChordId::Medium).unwrap();

        // Unplug AC -> switch to Low and remember Medium.
        write_file(&ac.join("online"), "0\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);

        // Re-plug AC -> restore Medium.
        write_file(&ac.join("online"), "1\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);

        // Idle `ollama serve` with NO inference child and low CPU must NOT trigger MaxLlm.
        let ollama_dir = procfs.join("5001");
        write_file(&ollama_dir.join("comm"), "ollama\n");
        for _ in 0..4 {
            backend.tick();
        }
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);

        // Spawn `ollama_llama_server` inference child -> triggers MaxLlm after 2 ticks.
        let inf_dir = procfs.join("5002");
        write_file(&inf_dir.join("comm"), "ollama_llama_server\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::MaxLlm);

        // Manual override during active workload is respected.
        backend.set_chord(ChordId::Medium).unwrap();
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);

        // Remove inference child; after 8 idle ticks override clears cleanly.
        let _ = fs::remove_dir_all(&inf_dir);
        for _ in 0..8 {
            backend.tick();
        }
        assert_eq!(backend.detected_workload_kind, DetectedWorkload::None);
        assert!(!backend.manual_override);

        let _ = fs::remove_dir_all(&base);
    }
}
