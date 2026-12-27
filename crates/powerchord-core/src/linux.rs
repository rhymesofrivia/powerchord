use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::acer::{
    unsupported, unsupported_keyboard, AcerNitroExtension, GenericLaptopExtension, VendorExtension,
};
use crate::automation::{ActiveRules, Rule};
use crate::backend::{CoreError, HardwareBackend};
use crate::chord::{ChordId, ChordProfile, DgpuPolicy, FanMode};
use crate::clock::{Clock, ResumeDetector, SystemClock};
use crate::config::{AutomationConfig, KeyboardConfig, PowerChordConfig, ThemeId, UsbOffCharging};
use crate::control::control_id;
use crate::device::{DeviceCapabilities, DeviceInfo};
use crate::cooling::{CoolingController, CoolingInputs, RequestOrigin};
use crate::display::{DisplayReport, DisplayReportSlot};
use crate::fan::FanCurve;
use crate::gpu::{enumerate_gpus, GpuDevice, GpuRole};
use crate::nvml::{NvmlApi, NvmlClient, NvmlLoader, NvmlTelemetry};
use crate::process::effective_uid;
use crate::sensors::{
    self, GpuPower, SampleScope, SampleStatus, SensorClass, SensorSample, SensorTelemetry,
    SensorTracker,
};
use crate::telemetry::{
    DgpuPowerState, DgpuProcess, MockWorkload, SimScenarioState, SystemSnapshot, TelemetrySnapshot,
};

mod fan_guard;
mod power;

use fan_guard::FanGuard;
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

impl DetectedWorkload {
    fn rule(self) -> Option<Rule> {
        match self {
            Self::None => None,
            Self::Gaming => Some(Rule::Gaming),
            Self::LocalLlm => Some(Rule::LocalLlm),
        }
    }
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
    prev_llm_cpu_ticks: BTreeMap<u32, u64>,
    last_cpu_total_delta: u64,
    llm_cpu_usage_pct: f32,
    clock: Box<dyn Clock>,
    resume: ResumeDetector,
    sensor_tracker: SensorTracker,
    gpu_power: GpuPower,
    /// State of the GPU that the laptop's own fan cools. `Absent` if there is none for certain.
    fan_gpu_power: GpuPower,
    /// Temperature of that GPU, read in the last refresh itself. The one in `telemetry` is that of
    /// the selected GPU and may be cached.
    gpu_temp_now: SensorSample,
    /// `Clock::boottime` of the last telemetry refresh.
    sampled_at: Duration,
    cooling: CoolingController,
    fan_guard: FanGuard,
    vendor_probe: ProbeSchedule,
    vendor: Option<Box<dyn VendorExtension>>,
    telemetry: TelemetrySnapshot,
    power: PowerRuntime,
    /// Last known state, also while a hold is in force.
    prev_on_ac: Option<bool>,
    rules: ActiveRules,
    detected_workload_kind: DetectedWorkload,
    /// What the last tick found, and for how many ticks in a row.
    workload_candidate: DetectedWorkload,
    detected_workload_ticks: u32,
    /// Ticks since the known workload was last the one found.
    idle_workload_ticks: u32,
    manual_override: bool,
    last_note: Option<String>,
    display_report: DisplayReportSlot,
    tick_count: u64,
    /// Set by `shutdown`. Nothing is changed any more, in the hardware or in the configuration.
    stopping: bool,
}

/// Where a backend reads and writes.
pub(crate) struct Places {
    pub sysfs_root: PathBuf,
    pub proc_root: PathBuf,
    pub config_path: Option<PathBuf>,
    /// For what has to survive the process but not a reboot. Not used in read-only mode.
    pub runtime_dir: Option<PathBuf>,
}

fn system_nvml_loader() -> NvmlLoader {
    Box::new(|| NvmlClient::try_load().map(|c| Box::new(c) as Box<dyn NvmlApi>))
}

impl LinuxStandardBackend {
    /// Creates a backend targeting real `/sys` and `/proc`.
    /// Automatically enforces `read_only = true` if the current process is not root (`uid != 0`).
    pub fn new(config_path: Option<PathBuf>, requested_read_only: bool) -> Self {
        let read_only = requested_read_only || effective_uid() != 0;
        // Set by systemd.
        let runtime_dir = std::env::var_os("RUNTIME_DIRECTORY")
            .and_then(|dirs| std::env::split_paths(&dirs).next())
            .filter(|dir| dir.is_absolute());
        let places = Places {
            sysfs_root: PathBuf::from("/sys"),
            proc_root: PathBuf::from("/proc"),
            config_path,
            runtime_dir,
        };
        Self::with_places(places, read_only, true, Box::new(SystemClock), system_nvml_loader())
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
        let loader = system_nvml_loader();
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
        let places = Places { sysfs_root, proc_root, config_path, runtime_dir: None };
        Self::with_places(places, read_only, enable_nvml, clock, nvml_loader)
    }

    pub(crate) fn with_places(
        places: Places,
        read_only: bool,
        enable_nvml: bool,
        clock: Box<dyn Clock>,
        nvml_loader: NvmlLoader,
    ) -> Self {
        let Places { sysfs_root, proc_root, config_path, runtime_dir } = places;
        let runtime_dir = runtime_dir.filter(|_| !read_only);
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

        let power = PowerRuntime::new(&sysfs_root, discovery.gpus, runtime_dir.as_deref());
        let mut backend = Self {
            fan_guard: FanGuard::new(&sysfs_root),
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
            prev_llm_cpu_ticks: BTreeMap::new(),
            last_cpu_total_delta: 0,
            llm_cpu_usage_pct: 0.0,
            resume: ResumeDetector::new(clock.as_ref()),
            clock,
            sensor_tracker: SensorTracker::new(),
            gpu_power: GpuPower::Unknown,
            fan_gpu_power: GpuPower::Unknown,
            gpu_temp_now: SensorSample::default(),
            sampled_at: Duration::ZERO,
            cooling,
            vendor_probe: ProbeSchedule::new(),
            vendor,
            telemetry: initial_telemetry,
            power,
            prev_on_ac: None,
            rules: ActiveRules::default(),
            detected_workload_kind: DetectedWorkload::None,
            workload_candidate: DetectedWorkload::None,
            detected_workload_ticks: 0,
            idle_workload_ticks: 0,
            manual_override: false,
            last_note: None,
            display_report: DisplayReportSlot::default(),
            tick_count: 0,
            stopping: false,
        };

        backend.prev_cpu_stat = read_cpu_stat(&backend.proc_root);
        // Settles the chord first, so that nothing of the other profile is applied in between.
        backend.refresh_battery();
        backend.follow_external_power();
        backend.config.override_chord(backend.automatic_chord());
        backend.refresh_telemetry();
        backend.init_power();
        backend.apply_profile_settings();
        backend.start_cooling();
        backend
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn last_note(&self) -> Option<&str> {
        self.last_note.as_deref()
    }

    fn ensure_running(&self) -> Result<(), CoreError> {
        if self.stopping {
            return Err(CoreError::ShuttingDown);
        }
        Ok(())
    }

    fn persist_config(&mut self) {
        if let Some(path) = &self.config_path {
            self.config.persist(path);
        }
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

    fn sample_llm_cpu_pct(&mut self) -> f32 {
        let Ok(entries) = fs::read_dir(&self.proc_root) else {
            self.prev_llm_cpu_ticks.clear();
            return 0.0;
        };
        let mut next_ticks = BTreeMap::new();
        let mut llm_delta: u64 = 0;
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Some(comm) = read_trimmed(&entry.path().join("comm")) else {
                continue;
            };
            let lower = comm.to_ascii_lowercase();
            if !LLM_PROCESS_NAMES.iter().any(|p| lower == *p || lower.starts_with(p)) {
                continue;
            }
            let Some(ticks) = read_proc_cpu_ticks(&entry.path().join("stat")) else {
                continue;
            };
            if let Some(&prev) = self.prev_llm_cpu_ticks.get(&pid) {
                llm_delta = llm_delta.saturating_add(ticks.saturating_sub(prev));
            }
            next_ticks.insert(pid, ticks);
        }
        self.prev_llm_cpu_ticks = next_ticks;
        if self.last_cpu_total_delta == 0 {
            0.0
        } else {
            ((llm_delta as f32 / self.last_cpu_total_delta as f32) * 100.0).clamp(0.0, 100.0)
        }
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
                start_time: None,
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
                            start_time: None,
                        },
                    );
                }
            }
        }
        by_pid.into_values().collect()
    }

    /// Applies everything it can and samples again. An error means that the fan interface is
    /// broken; it is also surfaced in the snapshot and retried by the next tick.
    fn apply_active_profile(&mut self, origin: RequestOrigin) -> Result<(), CoreError> {
        if origin == RequestOrigin::User {
            self.cooling.claim();
        }
        self.apply_profile_settings();
        self.apply_fan_mode(origin)
    }

    /// Everything in the active profile except the fans.
    fn apply_profile_settings(&mut self) {
        let profile = self.config.active_profile().clone();
        self.config.lcd_overdrive = profile.lcd_overdrive;
        self.apply_power_controls(&profile);
        self.apply_brightness(&profile);
        if self.read_only {
            self.last_note = Some(
                "Salt-okunur mod aktif: profil bellekte güncellendi, /sys yazımı yapılmadı"
                    .to_string(),
            );
            return;
        }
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
        self.refresh_fan_capabilities();
        self.refresh_charge_limit();
        // An idle GPU was not asked for this tick. Now a curve may need its temperature.
        self.refresh_telemetry();
    }

    fn sample_age(&self) -> Duration {
        self.clock.boottime().saturating_sub(self.sampled_at)
    }

    /// Puts the fan mode of the active profile in force, based on samples taken now.
    fn apply_fan_mode(&mut self, origin: RequestOrigin) -> Result<(), CoreError> {
        self.refresh_telemetry();
        self.run_cooling(Some(origin))
    }

    /// The firmware has the fans at this point. Curves start with the first tick, full speed at
    /// once. A failure is surfaced in the snapshot and retried by the next tick.
    fn start_cooling(&mut self) {
        if self.config.active_profile().fan_mode == FanMode::Custom {
            self.cooling.power_event();
        } else {
            let _ = self.run_cooling(Some(RequestOrigin::Automatic));
        }
        self.refresh_fan_capabilities();
    }

    /// Runs the fan policy on fresh samples, for a tick or for a newly requested profile. If the
    /// system slept or stalled since they were taken, they are taken again, and if that does not
    /// help the firmware gets the fans. Nothing but the evaluation itself may happen while the
    /// guard is locked, least of all a call that can block.
    fn run_cooling(&mut self, request: Option<RequestOrigin>) -> Result<(), CoreError> {
        if self.vendor.is_none() {
            return Ok(());
        }
        if self.sample_age() > MAX_COMMAND_AGE {
            self.cooling.distrust_record();
            self.refresh_telemetry();
        }
        let guarded = self.read_only
            || self.config.active_profile().fan_mode != FanMode::Custom
            || self.fan_guard.start();
        let mut watch = self.fan_guard.watch();
        let too_old = !guarded || self.sample_age() > MAX_COMMAND_AGE;
        let (Some(ext), Some(samples)) = (self.vendor.as_deref_mut(), &self.telemetry.sensors)
        else {
            return Ok(());
        };
        let mut cpu_temp = samples.cpu_temp.clone();
        if too_old && cpu_temp.status == SampleStatus::Valid {
            cpu_temp.status = SampleStatus::Stale;
        }
        let inputs = CoolingInputs {
            cpu_temp: &cpu_temp,
            gpu_temp: &self.gpu_temp_now,
            gpu_power: self.fan_gpu_power,
        };
        if watch.take_handover() {
            self.cooling.handed_over(ext);
        }
        let profile = self.config.active_profile();
        let result = if let Some(origin) = request {
            self.cooling.request(profile, inputs, origin, ext, self.read_only)
        } else {
            self.cooling.step(profile, inputs, ext, self.read_only);
            Ok(())
        };
        let controls_fans = !self.read_only && ext.has_fan_control();
        watch.finish(controls_fans && self.cooling.needs_attention());
        self.refresh_fan_capabilities();
        result
    }

    /// Offers fan control only while the interface answers and accepts what it is told. The driver
    /// can be unloaded and loaded again at any time. Attempts to restore the firmware mode do not
    /// depend on this.
    fn refresh_fan_capabilities(&mut self) {
        let works = self.fan_interface_answers() && !self.cooling.refuses_speeds();
        self.capabilities.has_custom_fan_curve = works;
        self.capabilities.has_independent_fans = works;
    }

    /// Whether the last write was confirmed and the setting can be read.
    fn fan_interface_answers(&self) -> bool {
        self.cooling.is_working()
            && self.vendor.as_ref().is_some_and(|ext| ext.read_fan_command().is_some())
    }

    fn sample_sensors(&mut self, nvml_temp: Option<(f32, Duration)>) -> SensorTelemetry {
        let others = self.other_gpus_to_ask();
        let (fan_gpu_power, fan_nvml_temp) = self.read_fan_gpu(nvml_temp);
        self.fan_gpu_power = fan_gpu_power;
        let fan_bdf = self.power.fan_gpu_bdf();
        let bdf = self.dgpu_bdf.as_deref();
        let mut ask: Vec<&str> = others.iter().map(String::as_str).collect();
        ask.extend(bdf.filter(|_| self.may_ask_gpu()));
        let gpus: Vec<&str> = bdf.into_iter().chain(fan_bdf).collect();
        let mut channels = self.sensor_tracker.sample(
            &self.sysfs_root,
            SampleScope::Control { gpus: &gpus, ask: &ask },
            self.sampled_at,
        );
        if fan_gpu_power == GpuPower::Suspended {
            sensors::mark_gpu_suspended(&mut channels);
        }
        let now = Duration::ZERO;
        self.gpu_temp_now =
            sensors::select_gpu_temp(&channels, fan_gpu_power, fan_bdf, fan_nvml_temp, now);
        // The laptop's own sensors know nothing about a GPU outside of it.
        let about_selected: Vec<_> = channels
            .iter()
            .filter(|c| fan_bdf == bdf || !c.is_embedded_gpu_temp())
            .cloned()
            .collect();
        let shown_for = sensors::NVML_FRESH_FOR;
        SensorTelemetry {
            cpu_temp: sensors::select_cpu_temp(&channels),
            gpu_temp: sensors::select_gpu_temp(
                &about_selected,
                self.gpu_power,
                bdf,
                nvml_temp,
                shown_for,
            ),
            cpu_fan: sensors::select_fan(&channels, SensorClass::CpuFan),
            gpu_fan: sensors::select_gpu_fan(&channels, bdf),
            readings: channels.into_iter().map(|c| c.reading).collect(),
            fan_control: Default::default(),
        }
    }

    fn switch_chord_internal(
        &mut self,
        chord: ChordId,
        is_manual: bool,
    ) -> Result<(), CoreError> {
        self.cooling.reset_curves();
        if is_manual {
            self.config.choose_chord(chord);
            // Saved along with the chord, before the profile is applied.
            self.config.lcd_overdrive = self.config.active_profile().lcd_overdrive;
            self.rules.clear();
            self.manual_override = self.workload_counts(self.detected_workload_kind);
            self.persist_config();
        } else {
            self.config.override_chord(chord);
        }
        self.apply_active_profile(if is_manual {
            RequestOrigin::User
        } else {
            RequestOrigin::Automatic
        })
    }

    /// Stops a process from the last snapshot. With an `owner`, only if it belongs to that user.
    fn release_listed_process(&mut self, pid: u32, owner: Option<u32>) -> Result<(), CoreError> {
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

        self.terminate_dgpu_process(pid, owner)?;
        self.refresh_telemetry();
        Ok(())
    }

    /// All workloads there is evidence for, the preferred one first.
    fn detect_active_workloads(&self) -> Vec<DetectedWorkload> {
        let proc_names = scan_proc_comm_names(&self.proc_root);
        let mut found = Vec::new();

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
            if llm_vram_active || inference_child || self.llm_cpu_usage_pct >= 45.0 {
                found.push(DetectedWorkload::LocalLlm);
            }
        }

        // 2. Gaming check.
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
            found.push(DetectedWorkload::Gaming);
        }

        found
    }

    /// The chord without any hold: what automation asks for, or else the user's choice.
    fn automatic_chord(&self) -> ChordId {
        self.rules.chord(&self.config.automation).unwrap_or(self.config.chosen_chord())
    }

    /// Notices a change between adapter and battery. The first known state counts as one, missing
    /// data never does.
    fn follow_external_power(&mut self) {
        let known = self.power.external_power();
        if let Some(on_ac) = known.filter(|_| known != self.prev_on_ac) {
            self.rules.set_on_battery(!on_ac);
            self.prev_on_ac = known;
        }
    }

    fn run_automation(&mut self) {
        self.follow_external_power();
        self.follow_workload();
        // What was found takes effect when the hold ends.
        if self.config.is_held() {
            return;
        }
        let chord = self.automatic_chord();
        if chord != self.config.active_chord {
            let _ = self.switch_chord_internal(chord, false);
        }
    }

    fn workload_counts(&self, workload: DetectedWorkload) -> bool {
        workload.rule().is_some_and(|rule| rule.is_enabled(&self.config.automation))
    }

    /// Workload detection with 2-tick enter / 8-tick exit hysteresis & manual override respect.
    ///
    /// Workloads whose rule is off are followed too: they end the one they replace.
    fn follow_workload(&mut self) {
        let found = self.detect_active_workloads();
        let known = self.detected_workload_kind;
        let detected = found
            .iter()
            .find(|w| self.workload_counts(**w))
            .or(found.iter().find(|w| **w == known))
            .or(found.first())
            .map_or(DetectedWorkload::None, |w| *w);
        if detected == known {
            self.idle_workload_ticks = 0;
            self.detected_workload_ticks = 0;
        } else {
            self.idle_workload_ticks += 1;
            if detected != self.workload_candidate {
                self.detected_workload_ticks = 0;
            }
            self.detected_workload_ticks += 1;
            let counts = self.workload_counts(detected);
            let settled = if counts {
                self.detected_workload_ticks >= 2
            } else {
                self.idle_workload_ticks >= 8
            };
            if settled {
                self.detected_workload_kind = detected;
                self.idle_workload_ticks = 0;
                self.detected_workload_ticks = 0;
                self.manual_override &= counts;
            }
        }
        self.workload_candidate = detected;
        if !self.manual_override {
            self.rules.set_workload(self.detected_workload_kind.rule());
        }
    }

    fn refresh_telemetry(&mut self) {
        // Taken before the first read, so that a slow read counts towards the age.
        self.sampled_at = self.clock.boottime();
        let current_cpu = read_cpu_stat(&self.proc_root);
        let (cpu_usage_pct, d_total) = match (self.prev_cpu_stat, current_cpu) {
            (Some(prev), Some(curr)) => {
                let d_total = curr.total.saturating_sub(prev.total);
                let d_idle = curr.idle.saturating_sub(prev.idle);
                let pct = if d_total > 0 {
                    (((d_total.saturating_sub(d_idle)) as f32 / d_total as f32) * 100.0)
                        .clamp(0.0, 100.0)
                } else {
                    self.telemetry.cpu_usage_pct
                };
                (pct, d_total)
            }
            _ => (0.0, 0),
        };
        if current_cpu.is_some() {
            self.prev_cpu_stat = current_cpu;
        }
        self.last_cpu_total_delta = d_total;
        self.llm_cpu_usage_pct = self.sample_llm_cpu_pct();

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
            match self.gpu_power {
                GpuPower::Active => {
                    let nvml_tel = self.poll_gpu_telemetry();
                    if let Some(ref tel) = nvml_tel {
                        if let Some(ref name) = tel.name {
                            self.device.dgpu_model = name.clone();
                        }
                    }
                    let mut processes = self.merge_dgpu_processes(nvml_tel.as_ref());
                    self.remember_dgpu_processes(&mut processes);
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
                // Suspended, removed, no dGPU, or no evidence that it runs -> D3Cold, ZERO NVML calls.
                _ => {
                    self.close_nvml();
                    self.reconcile_gpu_power();
                    (DgpuPowerState::D3Cold, None, 0.0, 0.0, Vec::new())
                }
            };

        let gpu_temp_age = self.gpu_telemetry_age();
        let samples = self.sample_sensors(gpu_temp_c.map(|t| (t, gpu_temp_age)));
        let legacy = |sample: &sensors::SensorSample| sample.valid_value().unwrap_or(0.0);
        // Legacy fields have no status. Between two looks at an idle GPU they keep the last value.
        let resting = self.gpu_power == GpuPower::Active && !self.may_ask_gpu();
        let last_seen = |sample: &sensors::SensorSample| sample.value.filter(|_| resting);
        let gpu_temp_legacy = samples
            .gpu_temp
            .valid_value()
            .or(gpu_temp_c)
            .or_else(|| last_seen(&samples.gpu_temp))
            .unwrap_or(0.0);
        let gpu_fan_legacy =
            last_seen(&samples.gpu_fan).unwrap_or_else(|| legacy(&samples.gpu_fan));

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
            gpu_fan_rpm: gpu_fan_legacy as u16,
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
            has_keyboard_effects: Some(false),
            has_keyboard_timeout: Some(false),
            has_usb_off_charging: false,
            has_lcd_overdrive: false,
            has_boot_sound: false,
            // Set in each snapshot from what the user session reports.
            has_display_hz_control: false,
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

fn read_proc_cpu_ticks(stat_path: &Path) -> Option<u64> {
    let content = fs::read_to_string(stat_path).ok()?;
    let after_comm = content.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime.saturating_add(stime))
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
        let display = self.display_report.telemetry(requested_hz, Instant::now());
        let mut capabilities = self.capabilities.clone();
        capabilities.has_display_hz_control = display.can_change_rate();
        telemetry.display = Some(display);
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
            capabilities,
            config: self.config.clone(),
            active_chord: self.config.active_chord,
            telemetry: self.config.annotate(telemetry),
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
        if self.stopping {
            return;
        }
        self.tick_count += 1;
        let resumed = self.resume.poll(self.clock.as_ref());
        self.power.collect_wifi_outcome();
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
        let _ = self.run_cooling(None);
    }

    fn shutdown(&mut self) -> Result<(), CoreError> {
        self.stopping = true;
        self.power.wifi = None; // Queued commands are not started any more.
        let watch = self.fan_guard.watch();
        let fans = match self.vendor.as_deref_mut() {
            Some(ext) => self.cooling.shutdown(ext, self.read_only),
            None => Ok(()),
        };
        watch.finish(false);
        self.restore_gpu_power();
        fans
    }

    fn shutdown_notes(&self) -> Vec<String> {
        LinuxStandardBackend::shutdown_notes(self)
    }

    fn set_chord(&mut self, chord: ChordId) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.switch_chord_internal(chord, true)
    }

    fn set_chord_hold(&mut self, chord: Option<ChordId>) -> Result<(), CoreError> {
        self.ensure_running()?;
        if self.config.apply_hold(chord).is_none() {
            return Ok(());
        }
        self.switch_chord_internal(chord.unwrap_or_else(|| self.automatic_chord()), false)
    }

    fn chord_hold_active(&self) -> bool {
        self.config.is_held()
    }

    fn set_fan_mode(&mut self, mode: FanMode) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.active_profile_mut().fan_mode = mode;
        self.persist_config();
        self.apply_fan_mode(RequestOrigin::User)
    }

    fn set_dgpu_tgp_limit(&mut self, watts: u16) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.request_gpu_power(watts)
    }

    fn update_chord_profile(&mut self, mut profile: ChordProfile) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.validate_profile_update(&mut profile)?;
        profile.cpu_fan_curve.normalize();
        profile.gpu_fan_curve.normalize();
        let id = profile.id;
        let fans = |p: &ChordProfile| (p.fan_mode, p.cpu_fan_curve.clone(), p.gpu_fan_curve.clone());
        let origin = if fans(&profile) == fans(self.config.profile(id)) {
            RequestOrigin::Automatic
        } else {
            RequestOrigin::User
        };
        self.config.profiles.insert(id, profile);
        self.persist_config();
        if id == self.config.active_chord {
            return self.apply_active_profile(origin);
        }
        self.refresh_telemetry();
        Ok(())
    }

    fn set_fan_curves(
        &mut self,
        chord: ChordId,
        cpu_curve: FanCurve,
        gpu_curve: FanCurve,
    ) -> Result<(), CoreError> {
        self.ensure_running()?;
        let profile = self.config.profile_mut(chord);
        profile.cpu_fan_curve = cpu_curve.normalized();
        profile.gpu_fan_curve = gpu_curve.normalized();
        profile.fan_mode = FanMode::Custom;
        if chord == self.config.active_chord {
            self.cooling.claim();
        }
        self.persist_config();
        Ok(())
    }

    fn set_battery_charge_limit_80(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.request_charge_limit(enabled)
    }

    fn set_automation(&mut self, automation: AutomationConfig) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.automation = automation;
        self.persist_config();
        Ok(())
    }

    fn set_keyboard(&mut self, keyboard: KeyboardConfig) -> Result<(), CoreError> {
        self.ensure_running()?;
        let kb = keyboard.validated()?;
        let effect = setting_name(&kb.effect);
        let result = match self.vendor.as_mut() {
            _ if self.read_only => Err(CoreError::ReadOnly("klavye ayarları yazılmadı".into())),
            None => Err(unsupported_keyboard()),
            Some(ext)
                if kb.timeout_30s != self.config.keyboard.timeout_30s
                    && !ext.has_keyboard_timeout() =>
            {
                Err(CoreError::Unsupported(
                    "klavye zaman aşımı denetimi desteklenmiyor".into(),
                ))
            }
            Some(ext) => ext.set_keyboard(&kb, false),
        };
        self.record_vendor_control(control_id::KEYBOARD, &effect, &result);
        result?;
        self.config.keyboard = kb;
        self.persist_config();
        Ok(())
    }

    fn set_usb_off_charging(&mut self, mode: UsbOffCharging) -> Result<(), CoreError> {
        self.ensure_running()?;
        let ext = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = ext.set_usb_off_charging(mode, self.read_only);
        self.record_vendor_control(control_id::USB_OFF_CHARGING, &setting_name(&mode), &result);
        result?;
        self.config.usb_off_charging = mode;
        self.persist_config();
        Ok(())
    }

    fn set_lcd_overdrive(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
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
        self.ensure_running()?;
        let ext = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = ext.set_boot_sound(enabled, self.read_only);
        self.record_vendor_control(control_id::BOOT_SOUND, on_off(enabled), &result);
        result?;
        self.config.boot_sound = enabled;
        self.persist_config();
        Ok(())
    }

    fn set_theme(&mut self, theme: ThemeId) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.theme = theme;
        self.persist_config();
        Ok(())
    }

    fn reset_gpu_clocks(&mut self) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.reset_gpu_clock_lock()
    }

    fn release_dgpu_process(&mut self, pid: u32) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.release_listed_process(pid, None)
    }

    fn release_dgpu_process_for(&mut self, pid: u32, caller_uid: u32) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.release_listed_process(pid, Some(caller_uid))
    }

    fn report_display(&mut self, report: DisplayReport) -> Result<(), CoreError> {
        self.ensure_running()?;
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
mod fan_tests;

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
        backend.apply_active_profile(RequestOrigin::User).unwrap();
        assert_eq!(read_trimmed(&bl.join("brightness")).as_deref(), Some("32768"));

        let _ = fs::remove_dir_all(&base);
    }

    /// A laptop with an adapter and a configuration file whose saved chord is `chord`.
    fn laptop(label: &str, online: &str, chord: ChordId) -> (PathBuf, PathBuf, PathBuf) {
        let (base, sysfs, _) = make_temp_roots(label);
        let ac = sysfs.join("class/power_supply/ACAD");
        write_file(&ac.join("type"), "Mains\n");
        write_file(&ac.join("online"), online);
        let mut config = PowerChordConfig { active_chord: chord, ..PowerChordConfig::default() };
        for profile in config.profiles.values_mut() {
            profile.lcd_overdrive = profile.id == ChordId::Max;
        }
        config.save_to_path(&base.join("config.toml")).unwrap();
        (base.clone(), ac.join("online"), base.join("config.toml"))
    }

    fn start(base: &Path) -> LinuxStandardBackend {
        let config = Some(base.join("config.toml"));
        LinuxStandardBackend::with_roots(base.join("sys"), base.join("proc"), config, false, false)
    }

    #[test]
    fn automatic_switches_are_never_saved_as_the_users_choice() {
        let (base, online, config) = laptop("auto-saved", "1", ChordId::Max);
        let saved = || PowerChordConfig::load_from_path(&config).unwrap();
        let mut backend = start(&base);
        write_file(&online, "0\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);
        assert!(!backend.snapshot().config.lcd_overdrive);
        assert_eq!(saved().active_chord, ChordId::Max);
        // Saving something else meanwhile does not let the override through either.
        backend.set_theme(ThemeId::Daylight).unwrap();
        assert_eq!((saved().active_chord, saved().lcd_overdrive), (ChordId::Max, true));

        // Restarted on battery, plugged in later.
        drop(backend);
        let mut backend = start(&base);
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);
        write_file(&online, "1\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max);

        // Restarted after the adapter came back.
        write_file(&online, "0\n");
        backend.tick();
        drop(backend);
        write_file(&online, "1\n");
        assert_eq!(start(&base).snapshot().active_chord, ChordId::Max);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_choice_made_on_battery_is_the_users_choice() {
        let (base, online, config) = laptop("auto-manual", "0", ChordId::Max);
        let saved = || PowerChordConfig::load_from_path(&config).unwrap().active_chord;
        let mut backend = start(&base);
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);
        backend.set_chord(ChordId::Medium).unwrap();
        backend.tick();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Medium, ChordId::Medium));

        // A workload on top of it returns to that choice.
        write_file(&base.join("proc/77/comm"), "gamemoded\n");
        backend.tick();
        backend.tick();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Max, ChordId::Medium));
        fs::remove_dir_all(base.join("proc/77")).unwrap();
        for _ in 0..8 {
            backend.tick();
        }
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);

        // Low chosen by hand stays when the adapter returns.
        backend.set_chord(ChordId::Low).unwrap();
        write_file(&online, "1\n");
        backend.tick();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Low, ChordId::Low));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_hold_saves_nothing_derived_from_the_held_profile() {
        let (base, _, config) = laptop("hold-derived", "1", ChordId::Medium);
        let saved = || PowerChordConfig::load_from_path(&config).unwrap();
        let mut backend = start(&base);
        backend.set_chord_hold(Some(ChordId::Max)).unwrap();
        backend.set_theme(ThemeId::Daylight).unwrap();
        assert!(backend.snapshot().config.lcd_overdrive);
        assert_eq!((saved().active_chord, saved().lcd_overdrive), (ChordId::Medium, false));
        backend.set_chord_hold(None).unwrap();
        assert_eq!((saved().active_chord, saved().lcd_overdrive), (ChordId::Medium, false));
        assert!(!backend.snapshot().config.lcd_overdrive);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_hold_over_an_automatic_chord_returns_to_automation() {
        let (base, online, config) = laptop("hold-over-auto", "0", ChordId::Max);
        let mut backend = start(&base);
        backend.set_chord_hold(Some(ChordId::Medium)).unwrap();
        backend.set_chord_hold(None).unwrap();
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);
        write_file(&online, "1\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max);
        assert_eq!(PowerChordConfig::load_from_path(&config).unwrap().active_chord, ChordId::Max);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn refresh_control_is_offered_only_for_a_reported_panel_with_several_rates() {
        let (base, sysfs, procfs) = make_temp_roots("hz-control");
        write_file(&sysfs.join("class/drm/card1-eDP-1/status"), "connected\n");
        let mut backend = LinuxStandardBackend::with_roots(sysfs, procfs, None, false, false);
        let offered = |b: &LinuxStandardBackend| b.snapshot().capabilities.has_display_hz_control;
        assert!(!offered(&backend), "a connector name says nothing about rates");

        let panel = r#","observed":{"connector":"eDP-1","mode_id":"1","width":1920,
            "height":1200,"refresh_mhz":60000}"#;
        for (observed, rates, expected) in [
            (panel, "60000,165000", true),
            (panel, "60000", false),
            (panel, "59940,60000", false),
            ("", "60000,165000", false),
        ] {
            let json = format!(
                r#"{{"backend":"sway","requested_hz":60,"status":"kept",
                    "available_mhz":[{rates}]{observed}}}"#
            );
            backend.report_display(serde_json::from_str(&json).unwrap()).unwrap();
            assert_eq!(offered(&backend), expected, "{json}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    const GAME: (&str, &str) = ("proc/77", "gamemoded");
    const LLM: (&str, &str) = ("proc/78", "llama-server");

    fn launch(base: &Path, (dir, name): (&str, &str)) {
        write_file(&base.join(dir).join("comm"), name);
    }

    fn quit(base: &Path, (dir, _): (&str, &str)) {
        fs::remove_dir_all(base.join(dir)).unwrap();
    }

    /// The active chord after so many ticks.
    fn after(backend: &mut LinuxStandardBackend, ticks: u32) -> ChordId {
        for _ in 0..ticks {
            backend.tick();
        }
        backend.snapshot().active_chord
    }

    #[test]
    fn a_workload_whose_rule_is_off_ends_the_one_it_replaces() {
        let (base, _, _) = laptop("rule-off", "1", ChordId::Medium);
        let mut backend = start(&base);
        backend.config.automation.auto_max_llm_on_llm = false;
        launch(&base, GAME);
        assert_eq!(after(&mut backend, 2), ChordId::Max);
        // Both at once: the game still counts.
        launch(&base, LLM);
        assert_eq!(after(&mut backend, 20), ChordId::Max);
        quit(&base, GAME);
        assert_eq!(after(&mut backend, 7), ChordId::Max);
        assert_eq!(after(&mut backend, 1), ChordId::Medium);

        // A game for a single tick is still not enough, however long the other one runs.
        launch(&base, GAME);
        assert_eq!(after(&mut backend, 1), ChordId::Medium);
        assert_eq!(after(&mut backend, 1), ChordId::Max);
        quit(&base, GAME);
        assert_eq!(after(&mut backend, 8), ChordId::Medium);

        // Switched on while it runs.
        backend.config.automation.auto_max_llm_on_llm = true;
        assert_eq!(after(&mut backend, 2), ChordId::MaxLlm);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_manual_choice_lasts_as_long_as_the_workload_it_overrides() {
        let (base, _, _) = laptop("rule-override", "1", ChordId::Medium);
        let mut backend = start(&base);
        backend.config.automation.auto_max_llm_on_llm = false;
        // One without a rule in force overrides nothing.
        launch(&base, LLM);
        after(&mut backend, 10);
        backend.set_chord(ChordId::Low).unwrap();
        launch(&base, GAME);
        assert_eq!(after(&mut backend, 2), ChordId::Max);

        backend.set_chord(ChordId::Low).unwrap();
        assert_eq!(after(&mut backend, 20), ChordId::Low);
        // Off and on again does not make it a new game.
        backend.config.automation.auto_max_on_gaming = false;
        quit(&base, LLM);
        after(&mut backend, 20);
        backend.config.automation.auto_max_on_gaming = true;
        assert_eq!(after(&mut backend, 20), ChordId::Low);
        quit(&base, GAME);
        launch(&base, LLM);
        after(&mut backend, 8);
        launch(&base, GAME);
        assert_eq!(after(&mut backend, 2), ChordId::Max);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn workloads_are_followed_during_a_hold() {
        let (base, _, _) = laptop("hold-workload", "1", ChordId::Medium);
        let mut backend = start(&base);
        launch(&base, GAME);
        assert_eq!(after(&mut backend, 2), ChordId::Max);
        backend.set_chord_hold(Some(ChordId::Low)).unwrap();
        quit(&base, GAME);
        assert_eq!(after(&mut backend, 8), ChordId::Low);
        backend.set_chord_hold(None).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium, "it ended meanwhile");

        backend.set_chord_hold(Some(ChordId::Low)).unwrap();
        launch(&base, GAME);
        assert_eq!(after(&mut backend, 2), ChordId::Low);
        backend.set_chord_hold(None).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max, "it started meanwhile");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_manual_switch_saves_the_overdrive_of_the_chosen_profile() {
        let (base, _, config) = laptop("manual-derived", "1", ChordId::Medium);
        let saved = || {
            let saved = PowerChordConfig::load_from_path(&config).unwrap();
            (saved.active_chord, saved.lcd_overdrive)
        };
        let mut backend = start(&base);
        backend.set_chord(ChordId::Max).unwrap();
        assert_eq!(saved(), (ChordId::Max, true));
        backend.set_chord(ChordId::Medium).unwrap();
        assert_eq!(saved(), (ChordId::Medium, false));
        backend.set_chord_hold(Some(ChordId::Max)).unwrap();
        backend.set_chord(ChordId::Low).unwrap();
        assert_eq!(saved(), (ChordId::Low, false));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn automation_waits_for_a_chord_hold_to_end() {
        let (base, sysfs, proc) = make_temp_roots("hold-automation");
        let ac = sysfs.join("class/power_supply/ACAD");
        write_file(&ac.join("type"), "Mains\n");
        write_file(&ac.join("online"), "1\n");
        let mut backend = LinuxStandardBackend::with_roots(sysfs, proc, None, false, false);
        backend.set_chord(ChordId::Max).unwrap();
        backend.set_chord_hold(Some(ChordId::Low)).unwrap();
        backend.tick();

        write_file(&ac.join("online"), "0\n");
        backend.tick();
        write_file(&ac.join("online"), "1\n");
        backend.tick();
        backend.set_chord_hold(None).unwrap();
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max);

        backend.set_chord_hold(Some(ChordId::Max)).unwrap();
        write_file(&ac.join("online"), "0\n");
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max, "the hold wins on battery");
        backend.set_chord_hold(None).unwrap();
        backend.tick();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low, "then automation catches up");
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

    #[test]
    fn idle_ollama_with_unrelated_high_cpu_does_not_trigger_max_llm() {
        let (base, sysfs, procfs) = make_temp_roots("idle-ollama-high-cpu");
        let ac = sysfs.join("class/power_supply/ACAD");
        write_file(&ac.join("type"), "Mains\n");
        write_file(&ac.join("online"), "1\n");

        let ollama_dir = procfs.join("5001");
        write_file(&ollama_dir.join("comm"), "ollama\n");
        // utime (field 14) + stime (field 15) stay at 10 + 5 = 15.
        write_file(
            &ollama_dir.join("stat"),
            "5001 (ollama serve) S 1 1 1 0 -1 0 0 0 0 0 10 5 0 0 20 0 1 0 1\n",
        );
        write_file(&procfs.join("stat"), "cpu  100 0 0 100 0 0 0 0 0 0\n");

        let mut backend =
            LinuxStandardBackend::with_roots(sysfs.clone(), procfs.clone(), None, true, false);
        backend.set_chord(ChordId::Medium).unwrap();

        // System CPU jumps to 90% busy, while idle ollama ticks stay flat.
        for step in 1..=5u64 {
            let busy = 100 + step * 90;
            let idle = 100 + step * 10;
            write_file(&procfs.join("stat"), &format!("cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\n"));
            backend.tick();
        }
        assert!(backend.snapshot().telemetry.cpu_usage_pct >= 80.0);
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);

        // Now ollama itself consumes >=45% of total system CPU ticks -> triggers MaxLlm after 2 ticks.
        let mut llm_ticks = 10u64;
        for step in 6..=7u64 {
            let busy = 100 + step * 90;
            let idle = 100 + step * 10;
            llm_ticks += 60; // 60 / 100 = 60% of total delta
            write_file(&procfs.join("stat"), &format!("cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\n"));
            write_file(
                &ollama_dir.join("stat"),
                &format!("5001 (ollama serve) S 1 1 1 0 -1 0 0 0 0 0 {llm_ticks} 5 0 0 20 0 1 0 1\n"),
            );
            backend.tick();
        }
        assert_eq!(backend.snapshot().active_chord, ChordId::MaxLlm);

        let _ = fs::remove_dir_all(&base);
    }
}
