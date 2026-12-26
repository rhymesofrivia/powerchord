//! Fan policy: decides every tick whether PowerChord or the firmware controls the fans.
//!
//! The rules, in order of importance:
//!
//! 1. A curve is only evaluated on temperatures that are valid right now. There is no grace
//!    period: losing a required temperature returns all fans to the firmware in the same tick.
//! 2. A failed write, including a failed return to firmware control, is reported and retried on
//!    every tick until it is confirmed by reading the setting back.
//! 3. Custom control resumes after [`RECOVERY_TICKS`] consecutive good ticks, with fresh curve
//!    state, and only once the firmware is confirmed to have been in control.
//! 4. A suspended GPU has no temperature. Its fan is left to the firmware while the CPU fan keeps
//!    following its curve. A running GPU without a readable temperature is a failure (rule 1).
//! 5. Full speed set by someone else, such as the Acer turbo key, stays until it is cleared there or
//!    the user chooses a profile, fan mode or curve here. Automation, holds, AC changes and resume
//!    leave it alone. That key also overclocks, so lowering the fans would be unsafe. Drivers lower
//!    them as a side effect of a platform profile or AC change; full speed is put back then.
//!
//! Rule 5 has limits, because all that can be seen is a readback of 100 % for both fans:
//!
//! - While PowerChord itself commands full speed, by mode or by curve, a press of the key changes
//!   nothing visible. The fans then follow PowerChord, as if the key had not been pressed.
//! - Full speed found when taking over an interface counts as left behind by a crashed run.
//! - Stopping the daemon returns the fans to the firmware in any case.
//!
//! The desired state is submitted every tick. The provider skips the write when its own record
//! and the readback both show it, so changes made behind our back are corrected within a second.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::acer::{AcerNitroExtension, VendorExtension};
use crate::backend::CoreError;
use crate::chord::{ChordProfile, FanMode};
use crate::fan::{FanCommand, FanCurveState};
use crate::sensors::{GpuPower, SampleStatus, SensorSample};

/// Consecutive ticks (seconds) with valid sensors before custom control resumes.
pub const RECOVERY_TICKS: u32 = 5;
/// Ticks for which the setting is rewritten after resume or an AC change, regardless of readback:
/// the firmware may reset it late and without the driver noticing.
pub const REASSERT_TICKS: u32 = 3;

/// Manual speeds are also rewritten at this interval (seconds). The bundled driver reports the
/// speed it was last told, not what the hardware does, so a firmware-side change may not show up in
/// the readback. The driver logs two lines per write, which rules out doing this every tick; a
/// minute is well below the time in which a laptop heats up beyond what the firmware tolerates.
pub const REASSERT_INTERVAL_TICKS: u32 = 60;

/// Who is controlling the fans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FanControlState {
    /// No supported fan interface. The firmware is in control.
    #[default]
    Unsupported,
    /// There is an interface, but this process does not write to it.
    ReadOnly,
    /// Firmware control, as requested.
    Firmware,
    Custom,
    Max,
    /// Firmware control although something else was requested. See `reason`.
    Fallback,
    /// The last write failed, so the fan state is unknown. Retried every tick.
    Failed,
    /// Nothing has been written and confirmed yet, so the fan state is unknown.
    Unconfirmed,
}

/// Fan control part of the telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FanControlStatus {
    pub state: FanControlState,
    /// Why the requested mode is not in effect, for display.
    #[serde(default)]
    pub reason: Option<String>,
    /// Commanded duty. `None` means the firmware controls that fan.
    #[serde(default)]
    pub cpu_duty_pct: Option<u8>,
    #[serde(default)]
    pub gpu_duty_pct: Option<u8>,
}

/// Who wants a profile to be put in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOrigin {
    /// Somebody chose this profile, fan mode or curve.
    User,
    /// Automation, a profile hold or a change that does not concern the fans.
    Automatic,
}

/// Temperatures for one evaluation.
#[derive(Debug, Clone, Copy)]
pub struct CoolingInputs<'a> {
    pub cpu_temp: &'a SensorSample,
    pub gpu_temp: &'a SensorSample,
    pub gpu_power: GpuPower,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    CpuTemperature(SampleStatus),
    GpuTemperature(SampleStatus),
    /// Another sensor took over the role. Its scale may differ, so start over.
    SourceChanged,
    /// The policy did not run in time and the fans were handed over without it.
    Stalled,
    Write(String),
}

impl Failure {
    fn describe(&self) -> String {
        let status = |s: &SampleStatus| match s {
            SampleStatus::Invalid => "geçersiz değer",
            SampleStatus::Stale => "güncel değil",
            SampleStatus::Suspended => "aygıt uykuda",
            SampleStatus::Missing | SampleStatus::Valid => "sensör yok",
        };
        match self {
            Self::CpuTemperature(s) => format!("CPU sıcaklığı okunamıyor ({})", status(s)),
            Self::GpuTemperature(s) => format!("GPU sıcaklığı okunamıyor ({})", status(s)),
            Self::SourceChanged => "Sıcaklık sensörü değişti".to_string(),
            Self::Stalled => "Fan denetimi zamanında çalışamadı".to_string(),
            Self::Write(err) => format!("Fan ayarı yazılamadı: {err}"),
        }
    }
}

#[derive(Debug)]
struct Fallback {
    failure: Failure,
    good_ticks: u32,
}

/// Fan policy state. Owns no hardware; every write goes through the vendor provider.
#[derive(Debug, Default)]
pub struct CoolingController {
    cpu_curve: FanCurveState,
    gpu_curve: FanCurveState,
    cpu_source: Option<String>,
    gpu_source: Option<String>,
    fallback: Option<Fallback>,
    /// Last command confirmed by the provider.
    applied: Option<FanCommand>,
    write_error: Option<String>,
    /// The interface did not take the last speed it was given. Returning to the firmware, which
    /// may well work, says nothing about that.
    refuses_speeds: bool,
    reassert_ticks: u32,
    /// Ticks since a manual speed was last rewritten.
    manual_ticks: u32,
    /// Something other than full speed was confirmed since we last asked for full speed. If it
    /// shows up in the readback now, someone else has set it.
    left_max: bool,
    /// Full speed was set by someone else and is left alone.
    external_max: bool,
    /// That speed was lost as a side effect and has to be put back.
    lost_max: bool,
    /// Ticks for which its loss is put down to the last power event.
    power_event_ticks: u32,
    stopped: bool,
}

impl CoolingController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes over a newly found fan interface. A crashed run may have left manual speeds behind, so
    /// this returns to firmware control first, whatever the profile says. A failure is recorded
    /// and retried by [`step`](Self::step).
    pub fn start(&mut self, vendor: &mut dyn VendorExtension, read_only: bool) {
        if self.stopped || read_only || !vendor.has_fan_control() {
            return;
        }
        self.refuses_speeds = false;
        let result = restore_with_retry(vendor);
        let _ = self.record(FanCommand::FIRMWARE, result);
    }

    /// Call after resume or an AC change, when the firmware or driver may have changed the fans.
    pub fn power_event(&mut self) {
        // Firmware may refuse speeds on battery only.
        self.refuses_speeds = false;
        self.power_event_ticks = REASSERT_TICKS;
        self.distrust_record();
    }

    /// Rewrites the setting for a few ticks and starts the curves over.
    pub fn distrust_record(&mut self) {
        self.reassert_ticks = REASSERT_TICKS;
        self.reset_curves();
    }

    pub fn reset_curves(&mut self) {
        self.cpu_curve.reset();
        self.gpu_curve.reset();
    }

    /// Applies a newly chosen profile right away, under the same rules as [`step`](Self::step), so
    /// `inputs` must be fresh. The setting is always written, which tells the caller whether the
    /// interface works.
    pub fn request(
        &mut self,
        profile: &ChordProfile,
        inputs: CoolingInputs<'_>,
        origin: RequestOrigin,
        vendor: &mut dyn VendorExtension,
        read_only: bool,
    ) -> Result<(), CoreError> {
        self.reset_curves();
        if self.stopped || read_only || !vendor.has_fan_control() {
            return Ok(());
        }
        if origin == RequestOrigin::User {
            self.claim();
        }
        if self.yields_to_external_max(vendor) {
            return Ok(());
        }
        // Applying a profile can change firmware fan behaviour, so do not trust the record.
        vendor.invalidate_fan_state();
        // Switching between custom profiles must not skip the recovery period.
        if profile.fan_mode != FanMode::Custom {
            self.fallback = None;
        }
        self.evaluate(profile, inputs, vendor, false)
            .map_err(|err| CoreError::InvalidParameter(format!("Fan ayarı yazılamadı: {err}")))
    }

    /// Ends full speed set by someone else with the next step, because the user wants to.
    pub fn claim(&mut self) {
        self.left_max = false;
        self.external_max = false;
        self.lost_max = false;
    }

    /// Call when the fans were handed over from outside, by [`hand_over_fans`]. Custom control
    /// resumes after the usual recovery period.
    pub fn handed_over(&mut self, vendor: &mut dyn VendorExtension) {
        vendor.invalidate_fan_state();
        self.applied = None;
        self.forget_sources();
        self.reset_curves();
        self.fallback = Some(Fallback {
            failure: Failure::Stalled,
            good_ticks: 0,
        });
    }

    /// Whether the setting in force depends on temperatures, or may do so because it is unknown.
    pub fn needs_attention(&self) -> bool {
        let safe = [FanCommand::FIRMWARE, FanCommand::MAX];
        !self.stopped && !self.external_max && self.applied.is_none_or(|c| !safe.contains(&c))
    }

    /// Runs `change`, which may make the driver lower the fans, and keeps full speed set by someone
    /// else in force. After a change the user asked for, [`claim`](Self::claim) comes first.
    pub fn keep_external_max<R>(
        &mut self,
        vendor: Option<&mut (dyn VendorExtension + 'static)>,
        read_only: bool,
        change: impl FnOnce() -> R,
    ) -> R {
        let vendor = vendor.filter(|v| !self.stopped && !read_only && v.has_fan_control());
        let Some(vendor) = vendor else {
            return change();
        };
        self.watch_external_max(vendor.read_fan_command());
        let result = change();
        let seen = vendor.read_fan_command();
        self.lost_max |= self.external_max && seen != Some(FanCommand::MAX);
        if self.lost_max && seen.is_some() {
            self.put_back_max(vendor);
        }
        result
    }

    /// Keeps track of full speed set by someone else. Failing to read the setting does not end it.
    fn watch_external_max(&mut self, seen: Option<FanCommand>) {
        match seen {
            Some(FanCommand::MAX) => {
                self.external_max = self.left_max;
                self.lost_max = false;
            }
            Some(_) if self.external_max && (self.lost_max || self.power_event_ticks > 0) => {
                self.lost_max = true;
            }
            Some(_) => self.external_max = false,
            None => {}
        }
    }

    fn put_back_max(&mut self, vendor: &mut dyn VendorExtension) {
        vendor.invalidate_fan_state();
        let result = vendor.apply_fan_command(FanCommand::MAX, false);
        self.lost_max = result.is_err();
        self.write_error = result.err().map(|err| err.to_string());
    }

    /// Whether someone else set full speed, which is then all there is to look after.
    fn yields_to_external_max(&mut self, vendor: &mut dyn VendorExtension) -> bool {
        let seen = vendor.read_fan_command();
        self.watch_external_max(seen);
        if self.external_max {
            self.applied = None;
            self.write_error = seen.is_none().then(|| "fan ayarı okunamıyor".to_string());
            self.fallback = None;
            self.reset_curves();
            self.forget_sources();
            if self.lost_max && seen.is_some() {
                self.put_back_max(vendor);
            }
        }
        self.external_max
    }

    /// Runs the policy once. Call exactly once per tick.
    pub fn step(
        &mut self,
        profile: &ChordProfile,
        inputs: CoolingInputs<'_>,
        vendor: &mut dyn VendorExtension,
        read_only: bool,
    ) {
        if self.stopped || read_only || !vendor.has_fan_control() {
            return;
        }
        let yields = self.yields_to_external_max(vendor);
        self.power_event_ticks = self.power_event_ticks.saturating_sub(1);
        if yields {
            return;
        }
        if self.reassert_ticks > 0 {
            self.reassert_ticks -= 1;
            vendor.invalidate_fan_state();
        }
        self.manual_ticks += 1;
        if profile.fan_mode == FanMode::Auto {
            self.manual_ticks = 0;
        } else if self.manual_ticks >= REASSERT_INTERVAL_TICKS {
            self.manual_ticks = 0;
            vendor.invalidate_fan_state();
        }
        // A failure is recorded and retried by the next step.
        let _ = self.evaluate(profile, inputs, vendor, true);
    }

    /// Decides on a setting and writes it. Only ticks count towards the recovery period. The error
    /// is that of the first failed write, even if the firmware could be put in control afterwards.
    fn evaluate(
        &mut self,
        profile: &ChordProfile,
        inputs: CoolingInputs<'_>,
        vendor: &mut dyn VendorExtension,
        is_tick: bool,
    ) -> Result<(), String> {
        let ready = match profile.fan_mode {
            FanMode::Auto => {
                self.fallback = None;
                self.forget_sources();
                return self.command(FanCommand::FIRMWARE, vendor);
            }
            // Full speed is safe without any temperature.
            FanMode::Max => {
                self.forget_sources();
                Ok(())
            }
            FanMode::Custom => self.check_inputs(inputs),
        };
        if let Err(failure) = ready {
            return self.enter_fallback(failure, vendor);
        }
        if let Some(good_ticks) = self.fallback.as_ref().map(|f| f.good_ticks) {
            if !is_tick || good_ticks + 1 < RECOVERY_TICKS {
                let result = self.command(FanCommand::FIRMWARE, vendor);
                if let Some(fallback) = &mut self.fallback {
                    fallback.good_ticks = match &result {
                        Ok(()) => good_ticks + u32::from(is_tick),
                        Err(_) => 0,
                    };
                }
                return result;
            }
            self.fallback = None;
            self.reset_curves();
        }
        let command = match profile.fan_mode {
            FanMode::Custom => FanCommand {
                cpu: inputs
                    .cpu_temp
                    .valid_value()
                    .map(|t| self.cpu_curve.evaluate(&profile.cpu_fan_curve, t)),
                gpu: inputs
                    .gpu_temp
                    .valid_value()
                    .map(|t| self.gpu_curve.evaluate(&profile.gpu_fan_curve, t)),
            },
            _ => FanCommand::MAX,
        };
        let result = self.command(command, vendor);
        if let Err(err) = &result {
            // Its own failure is recorded and retried.
            let _ = self.enter_fallback(Failure::Write(err.clone()), vendor);
        }
        result
    }

    /// Returns the fans to the firmware for good. Later steps and requests write nothing.
    pub fn shutdown(
        &mut self,
        vendor: &mut dyn VendorExtension,
        read_only: bool,
    ) -> Result<(), CoreError> {
        self.stopped = true;
        if read_only || !vendor.has_fan_control() {
            return Ok(());
        }
        self.fallback = None;
        self.claim();
        let result = restore_with_retry(vendor);
        self.applied = result.is_ok().then_some(FanCommand::FIRMWARE);
        self.write_error = result.as_ref().err().map(ToString::to_string);
        result
    }

    /// Whether [`shutdown`](Self::shutdown) ran and succeeded.
    pub fn is_shut_down(&self) -> bool {
        self.stopped && self.write_error.is_none()
    }

    /// Whether the last write, if any, was confirmed.
    pub fn is_working(&self) -> bool {
        self.write_error.is_none()
    }

    /// Whether the interface refused the last speed it was given, whatever happened since.
    pub fn refuses_speeds(&self) -> bool {
        self.refuses_speeds
    }

    pub fn status(
        &self,
        requested: FanMode,
        vendor: Option<&dyn VendorExtension>,
        read_only: bool,
    ) -> FanControlStatus {
        if !vendor.is_some_and(|v| v.has_fan_control()) {
            return FanControlStatus::default();
        }
        if read_only {
            return FanControlStatus {
                state: FanControlState::ReadOnly,
                ..FanControlStatus::default()
            };
        }
        if self.external_max && self.is_working() {
            return FanControlStatus {
                state: FanControlState::Max,
                reason: Some(
                    "Fanlar turbo tuşu veya başka bir araç tarafından tam hıza alındı".to_string(),
                ),
                cpu_duty_pct: FanCommand::MAX.cpu,
                gpu_duty_pct: FanCommand::MAX.gpu,
            };
        }
        let applied = self.applied.unwrap_or(FanCommand::FIRMWARE);
        let state = if self.write_error.is_some() {
            FanControlState::Failed
        } else if self.applied.is_none() {
            FanControlState::Unconfirmed
        } else if self.fallback.is_some() {
            FanControlState::Fallback
        } else if applied == FanCommand::FIRMWARE {
            FanControlState::Firmware
        } else if requested == FanMode::Max {
            FanControlState::Max
        } else {
            FanControlState::Custom
        };
        let reason = match (&self.write_error, &self.fallback) {
            (Some(err), _) => Some(err.clone()),
            (None, Some(fallback)) => Some(fallback.failure.describe()),
            (None, None) => None,
        };
        FanControlStatus {
            state,
            reason,
            cpu_duty_pct: applied.cpu,
            gpu_duty_pct: applied.gpu,
        }
    }

    /// User-facing warnings, most important first.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(err) = &self.write_error {
            warnings.push(format!(
                "Fan denetimi doğrulanamadı, her saniye yeniden deneniyor: {err}"
            ));
        }
        if let Some(fallback) = &self.fallback {
            let outcome = if self.write_error.is_some() {
                "fanlar donanım yazılımına bırakılmaya çalışılıyor"
            } else {
                "fanlar donanım yazılımının denetiminde"
            };
            warnings.push(format!("{}; {outcome}.", fallback.failure.describe()));
        }
        warnings
    }

    fn check_inputs(&mut self, inputs: CoolingInputs<'_>) -> Result<(), Failure> {
        let cpu = inputs.cpu_temp;
        if cpu.valid_value().is_none() {
            return Err(Failure::CpuTemperature(cpu.status));
        }
        let gpu = inputs.gpu_temp;
        // Only a GPU that is known to be off may lack a temperature.
        let gpu_off = matches!(inputs.gpu_power, GpuPower::Absent | GpuPower::Suspended)
            || gpu.status == SampleStatus::Suspended;
        if gpu.valid_value().is_none() && !gpu_off {
            return Err(Failure::GpuTemperature(gpu.status));
        }
        let changed = |known: &Option<String>, sample: &SensorSample| {
            known.is_some() && sample.valid_value().is_some() && *known != sample.source
        };
        let source_changed =
            changed(&self.cpu_source, cpu) || changed(&self.gpu_source, gpu);
        self.cpu_source.clone_from(&cpu.source);
        if gpu.valid_value().is_some() {
            self.gpu_source.clone_from(&gpu.source);
        } else {
            self.gpu_source = None;
            self.gpu_curve.reset();
        }
        if source_changed {
            return Err(Failure::SourceChanged);
        }
        Ok(())
    }

    fn forget_sources(&mut self) {
        self.cpu_source = None;
        self.gpu_source = None;
    }

    fn enter_fallback(
        &mut self,
        failure: Failure,
        vendor: &mut dyn VendorExtension,
    ) -> Result<(), String> {
        if !matches!(failure, Failure::SourceChanged) {
            self.forget_sources();
        }
        self.reset_curves();
        self.fallback = Some(Fallback {
            failure,
            good_ticks: 0,
        });
        self.command(FanCommand::FIRMWARE, vendor)
    }

    fn command(
        &mut self,
        command: FanCommand,
        vendor: &mut dyn VendorExtension,
    ) -> Result<(), String> {
        if command == FanCommand::MAX {
            self.left_max = false;
        }
        let result = vendor.apply_fan_command(command, false);
        self.record(command, result)
    }

    fn record(
        &mut self,
        command: FanCommand,
        result: Result<(), CoreError>,
    ) -> Result<(), String> {
        let result = result.map_err(|err| err.to_string());
        self.applied = result.is_ok().then_some(command);
        self.left_max |= result.is_ok() && command != FanCommand::MAX;
        if command != FanCommand::FIRMWARE {
            self.refuses_speeds = result.is_err();
        }
        self.write_error = result.clone().err();
        result
    }
}

fn restore_with_retry(vendor: &mut dyn VendorExtension) -> Result<(), CoreError> {
    let mut result = Ok(());
    for _ in 0..3 {
        vendor.invalidate_fan_state();
        result = vendor.apply_fan_command(FanCommand::FIRMWARE, false);
        if result.is_ok() {
            break;
        }
    }
    result
}

/// Result of [`restore_firmware_fans`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanRestoreOutcome {
    /// This machine has no supported fan interface. Nothing was written.
    NoInterface,
    /// Firmware control was written and read back.
    Restored {
        provider: &'static str,
    },
}

/// Finds the provider of a writable fan interface. Add new vendors here.
pub(crate) fn probe_fan_provider(sysfs_root: &Path) -> Option<Box<dyn VendorExtension>> {
    AcerNitroExtension::probe(sysfs_root)
        .map(|ext| Box::new(ext) as Box<dyn VendorExtension>)
        .filter(|ext| ext.has_fan_control())
}

/// Result of [`hand_over_fans`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandOver {
    /// The firmware has the fans, or there are none to control.
    Firmware,
    /// They run at full speed, which is safe and may be somebody else's doing. Left alone.
    FullSpeed,
}

/// Ends a manual speed that nobody looks after any more. Must not run at the same time as a
/// [`CoolingController`], which has to be [told](CoolingController::handed_over) afterwards.
pub(crate) fn hand_over_fans(sysfs_root: &Path) -> Result<HandOver, CoreError> {
    let provider = probe_fan_provider(sysfs_root);
    if provider.is_some_and(|p| p.read_fan_command() == Some(FanCommand::MAX)) {
        return Ok(HandOver::FullSpeed);
    }
    restore_firmware_fans(sysfs_root).map(|_| HandOver::Firmware)
}

/// Returns all fans to firmware control without a running daemon. Idempotent.
///
/// This is the recovery path for a daemon that died without cleaning up (SIGKILL, abort, OOM). It
/// always writes, because after a crash or resume a readback of "auto" is not proof.
pub fn restore_firmware_fans(sysfs_root: &Path) -> Result<FanRestoreOutcome, CoreError> {
    let Some(mut vendor) = probe_fan_provider(sysfs_root) else {
        return Ok(FanRestoreOutcome::NoInterface);
    };
    restore_with_retry(vendor.as_mut())?;
    Ok(FanRestoreOutcome::Restored {
        provider: vendor.name(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PowerChordConfig;
    use crate::device::DeviceCapabilities;

    struct FakeFans;

    impl VendorExtension for FakeFans {
        fn name(&self) -> &'static str {
            "FakeFans"
        }
        fn augment_capabilities(&self, _: &mut DeviceCapabilities) {}
        fn sync_initial_config(&self, _: &mut PowerChordConfig) {}
        fn set_battery_charge_limit_80(&mut self, _: bool, _: bool) -> Result<(), CoreError> {
            Ok(())
        }
        fn has_fan_control(&self) -> bool {
            true
        }
    }

    #[test]
    fn firmware_control_is_not_claimed_before_it_was_confirmed() {
        let mut cooling = CoolingController::new();
        let state = |c: &CoolingController| c.status(FanMode::Auto, Some(&FakeFans), false).state;
        assert_eq!(state(&cooling), FanControlState::Unconfirmed);
        cooling.start(&mut FakeFans, false);
        assert_eq!(state(&cooling), FanControlState::Firmware);
    }
}
