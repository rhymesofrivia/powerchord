use std::path::Path;

use thiserror::Error;

use crate::chord::{ChordId, ChordProfile, FanMode};
use crate::config::{AutomationConfig, KeyboardConfig, ThemeId, UsbOffCharging};
use crate::device::{DeviceCapabilities, DeviceInfo};
use crate::display::DisplayReport;
use crate::fan::FanCurve;
use crate::process::{not_owned, runs_entirely_as};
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
    #[error("{0}")]
    Unsupported(String),
    #[error("Salt-okunur mod: {0}")]
    ReadOnly(String),
    #[error("RGB komutu kabul edildi ancak sonucu doğrulanmadı; klavye zaman aşımı ayarlanamadı: {0}")]
    KeyboardTimeoutAfterRgb(#[source] Box<CoreError>),
    #[error("process {0} not found")]
    ProcessNotFound(u32),
    #[error("PowerChord kapanıyor; istek uygulanmadı")]
    ShuttingDown,
}

/// Pluggable Hardware Abstraction Layer implemented by mock and real Linux backends.
pub trait HardwareBackend: Send {
    fn device_info(&self) -> &DeviceInfo;
    fn capabilities(&self) -> &DeviceCapabilities;
    fn snapshot(&self) -> SystemSnapshot;

    /// Advances backend telemetry/physics/automation by one 1-second step.
    fn tick(&mut self);

    /// Returns hardware to a safe state before the process exits. Can be repeated after an error.
    /// From the first call on, every request fails with [`CoreError::ShuttingDown`] and ticks do
    /// nothing, because clients may still be waiting for their turn.
    fn shutdown(&mut self) -> Result<(), CoreError> {
        Ok(())
    }

    /// What `shutdown` could not restore besides the fans, for the log. None of it is dangerous.
    fn shutdown_notes(&self) -> Vec<String> {
        Vec::new()
    }

    fn set_chord(&mut self, chord: ChordId) -> Result<(), CoreError>;

    /// Temporarily overrides the active chord, or ends the override with `None`.
    ///
    /// The user's own choice stays the saved one and returns when the override ends.
    /// Automation pauses meanwhile and [`Self::set_chord`] cancels the override.
    fn set_chord_hold(&mut self, chord: Option<ChordId>) -> Result<(), CoreError>;
    fn chord_hold_active(&self) -> bool;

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

    /// Rejects a selection made from an outdated list, where `pid` may have been another process.
    /// The release that follows verifies that the listed process still is the running one.
    /// Only simulated processes have no start time.
    fn confirm_dgpu_process(&self, pid: u32, start_time: Option<u64>) -> Result<(), CoreError> {
        let snapshot = self.snapshot();
        if start_time.is_none() && !snapshot.is_mock {
            return Err(CoreError::InvalidParameter(
                "süreç seçimi doğrulanamıyor; PowerChord uygulamasını güncelleyip yeniden açın"
                    .to_string(),
            ));
        }
        let mut listed = snapshot.telemetry.dgpu_processes.iter();
        if listed.any(|p| p.pid == pid && p.start_time == start_time) {
            return Ok(());
        }
        Err(CoreError::ProcessNotFound(pid))
    }

    /// Stores what the user session observed on the internal panel. Never touches hardware.
    fn report_display(&mut self, _report: DisplayReport) -> Result<(), CoreError> {
        Err(CoreError::InvalidParameter(
            "display reports are not supported by this backend".to_string(),
        ))
    }

    /// Releases a process on behalf of an unprivileged client, which may only stop its own.
    fn release_dgpu_process_for(&mut self, pid: u32, caller_uid: u32) -> Result<(), CoreError> {
        if !runs_entirely_as(Path::new("/proc"), pid, caller_uid) {
            return Err(not_owned(pid));
        }
        self.release_dgpu_process(pid)
    }

    // Simulation controls (no-op or unsupported on real hardware backends in future phases).
    fn set_sim_hdmi(&mut self, connected: bool) -> Result<(), CoreError>;
    fn set_sim_discord_hog(&mut self, enabled: bool) -> Result<(), CoreError>;
    fn set_sim_ac_power(&mut self, on_ac: bool) -> Result<(), CoreError>;
    fn set_sim_workload(&mut self, workload: MockWorkload) -> Result<(), CoreError>;
}
