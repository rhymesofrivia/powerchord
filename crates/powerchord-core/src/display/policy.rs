//! Decides whether an advertised mode satisfies the requested refresh rate.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{format_mhz, is_safe_connector_name, DisplayMode, DisplayOutput};

/// Nominal match tolerance: 5 mHz per requested Hz, i.e. 0.5 %.
///
/// Panels advertise NTSC rates (59.94, 119.88, 143.856, 239.76: 0.1 % low) and pixel clock
/// rounding (59.87, 60.03, 164.96: up to 0.3 %). 0.5 % accepts all of them for 60, 120, 144, 165
/// and 240 Hz, while real neighbours such as 144 and 165 or 75 and 60 stay far apart.
pub const NOMINAL_TOLERANCE_MHZ_PER_HZ: u32 = 5;

/// Optional `[display]` table of the configuration. The defaults never substitute a rate and
/// never touch an external monitor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    /// Without a nominal match, use the closest advertised rate at the current resolution.
    pub allow_nearest_rate: bool,
    /// Exact names of external connectors (e.g. `HDMI-A-1`) that also follow the profile rate.
    pub external_connectors: Vec<String>,
}

/// Why the current mode was left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepReason {
    AlreadyActive,
    /// Only with `allow_nearest_rate`: no nominal match, and nothing closer than this.
    NearestActive,
    NoInternalPanel,
    PanelDisabled,
    MultiplePanels,
    Mirrored,
    CurrentModeUnknown,
    CustomMode,
    UnsafeName,
    NoMatch { target_hz: u16, available: Vec<u32> },
}

impl fmt::Display for KeepReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyActive => f.write_str("istenen hız zaten etkin"),
            Self::NearestActive => {
                f.write_str("istenen hız sunulmuyor; en yakın hız zaten etkin")
            }
            Self::NoInternalPanel => f.write_str("bağlı dahili panel yok"),
            Self::PanelDisabled => f.write_str("dahili panel kapalı (kapak veya ekran ayarı)"),
            Self::MultiplePanels => {
                f.write_str("birden fazla etkin dahili panel var; hiçbiri değiştirilmedi")
            }
            Self::Mirrored => f.write_str("ekran yansıtılıyor; mevcut mod korundu"),
            Self::CurrentModeUnknown => f.write_str("etkin mod okunamadı; değişiklik yapılmadı"),
            Self::CustomMode => {
                f.write_str("özel (listelenmeyen) bir mod etkin; mevcut mod korundu")
            }
            Self::UnsafeName => f.write_str("beklenmeyen çıkış adı; değişiklik yapılmadı"),
            Self::NoMatch {
                target_hz,
                available,
            } => {
                let rates: Vec<String> = available.iter().map(|&mhz| format_mhz(mhz)).collect();
                write!(
                    f,
                    "bu çözünürlükte {target_hz} Hz sunulmuyor (sunulan: {} Hz); mevcut mod korundu",
                    rates.join(", ")
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Keep(KeepReason),
    Switch(DisplayMode),
}

pub fn matches_nominal(refresh_mhz: u32, target_hz: u16) -> bool {
    let target = u32::from(target_hz);
    target > 0 && refresh_mhz.abs_diff(target * 1000) <= target * NOMINAL_TOLERANCE_MHZ_PER_HZ
}

/// The one enabled internal panel. Hybrid laptops can list a second, disconnected one.
pub fn internal_panel(outputs: &[DisplayOutput]) -> Result<&DisplayOutput, KeepReason> {
    let connected: Vec<&DisplayOutput> = outputs
        .iter()
        .filter(|o| o.is_internal() && o.connected)
        .collect();
    let mut active = connected.iter().filter(|o| o.enabled);
    match (active.next(), active.next()) {
        (Some(panel), None) => Ok(panel),
        (Some(_), Some(_)) => Err(KeepReason::MultiplePanels),
        _ if connected.is_empty() => Err(KeepReason::NoInternalPanel),
        _ => Err(KeepReason::PanelDisabled),
    }
}

/// Picks a mode for `output`, always at its current resolution.
pub fn decide(
    output: &DisplayOutput,
    outputs: &[DisplayOutput],
    target_hz: u16,
    config: &DisplayConfig,
) -> Decision {
    if !is_safe_connector_name(&output.name) {
        return Decision::Keep(KeepReason::UnsafeName);
    }
    let Some(current) = &output.current else {
        return Decision::Keep(KeepReason::CurrentModeUnknown);
    };
    // The running mode wins over a "better" match: no pointless 59.94 <-> 60 mode set.
    if matches_nominal(current.refresh_mhz, target_hz) {
        return Decision::Keep(KeepReason::AlreadyActive);
    }
    let shares_position = outputs.iter().any(|other| {
        other.name != output.name
            && other.is_active()
            && (other.x, other.y) == (output.x, output.y)
    });
    if output.mirrored || shares_position {
        return Decision::Keep(KeepReason::Mirrored);
    }
    if !output.current_advertised {
        return Decision::Keep(KeepReason::CustomMode);
    }
    let target_mhz = u32::from(target_hz) * 1000;
    let closest = output
        .modes_at_current_resolution()
        .filter(|mode| {
            target_hz > 0
                && (config.allow_nearest_rate || matches_nominal(mode.refresh_mhz, target_hz))
        })
        .min_by_key(|mode| (mode.refresh_mhz.abs_diff(target_mhz), !mode.preferred));
    match closest {
        Some(mode) if mode.same_timing(current) => Decision::Keep(KeepReason::NearestActive),
        Some(mode) => Decision::Switch(mode.clone()),
        None => Decision::Keep(KeepReason::NoMatch {
            target_hz,
            available: output.available_mhz(),
        }),
    }
}
