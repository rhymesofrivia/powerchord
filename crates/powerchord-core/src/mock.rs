use std::path::PathBuf;
use std::time::Instant;

use crate::automation::{ActiveRules, Rule};
use crate::backend::{CoreError, HardwareBackend};
use crate::battery::BatterySummary;
use crate::chord::{ChordId, ChordProfile, DgpuPolicy, FanMode};
use crate::config::{AutomationConfig, KeyboardConfig, PowerChordConfig, ThemeId, UsbOffCharging};
use crate::control::{
    control_id, ControlRange, ControlReport, ControlState, ControlStatus, ControlValue,
};
use crate::device::{DeviceCapabilities, DeviceInfo};
use crate::cooling::{FanControlState, FanControlStatus};
use crate::display::{DisplayReport, DisplayReportSlot};
use crate::fan::{FanCurve, FanCurveState};
use crate::sensors::{SampleStatus, SensorSample, SensorTelemetry};
use crate::telemetry::{
    DgpuPowerState, DgpuProcess, MockWorkload, SimScenarioState, SystemSnapshot, TelemetrySnapshot,
};

const DISCORD_PID: u32 = 1939;
const MAX_FAN_RPM: f32 = 5400.0;
/// Simulated GPU power range. Real devices report their own; never use these outside the mock.
pub const MIN_USER_TGP_W: u16 = 45;
pub const MAX_USER_TGP_W: u16 = 140;

/// Realistic Acer Nitro 16 AN16-41 simulator for Phase 1 development and testing.
pub struct MockNitro16Backend {
    device: DeviceInfo,
    capabilities: DeviceCapabilities,
    config: PowerChordConfig,
    config_path: Option<PathBuf>,
    sim: SimScenarioState,
    rules: ActiveRules,
    cpu_temp_c: f32,
    gpu_temp_c: f32,
    cpu_usage_pct: f32,
    gpu_usage_pct: f32,
    cpu_fan_rpm: f32,
    gpu_fan_rpm: f32,
    cpu_fan_pct: u8,
    gpu_fan_pct: u8,
    cpu_curve_state: FanCurveState,
    gpu_curve_state: FanCurveState,
    dgpu_power_state: DgpuPowerState,
    dgpu_power_w: f32,
    dgpu_wake_reasons: Vec<String>,
    dgpu_processes: Vec<DgpuProcess>,
    battery_pct: f32,
    battery_power_w: f32,
    estimated_hours_remaining: Option<f32>,
    warnings: Vec<String>,
    display_report: DisplayReportSlot,
    tick_count: u64,
    stopping: bool,
}

impl MockNitro16Backend {
    /// Creates a new simulator with optional TOML config persistence path.
    pub fn new(config_path: Option<PathBuf>) -> Self {
        let config = match &config_path {
            Some(path) => PowerChordConfig::load_from_path(path).unwrap_or_default(),
            None => PowerChordConfig::default(),
        };

        let mut backend = Self {
            device: DeviceInfo::nitro_16_an16_41(),
            capabilities: DeviceCapabilities::nitro_16_an16_41(),
            config,
            config_path,
            sim: SimScenarioState::default(),
            rules: ActiveRules::default(),
            cpu_temp_c: 44.0,
            gpu_temp_c: 42.0,
            cpu_usage_pct: 12.0,
            gpu_usage_pct: 4.0,
            cpu_fan_rpm: 1650.0,
            gpu_fan_rpm: 1500.0,
            cpu_fan_pct: 30,
            gpu_fan_pct: 28,
            cpu_curve_state: FanCurveState::new(),
            gpu_curve_state: FanCurveState::new(),
            dgpu_power_state: DgpuPowerState::D0Active,
            dgpu_power_w: 11.5,
            dgpu_wake_reasons: Vec::new(),
            dgpu_processes: Vec::new(),
            battery_pct: 78.0,
            battery_power_w: 0.0,
            estimated_hours_remaining: None,
            warnings: Vec::new(),
            display_report: DisplayReportSlot::default(),
            tick_count: 0,
            stopping: false,
        };
        backend.recompute_derived_instant();
        backend
    }

    /// Creates a simulator using an in-memory config with no disk writes.
    pub fn in_memory() -> Self {
        Self::new(None)
    }

    fn simulated_controls(&self) -> ControlReport {
        let mw = |w: u16| ControlValue::Number(i64::from(w) * 1000);
        let target = Some(mw(self.config.active_profile().dgpu_tgp_limit_w));
        let mut gpu =
            ControlState::new(control_id::GPU_POWER_LIMIT, "simulated-gpu", "mW", "simulated");
        gpu.range = Some(ControlRange {
            min: i64::from(MIN_USER_TGP_W) * 1000,
            max: i64::from(MAX_USER_TGP_W) * 1000,
            step: None,
            default: Some(i64::from(MAX_USER_TGP_W) * 1000),
        });
        gpu.requested = target.clone();
        gpu.selected = target.clone();
        gpu.applied = target.clone();
        gpu.observed = target;
        ControlReport {
            controls: vec![gpu.finish(ControlStatus::Applied, None)],
            battery: BatterySummary {
                external_power: Some(self.sim.on_ac_power),
                pct: Some(self.battery_pct),
                power_w: Some(self.battery_power_w),
                design_wh: Some(self.device.battery_design_wh),
                hours_remaining: self.estimated_hours_remaining,
                ..BatterySummary::default()
            },
            ..ControlReport::default()
        }
    }

    fn persist_config(&mut self) {
        if let Some(path) = &self.config_path {
            self.config.persist(path);
        }
    }

    fn compute_dgpu_processes_and_reasons(&self) -> (Vec<DgpuProcess>, Vec<String>, bool) {
        let mut processes = Vec::new();
        let mut reasons = Vec::new();
        let profile = self.config.active_profile();

        if self.sim.hdmi_connected {
            reasons.push("HDMI-A-2 çıkışı doğrudan RTX 4060 hattına bağlı".to_string());
        }

        if self.sim.discord_gpu_hog {
            processes.push(DgpuProcess {
                pid: DISCORD_PID,
                name: "discord-phoenix".to_string(),
                vram_mb: 145,
                note: "Donanım hızlandırma / WebGL bağlamı".to_string(),
                releasable: true,
                start_time: None,
            });
            reasons.push("discord-phoenix (PID 1939, 145 MB VRAM) dGPU'yu açık tutuyor".to_string());
        }

        let workload_uses_dgpu = match self.sim.workload {
            MockWorkload::Gaming => {
                processes.push(DgpuProcess {
                    pid: 4820,
                    name: "cyber-benchmark".to_string(),
                    vram_mb: 5120,
                    note: "Vulkan 3D Oyun Yükü".to_string(),
                    releasable: false,
                    start_time: None,
                });
                reasons.push("Aktif oyun iş yükü RTX 4060 kullanıyor".to_string());
                true
            }
            MockWorkload::LocalLlm => {
                processes.push(DgpuProcess {
                    pid: 6214,
                    name: "llama-server".to_string(),
                    vram_mb: 6840,
                    note: "CUDA Yerel LLM Çıkarımı".to_string(),
                    releasable: false,
                    start_time: None,
                });
                reasons.push("Yerel LLM çıkarımı RTX 4060 üzerinde çalışıyor".to_string());
                true
            }
            MockWorkload::Idle | MockWorkload::Moderate => false,
        };

        let policy_keeps_awake = matches!(profile.dgpu_policy, DgpuPolicy::Active);
        if policy_keeps_awake && !workload_uses_dgpu {
            reasons.push("Aktif mod politikası dGPU'yu hazır (D0) tutuyor".to_string());
        }

        let must_stay_awake = self.sim.hdmi_connected
            || self.sim.discord_gpu_hog
            || workload_uses_dgpu
            || policy_keeps_awake;

        (processes, reasons, must_stay_awake)
    }

    fn target_loads_and_temps(&self, dgpu_awake: bool) -> (f32, f32, f32, f32, f32) {
        let profile = self.config.active_profile();
        let tgp = profile.dgpu_tgp_limit_w as f32;
        let boost_heat = if profile.cpu_boost { 4.5 } else { 0.0 };

        let (cpu_load, gpu_load, cpu_base_temp, gpu_base_temp, dgpu_watts) = match self.sim.workload
        {
            MockWorkload::Idle => {
                let c_temp = if profile.id == ChordId::Low {
                    37.0
                } else {
                    42.0 + boost_heat * 0.5
                };
                let g_temp = if dgpu_awake { 43.0 } else { 36.0 };
                let g_w = if dgpu_awake { 11.8 } else { 0.0 };
                (8.0, if dgpu_awake { 3.0 } else { 0.0 }, c_temp, g_temp, g_w)
            }
            MockWorkload::Moderate => {
                let g_w = if dgpu_awake { (28.0_f32).min(tgp) } else { 0.0 };
                (
                    38.0,
                    if dgpu_awake { 26.0 } else { 0.0 },
                    53.0 + boost_heat,
                    if dgpu_awake { 54.0 } else { 39.0 },
                    g_w,
                )
            }
            MockWorkload::Gaming => {
                let g_w = tgp.clamp(45.0, 140.0);
                let g_ratio = g_w / 140.0;
                (
                    72.0,
                    96.0,
                    71.0 + boost_heat + g_ratio * 8.0,
                    64.0 + g_ratio * 19.0,
                    g_w,
                )
            }
            MockWorkload::LocalLlm => {
                let g_w = tgp.clamp(45.0, 140.0);
                let g_ratio = g_w / 140.0;
                // Shared heatpipe benefits noticeably when CPU boost is disabled in MaxLlm.
                let cpu_t = 57.0 + boost_heat * 2.2 + g_ratio * 10.0;
                let gpu_t = 59.0 + g_ratio * 19.0;
                (26.0, 98.0, cpu_t, gpu_t, g_w)
            }
        };

        (
            cpu_load,
            gpu_load,
            cpu_base_temp.clamp(36.0, 84.0),
            gpu_base_temp.clamp(36.0, 84.0),
            dgpu_watts,
        )
    }

    fn compute_battery_draw_w(&self, dgpu_awake: bool) -> f32 {
        if self.sim.on_ac_power {
            return 0.0;
        }
        let profile = self.config.active_profile();
        let hz_penalty = if profile.display_refresh_hz >= 165 {
            2.4
        } else {
            0.0
        };
        let deep_save_bonus = if profile.deep_power_save { -1.6 } else { 0.0 };
        let workload_extra = match self.sim.workload {
            MockWorkload::Idle => 0.0,
            MockWorkload::Moderate => 7.5,
            MockWorkload::Gaming => 26.0,
            MockWorkload::LocalLlm => 18.0,
        };

        let base = match profile.id {
            ChordId::Low => {
                // Target ~9.5W with dGPU asleep (D3cold), ~21.5W when awake.
                if dgpu_awake {
                    21.5
                } else {
                    9.5
                }
            }
            ChordId::Medium => {
                if dgpu_awake {
                    24.0
                } else {
                    12.5
                }
            }
            ChordId::Max => 38.0,
            ChordId::MaxLlm => 32.0,
        };

        let raw: f32 = match profile.id {
            ChordId::Low => base + workload_extra,
            _ => base + hz_penalty + deep_save_bonus + workload_extra,
        };
        raw.clamp(7.5, 95.0)
    }

    /// Sensor section with everything marked as coming from the simulation.
    fn simulated_sensors(&self) -> SensorTelemetry {
        let sample = |value: f32| SensorSample::valid(value.round(), "simulation");
        let fan = |rpm: f32, pct: u8| SensorSample {
            percent: Some(pct),
            ..sample(rpm)
        };
        SensorTelemetry {
            cpu_temp: sample(self.cpu_temp_c),
            gpu_temp: match self.dgpu_power_state {
                DgpuPowerState::D0Active => sample(self.gpu_temp_c),
                DgpuPowerState::D3Cold => SensorSample::unavailable(SampleStatus::Suspended),
            },
            cpu_fan: fan(self.cpu_fan_rpm, self.cpu_fan_pct),
            gpu_fan: fan(self.gpu_fan_rpm, self.gpu_fan_pct),
            readings: Vec::new(),
            fan_control: FanControlStatus {
                state: match self.config.active_profile().fan_mode {
                    FanMode::Auto => FanControlState::Firmware,
                    FanMode::Max => FanControlState::Max,
                    FanMode::Custom => FanControlState::Custom,
                },
                ..FanControlStatus::default()
            },
        }
    }

    fn compute_fan_targets(&mut self) -> (u8, u8) {
        let profile = self.config.active_profile().clone();
        match profile.fan_mode {
            FanMode::Max => (100, 100),
            FanMode::Custom => (
                self.cpu_curve_state
                    .evaluate(&profile.cpu_fan_curve, self.cpu_temp_c),
                self.gpu_curve_state
                    .evaluate(&profile.gpu_fan_curve, self.gpu_temp_c),
            ),
            FanMode::Auto => {
                let cpu_auto = match profile.id {
                    ChordId::Low => FanCurve::new(
                        vec![
                            crate::fan::FanPoint::new(38, 0),
                            crate::fan::FanPoint::new(50, 22),
                            crate::fan::FanPoint::new(68, 48),
                            crate::fan::FanPoint::new(82, 80),
                        ],
                        3,
                    ),
                    ChordId::Max => FanCurve::new(
                        vec![
                            crate::fan::FanPoint::new(40, 35),
                            crate::fan::FanPoint::new(55, 55),
                            crate::fan::FanPoint::new(70, 78),
                            crate::fan::FanPoint::new(82, 100),
                        ],
                        3,
                    ),
                    ChordId::Medium | ChordId::MaxLlm => FanCurve::default_cpu(),
                };
                let gpu_auto = match profile.id {
                    ChordId::Low => FanCurve::new(
                        vec![
                            crate::fan::FanPoint::new(42, 0),
                            crate::fan::FanPoint::new(56, 25),
                            crate::fan::FanPoint::new(70, 50),
                            crate::fan::FanPoint::new(82, 82),
                        ],
                        3,
                    ),
                    ChordId::Max => FanCurve::new(
                        vec![
                            crate::fan::FanPoint::new(40, 35),
                            crate::fan::FanPoint::new(56, 56),
                            crate::fan::FanPoint::new(70, 80),
                            crate::fan::FanPoint::new(82, 100),
                        ],
                        3,
                    ),
                    ChordId::Medium | ChordId::MaxLlm => FanCurve::default_gpu(),
                };
                (
                    self.cpu_curve_state.evaluate(&cpu_auto, self.cpu_temp_c),
                    self.gpu_curve_state.evaluate(&gpu_auto, self.gpu_temp_c),
                )
            }
        }
    }

    fn build_warnings(&self, dgpu_awake: bool) -> Vec<String> {
        let mut warnings = Vec::new();
        let active = self.config.active_chord;

        if self.sim.hdmi_connected && active == ChordId::Low {
            warnings.push(
                "HDMI-A-2 takılı olduğu için RTX 4060 uyuyamaz (D3cold engellendi).".to_string(),
            );
        } else if self.sim.hdmi_connected {
            warnings.push("HDMI-A-2 bağlantısı RTX 4060 çıkışını aktif tutuyor.".to_string());
        }

        if self.sim.discord_gpu_hog && dgpu_awake && active == ChordId::Low {
            warnings.push(
                "discord-phoenix (PID 1939) RTX 4060'ı uyanık tutuyor; pil ömrü kısalabilir."
                    .to_string(),
            );
        }

        if !self.sim.on_ac_power && matches!(active, ChordId::Max | ChordId::MaxLlm) {
            warnings.push(
                "Pilde yüksek güç modu açık: fan sesi ve pil tüketimi artacaktır.".to_string(),
            );
        }

        warnings
    }

    fn recompute_derived_instant(&mut self) {
        let (processes, reasons, dgpu_awake) = self.compute_dgpu_processes_and_reasons();
        let (_, _, cpu_t, gpu_t, dgpu_w) = self.target_loads_and_temps(dgpu_awake);
        self.dgpu_processes = processes;
        self.dgpu_wake_reasons = reasons;
        self.dgpu_power_state = if dgpu_awake {
            DgpuPowerState::D0Active
        } else {
            DgpuPowerState::D3Cold
        };
        self.dgpu_power_w = dgpu_w;
        self.cpu_temp_c = cpu_t;
        self.gpu_temp_c = gpu_t;
        self.battery_power_w = self.compute_battery_draw_w(dgpu_awake);
        self.estimated_hours_remaining = self.estimate_hours();
        self.warnings = self.build_warnings(dgpu_awake);

        let (cpu_pct, gpu_pct) = self.compute_fan_targets();
        self.cpu_fan_pct = cpu_pct;
        self.gpu_fan_pct = gpu_pct;
        self.cpu_fan_rpm = (cpu_pct as f32 / 100.0) * MAX_FAN_RPM;
        self.gpu_fan_rpm = (gpu_pct as f32 / 100.0) * MAX_FAN_RPM;
    }

    fn ensure_running(&self) -> Result<(), CoreError> {
        if self.stopping {
            return Err(CoreError::ShuttingDown);
        }
        Ok(())
    }

    fn estimate_hours(&self) -> Option<f32> {
        if self.sim.on_ac_power || self.battery_power_w <= 0.1 {
            return None;
        }
        let remaining_wh = (self.battery_pct / 100.0) * self.device.battery_design_wh;
        Some((remaining_wh / self.battery_power_w).clamp(0.1, 24.0))
    }

    /// Puts the profile of a chord that has just become active in force.
    fn chord_switched(&mut self) {
        self.config.lcd_overdrive = self.config.active_profile().lcd_overdrive;
        self.cpu_curve_state.reset();
        self.gpu_curve_state.reset();
        self.recompute_derived_instant();
    }

    fn automatic_chord(&self) -> ChordId {
        self.rules.chord(&self.config.automation).unwrap_or(self.config.chosen_chord())
    }

    fn follow_rules(&mut self) {
        let chord = self.automatic_chord();
        if !self.config.is_held() && chord != self.config.active_chord {
            self.config.override_chord(chord);
            self.chord_switched();
        }
    }
}

impl HardwareBackend for MockNitro16Backend {
    fn device_info(&self) -> &DeviceInfo {
        &self.device
    }

    fn capabilities(&self) -> &DeviceCapabilities {
        &self.capabilities
    }

    fn snapshot(&self) -> SystemSnapshot {
        let requested_hz = self.config.active_profile().display_refresh_hz;
        let display = self.display_report.telemetry(requested_hz, Instant::now());
        SystemSnapshot {
            device: self.device.clone(),
            capabilities: self.capabilities.clone(),
            config: self.config.clone(),
            active_chord: self.config.active_chord,
            telemetry: self.config.annotate(TelemetrySnapshot {
                cpu_temp_c: (self.cpu_temp_c * 10.0).round() / 10.0,
                gpu_temp_c: (self.gpu_temp_c * 10.0).round() / 10.0,
                cpu_usage_pct: (self.cpu_usage_pct * 10.0).round() / 10.0,
                gpu_usage_pct: (self.gpu_usage_pct * 10.0).round() / 10.0,
                cpu_fan_rpm: self.cpu_fan_rpm.round().clamp(0.0, MAX_FAN_RPM) as u16,
                gpu_fan_rpm: self.gpu_fan_rpm.round().clamp(0.0, MAX_FAN_RPM) as u16,
                cpu_fan_pct: self.cpu_fan_pct,
                gpu_fan_pct: self.gpu_fan_pct,
                dgpu_power_state: self.dgpu_power_state,
                dgpu_power_w: (self.dgpu_power_w * 10.0).round() / 10.0,
                dgpu_wake_reasons: self.dgpu_wake_reasons.clone(),
                dgpu_processes: self.dgpu_processes.clone(),
                battery_pct: (self.battery_pct * 10.0).round() / 10.0,
                battery_power_w: (self.battery_power_w * 10.0).round() / 10.0,
                estimated_hours_remaining: self
                    .estimated_hours_remaining
                    .map(|h| (h * 10.0).round() / 10.0),
                on_ac_power: self.sim.on_ac_power,
                active_refresh_hz: requested_hz,
                display: Some(display),
                warnings: self.warnings.clone(),
                sensors: Some(self.simulated_sensors()),
            }),
            sim: self.sim.clone(),
            backend_name: "MockNitro16Backend".to_string(),
            is_mock: true,
            read_only: false,
            tick_count: self.tick_count,
            controls: self.simulated_controls(),
        }
    }

    fn shutdown(&mut self) -> Result<(), CoreError> {
        self.stopping = true;
        Ok(())
    }

    fn tick(&mut self) {
        if self.stopping {
            return;
        }
        self.tick_count += 1;

        let (processes, reasons, dgpu_awake) = self.compute_dgpu_processes_and_reasons();
        self.dgpu_processes = processes;
        self.dgpu_wake_reasons = reasons;
        self.dgpu_power_state = if dgpu_awake {
            DgpuPowerState::D0Active
        } else {
            DgpuPowerState::D3Cold
        };

        let (target_cpu_load, target_gpu_load, target_cpu_temp, target_gpu_temp, target_dgpu_w) =
            self.target_loads_and_temps(dgpu_awake);

        // Smooth EMA transitions for realistic thermal & utilization inertia.
        self.cpu_usage_pct += (target_cpu_load - self.cpu_usage_pct) * 0.35;
        self.gpu_usage_pct += (target_gpu_load - self.gpu_usage_pct) * 0.35;
        self.cpu_temp_c = (self.cpu_temp_c + (target_cpu_temp - self.cpu_temp_c) * 0.25)
            .clamp(36.0, 84.0);
        self.gpu_temp_c = (self.gpu_temp_c + (target_gpu_temp - self.gpu_temp_c) * 0.25)
            .clamp(36.0, 84.0);
        self.dgpu_power_w = if dgpu_awake {
            self.dgpu_power_w + (target_dgpu_w - self.dgpu_power_w) * 0.35
        } else {
            0.0
        };

        let (cpu_pct, gpu_pct) = self.compute_fan_targets();
        self.cpu_fan_pct = cpu_pct;
        self.gpu_fan_pct = gpu_pct;
        let target_cpu_rpm = (cpu_pct as f32 / 100.0) * MAX_FAN_RPM;
        let target_gpu_rpm = (gpu_pct as f32 / 100.0) * MAX_FAN_RPM;
        self.cpu_fan_rpm += (target_cpu_rpm - self.cpu_fan_rpm) * 0.3;
        self.gpu_fan_rpm += (target_gpu_rpm - self.gpu_fan_rpm) * 0.3;

        let target_batt_w = self.compute_battery_draw_w(dgpu_awake);
        self.battery_power_w = if self.sim.on_ac_power {
            0.0
        } else {
            self.battery_power_w + (target_batt_w - self.battery_power_w) * 0.4
        };

        if self.sim.on_ac_power {
            let cap = if self.config.battery_charge_limit_80 {
                80.0
            } else {
                100.0
            };
            if self.battery_pct < cap {
                self.battery_pct = (self.battery_pct + 0.08).min(cap);
            } else if self.battery_pct > cap {
                self.battery_pct = (self.battery_pct - 0.02).max(cap);
            }
        } else {
            let drain_per_sec = (self.battery_power_w / self.device.battery_design_wh) * 100.0 / 3600.0;
            self.battery_pct = (self.battery_pct - drain_per_sec).max(5.0);
        }

        self.estimated_hours_remaining = self.estimate_hours();
        self.warnings = self.build_warnings(dgpu_awake);
    }

    fn set_chord(&mut self, chord: ChordId) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.rules.clear();
        self.config.choose_chord(chord);
        self.chord_switched();
        self.persist_config();
        Ok(())
    }

    fn set_chord_hold(&mut self, chord: Option<ChordId>) -> Result<(), CoreError> {
        self.ensure_running()?;
        if self.config.apply_hold(chord).is_some() {
            self.config.override_chord(chord.unwrap_or_else(|| self.automatic_chord()));
            self.chord_switched();
        }
        Ok(())
    }

    fn chord_hold_active(&self) -> bool {
        self.config.is_held()
    }

    fn set_fan_mode(&mut self, mode: FanMode) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.active_profile_mut().fan_mode = mode;
        self.cpu_curve_state.reset();
        self.gpu_curve_state.reset();
        self.persist_config();
        let (cpu_pct, gpu_pct) = self.compute_fan_targets();
        self.cpu_fan_pct = cpu_pct;
        self.gpu_fan_pct = gpu_pct;
        Ok(())
    }

    fn set_dgpu_tgp_limit(&mut self, watts: u16) -> Result<(), CoreError> {
        self.ensure_running()?;
        if !(MIN_USER_TGP_W..=MAX_USER_TGP_W).contains(&watts) {
            return Err(CoreError::InvalidParameter(format!(
                "TGP limit must be between {MIN_USER_TGP_W}W and {MAX_USER_TGP_W}W"
            )));
        }
        let profile = self.config.active_profile_mut();
        profile.dgpu_tgp_limit_w = watts;
        profile.dgpu_tgp_user_set = true;
        self.persist_config();
        Ok(())
    }

    fn update_chord_profile(&mut self, mut profile: ChordProfile) -> Result<(), CoreError> {
        self.ensure_running()?;
        profile.dgpu_tgp_limit_w = profile
            .dgpu_tgp_limit_w
            .clamp(MIN_USER_TGP_W, MAX_USER_TGP_W);
        profile.cpu_fan_curve.normalize();
        profile.gpu_fan_curve.normalize();
        let id = profile.id;
        self.config.profiles.insert(id, profile);
        self.persist_config();
        self.recompute_derived_instant();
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
        self.persist_config();
        let (cpu_pct, gpu_pct) = self.compute_fan_targets();
        self.cpu_fan_pct = cpu_pct;
        self.gpu_fan_pct = gpu_pct;
        Ok(())
    }

    fn set_battery_charge_limit_80(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.battery_charge_limit_80 = enabled;
        self.persist_config();
        Ok(())
    }

    fn set_automation(&mut self, automation: AutomationConfig) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.automation = automation;
        self.persist_config();
        self.follow_rules();
        Ok(())
    }

    fn set_keyboard(&mut self, keyboard: KeyboardConfig) -> Result<(), CoreError> {
        self.ensure_running()?;
        let mut kb = keyboard;
        kb.brightness = kb.brightness.min(100);
        self.config.keyboard = kb;
        self.persist_config();
        Ok(())
    }

    fn set_usb_off_charging(&mut self, mode: UsbOffCharging) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.usb_off_charging = mode;
        self.persist_config();
        Ok(())
    }

    fn set_lcd_overdrive(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.config.lcd_overdrive = enabled;
        self.config.active_profile_mut().lcd_overdrive = enabled;
        self.persist_config();
        Ok(())
    }

    fn set_boot_sound(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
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

    fn release_dgpu_process_for(&mut self, pid: u32, _caller_uid: u32) -> Result<(), CoreError> {
        self.ensure_running()?;
        // Simulated processes have no owner.
        self.release_dgpu_process(pid)
    }

    fn release_dgpu_process(&mut self, pid: u32) -> Result<(), CoreError> {
        self.ensure_running()?;
        if pid == DISCORD_PID && self.sim.discord_gpu_hog {
            self.sim.discord_gpu_hog = false;
            self.recompute_derived_instant();
            return Ok(());
        }
        Err(CoreError::ProcessNotFound(pid))
    }

    fn report_display(&mut self, report: DisplayReport) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.display_report.store(report, Instant::now())
    }

    fn set_sim_hdmi(&mut self, connected: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.sim.hdmi_connected = connected;
        self.recompute_derived_instant();
        Ok(())
    }

    fn set_sim_discord_hog(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.sim.discord_gpu_hog = enabled;
        self.recompute_derived_instant();
        Ok(())
    }

    fn set_sim_ac_power(&mut self, on_ac: bool) -> Result<(), CoreError> {
        self.ensure_running()?;
        let was_ac = self.sim.on_ac_power;
        self.sim.on_ac_power = on_ac;
        if was_ac != on_ac {
            self.rules.set_on_battery(!on_ac);
            self.follow_rules();
        }
        self.recompute_derived_instant();
        Ok(())
    }

    fn set_sim_workload(&mut self, workload: MockWorkload) -> Result<(), CoreError> {
        self.ensure_running()?;
        self.sim.workload = workload;
        self.rules.set_workload(match workload {
            MockWorkload::Gaming => Some(Rule::Gaming),
            MockWorkload::LocalLlm => Some(Rule::LocalLlm),
            _ => None,
        });
        self.follow_rules();
        self.recompute_derived_instant();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_mode_sleeps_dgpu_only_when_hdmi_and_discord_are_clear() {
        let mut backend = MockNitro16Backend::in_memory();
        backend.set_sim_ac_power(false).unwrap();
        backend.set_chord(ChordId::Low).unwrap();

        // Initially discord_gpu_hog is true -> dGPU stays awake, higher battery draw.
        let snap_hog = backend.snapshot();
        assert_eq!(snap_hog.telemetry.dgpu_power_state, DgpuPowerState::D0Active);
        assert!(snap_hog.telemetry.battery_power_w > 18.0);
        assert!(snap_hog
            .telemetry
            .dgpu_processes
            .iter()
            .any(|p| p.pid == DISCORD_PID));

        // Release discord-phoenix -> HDMI is off so dGPU sleeps to D3cold 0W.
        backend.release_dgpu_process(DISCORD_PID).unwrap();
        let snap_sleep = backend.snapshot();
        assert_eq!(snap_sleep.telemetry.dgpu_power_state, DgpuPowerState::D3Cold);
        assert_eq!(snap_sleep.telemetry.dgpu_power_w, 0.0);
        assert!(snap_sleep.telemetry.battery_power_w < 11.0);
        assert!(snap_sleep.telemetry.estimated_hours_remaining.unwrap() > 6.5);

        // Connect HDMI-A-2 -> blocks D3cold even in Low mode.
        backend.set_sim_hdmi(true).unwrap();
        let snap_hdmi = backend.snapshot();
        assert_eq!(snap_hdmi.telemetry.dgpu_power_state, DgpuPowerState::D0Active);
        assert!(snap_hdmi
            .telemetry
            .dgpu_wake_reasons
            .iter()
            .any(|r| r.contains("HDMI-A-2")));
        assert!(snap_hdmi
            .telemetry
            .warnings
            .iter()
            .any(|w| w.contains("HDMI-A-2")));
    }

    #[test]
    fn automation_switches_chords_on_ac_and_workload() {
        let mut backend = MockNitro16Backend::in_memory();
        backend.set_sim_ac_power(false).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);

        backend.set_sim_ac_power(true).unwrap();
        backend.set_sim_workload(MockWorkload::LocalLlm).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::MaxLlm);
        assert_eq!(
            backend
                .snapshot()
                .config
                .profile(ChordId::MaxLlm)
                .dgpu_tgp_limit_w,
            90
        );

        backend.set_sim_workload(MockWorkload::Gaming).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max);
    }

    #[test]
    fn automation_ends_with_its_reason_and_is_not_saved() {
        let t = crate::testutil::TempTree::new("mock-auto");
        let path = t.base.join("config.toml");
        let saved = || PowerChordConfig::load_from_path(&path).unwrap().active_chord;
        let mut backend = MockNitro16Backend::new(Some(path.clone()));
        backend.set_chord(ChordId::Medium).unwrap();
        backend.set_sim_ac_power(false).unwrap();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Low, ChordId::Medium));
        backend.set_sim_workload(MockWorkload::Gaming).unwrap();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Max, ChordId::Medium));
        backend.set_sim_workload(MockWorkload::Idle).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);
        backend.set_sim_ac_power(true).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);

        // A manual choice during automation is the user's.
        backend.set_sim_ac_power(false).unwrap();
        backend.set_chord(ChordId::Max).unwrap();
        backend.set_sim_ac_power(true).unwrap();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Max, ChordId::Max));

        // A hold wins; what changed meanwhile counts once it ends.
        backend.set_chord_hold(Some(ChordId::Medium)).unwrap();
        backend.set_sim_ac_power(false).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Medium);
        backend.set_chord_hold(None).unwrap();
        assert_eq!((backend.snapshot().active_chord, saved()), (ChordId::Low, ChordId::Max));
    }

    #[test]
    fn a_manual_switch_saves_the_overdrive_of_the_chosen_profile() {
        let t = crate::testutil::TempTree::new("mock-derived");
        let path = t.base.join("config.toml");
        let mut backend = MockNitro16Backend::new(Some(path.clone()));
        for profile in backend.config.profiles.values_mut() {
            profile.lcd_overdrive = profile.id == ChordId::Max;
        }
        let saved = || {
            let saved = PowerChordConfig::load_from_path(&path).unwrap();
            (saved.active_chord, saved.lcd_overdrive)
        };
        backend.set_chord(ChordId::Max).unwrap();
        assert_eq!(saved(), (ChordId::Max, true));
        backend.set_chord_hold(Some(ChordId::Medium)).unwrap();
        backend.set_chord(ChordId::Low).unwrap();
        assert_eq!(saved(), (ChordId::Low, false));
    }

    #[test]
    fn tgp_limit_validates_bounds() {
        let mut backend = MockNitro16Backend::in_memory();
        assert!(backend.set_dgpu_tgp_limit(44).is_err());
        assert!(backend.set_dgpu_tgp_limit(141).is_err());
        assert!(backend.set_dgpu_tgp_limit(95).is_ok());
        assert_eq!(
            backend.snapshot().config.active_profile().dgpu_tgp_limit_w,
            95
        );
    }

    #[test]
    fn tick_advances_state_smoothly() {
        let mut backend = MockNitro16Backend::in_memory();
        backend.set_sim_workload(MockWorkload::Gaming).unwrap();
        for _ in 0..5 {
            backend.tick();
        }
        let snap = backend.snapshot();
        assert_eq!(snap.tick_count, 5);
        assert!(snap.telemetry.cpu_temp_c >= 36.0 && snap.telemetry.cpu_temp_c <= 84.0);
        assert!(snap.telemetry.gpu_temp_c >= 36.0 && snap.telemetry.gpu_temp_c <= 84.0);
        assert!(snap.telemetry.cpu_fan_rpm <= 5400);
        assert!(snap.telemetry.gpu_fan_rpm <= 5400);
    }
}
