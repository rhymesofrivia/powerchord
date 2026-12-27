use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::fan::FanCurve;

/// The four core PowerChord operating modes ("chords").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChordId {
    Low,
    Medium,
    Max,
    MaxLlm,
}

impl ChordId {
    pub const ALL: [ChordId; 4] = [ChordId::Low, ChordId::Medium, ChordId::Max, ChordId::MaxLlm];

    pub const fn display_name_tr(self) -> &'static str {
        match self {
            ChordId::Low => "Düşük",
            ChordId::Medium => "Orta",
            ChordId::Max => "Unleashed",
            ChordId::MaxLlm => "Yüksek",
        }
    }

    pub const fn display_name_en(self) -> &'static str {
        match self {
            ChordId::Low => "Low",
            ChordId::Medium => "Medium",
            ChordId::Max => "Unleashed",
            ChordId::MaxLlm => "High",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ChordId::Low => "low",
            ChordId::Medium => "medium",
            ChordId::Max => "max",
            ChordId::MaxLlm => "max-llm",
        }
    }
}

impl fmt::Display for ChordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChordId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" | "med" | "balanced" => Ok(Self::Medium),
            "max" | "game" | "gaming" => Ok(Self::Max),
            "max-llm" | "maxllm" | "llm" => Ok(Self::MaxLlm),
            other => Err(format!("Unknown chord id: {other}")),
        }
    }
}

/// CPU Energy Performance Preference (`amd-pstate-epp` target values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuEpp {
    Power,
    BalancePower,
    BalancePerformance,
    Performance,
}

impl fmt::Display for CpuEpp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            CpuEpp::Power => "power",
            CpuEpp::BalancePower => "balance_power",
            CpuEpp::BalancePerformance => "balance_performance",
            CpuEpp::Performance => "performance",
        };
        f.write_str(s)
    }
}

/// Linux ACPI `platform_profile` target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlatformProfile {
    LowPower,
    Quiet,
    Balanced,
    BalancedPerformance,
    Performance,
}

impl fmt::Display for PlatformProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            PlatformProfile::LowPower => "low-power",
            PlatformProfile::Quiet => "quiet",
            PlatformProfile::Balanced => "balanced",
            PlatformProfile::BalancedPerformance => "balanced-performance",
            PlatformProfile::Performance => "performance",
        };
        f.write_str(s)
    }
}

/// Desired hybrid dGPU power state policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DgpuPolicy {
    Sleep,
    OnDemand,
    Active,
}

impl fmt::Display for DgpuPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            DgpuPolicy::Sleep => "sleep",
            DgpuPolicy::OnDemand => "on-demand",
            DgpuPolicy::Active => "active",
        };
        f.write_str(s)
    }
}

/// Fan control strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FanMode {
    Auto,
    Max,
    Custom,
}

impl fmt::Display for FanMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            FanMode::Auto => "auto",
            FanMode::Max => "max",
            FanMode::Custom => "custom",
        };
        f.write_str(s)
    }
}

impl FromStr for FanMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "max" => Ok(Self::Max),
            "custom" => Ok(Self::Custom),
            other => Err(format!("Unknown fan mode: {other}")),
        }
    }
}

/// Configurable rule set attached to a single `ChordId`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChordProfile {
    pub id: ChordId,
    pub cpu_epp: CpuEpp,
    pub cpu_boost: bool,
    pub platform_profile: PlatformProfile,
    pub dgpu_policy: DgpuPolicy,
    /// GPU power target in watts. A request, not a device limit; `0` keeps the firmware default.
    pub dgpu_tgp_limit_w: u16,
    /// Set once the user chooses the target. The built-in numbers describe the reference machine
    /// and are never applied to other hardware on their own.
    #[serde(default)]
    pub dgpu_tgp_user_set: bool,
    /// Optional explicit GPU graphics clock cap in MHz (`nvmlDeviceSetGpuLockedClocks(0, cap)`).
    /// `None` leaves GPU clocks automatic. Not a Watt guarantee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dgpu_clock_cap_mhz: Option<u32>,
    pub display_refresh_hz: u16,
    #[serde(default)]
    pub brightness_pct: Option<u8>,
    pub deep_power_save: bool,
    pub lcd_overdrive: bool,
    pub fan_mode: FanMode,
    pub cpu_fan_curve: FanCurve,
    pub gpu_fan_curve: FanCurve,
}

impl ChordProfile {
    /// Default configuration for the requested chord.
    pub fn default_for(id: ChordId) -> Self {
        match id {
            ChordId::Low => Self {
                id,
                cpu_epp: CpuEpp::Power,
                cpu_boost: false,
                platform_profile: PlatformProfile::LowPower,
                dgpu_policy: DgpuPolicy::Sleep,
                dgpu_tgp_limit_w: 45,
                dgpu_tgp_user_set: false,
                dgpu_clock_cap_mhz: None,
                display_refresh_hz: 60,
                brightness_pct: None,
                deep_power_save: true,
                lcd_overdrive: false,
                fan_mode: FanMode::Auto,
                cpu_fan_curve: FanCurve::default_cpu(),
                gpu_fan_curve: FanCurve::default_gpu(),
            },
            ChordId::Medium => Self {
                id,
                cpu_epp: CpuEpp::BalancePower,
                cpu_boost: true,
                platform_profile: PlatformProfile::Balanced,
                dgpu_policy: DgpuPolicy::OnDemand,
                dgpu_tgp_limit_w: 70,
                dgpu_tgp_user_set: false,
                dgpu_clock_cap_mhz: None,
                display_refresh_hz: 165,
                brightness_pct: None,
                deep_power_save: false,
                lcd_overdrive: false,
                fan_mode: FanMode::Auto,
                cpu_fan_curve: FanCurve::default_cpu(),
                gpu_fan_curve: FanCurve::default_gpu(),
            },
            ChordId::Max => Self {
                id,
                cpu_epp: CpuEpp::Performance,
                cpu_boost: true,
                platform_profile: PlatformProfile::Performance,
                dgpu_policy: DgpuPolicy::Active,
                dgpu_tgp_limit_w: 140,
                dgpu_tgp_user_set: false,
                dgpu_clock_cap_mhz: None,
                display_refresh_hz: 165,
                brightness_pct: None,
                deep_power_save: false,
                lcd_overdrive: true,
                fan_mode: FanMode::Auto,
                cpu_fan_curve: FanCurve::default_cpu(),
                gpu_fan_curve: FanCurve::default_gpu(),
            },
            ChordId::MaxLlm => Self {
                id,
                cpu_epp: CpuEpp::BalancePower,
                cpu_boost: false,
                platform_profile: PlatformProfile::BalancedPerformance,
                dgpu_policy: DgpuPolicy::Active,
                dgpu_tgp_limit_w: 90,
                dgpu_tgp_user_set: false,
                dgpu_clock_cap_mhz: None,
                display_refresh_hz: 165,
                brightness_pct: None,
                deep_power_save: false,
                lcd_overdrive: false,
                fan_mode: FanMode::Custom,
                cpu_fan_curve: FanCurve::quiet_llm_cpu(),
                gpu_fan_curve: FanCurve::quiet_llm_gpu(),
            },
        }
    }

    /// Whether the GPU power target was chosen by the user. Files from older versions have no
    /// marker: there, any value other than the built-in one must have been chosen.
    pub fn has_chosen_gpu_power(&self) -> bool {
        self.dgpu_tgp_limit_w > 0
            && (self.dgpu_tgp_user_set
                || self.dgpu_tgp_limit_w != Self::default_for(self.id).dgpu_tgp_limit_w)
    }
}
