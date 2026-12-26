//! Platform profile, deep power saving and backlight. Every write is validated against what the
//! kernel offers, read back and reported.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::chord::PlatformProfile;
use crate::control::{
    bracketed_choice, control_id, is_writable_attr, list_choices, read_trimmed, read_u64,
    write_verified, ControlRange, ControlState, ControlStatus, ControlValue, WriteResult,
    UNVERIFIED,
};

const READ_ONLY: &str = "salt-okunur mod: yazılmadı";
const UNKNOWN_ORIGINAL: &str = "şu anki değer okunamıyor; geri alınamayacağı için değiştirilmedi";

/// Acceptable choices, best first. Substitution goes towards less power; a request is never
/// answered with a mode above it, except that a machine offering nothing quieter gets `balanced`.
fn profile_candidates(profile: PlatformProfile) -> &'static [&'static str] {
    match profile {
        PlatformProfile::Performance => &["performance", "balanced-performance", "balanced"],
        PlatformProfile::BalancedPerformance => &["balanced-performance", "balanced"],
        PlatformProfile::Balanced => &["balanced", "quiet", "cool", "low-power"],
        PlatformProfile::Quiet => &["quiet", "cool", "low-power", "balanced"],
        PlatformProfile::LowPower => &["low-power", "quiet", "cool", "balanced"],
    }
}

fn profile_choices(root: &Path) -> Vec<String> {
    read_trimmed(&root.join("firmware/acpi/platform_profile_choices"))
        .map(|raw| list_choices(&raw))
        .unwrap_or_default()
}

pub(crate) fn validate_platform_profile(
    root: &Path,
    profile: PlatformProfile,
) -> Result<(), String> {
    let choices = profile_choices(root);
    if choices.is_empty() {
        return Err("bu cihaz platform güç profili sunmuyor".to_string());
    }
    if profile_candidates(profile).iter().any(|c| choices.iter().any(|o| o == c)) {
        return Ok(());
    }
    Err(format!(
        "platform profili '{profile}' için uygun seçenek yok; sunulanlar: {}",
        choices.join(", ")
    ))
}

pub(crate) fn apply_platform_profile(
    root: &Path,
    profile: PlatformProfile,
    read_only: bool,
) -> ControlState {
    let path = root.join("firmware/acpi/platform_profile");
    let mut state = ControlState::new(
        control_id::PLATFORM_PROFILE,
        "platform",
        "choice",
        "acpi:platform_profile",
    );
    state.requested = Some(profile.to_string().into());
    state.choices = profile_choices(root);
    state.observed = read_trimmed(&path).filter(|v| !v.is_empty()).map(Into::into);

    if let Err(why) = validate_platform_profile(root, profile) {
        return state.finish(ControlStatus::Unsupported, Some(why));
    }
    let candidates: Vec<&str> = profile_candidates(profile)
        .iter()
        .copied()
        .filter(|c| state.choices.iter().any(|o| o == c))
        .collect();
    let substituted = |chosen: &str| {
        (chosen != profile.to_string())
            .then(|| format!("'{profile}' sunulmuyor, '{chosen}' kullanıldı"))
    };
    if read_only {
        state.selected = Some(candidates[0].into());
        return state.finish(ControlStatus::ReadOnly, Some(READ_ONLY.to_string()));
    }

    // Firmware may refuse a listed choice, for example `performance` on battery.
    let mut refusals = Vec::new();
    for candidate in candidates {
        state.selected = Some(candidate.into());
        match write_verified(&path, candidate, read_trimmed) {
            WriteResult::Confirmed => {
                state.applied = Some(candidate.into());
                state.observed = Some(candidate.into());
                let reason = if refusals.is_empty() {
                    substituted(candidate)
                } else {
                    Some(format!("{}; '{candidate}' kullanıldı", refusals.join("; ")))
                };
                return state.finish(ControlStatus::Applied, reason);
            }
            WriteResult::Mismatch(observed) => {
                let why = format!("istenen {candidate}, geri okunan {observed}");
                state.observed = Some(observed.into());
                return state.finish(ControlStatus::Mismatch, Some(why));
            }
            // Some firmware answers reads of this attribute with EINVAL.
            WriteResult::Unverified => {
                state.observed = None;
                return state.finish(ControlStatus::Unverified, Some(UNVERIFIED.to_string()));
            }
            WriteResult::Failed(err) => refusals.push(format!("'{candidate}' reddedildi: {err}")),
        }
    }
    state.finish(ControlStatus::Failed, Some(refusals.join("; ")))
}

/// Runs an external tool and returns its stdout, or a failure description.
pub(crate) type CommandRunner = fn(&str, &[&str]) -> Result<String, String>;

pub(crate) fn run_command(program: &str, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("{program}: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("{program}: {}", stderr.lines().next().unwrap_or("başarısız")))
    }
}

/// Deep power saving. A setting's original is remembered only once switching this on has really
/// changed it, and only those are put back; everything else is left alone.
#[derive(Debug, Default)]
pub(crate) struct DeepPowerSave {
    originals: BTreeMap<String, String>,
}

impl DeepPowerSave {
    pub fn apply(
        &mut self,
        root: &Path,
        enabled: bool,
        read_only: bool,
        runner: Option<CommandRunner>,
    ) -> Vec<ControlState> {
        let mut states = Vec::new();

        let aspm = root.join("module/pcie_aspm/parameters/policy");
        if let Some(raw) = read_trimmed(&aspm) {
            let choices = list_choices(&raw);
            let target = ["powersupersave", "powersave"]
                .into_iter()
                .find(|c| choices.iter().any(|o| o == c));
            let mut state =
                ControlState::new(control_id::PCIE_ASPM, "pcie", "choice", "pcie_aspm:policy");
            state.choices = choices;
            let read = |p: &Path| read_trimmed(p).as_deref().and_then(bracketed_choice);
            states.push(self.toggle(state, &aspm, enabled, read_only, target, read));
        }

        let audio = root.join("module/snd_hda_intel/parameters/power_save");
        if audio.exists() {
            let state = ControlState::new(
                control_id::AUDIO_POWER_SAVE,
                "snd_hda_intel",
                "s",
                "snd_hda_intel:power_save",
            );
            let read = |p: &Path| read_trimmed(p).filter(|v| !v.is_empty());
            states.push(self.toggle(state, &audio, enabled, read_only, Some("1"), read));
        }

        if let Some(run) = runner.filter(|_| !read_only) {
            for iface in wireless_interfaces(root) {
                states.extend(self.toggle_wifi(run, &iface, enabled));
            }
        }
        states
    }

    fn toggle(
        &mut self,
        mut state: ControlState,
        path: &Path,
        enabled: bool,
        read_only: bool,
        target: Option<&str>,
        read: impl Fn(&Path) -> Option<String>,
    ) -> ControlState {
        let key = state.id.clone();
        let current = read(path);
        state.observed = current.clone().map(Into::into);

        let value = if enabled {
            let Some(target) = target else {
                return state.finish(
                    ControlStatus::Unsupported,
                    Some("çekirdek güç tasarrufu seçeneği sunmuyor".to_string()),
                );
            };
            target.to_string()
        } else {
            match self.originals.get(&key) {
                Some(original) => original.clone(),
                None => {
                    return state.finish(
                        ControlStatus::FirmwareDefault,
                        Some("PowerChord bu ayarı değiştirmedi".to_string()),
                    )
                }
            }
        };
        state.requested = Some(value.as_str().into());
        state.selected = state.requested.clone();
        if read_only {
            return state.finish(ControlStatus::ReadOnly, Some(READ_ONLY.to_string()));
        }
        if !is_writable_attr(path) {
            return state.finish(
                ControlStatus::Unsupported,
                Some("ayar yazılabilir değil".to_string()),
            );
        }
        if enabled && current.is_none() {
            return state.finish(ControlStatus::Unsupported, Some(UNKNOWN_ORIGINAL.to_string()));
        }
        let result = write_verified(path, &value, &read);
        let now = read(path);
        self.remember(key, enabled, current, now.as_ref(), &result);
        state.observed = now.map(Into::into);
        finish_write(state, result)
    }

    /// Keeps the original for as long as our change is in force.
    fn remember(
        &mut self,
        key: String,
        enabled: bool,
        before: Option<String>,
        now: Option<&String>,
        result: &WriteResult,
    ) {
        if enabled {
            if let Some(before) = before.filter(|b| Some(b) != now) {
                self.originals.entry(key).or_insert(before);
            }
        } else if *result == WriteResult::Confirmed {
            self.originals.remove(&key);
        }
    }

    fn toggle_wifi(
        &mut self,
        run: CommandRunner,
        iface: &str,
        enabled: bool,
    ) -> Option<ControlState> {
        let key = format!("{}:{iface}", control_id::WIFI_POWER_SAVE);
        let read = || -> Result<String, String> {
            let out = run("iw", &["dev", iface, "get", "power_save"])?;
            Ok(out.rsplit(':').next().unwrap_or_default().trim().to_string())
        };
        let mut state =
            ControlState::new(control_id::WIFI_POWER_SAVE, iface, "switch", "iw:power_save");
        let current = read();
        let value = if enabled {
            "on".to_string()
        } else {
            self.originals.get(&key)?.clone()
        };
        state.requested = Some(value.as_str().into());
        state.selected = state.requested.clone();
        let current = match current {
            Ok(c) => c,
            Err(err) => return Some(state.finish(ControlStatus::Unsupported, Some(err))),
        };
        if !["on", "off"].contains(&current.as_str()) {
            return Some(
                state.finish(ControlStatus::Unsupported, Some(UNKNOWN_ORIGINAL.to_string())),
            );
        }
        let mut now = Some(current.clone());
        let result = if current == value {
            WriteResult::Confirmed
        } else {
            let written = run("iw", &["dev", iface, "set", "power_save", &value]);
            now = read().ok();
            match written {
                Err(err) => WriteResult::Failed(err),
                Ok(_) if now.as_ref() == Some(&value) => WriteResult::Confirmed,
                Ok(_) => now.clone().map_or(WriteResult::Unverified, WriteResult::Mismatch),
            }
        };
        self.remember(key, enabled, Some(current), now.as_ref(), &result);
        state.observed = now.map(Into::into);
        Some(finish_write(state, result))
    }
}

pub(crate) fn finish_write(mut state: ControlState, result: WriteResult) -> ControlState {
    match result {
        WriteResult::Confirmed => {
            state.applied = state.selected.clone();
            state.finish(ControlStatus::Applied, None)
        }
        WriteResult::Mismatch(observed) => {
            let why = format!("yazılan değer korunmadı, geri okunan {observed}");
            state.finish(ControlStatus::Mismatch, Some(why))
        }
        WriteResult::Unverified => {
            state.finish(ControlStatus::Unverified, Some(UNVERIFIED.to_string()))
        }
        WriteResult::Failed(err) => {
            state.finish(ControlStatus::Failed, Some(format!("yazılamadı: {err}")))
        }
    }
}

fn wireless_interfaces(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("class/net"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().join("wireless").is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn find_backlight_dir(root: &Path) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(root.join("class/backlight"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_writable_attr(&p.join("brightness")))
        .collect();
    entries.sort();
    let rank = |p: &PathBuf| {
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        match name {
            n if n.starts_with("amdgpu_bl") => 0,
            "intel_backlight" => 1,
            "nvidia_wmi_ec_backlight" => 2,
            _ => 3,
        }
    };
    entries.into_iter().min_by_key(rank)
}

/// Converts a clamped percentage (`5..=100`) to a raw backlight sysfs value.
pub fn pct_to_raw_backlight(pct: u8, max_brightness: u64) -> u64 {
    let clamped = pct.clamp(5, 100) as f64;
    ((clamped / 100.0) * max_brightness as f64).round() as u64
}

pub(crate) fn validate_brightness(root: &Path, pct: u8) -> Result<(), String> {
    if pct > 100 {
        return Err(format!("parlaklık %{pct} olamaz (en fazla %100)"));
    }
    find_backlight_dir(root)
        .map(|_| ())
        .ok_or_else(|| "ayarlanabilir bir ekran arka ışığı yok".to_string())
}

pub(crate) fn apply_brightness(root: &Path, pct: u8, read_only: bool) -> ControlState {
    let mut state = ControlState::new(control_id::BRIGHTNESS, "", "%", "backlight");
    state.requested = Some(ControlValue::Number(pct.into()));
    let found = find_backlight_dir(root).and_then(|dir| {
        let max = read_u64(&dir.join("max_brightness")).filter(|&v| v > 0)?;
        Some((dir, max))
    });
    let Some((dir, max)) = found else {
        return state.finish(
            ControlStatus::Unsupported,
            Some("ayarlanabilir bir ekran arka ışığı yok".to_string()),
        );
    };
    state.device = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // Below 5% some panels switch off completely.
    state.range = Some(ControlRange { min: 5, max: 100, step: Some(1), default: None });
    state.selected = Some(ControlValue::Number(pct.clamp(5, 100).into()));
    if read_only {
        return state.finish(ControlStatus::ReadOnly, Some(READ_ONLY.to_string()));
    }
    let path = dir.join("brightness");
    let result = write_verified(&path, &pct_to_raw_backlight(pct, max).to_string(), read_trimmed);
    state.observed = read_u64(&path)
        .map(|raw| ControlValue::Number((raw as f64 * 100.0 / max as f64).round() as i64));
    finish_write(state, result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::fault::{self, Fault};
    use crate::testutil::{write_file, TempTree};

    fn profile_tree(label: &str, choices: &str, current: &str) -> (TempTree, PathBuf) {
        let t = TempTree::new(label);
        write_file(&t.sys.join("firmware/acpi/platform_profile_choices"), choices);
        let path = t.sys.join("firmware/acpi/platform_profile");
        write_file(&path, current);
        (t, path)
    }

    #[test]
    fn balanced_never_escalates_to_a_performance_mode() {
        let (t, path) = profile_tree("pp-esc", "balanced-performance performance", "performance");
        let state = apply_platform_profile(&t.sys, PlatformProfile::Balanced, false);
        assert_eq!(state.status, ControlStatus::Unsupported);
        assert!(fault::writes("platform_profile").is_empty());
        assert_eq!(read_trimmed(&path).as_deref(), Some("performance"));
        assert!(validate_platform_profile(&t.sys, PlatformProfile::Balanced).is_err());
    }

    #[test]
    fn substitution_and_battery_refusal_are_reported() {
        let (t, path) = profile_tree("pp-sub", "low-power balanced performance", "balanced");
        let state = apply_platform_profile(&t.sys, PlatformProfile::Quiet, false);
        assert_eq!(state.selected, Some("low-power".into()));
        assert_eq!(state.requested, Some("quiet".into()));
        assert!(state.reason.unwrap().contains("low-power"));

        fault::inject(&path, Fault::Errno(libc::EOPNOTSUPP));
        let state = apply_platform_profile(&t.sys, PlatformProfile::Performance, false);
        assert_eq!(state.status, ControlStatus::Failed);
        assert_eq!(
            fault::writes("platform_profile"),
            ["low-power", "performance", "balanced"]
        );
    }

    #[test]
    fn ignored_profile_write_is_a_mismatch() {
        let (t, path) = profile_tree("pp-mis", "low-power balanced", "balanced");
        fault::inject(&path, Fault::Ignore);
        let state = apply_platform_profile(&t.sys, PlatformProfile::LowPower, false);
        assert_eq!(state.status, ControlStatus::Mismatch);
        assert_eq!(state.observed, Some("balanced".into()));
    }

    fn fake_iw(_: &str, args: &[&str]) -> Result<String, String> {
        thread_local!(static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if args[2] == "set" {
            ON.set(args[4] == "on");
            return Ok(String::new());
        }
        Ok(format!("Power save: {}\n", if ON.get() { "on" } else { "off" }))
    }

    #[test]
    fn deep_power_save_restores_only_what_it_changed() {
        let t = TempTree::new("deep");
        let aspm = t.sys.join("module/pcie_aspm/parameters/policy");
        let audio = t.sys.join("module/snd_hda_intel/parameters/power_save");
        write_file(&aspm, "default [performance] powersave powersupersave");
        write_file(&audio, "10");
        fs::create_dir_all(t.sys.join("class/net/wlan0/wireless")).unwrap();

        let mut deep = DeepPowerSave::default();
        let states = deep.apply(&t.sys, false, false, Some(fake_iw));
        assert_eq!(fault::write_count(), 0, "never enabled, nothing to restore");
        assert!(states.iter().all(|s| s.status == ControlStatus::FirmwareDefault));

        let states = deep.apply(&t.sys, true, false, Some(fake_iw));
        // A plain file cannot emulate the kernel's bracket notation, so ASPM reads as mismatch.
        assert_eq!(fault::writes("policy"), ["powersupersave"]);
        assert_eq!(read_trimmed(&audio).as_deref(), Some("1"));
        let wifi = states.iter().find(|s| s.id == control_id::WIFI_POWER_SAVE).unwrap();
        assert_eq!(wifi.status, ControlStatus::Applied);

        deep.apply(&t.sys, false, false, Some(fake_iw));
        assert_eq!(fault::writes("policy"), ["powersupersave", "performance"]);
        assert_eq!(read_trimmed(&audio).as_deref(), Some("10"));
        assert_eq!(fake_iw("iw", &["dev", "wlan0", "get"]).unwrap(), "Power save: off\n");
    }

    #[test]
    fn brightness_is_validated_and_read_back() {
        let t = TempTree::new("bright");
        assert!(validate_brightness(&t.sys, 50).is_err());
        let bl = t.sys.join("class/backlight/panel0");
        write_file(&bl.join("max_brightness"), "400");
        write_file(&bl.join("brightness"), "100");
        assert!(validate_brightness(&t.sys, 101).is_err());
        assert!(validate_brightness(&t.sys, 50).is_ok());
        let state = apply_brightness(&t.sys, 50, false);
        assert_eq!(state.status, ControlStatus::Applied);
        assert_eq!(state.observed, Some(ControlValue::Number(50)));
        fault::inject(&bl.join("brightness"), Fault::Ignore);
        assert_eq!(apply_brightness(&t.sys, 80, false).status, ControlStatus::Mismatch);
    }

    #[test]
    fn deep_power_save_does_not_claim_settings_that_were_already_there() {
        let t = TempTree::new("deep-preset");
        let aspm = t.sys.join("module/pcie_aspm/parameters/policy");
        let audio = t.sys.join("module/snd_hda_intel/parameters/power_save");
        write_file(&aspm, "default performance powersave [powersupersave]");
        write_file(&audio, "10");
        fault::inject(&audio, Fault::Errno(libc::EIO));
        let mut deep = DeepPowerSave::default();
        deep.apply(&t.sys, true, false, None);
        let attempts = fault::write_count();
        deep.apply(&t.sys, false, false, None);
        assert_eq!(fault::write_count(), attempts, "neither setting was changed by us");

        // Without a known original there would be no way back.
        write_file(&aspm, "default performance powersave powersupersave");
        write_file(&audio, "");
        deep.apply(&t.sys, true, false, None);
        assert_eq!(fault::write_count(), attempts);
    }

    #[test]
    fn unreadable_platform_profile_is_unknown_not_a_mismatch() {
        // Seen on a Lenovo: the profile attribute answers reads with EINVAL.
        let (t, path) = profile_tree("pp-einval", "low-power balanced", "");
        fault::inject(&path, Fault::Ignore);
        let state = apply_platform_profile(&t.sys, PlatformProfile::Balanced, false);
        assert_ne!(state.status, ControlStatus::Mismatch);
        assert_ne!(state.status, ControlStatus::Applied);
        assert!(!state.is_problem());
        assert_eq!((state.observed, state.applied), (None, None));
    }
}
