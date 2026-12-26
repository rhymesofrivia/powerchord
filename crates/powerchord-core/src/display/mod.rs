//! Display modes and refresh rates of the running desktop session.
//!
//! Everything here runs in the *user session*; the root daemon cannot see the compositor.
//! The profile's `display_refresh_hz` is a request. The session writer ([`sync`]) decides
//! whether an advertised mode satisfies it ([`policy`]), switches and verifies ([`apply`]),
//! and reports what the compositor really runs ([`report`]) back to the daemon.
//!
//! Refresh rates are integer millihertz everywhere; [`hz_to_mhz`] is the only conversion.

pub mod apply;
mod hyprland;
mod kde;
pub mod policy;
pub mod report;
pub mod runner;
mod sway;
pub mod sync;
mod undo;
mod xrandr;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

pub use apply::{
    apply_refresh, plan_switch, query_outputs, settle_switch, ApplyOutcome, PendingSwitch,
};
pub use policy::{decide, internal_panel, matches_nominal, Decision, DisplayConfig, KeepReason};
pub use report::{
    DisplayReport, DisplayReportSlot, DisplaySyncStatus, DisplayTelemetry, ObservedMode,
};
pub use runner::{CommandOutput, CommandRunner, CommandSpec, SystemRunner};
pub use sync::{SessionSync, SyncRequest, TopologySource, WriterLock};

/// Tool used to talk to the running desktop session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayBackendKind {
    KdeKscreen,
    Hyprland,
    Sway,
    X11Xrandr,
    Unknown,
}

impl fmt::Display for DisplayBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            DisplayBackendKind::KdeKscreen => "KDE / kscreen-doctor",
            DisplayBackendKind::Hyprland => "Hyprland / hyprctl",
            DisplayBackendKind::Sway => "Sway / swaymsg",
            DisplayBackendKind::X11Xrandr => "X11 / xrandr",
            DisplayBackendKind::Unknown => "Algılanamadı",
        };
        f.write_str(label)
    }
}

/// Variable refresh behaviour, which is independent of the configured mode timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VariableRefresh {
    Off,
    Automatic,
    On,
}

impl fmt::Display for VariableRefresh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            VariableRefresh::Off => "kapalı",
            VariableRefresh::Automatic => "otomatik",
            VariableRefresh::On => "açık",
        })
    }
}

/// hyprctl lists modes with two decimals but reports the running rate in full.
pub(crate) const LISTED_RATE_ROUNDING_MHZ: u32 = 10;

/// One mode advertised by an output. `id` is the compositor's own identifier, used verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayMode {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub preferred: bool,
    pub interlaced: bool,
    /// How far the tool's own rounding can put `refresh_mhz` off. 0 for exact tools.
    pub rounding_mhz: u32,
}

impl DisplayMode {
    /// The very mode `other`: same timing and the same identity in the compositor.
    pub fn same_mode(&self, other: &DisplayMode) -> bool {
        self.id == other.id && self.same_timing(other)
    }

    /// Looks the same to the user, but may be another entry of the mode list.
    pub fn same_timing(&self, other: &DisplayMode) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.interlaced == other.interlaced
            && self.refresh_mhz.abs_diff(other.refresh_mhz)
                <= self.rounding_mhz.max(other.rounding_mhz)
    }
}

/// State of one connector as reported by the desktop.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayOutput {
    pub name: String,
    pub connected: bool,
    pub enabled: bool,
    pub current: Option<DisplayMode>,
    /// `false` when a custom modeline is active: it could not be restored after a switch.
    pub current_advertised: bool,
    pub modes: Vec<DisplayMode>,
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: String,
    pub mirrored: bool,
    pub variable_refresh: Option<VariableRefresh>,
    /// Remaining backend specific properties a refresh change must leave alone.
    pub settings: BTreeMap<String, String>,
}

impl DisplayOutput {
    pub fn is_internal(&self) -> bool {
        is_internal_panel_name(&self.name)
    }

    pub fn is_active(&self) -> bool {
        self.connected && self.enabled
    }

    /// Advertised progressive modes at the current resolution.
    pub fn modes_at_current_resolution(&self) -> impl Iterator<Item = &DisplayMode> {
        let size = self.current.as_ref().map(|m| (m.width, m.height));
        self.modes
            .iter()
            .filter(move |m| Some((m.width, m.height)) == size && !m.interlaced)
    }

    /// Distinct advertised rates at the current resolution, ascending.
    pub fn available_mhz(&self) -> Vec<u32> {
        let mut rates: Vec<u32> = self
            .modes_at_current_resolution()
            .map(|m| m.refresh_mhz)
            .collect();
        rates.sort_unstable();
        rates.dedup();
        rates
    }

    /// Name of the first property that differs, ignoring only the refresh rate if asked to.
    fn changed_property(&self, after: &DisplayOutput, ignore_refresh: bool) -> Option<String> {
        let current_changed = match (&self.current, &after.current) {
            (Some(a), Some(b)) if ignore_refresh => {
                (a.width, a.height, a.interlaced) != (b.width, b.height, b.interlaced)
            }
            (Some(a), Some(b)) => !a.same_mode(b),
            (None, None) => false,
            _ => true,
        };
        if self.enabled != after.enabled {
            Some("etkinlik".to_string())
        } else if current_changed {
            Some("mod".to_string())
        } else if (self.x, self.y) != (after.x, after.y) {
            Some("konum".to_string())
        } else if (self.scale - after.scale).abs() > 0.011 {
            Some("ölçek".to_string())
        } else if self.transform != after.transform {
            Some("döndürme".to_string())
        } else if self.mirrored != after.mirrored {
            Some("yansıtma".to_string())
        } else if self.variable_refresh != after.variable_refresh {
            Some("değişken yenileme (VRR)".to_string())
        } else {
            self.settings
                .iter()
                .find(|(key, value)| after.settings.get(*key) != Some(value))
                .map(|(key, _)| key.clone())
        }
    }
}

/// Returns `true` only for internal laptop panels — NEVER external `HDMI-*` / `DP-*` outputs.
pub fn is_internal_panel_name(name: &str) -> bool {
    name.starts_with("eDP") || name.starts_with("LVDS") || name.starts_with("DSI")
}

/// Connector names end up in tool arguments; anything unusual is never passed on.
pub(crate) fn is_safe_connector_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The single Hz to millihertz conversion. Rejects values no display can run.
pub fn hz_to_mhz(hz: f64) -> Option<u32> {
    (hz.is_finite() && (1.0..=1000.0).contains(&hz)).then(|| (hz * 1000.0).round() as u32)
}

/// `59940` -> `59.94`, `165000` -> `165`.
pub fn format_mhz(mhz: u32) -> String {
    let text = format!("{}.{:03}", mhz / 1000, mhz % 1000);
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Desktop session PowerChord is running in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopSession {
    Supported(DisplayBackendKind),
    /// No safe adapter. Carries the desktop name, empty when there is no graphical session.
    Unsupported(String),
}

impl DesktopSession {
    pub fn from_env() -> Self {
        Self::detect(|key| std::env::var(key).ok())
    }

    /// Picks exactly one tool from the session environment, so that no other tool is ever run.
    /// `XDG_CURRENT_DESKTOP` wins because the other variables can leak into nested sessions.
    pub fn detect(env: impl Fn(&str) -> Option<String>) -> Self {
        use DisplayBackendKind::*;
        let get = |key: &str| env(key).filter(|v| !v.trim().is_empty());
        let desktop = get("XDG_CURRENT_DESKTOP").unwrap_or_default();
        for entry in desktop.split(':') {
            match entry.trim().to_ascii_lowercase().as_str() {
                "kde" => return Self::Supported(KdeKscreen),
                "hyprland" => return Self::Supported(Hyprland),
                "sway" => return Self::Supported(Sway),
                _ => {}
            }
        }
        let x11 = match get("XDG_SESSION_TYPE") {
            Some(kind) if kind.eq_ignore_ascii_case("x11") => true,
            Some(kind) if kind.eq_ignore_ascii_case("wayland") => false,
            _ => get("DISPLAY").is_some() && get("WAYLAND_DISPLAY").is_none(),
        };
        if x11 {
            return Self::Supported(X11Xrandr);
        }
        if desktop.is_empty() {
            if get("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
                return Self::Supported(Hyprland);
            }
            if get("SWAYSOCK").is_some() {
                return Self::Supported(Sway);
            }
            if get("KDE_FULL_SESSION").is_some() {
                return Self::Supported(KdeKscreen);
            }
        }
        Self::Unsupported(desktop)
    }

    pub fn backend(&self) -> DisplayBackendKind {
        match self {
            Self::Supported(kind) => *kind,
            Self::Unsupported(_) => DisplayBackendKind::Unknown,
        }
    }

    pub fn unsupported_reason(&self) -> String {
        match self {
            Self::Unsupported(desktop) if !desktop.is_empty() => {
                format!("{desktop} masaüstünde ekran hızı denetimi desteklenmiyor")
            }
            _ => "grafik oturumu algılanamadı".to_string(),
        }
    }
}
