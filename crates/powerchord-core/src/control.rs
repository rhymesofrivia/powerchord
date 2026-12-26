//! Vendor-neutral control-state model and the single sysfs write path.
//!
//! A saved profile is a *request*. For every control the backend reports what was requested,
//! what it selected from the supported choices, what it wrote and what it read back, so a
//! client never has to guess whether a preference reached the hardware.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::battery::BatterySummary;
use crate::cpu::CpuPowerDomain;
use crate::gpu::GpuDevice;

/// Control identifiers are plain strings on the wire so newer daemons can add controls without
/// breaking older clients.
pub mod control_id {
    pub const GPU_POWER_LIMIT: &str = "gpu-power-limit";
    pub const GPU_CLOCK_LIMIT: &str = "gpu-clock-limit";
    pub const GPU_RUNTIME_PM: &str = "gpu-runtime-pm";
    pub const CPU_GOVERNOR: &str = "cpu-governor";
    pub const CPU_EPP: &str = "cpu-epp";
    pub const CPU_BOOST: &str = "cpu-boost";
    pub const CPU_PACKAGE_POWER: &str = "cpu-package-power";
    pub const PLATFORM_PROFILE: &str = "platform-profile";
    pub const PCIE_ASPM: &str = "pcie-aspm";
    pub const AUDIO_POWER_SAVE: &str = "audio-power-save";
    pub const WIFI_POWER_SAVE: &str = "wifi-power-save";
    pub const BRIGHTNESS: &str = "brightness";
    pub const BATTERY_CHARGE_LIMIT: &str = "battery-charge-limit";
    pub const LCD_OVERDRIVE: &str = "lcd-overdrive";
    pub const USB_OFF_CHARGING: &str = "usb-off-charging";
    pub const BOOT_SOUND: &str = "boot-sound";
    pub const KEYBOARD: &str = "keyboard";
}

/// A control value. Power is always an integer number of milliwatts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ControlValue {
    Number(i64),
    Text(String),
}

impl From<&str> for ControlValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

impl From<String> for ControlValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<u32> for ControlValue {
    fn from(value: u32) -> Self {
        Self::Number(value.into())
    }
}

/// Outcome of the last attempt to satisfy a request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ControlStatus {
    /// Selected value was confirmed by reading it back.
    Applied,
    /// In force on some parts of the device only; the others do not offer the choice.
    Partial,
    /// No request is in force; firmware or driver defaults stay in control.
    FirmwareDefault,
    /// Will be evaluated later, for example when a sleeping GPU wakes on its own.
    Deferred,
    /// The request is outside the current limits. Nothing was written for it.
    Rejected,
    Unsupported,
    Failed,
    /// The write was accepted but the hardware reports a different value.
    Mismatch,
    /// The write was accepted, but the hardware cannot tell what is in force now.
    Unverified,
    ObservedOnly,
    ReadOnly,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRange {
    pub min: i64,
    pub max: i64,
    #[serde(default)]
    pub step: Option<i64>,
    #[serde(default)]
    pub default: Option<i64>,
}

/// Requested, selected, applied and observed value of one control on one device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlState {
    pub id: String,
    /// Stable device identity (PCI address with IDs, power-supply name, ...), never `cardN`.
    pub device: String,
    pub unit: String,
    pub choices: Vec<String>,
    pub range: Option<ControlRange>,
    pub requested: Option<ControlValue>,
    pub selected: Option<ControlValue>,
    pub applied: Option<ControlValue>,
    pub observed: Option<ControlValue>,
    pub source: String,
    pub status: ControlStatus,
    pub reason: Option<String>,
}

impl ControlState {
    pub fn new(id: &str, device: &str, unit: &str, source: &str) -> Self {
        Self {
            id: id.to_string(),
            device: device.to_string(),
            unit: unit.to_string(),
            source: source.to_string(),
            ..Self::default()
        }
    }

    pub fn finish(mut self, status: ControlStatus, reason: impl Into<Option<String>>) -> Self {
        self.status = status;
        self.reason = reason.into();
        self
    }

    /// True when a request was made but did not take effect as asked.
    pub fn is_problem(&self) -> bool {
        matches!(self.status, ControlStatus::Failed | ControlStatus::Mismatch)
    }
}

/// Additive hardware report attached to `SystemSnapshot`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlReport {
    pub controls: Vec<ControlState>,
    pub gpus: Vec<GpuDevice>,
    pub cpu_power: Vec<CpuPowerDomain>,
    pub battery: BatterySummary,
}

impl ControlReport {
    pub fn control(&self, id: &str) -> Option<&ControlState> {
        self.controls.iter().find(|c| c.id == id)
    }
}

pub(crate) fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub(crate) fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

/// Whether the attribute advertises a write permission. Existence alone proves nothing.
pub(crate) fn is_writable_attr(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o222 != 0)
}

/// Writes an existing attribute. Never creates a file, unlike `fs::write`.
pub(crate) fn sysfs_write(path: &Path, value: &str) -> io::Result<()> {
    #[cfg(test)]
    if let Some(result) = fault::intercept(path, value) {
        return result;
    }
    OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?
        .write_all(value.as_bytes())
}

pub(crate) const UNVERIFIED: &str = "yazıldı, ancak donanım geçerli değeri bildirmiyor";

/// Result of a write followed by a read of the same attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WriteResult {
    Confirmed,
    Mismatch(String),
    /// Accepted, but the attribute gives no answer when read back.
    Unverified,
    Failed(String),
}

/// Writes `value` unless it is already active, then reads it back through `read`.
pub(crate) fn write_verified(
    path: &Path,
    value: &str,
    read: impl Fn(&Path) -> Option<String>,
) -> WriteResult {
    let read = |path: &Path| read(path).filter(|seen| !seen.is_empty());
    if read(path).as_deref() == Some(value) {
        return WriteResult::Confirmed;
    }
    if let Err(err) = sysfs_write(path, value) {
        return WriteResult::Failed(err.to_string());
    }
    match read(path) {
        Some(observed) if observed == value => WriteResult::Confirmed,
        Some(observed) => WriteResult::Mismatch(observed),
        None => WriteResult::Unverified,
    }
}

/// Selected entry of a bracketed list such as `Fast Standard [Long_Life]`.
pub(crate) fn bracketed_choice(raw: &str) -> Option<String> {
    raw.split_whitespace().find_map(|token| {
        token
            .strip_prefix('[')?
            .strip_suffix(']')
            .map(str::to_string)
    })
}

pub(crate) fn list_choices(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(|s| s.trim_matches(|c| c == '[' || c == ']').to_string())
        .collect()
}

/// Per-thread write log and fault injection, so tests can assert on exact writes.
#[cfg(test)]
pub(crate) mod fault {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[derive(Clone)]
    pub enum Fault {
        Errno(i32),
        /// Accept the write but keep the old value.
        Ignore,
        /// Accept the write and do something else as well, like a driver with side effects.
        Also(std::rc::Rc<dyn Fn()>),
    }

    thread_local! {
        static FAULTS: RefCell<HashMap<PathBuf, Fault>> = RefCell::default();
        static LOG: RefCell<Vec<(PathBuf, String)>> = RefCell::default();
    }

    pub fn inject(path: &Path, fault: Fault) {
        FAULTS.with_borrow_mut(|f| f.insert(path.to_path_buf(), fault));
    }

    pub fn clear() {
        FAULTS.with_borrow_mut(HashMap::clear);
        LOG.with_borrow_mut(Vec::clear);
    }

    /// Values written (or attempted) to paths ending in `suffix`, in order.
    pub fn writes(suffix: &str) -> Vec<String> {
        LOG.with_borrow(|log| {
            log.iter()
                .filter(|(p, _)| p.ends_with(suffix))
                .map(|(_, v)| v.clone())
                .collect()
        })
    }

    pub fn write_count() -> usize {
        LOG.with_borrow(Vec::len)
    }

    pub(super) fn intercept(path: &Path, value: &str) -> Option<io::Result<()>> {
        LOG.with_borrow_mut(|log| log.push((path.to_path_buf(), value.to_string())));
        FAULTS.with_borrow(|f| {
            f.get(path).and_then(|fault| match fault {
                Fault::Errno(code) => Some(Err(io::Error::from_raw_os_error(*code))),
                Fault::Ignore => Some(Ok(())),
                Fault::Also(effect) => {
                    effect();
                    None
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_status_values_do_not_break_older_clients() {
        let state: ControlState = serde_json::from_str(
            r#"{"id":"future","status":"some-new-state","requested":70000,"extra":1}"#,
        )
        .unwrap();
        assert_eq!(state.status, ControlStatus::Unknown);
        assert_eq!(state.requested, Some(ControlValue::Number(70_000)));
    }

    #[test]
    fn bracketed_lists_are_parsed() {
        let raw = "Fast Standard [Long_Life]";
        assert_eq!(bracketed_choice(raw).as_deref(), Some("Long_Life"));
        assert_eq!(list_choices(raw), ["Fast", "Standard", "Long_Life"]);
        assert_eq!(bracketed_choice("auto"), None);
    }
}
