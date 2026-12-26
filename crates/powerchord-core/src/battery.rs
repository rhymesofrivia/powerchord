//! Battery and external-power readings, and the charge-limit interfaces.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::control::{
    bracketed_choice, is_writable_attr, list_choices, read_trimmed, read_u64, write_verified,
    WriteResult,
};

/// How a charge limit is defined. Only the first kind is a percentage PowerChord chooses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChargeLimitKind {
    /// `charge_control_end_threshold`: charging stops at an explicit percentage.
    PercentThreshold,
    /// `charge_types` with `Long_Life`: the firmware decides where charging stops.
    LongLife,
    /// Lenovo `conservation_mode`: the firmware decides where charging stops.
    Conservation,
    /// Vendor on/off health mode reached through a vendor provider.
    VendorHealthMode,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChargeLimitInfo {
    pub kind: ChargeLimitKind,
    /// Stop percentage, only when it is explicitly programmed.
    pub percent: Option<u8>,
    pub devices: Vec<String>,
    /// Whether a limit of at most 80%, or the firmware mode, is on. `None` when unreadable or
    /// when batteries disagree.
    pub enabled: Option<bool>,
    /// What each device in `devices` reports.
    pub observations: Vec<ChargeLimitObservation>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChargeLimitObservation {
    pub device: String,
    /// Stop percentage of a threshold control.
    pub percent: Option<u8>,
    /// `None` when unreadable.
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatteryUnit {
    pub name: String,
    pub present: bool,
    pub status: Option<String>,
    pub pct: Option<f32>,
    pub energy_wh: Option<f32>,
    pub full_wh: Option<f32>,
    pub design_wh: Option<f32>,
    /// Positive while discharging, negative while charging.
    pub power_w: Option<f32>,
    /// Active `charge_behaviour`. `inhibit-charge` stops charging entirely; it is not a limit.
    pub charge_behaviour: Option<String>,
}

/// Combined view of the system batteries. `None` always means unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatterySummary {
    pub external_power: Option<bool>,
    pub pct: Option<f32>,
    /// Net flow: positive while discharging, negative while charging.
    pub power_w: Option<f32>,
    pub design_wh: Option<f32>,
    pub hours_remaining: Option<f32>,
    pub units: Vec<BatteryUnit>,
    pub charge_limit: Option<ChargeLimitInfo>,
}

fn supplies(root: &Path) -> Vec<(String, PathBuf)> {
    let mut list: Vec<(String, PathBuf)> = fs::read_dir(root.join("class/power_supply"))
        .map(|entries| {
            entries
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect()
        })
        .unwrap_or_default();
    list.sort();
    list
}

/// Peripheral supplies (headsets, mice, a port powering a phone) carry another scope.
fn is_system_scope(path: &Path) -> bool {
    read_trimmed(&path.join("scope")).is_none_or(|s| s == "System" || s == "Unknown")
}

fn read_unit(name: String, path: &Path) -> BatteryUnit {
    let positive = |attr: &str| read_u64(&path.join(attr)).filter(|&v| v > 0);
    let present = read_u64(&path.join("present")) != Some(0);
    if !present {
        return BatteryUnit { name, ..BatteryUnit::default() };
    }
    let status = read_trimmed(&path.join("status"));
    let voltage_now = positive("voltage_now");
    // One voltage for all charge-based values keeps their ratio exact.
    let voltage = positive("voltage_min_design").or(voltage_now);
    let energy = |energy_attr: &str, charge_attr: &str| -> Option<f32> {
        if let Some(uwh) = read_u64(&path.join(energy_attr)) {
            return Some((uwh as f64 / 1e6) as f32);
        }
        let uah = read_u64(&path.join(charge_attr))?;
        Some((uah as f64 * voltage? as f64 / 1e12) as f32)
    };
    let signed = |attr: &str| {
        read_trimmed(&path.join(attr)).and_then(|raw| raw.parse::<i64>().ok())
    };
    let magnitude = signed("power_now")
        .map(|uw| uw.unsigned_abs() as f64 / 1e6)
        .or_else(|| {
            let ua = signed("current_now")?.unsigned_abs();
            Some(ua as f64 * voltage_now? as f64 / 1e12)
        });
    // The sign of the raw value is driver specific, the status is not.
    let power_w = match status.as_deref() {
        Some("Discharging") => magnitude,
        Some("Charging") => magnitude.map(|w| -w),
        Some("Full" | "Not charging") => Some(magnitude.unwrap_or(0.0)),
        _ => magnitude,
    }
    .map(|w| w as f32);

    let known = |wh: Option<f32>| wh.filter(|&v| v > 0.0);
    let energy_wh = energy("energy_now", "charge_now");
    let full_wh = known(energy("energy_full", "charge_full"));
    let design_wh = known(energy("energy_full_design", "charge_full_design"));
    let pct = read_u64(&path.join("capacity"))
        .filter(|&c| c <= 100)
        .map(|c| c as f32)
        .or_else(|| Some((energy_wh? / full_wh? * 100.0).clamp(0.0, 100.0)));
    BatteryUnit {
        name,
        present,
        status,
        pct,
        energy_wh,
        full_wh,
        design_wh,
        power_w,
        charge_behaviour: read_trimmed(&path.join("charge_behaviour"))
            .as_deref()
            .and_then(bracketed_choice),
    }
}

/// Sum over all units, or `None` if any of them is unknown: a partial sum would mislead.
fn total(units: &[&BatteryUnit], value: impl Fn(&BatteryUnit) -> Option<f32>) -> Option<f32> {
    if units.is_empty() {
        return None;
    }
    units.iter().map(|u| value(u)).sum()
}

fn external_power(root: &Path, batteries: &[&BatteryUnit]) -> Option<bool> {
    let mut mains_offline = false;
    for (_, path) in supplies(root) {
        let kind = read_trimmed(&path.join("type")).unwrap_or_default();
        let is_mains = kind == "Mains";
        // USB-C chargers can be the only supply; older kernels use USB_PD, USB_DCP, ...
        if !is_mains && !(kind.starts_with("USB") || kind == "Wireless") {
            continue;
        }
        if !is_system_scope(&path) {
            continue;
        }
        match read_u64(&path.join("online")) {
            Some(0) => mains_offline |= is_mains,
            Some(_) => return Some(true),
            None => {}
        }
    }
    let any = |status: &str| batteries.iter().any(|b| b.status.as_deref() == Some(status));
    if any("Charging") {
        // Energy is flowing in, whatever the adapter driver says.
        return Some(true);
    }
    if mains_offline || any("Discharging") {
        return Some(false);
    }
    // An idle battery ("Full", "Not charging") may sit at a charge limit on AC or simply rest
    // between two readings, and idle USB ports say nothing about a barrel adapter.
    None
}

pub(crate) fn read_battery_summary(root: &Path) -> BatterySummary {
    let units: Vec<BatteryUnit> = supplies(root)
        .into_iter()
        .filter(|(_, path)| {
            read_trimmed(&path.join("type")).as_deref() == Some("Battery") && is_system_scope(path)
        })
        .map(|(name, path)| read_unit(name, &path))
        .collect();
    let present: Vec<&BatteryUnit> = units.iter().filter(|u| u.present).collect();

    let energy = total(&present, |u| u.energy_wh);
    let full = total(&present, |u| u.full_wh.or(u.design_wh));
    let pct = match present.as_slice() {
        [] => None,
        [only] => only.pct,
        // Batteries differ in size: weigh by energy instead of averaging percentages.
        _ => energy
            .zip(full)
            .filter(|(_, full)| *full > 0.0)
            .map(|(now, full)| (now / full * 100.0).clamp(0.0, 100.0)),
    };
    let power_w = total(&present, |u| u.power_w);
    let external_power = external_power(root, &present);
    let discharging = present.iter().any(|u| u.status.as_deref() == Some("Discharging"));
    let hours_remaining = energy
        .zip(power_w)
        .filter(|(wh, w)| discharging && *w > 0.5 && *wh > 0.0)
        .map(|(wh, w)| (wh / w).clamp(0.1, 24.0));

    BatterySummary {
        external_power,
        pct,
        power_w,
        design_wh: total(&present, |u| u.design_wh),
        hours_remaining,
        charge_limit: None,
        units,
    }
}

fn percentage(value: &str) -> Option<u8> {
    value.parse().ok().filter(|p| (1..=100).contains(p))
}

#[derive(Debug, Clone)]
struct ChargeTarget {
    device: String,
    path: PathBuf,
}

/// One charge-limit interface, possibly spanning several batteries.
///
/// `charge_behaviour` is deliberately not one of them: `inhibit-charge` stops charging at any
/// level, so presenting it as an 80% limit would leave the battery draining.
#[derive(Debug, Clone)]
pub(crate) struct ChargeLimit {
    kind: ChargeLimitKind,
    targets: Vec<ChargeTarget>,
    off: String,
}

impl ChargeLimitInfo {
    /// Whether each device is in the state of the 80% switch, or `None` where it is unreadable. A
    /// percentage has to be exact: 65% is neither the limit asked for nor no limit.
    pub(crate) fn matches(&self, wanted: bool) -> impl Iterator<Item = Option<bool>> + '_ {
        let explicit = self.kind == ChargeLimitKind::PercentThreshold;
        self.observations.iter().map(move |o| {
            if explicit {
                Some(o.percent? == if wanted { 80 } else { 100 })
            } else {
                Some(o.enabled? == wanted)
            }
        })
    }

    /// Everything observed, for a person to read.
    pub fn describe(&self) -> String {
        let one = |o: &ChargeLimitObservation| match (o.percent, o.enabled) {
            (Some(percent), _) => format!("{} %{percent}", o.device),
            (None, Some(true)) => format!("{} açık", o.device),
            (None, Some(false)) => format!("{} kapalı", o.device),
            (None, None) => format!("{} okunamıyor", o.device),
        };
        self.observations.iter().map(one).collect::<Vec<_>>().join(", ")
    }
}

impl ChargeLimit {
    /// Standard kernel interfaces; an explicit percentage is preferred over firmware modes.
    pub fn probe(root: &Path) -> Option<Self> {
        let batteries: Vec<(String, PathBuf)> = supplies(root)
            .into_iter()
            .filter(|(name, path)| match read_trimmed(&path.join("type")) {
                Some(kind) => kind == "Battery" && is_system_scope(path),
                None => name.starts_with("BAT"),
            })
            .collect();
        let with_attr = |attr: &str| -> Vec<ChargeTarget> {
            batteries
                .iter()
                .map(|(device, dir)| ChargeTarget { device: device.clone(), path: dir.join(attr) })
                .filter(|t| is_writable_attr(&t.path))
                .collect()
        };

        let thresholds = with_attr("charge_control_end_threshold");
        if !thresholds.is_empty() {
            return Some(Self::new(ChargeLimitKind::PercentThreshold, thresholds, "100"));
        }

        let offered = |t: &ChargeTarget| list_choices(&read_trimmed(&t.path).unwrap_or_default());
        let types: Vec<ChargeTarget> = with_attr("charge_types")
            .into_iter()
            .filter(|t| {
                let choices = offered(t);
                ["Long_Life", "Standard"].iter().all(|c| choices.iter().any(|o| o == c))
            })
            .collect();
        if !types.is_empty() {
            return Some(Self::new(ChargeLimitKind::LongLife, types, "Standard"));
        }

        let mut modes: Vec<ChargeTarget> =
            fs::read_dir(root.join("bus/platform/drivers/ideapad_acpi"))
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|e| ChargeTarget {
                            device: e.file_name().to_string_lossy().into_owned(),
                            path: e.path().join("conservation_mode"),
                        })
                        .filter(|t| is_writable_attr(&t.path))
                        .collect()
                })
                .unwrap_or_default();
        modes.sort_by(|a, b| a.device.cmp(&b.device));
        (!modes.is_empty()).then(|| Self::new(ChargeLimitKind::Conservation, modes, "0"))
    }

    /// A vendor provider's `1`/`0` health-mode switch.
    pub fn vendor_switch(path: PathBuf) -> Option<Self> {
        is_writable_attr(&path).then(|| {
            let device = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let target = ChargeTarget { device, path };
            Self::new(ChargeLimitKind::VendorHealthMode, vec![target], "0")
        })
    }

    fn new(kind: ChargeLimitKind, targets: Vec<ChargeTarget>, off: &str) -> Self {
        Self { kind, targets, off: off.to_string() }
    }

    fn on_value(&self) -> &'static str {
        match self.kind {
            ChargeLimitKind::PercentThreshold => "80",
            ChargeLimitKind::LongLife => "Long_Life",
            _ => "1",
        }
    }

    fn read(&self, path: &Path) -> Option<String> {
        let raw = read_trimmed(path)?;
        match self.kind {
            ChargeLimitKind::LongLife => bracketed_choice(&raw),
            _ => Some(raw).filter(|r| !r.is_empty()),
        }
    }

    fn is_on(&self, value: &str) -> Option<bool> {
        match self.kind {
            ChargeLimitKind::PercentThreshold => percentage(value).map(|p| p <= 80),
            ChargeLimitKind::LongLife => Some(value == "Long_Life"),
            _ => match value {
                "1" => Some(true),
                "0" => Some(false),
                // Vendor drivers use other values for "unknown".
                _ => None,
            },
        }
    }

    pub fn info(&self) -> ChargeLimitInfo {
        let explicit = self.kind == ChargeLimitKind::PercentThreshold;
        let observations: Vec<ChargeLimitObservation> = self
            .targets
            .iter()
            .map(|target| {
                let value = self.read(&target.path);
                ChargeLimitObservation {
                    device: target.device.clone(),
                    percent: value.as_deref().filter(|_| explicit).and_then(percentage),
                    enabled: value.as_deref().and_then(|v| self.is_on(v)),
                }
            })
            .collect();
        let first = &observations[0];
        let percent =
            first.percent.filter(|_| observations.iter().all(|o| o.percent == first.percent));
        let enabled =
            first.enabled.filter(|_| observations.iter().all(|o| o.enabled == first.enabled));
        ChargeLimitInfo {
            kind: self.kind,
            percent,
            devices: self.targets.iter().map(|t| t.device.clone()).collect(),
            enabled,
            observations,
        }
    }

    /// Switches every battery or none: if one refuses, the ones already changed are put back.
    /// If that also fails, the error says exactly which battery ended up in which state.
    pub fn set(&self, enabled: bool) -> Result<(), String> {
        let value = if enabled { self.on_value() } else { &self.off };
        // Know every original before touching anything, or a later failure cannot be undone.
        let mut originals = Vec::new();
        for target in &self.targets {
            let before = self.read(&target.path).ok_or_else(|| {
                format!(
                    "{} için şu anki şarj sınırı okunamıyor; hiçbir bataryaya yazılmadı",
                    target.device
                )
            })?;
            originals.push((target, before));
        }
        let mut changed: Vec<(&ChargeTarget, String)> = Vec::new();
        for (target, before) in originals {
            if before == value {
                continue;
            }
            let failure = match write_verified(&target.path, value, |p| self.read(p)) {
                WriteResult::Confirmed => None,
                // Vendor "unknown": the driver accepted the write, and the state is reported as
                // unverified as long as it cannot be read.
                WriteResult::Unverified if self.kind == ChargeLimitKind::VendorHealthMode => None,
                WriteResult::Mismatch(seen)
                    if self.kind == ChargeLimitKind::VendorHealthMode
                        && self.is_on(&seen).is_none() =>
                {
                    None
                }
                WriteResult::Mismatch(seen) => Some(format!("istenen {value}, geri okunan {seen}")),
                WriteResult::Unverified => Some(format!("{value} yazıldı ama geri okunamadı")),
                WriteResult::Failed(err) => Some(err),
            };
            if let Some(why) = failure {
                // This battery may have taken an unexpected value as well.
                if self.read(&target.path).as_ref() != Some(&before) {
                    changed.push((target, before));
                }
                return Err(self.roll_back(&target.device, &why, changed));
            }
            changed.push((target, before));
        }
        Ok(())
    }

    fn roll_back(&self, device: &str, why: &str, changed: Vec<(&ChargeTarget, String)>) -> String {
        let mut message = format!("şarj sınırı {device} üzerinde ayarlanamadı: {why}");
        let (mut restored, mut stuck) = (Vec::new(), Vec::new());
        for (target, before) in changed.into_iter().rev() {
            match write_verified(&target.path, &before, |p| self.read(p)) {
                WriteResult::Confirmed => restored.push(target.device.as_str()),
                _ => stuck.push(target.device.as_str()),
            }
        }
        if !restored.is_empty() {
            message.push_str(&format!("; eski değere döndürüldü: {}", restored.join(", ")));
        }
        if !stuck.is_empty() {
            message.push_str(&format!("; eski değere DÖNDÜRÜLEMEDİ: {}", stuck.join(", ")));
        }
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::fault::{self, Fault};
    use crate::testutil::{write_file, TempTree};

    fn supply(t: &TempTree, name: &str, attrs: &[(&str, &str)]) -> PathBuf {
        let dir = t.sys.join("class/power_supply").join(name);
        for (attr, value) in attrs {
            write_file(&dir.join(attr), value);
        }
        dir
    }

    fn battery(t: &TempTree, name: &str, now: &str, full: &str, status: &str) -> PathBuf {
        supply(
            t,
            name,
            &[
                ("type", "Battery"),
                ("status", status),
                ("energy_now", now),
                ("energy_full", full),
                ("energy_full_design", full),
                ("power_now", "0"),
            ],
        )
    }

    #[test]
    fn dual_batteries_are_weighted_by_energy() {
        let t = TempTree::new("bat-dual");
        let a = battery(&t, "BAT0", "20000000", "20000000", "Not charging");
        let b = battery(&t, "BAT1", "20000000", "80000000", "Discharging");
        write_file(&a.join("capacity"), "100");
        write_file(&b.join("capacity"), "25");
        write_file(&b.join("power_now"), "10000000");
        let s = read_battery_summary(&t.sys);
        assert_eq!(s.pct, Some(40.0), "40 of 100 Wh, not the 62.5% average");
        assert_eq!(s.design_wh, Some(100.0));
        assert_eq!(s.power_w, Some(10.0));
        assert_eq!(s.hours_remaining, Some(4.0));
        assert_eq!(s.external_power, Some(false));

        // Unknown size of one battery must not produce a confident total.
        fs::remove_file(b.join("energy_full_design")).unwrap();
        fs::remove_file(b.join("energy_full")).unwrap();
        let s = read_battery_summary(&t.sys);
        assert_eq!((s.pct, s.design_wh), (None, None));
    }

    #[test]
    fn removed_or_missing_battery_is_unknown_not_a_default() {
        let t = TempTree::new("bat-none");
        assert_eq!(read_battery_summary(&t.sys), BatterySummary::default());
        let bat = battery(&t, "BAT0", "1", "1", "Unknown");
        write_file(&bat.join("present"), "0");
        let s = read_battery_summary(&t.sys);
        assert!(!s.units[0].present);
        assert_eq!((s.pct, s.design_wh, s.external_power), (None, None, None));
    }

    #[test]
    fn external_power_sources() {
        let mains = |online| ("AC", vec![("type", "Mains"), ("online", online)]);
        let usb = |online| ("ucsi-1", vec![("type", "USB"), ("online", online)]);
        let phone = ("ucsi-2", vec![("type", "USB"), ("online", "1"), ("scope", "Device")]);
        let broken = ("AC", vec![("type", "Mains")]);
        for (supplies, status, expected) in [
            (vec![mains("0"), usb("1")], "Discharging", Some(true)),
            (vec![usb("1")], "Unknown", Some(true)),
            (vec![usb("0")], "Discharging", Some(false)),
            (vec![usb("0")], "Unknown", None),
            (vec![mains("0"), usb("0")], "Not charging", Some(false)),
            (vec![mains("0")], "Charging", Some(true)),
            (vec![mains("0"), phone], "Discharging", Some(false)),
            (vec![broken], "Unknown", None),
            // Idle without adapter data can mean either.
            (vec![], "Full", None),
            (vec![], "Not charging", None),
            (vec![usb("0")], "Not charging", None),
            (vec![], "Discharging", Some(false)),
        ] {
            let t = TempTree::new("bat-ac");
            for (name, attrs) in &supplies {
                supply(&t, name, attrs);
            }
            battery(&t, "BAT0", "1", "1", status);
            let seen = read_battery_summary(&t.sys).external_power;
            assert_eq!(seen, expected, "{supplies:?} {status}");
        }
    }

    #[test]
    fn limit_kinds_are_distinguished_and_prefer_a_percentage() {
        let t = TempTree::new("limit-kinds");
        let bat = supply(
            &t,
            "BAT0",
            &[("type", "Battery"), ("charge_behaviour", "[auto] inhibit-charge")],
        );
        assert!(ChargeLimit::probe(&t.sys).is_none(), "inhibit-charge is not a limit");

        write_file(
            &t.sys.join("bus/platform/drivers/ideapad_acpi/VPC2004:00/conservation_mode"),
            "1",
        );
        let info = ChargeLimit::probe(&t.sys).unwrap().info();
        assert_eq!((info.kind, info.percent), (ChargeLimitKind::Conservation, None));
        assert_eq!(info.enabled, Some(true));

        write_file(&bat.join("charge_types"), "Fast Standard [Long_Life]");
        let limit = ChargeLimit::probe(&t.sys).unwrap();
        assert_eq!(limit.info().kind, ChargeLimitKind::LongLife);
        assert_eq!(limit.info().enabled, Some(true));
        assert!(limit.set(true).is_ok());
        assert_eq!(fault::write_count(), 0);
        let _ = limit.set(false);
        assert_eq!(fault::writes("charge_types")[0], "Standard");

        write_file(&bat.join("charge_control_end_threshold"), "60");
        let info = ChargeLimit::probe(&t.sys).unwrap().info();
        assert_eq!((info.kind, info.percent), (ChargeLimitKind::PercentThreshold, Some(60)));
        assert_eq!(info.enabled, Some(true));
    }

    #[test]
    fn partial_write_is_rolled_back_and_described() {
        let t = TempTree::new("limit-partial");
        let attr = "charge_control_end_threshold";
        let a = supply(&t, "BAT0", &[("type", "Battery"), (attr, "95")]).join(attr);
        let b = supply(&t, "BAT1", &[("type", "Battery"), (attr, "100")]).join(attr);
        let limit = ChargeLimit::probe(&t.sys).unwrap();

        fault::inject(&b, Fault::Errno(libc::EINVAL));
        let err = limit.set(true).unwrap_err();
        assert!(err.contains("BAT1") && err.contains("döndürüldü: BAT0"), "{err}");
        assert_eq!(read_trimmed(&a).as_deref(), Some("95"));
        assert_eq!(read_trimmed(&b).as_deref(), Some("100"));

        fault::inject(&b, Fault::Ignore);
        assert!(limit.set(true).unwrap_err().contains("geri okunan 100"));
        assert_eq!(limit.info().enabled, Some(false));

        write_file(&b, "80");
        assert_eq!(limit.info().enabled, None, "batteries disagree");
        assert_eq!(limit.info().percent, None);
    }

    #[test]
    fn nothing_is_written_unless_every_original_is_known() {
        let t = TempTree::new("limit-preflight");
        let attr = "charge_control_end_threshold";
        let a = supply(&t, "BAT0", &[("type", "Battery"), (attr, "")]).join(attr);
        let b = supply(&t, "BAT1", &[("type", "Battery"), (attr, "100")]).join(attr);
        fault::inject(&b, Fault::Errno(libc::EINVAL));
        let err = ChargeLimit::probe(&t.sys).unwrap().set(true).unwrap_err();
        assert!(err.contains("BAT0"), "{err}");
        assert_eq!(fault::write_count(), 0);
        assert_eq!(read_trimmed(&a).as_deref(), Some(""));
    }

    #[test]
    fn scope_unknown_battery_is_included_while_device_scope_is_excluded() {
        let t = TempTree::new("bat-scope");
        let unknown = battery(&t, "BAT0", "8", "10", "Discharging");
        write_file(&unknown.join("scope"), "Unknown");
        let headset = battery(&t, "headset_battery", "1", "1", "Discharging");
        write_file(&headset.join("scope"), "Device");
        let s = read_battery_summary(&t.sys);
        assert_eq!(s.units.len(), 1);
        assert_eq!(s.units[0].name, "BAT0");
    }
}
