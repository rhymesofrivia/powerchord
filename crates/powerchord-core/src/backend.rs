use thiserror::Error;

use crate::chord::{ChordId, ChordProfile, FanMode};
use crate::config::{AutomationConfig, KeyboardConfig, ThemeId, UsbOffCharging};
use crate::device::{DeviceCapabilities, DeviceInfo};
use crate::display::DisplayReport;
use crate::fan::FanCurve;
use crate::telemetry::{MockWorkload, SystemSnapshot};

/// Domain errors returned by hardware backends and configuration persistence.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TOML serialization error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("TOML deserialization error: {0}")]
    TomlDeserialize(#[from] toml::de::Error),
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
    #[error("process {0} not found")]
    ProcessNotFound(u32),
}

/// Pluggable Hardware Abstraction Layer implemented by mock and real Linux backends.
pub trait HardwareBackend: Send {
    fn device_info(&self) -> &DeviceInfo;
    fn capabilities(&self) -> &DeviceCapabilities;
    fn snapshot(&self) -> SystemSnapshot;

    /// Advances backend telemetry/physics/automation by one 1-second step.
    fn tick(&mut self);

    /// Returns hardware to a safe state before the process exits. Idempotent. The backend writes
    /// nothing to the restored controls afterwards.
    fn shutdown(&mut self) -> Result<(), CoreError> {
        Ok(())
    }

    fn set_chord(&mut self, chord: ChordId) -> Result<(), CoreError>;
    fn set_fan_mode(&mut self, mode: FanMode) -> Result<(), CoreError>;
    fn set_dgpu_tgp_limit(&mut self, watts: u16) -> Result<(), CoreError>;
    fn update_chord_profile(&mut self, profile: ChordProfile) -> Result<(), CoreError>;
    fn set_fan_curves(
        &mut self,
        chord: ChordId,
        cpu_curve: FanCurve,
        gpu_curve: FanCurve,
    ) -> Result<(), CoreError>;

    fn set_battery_charge_limit_80(&mut self, enabled: bool) -> Result<(), CoreError>;
    fn set_automation(&mut self, automation: AutomationConfig) -> Result<(), CoreError>;
    fn set_keyboard(&mut self, keyboard: KeyboardConfig) -> Result<(), CoreError>;
    fn set_usb_off_charging(&mut self, mode: UsbOffCharging) -> Result<(), CoreError>;
    fn set_lcd_overdrive(&mut self, enabled: bool) -> Result<(), CoreError>;
    fn set_boot_sound(&mut self, enabled: bool) -> Result<(), CoreError>;
    fn set_theme(&mut self, theme: ThemeId) -> Result<(), CoreError>;

    /// One-shot repair: drops a GPU clock lock left behind by an older PowerChord version.
    fn reset_gpu_clocks(&mut self) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "GPU saat kilidi sıfırlama bu ortamda desteklenmiyor".to_string(),
        ))
    }

    fn release_dgpu_process(&mut self, pid: u32) -> Result<(), CoreError>;

    /// Stores what the user session observed on the internal panel. Never touches hardware.
    fn report_display(&mut self, _report: DisplayReport) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "display reports are not supported by this backend".to_string(),
        ))
    }

    // Simulation controls (no-op or unsupported on real hardware backends in future phases).
    fn set_sim_hdmi(&mut self, connected: bool) -> Result<(), CoreError>;
    fn set_sim_discord_hog(&mut self, enabled: bool) -> Result<(), CoreError>;
    fn set_sim_ac_power(&mut self, on_ac: bool) -> Result<(), CoreError>;
    fn set_sim_workload(&mut self, workload: MockWorkload) -> Result<(), CoreError>;
}
