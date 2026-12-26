use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::backend::CoreError;
use crate::chord::{ChordId, ChordProfile};
use crate::display::DisplayConfig;

/// Subtle keyboard backlight animation presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RgbEffect {
    Static,
    Breathing,
    Wave,
    Off,
}

/// 4-zone keyboard RGB settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardConfig {
    pub zones: [String; 4],
    pub brightness: u8,
    pub effect: RgbEffect,
    pub timeout_30s: bool,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            zones: [
                "#38bdf8".to_string(),
                "#38bdf8".to_string(),
                "#60a5fa".to_string(),
                "#38bdf8".to_string(),
            ],
            brightness: 65,
            effect: RgbEffect::Static,
            timeout_30s: true,
        }
    }
}

/// Power-off USB charging cutoff threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsbOffCharging {
    Off,
    Limit10,
    Limit20,
    Limit30,
}

/// Automatic chord switching rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationConfig {
    pub auto_low_on_battery: bool,
    pub auto_max_on_gaming: bool,
    pub auto_max_llm_on_llm: bool,
}

impl Default for AutomationConfig {
    fn default() -> Self {
        Self {
            auto_low_on_battery: true,
            auto_max_on_gaming: true,
            auto_max_llm_on_llm: true,
        }
    }
}

/// GUI theme identifiers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeId {
    #[default]
    SlateDark,
    NitroClean,
    Daylight,
}

/// Persisted PowerChord configuration stored at `~/.config/powerchord/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerChordConfig {
    pub active_chord: ChordId,
    pub battery_charge_limit_80: bool,
    pub usb_off_charging: UsbOffCharging,
    pub lcd_overdrive: bool,
    pub boot_sound: bool,
    #[serde(default)]
    pub allow_pcie_remove: bool,
    pub theme: ThemeId,
    #[serde(default)]
    pub display: DisplayConfig,
    pub automation: AutomationConfig,
    pub keyboard: KeyboardConfig,
    pub profiles: BTreeMap<ChordId, ChordProfile>,
}

impl Default for PowerChordConfig {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        for id in ChordId::ALL {
            profiles.insert(id, ChordProfile::default_for(id));
        }
        Self {
            active_chord: ChordId::Medium,
            battery_charge_limit_80: true,
            usb_off_charging: UsbOffCharging::Limit20,
            lcd_overdrive: false,
            boot_sound: false,
            allow_pcie_remove: false,
            theme: ThemeId::SlateDark,
            display: DisplayConfig::default(),
            automation: AutomationConfig::default(),
            keyboard: KeyboardConfig::default(),
            profiles,
        }
    }
}

impl PowerChordConfig {
    /// Returns the default configuration path:
    /// `/etc/powerchord/config.toml` when running as root (`uid == 0`),
    /// otherwise `$XDG_CONFIG_HOME/powerchord/config.toml` (`~/.config/powerchord/config.toml`).
    pub fn default_config_path() -> PathBuf {
        let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000);
        if uid == 0 {
            return PathBuf::from("/etc/powerchord/config.toml");
        }
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("powerchord").join("config.toml");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("powerchord")
                .join("config.toml");
        }
        PathBuf::from(".config/powerchord/config.toml")
    }

    /// Loads config from disk if present, otherwise returns defaults.
    pub fn load_from_path(path: &Path) -> Result<Self, CoreError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut cfg: Self = toml::from_str(&raw)?;
        for id in ChordId::ALL {
            cfg.profiles
                .entry(id)
                .or_insert_with(|| ChordProfile::default_for(id));
        }
        Ok(cfg)
    }

    /// Atomically writes TOML config by flushing to a sibling temp file and renaming.
    pub fn save_to_path(&self, path: &Path) -> Result<(), CoreError> {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        fs::create_dir_all(parent)?;
        let serialized = toml::to_string_pretty(self)?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, serialized)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    pub fn profile(&self, id: ChordId) -> &ChordProfile {
        self.profiles
            .get(&id)
            .expect("all chord profiles are initialized")
    }

    pub fn profile_mut(&mut self, id: ChordId) -> &mut ChordProfile {
        self.profiles
            .entry(id)
            .or_insert_with(|| ChordProfile::default_for(id))
    }

    pub fn active_profile(&self) -> &ChordProfile {
        self.profile(self.active_chord)
    }

    pub fn active_profile_mut(&mut self) -> &mut ChordProfile {
        let id = self.active_chord;
        self.profile_mut(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn toml_round_trip_in_temp_dir() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("powerchord-cfg-test-{nanos}"));
        let path = dir.join("config.toml");

        let mut cfg = PowerChordConfig::default();
        cfg.active_chord = ChordId::MaxLlm;
        cfg.theme = ThemeId::NitroClean;
        cfg.profile_mut(ChordId::MaxLlm).dgpu_tgp_limit_w = 95;
        cfg.keyboard.zones[0] = "#f59e0b".to_string();

        cfg.save_to_path(&path).unwrap();
        let loaded = PowerChordConfig::load_from_path(&path).unwrap();

        assert_eq!(loaded, cfg);
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["config.toml".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_profiles_match_spec() {
        let cfg = PowerChordConfig::default();
        let low = cfg.profile(ChordId::Low);
        assert_eq!(low.display_refresh_hz, 60);
        assert!(!low.cpu_boost);
        assert!(low.deep_power_save);

        let llm = cfg.profile(ChordId::MaxLlm);
        assert_eq!(llm.dgpu_tgp_limit_w, 90);
        assert!(!llm.cpu_boost);
        assert_eq!(llm.cpu_epp, crate::chord::CpuEpp::BalancePower);
    }
}
