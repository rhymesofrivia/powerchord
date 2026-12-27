use serde::{Deserialize, Serialize};

/// Static hardware identity metadata reported by the active backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub vendor: String,
    pub model: String,
    pub cpu_model: String,
    pub igpu_model: String,
    pub dgpu_model: String,
    /// Current power-limit bounds of the selected dGPU; `0` while unknown.
    pub dgpu_min_tgp_w: u16,
    pub dgpu_max_tgp_w: u16,
    /// Combined design capacity; `0` while unknown.
    pub battery_design_wh: f32,
}

impl DeviceInfo {
    /// Preset matching the primary development target: Acer Nitro 16 AN16-41.
    pub fn nitro_16_an16_41() -> Self {
        Self {
            vendor: "Acer".to_string(),
            model: "Nitro 16 AN16-41".to_string(),
            cpu_model: "AMD Ryzen 7 7840HS".to_string(),
            igpu_model: "AMD Radeon 780M".to_string(),
            dgpu_model: "NVIDIA GeForce RTX 4060 Laptop GPU".to_string(),
            dgpu_min_tgp_w: 5,
            dgpu_max_tgp_w: 140,
            battery_design_wh: 90.0,
        }
    }
}

/// Feature flags exposed by the active backend so CLI/GUI adapt dynamically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub has_dgpu: bool,
    /// True only after a power limit with known bounds was written and read back on this device.
    pub has_dgpu_tgp_control: bool,
    pub dgpu_wired_outputs: Vec<String>,
    pub has_independent_fans: bool,
    pub has_custom_fan_curve: bool,
    pub has_battery_charge_limit: bool,
    /// Writable per-zone interface for static and off modes.
    pub has_four_zone_rgb: bool,
    /// Absent in older daemon snapshots. Preserve omission through the GUI bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_keyboard_effects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_keyboard_timeout: Option<bool>,
    pub has_usb_off_charging: bool,
    pub has_lcd_overdrive: bool,
    pub has_boot_sound: bool,
    pub has_display_hz_control: bool,
}

impl DeviceCapabilities {
    /// Capability set for the Acer Nitro 16 AN16-41 platform.
    pub fn nitro_16_an16_41() -> Self {
        Self {
            has_dgpu: true,
            has_dgpu_tgp_control: true,
            dgpu_wired_outputs: vec!["HDMI-A-2".to_string()],
            has_independent_fans: true,
            has_custom_fan_curve: true,
            has_battery_charge_limit: true,
            has_four_zone_rgb: true,
            has_keyboard_effects: Some(true),
            has_keyboard_timeout: Some(true),
            has_usb_off_charging: true,
            has_lcd_overdrive: true,
            has_boot_sound: true,
            has_display_hz_control: true,
        }
    }
}
