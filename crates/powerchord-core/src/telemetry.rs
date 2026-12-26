use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::chord::ChordId;
use crate::config::PowerChordConfig;
use crate::control::ControlReport;
use crate::device::{DeviceCapabilities, DeviceInfo};
use crate::sensors::SensorTelemetry;
use crate::display::DisplayTelemetry;

/// Reported runtime power state for the discrete GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DgpuPowerState {
    D3Cold,
    D0Active,
}

impl fmt::Display for DgpuPowerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DgpuPowerState::D3Cold => f.write_str("D3cold"),
            DgpuPowerState::D0Active => f.write_str("D0 Active"),
        }
    }
}

/// Process currently keeping the dGPU awake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DgpuProcess {
    pub pid: u32,
    pub name: String,
    pub vram_mb: u32,
    pub note: String,
    #[serde(default)]
    pub releasable: bool,
    /// Start time in clock ticks since boot. Together with `pid` it names one process for good.
    /// Absent when unknown and in snapshots of older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<u64>,
}

/// Simulated system workload selector for testing automations and thermals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MockWorkload {
    Idle,
    Moderate,
    Gaming,
    LocalLlm,
}

impl fmt::Display for MockWorkload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            MockWorkload::Idle => "idle",
            MockWorkload::Moderate => "moderate",
            MockWorkload::Gaming => "gaming",
            MockWorkload::LocalLlm => "llm",
        };
        f.write_str(s)
    }
}

impl FromStr for MockWorkload {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "idle" => Ok(Self::Idle),
            "moderate" | "mod" | "balanced" => Ok(Self::Moderate),
            "gaming" | "game" => Ok(Self::Gaming),
            "llm" | "local-llm" | "localllm" => Ok(Self::LocalLlm),
            other => Err(format!("Unknown workload: {other}")),
        }
    }
}

/// Interactive scenario toggles exposed by the Phase 1 Nitro 16 simulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimScenarioState {
    pub hdmi_connected: bool,
    pub discord_gpu_hog: bool,
    pub on_ac_power: bool,
    pub workload: MockWorkload,
}

impl Default for SimScenarioState {
    fn default() -> Self {
        Self {
            hdmi_connected: false,
            discord_gpu_hog: true,
            on_ac_power: true,
            workload: MockWorkload::Idle,
        }
    }
}

/// Live sensor readings sampled each tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub cpu_temp_c: f32,
    pub gpu_temp_c: f32,
    pub cpu_usage_pct: f32,
    pub gpu_usage_pct: f32,
    pub cpu_fan_rpm: u16,
    pub gpu_fan_rpm: u16,
    pub cpu_fan_pct: u8,
    pub gpu_fan_pct: u8,
    pub dgpu_power_state: DgpuPowerState,
    pub dgpu_power_w: f32,
    pub dgpu_wake_reasons: Vec<String>,
    pub dgpu_processes: Vec<DgpuProcess>,
    pub battery_pct: f32,
    pub battery_power_w: f32,
    pub estimated_hours_remaining: Option<f32>,
    pub on_ac_power: bool,
    /// Legacy: the *requested* rate, despite its name. Older session agents apply this value, so
    /// it must never become 0 or an observation. Use `display` for the truth.
    pub active_refresh_hz: u16,
    /// Requested and observed display state. Absent in snapshots of older daemons.
    #[serde(default)]
    pub display: Option<DisplayTelemetry>,
    pub warnings: Vec<String>,
    /// Validity, source and age of the readings above, plus the individual channels. `None` when
    /// talking to a daemon that predates it. The plain fields above are 0 when a value is unknown.
    #[serde(default)]
    pub sensors: Option<SensorTelemetry>,
}

/// Full serialized snapshot returned by daemon IPC and Tauri commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemSnapshot {
    pub device: DeviceInfo,
    pub capabilities: DeviceCapabilities,
    pub config: PowerChordConfig,
    pub active_chord: ChordId,
    pub telemetry: TelemetrySnapshot,
    pub sim: SimScenarioState,
    pub backend_name: String,
    pub is_mock: bool,
    /// The receiver of this snapshot cannot change anything: either the backend writes nothing at
    /// all, or the daemon does not accept changes from this user.
    #[serde(default)]
    pub read_only: bool,
    pub tick_count: u64,
    /// Requested/applied/observed state per control. Empty when talking to an older daemon.
    #[serde(default)]
    pub controls: ControlReport,
}
