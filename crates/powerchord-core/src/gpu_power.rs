//! GPU power-limit control for the selected discrete GPU.
//!
//! Rules enforced here:
//! - Bounds come from the driver of that device. Unknown bounds mean firmware stays in control.
//! - A value outside the current bounds is never written and never silently clamped. The stored
//!   preference is left untouched and the reason is reported.
//! - Control is advertised only after a write was accepted *and* confirmed by reading it back.
//! - The limit found before the first change is restored when no request is in force. Only a
//!   limit this process changed is ever restored.
//! - Every write goes through one function that asks the driver for its bounds again first.
//!
//! Internally everything is in microwatts, the finest native unit, so no bound is widened and no
//! original value is altered by rounding.

use std::fs;
use std::path::{Path, PathBuf};

use crate::control::{
    control_id, is_writable_attr, read_u64, sysfs_write, ControlRange, ControlState,
    ControlStatus, ControlValue,
};
use crate::gpu::pci_dir;
use crate::nvml::NvmlApi;

const UW_PER_W: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PowerLimits {
    pub min_mw: Option<u32>,
    pub max_mw: Option<u32>,
    pub step_mw: Option<u32>,
    pub default_mw: Option<u32>,
    pub current_mw: Option<u32>,
    /// Lowest of all active limiters, when the driver reports it.
    pub enforced_mw: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PowerLimitError {
    NotSupported,
    PermissionDenied,
    /// The device stopped being awake (or being the same device) before it could be asked.
    Asleep,
    Other(String),
}

impl PowerLimitError {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::NotSupported => {
                "sürücü veya firmware bu GPU için güç sınırı ayarını desteklemiyor".to_string()
            }
            Self::PermissionDenied => "GPU güç sınırı için yetki yok".to_string(),
            Self::Asleep => "GPU şu anda uyanık değil".to_string(),
            Self::Other(message) => message.clone(),
        }
    }
}

/// Limits as the driver states them, in microwatts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeLimits {
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub step: Option<u64>,
    pub default: Option<u64>,
    pub current: Option<u64>,
    pub enforced: Option<u64>,
}

impl From<PowerLimits> for NativeLimits {
    fn from(l: PowerLimits) -> Self {
        let uw = |mw: Option<u32>| mw.map(|v| u64::from(v) * 1000);
        Self {
            min: uw(l.min_mw),
            max: uw(l.max_mw),
            step: uw(l.step_mw),
            default: uw(l.default_mw),
            current: uw(l.current_mw),
            enforced: uw(l.enforced_mw),
        }
    }
}

impl NativeLimits {
    /// Usable bounds. A zero or missing bound means the driver does not know its limits.
    fn range(&self) -> Option<(u64, u64)> {
        match (self.min, self.max) {
            (Some(min), Some(max)) if min > 0 && min <= max => Some((min, max)),
            _ => None,
        }
    }

    fn fits(&self, uw: u64) -> bool {
        self.range().is_some_and(|(min, max)| (min..=max).contains(&uw))
    }
}

/// One awake device whose limit can be read and possibly written.
pub(crate) trait PowerLimitPort {
    fn source(&self) -> &'static str;
    fn limits(&self) -> Result<NativeLimits, PowerLimitError>;
    fn set_uw(&self, microwatts: u64) -> Result<(), PowerLimitError>;
}

pub(crate) struct NvmlPort<'a> {
    pub api: &'a dyn NvmlApi,
    pub bdf: &'a str,
}

impl PowerLimitPort for NvmlPort<'_> {
    fn source(&self) -> &'static str {
        "nvml"
    }
    fn limits(&self) -> Result<NativeLimits, PowerLimitError> {
        self.api.power_limits(self.bdf).map(Into::into)
    }
    fn set_uw(&self, microwatts: u64) -> Result<(), PowerLimitError> {
        // Everything offered here came from the driver in milliwatts or is a whole watt.
        let mw = u32::try_from(microwatts / 1000).ok().filter(|_| microwatts.is_multiple_of(1000));
        let mw = mw.ok_or_else(|| PowerLimitError::Other("geçersiz güç değeri".into()))?;
        self.api.set_power_limit_mw(self.bdf, mw)
    }
}

/// amdgpu `power1_cap*` (microwatts). Resolved from the PCI device on every use because hwmon
/// numbering is not stable.
pub(crate) struct HwmonPort {
    dir: PathBuf,
}

impl HwmonPort {
    pub fn find(sysfs_root: &Path, bdf: &str) -> Option<Self> {
        let entries = fs::read_dir(pci_dir(sysfs_root, bdf).join("hwmon")).ok()?;
        entries
            .flatten()
            .map(|e| e.path())
            .find(|p| p.join("power1_cap").exists())
            .map(|dir| Self { dir })
    }

    fn read(&self, name: &str) -> Option<u64> {
        read_u64(&self.dir.join(name))
    }
}

impl PowerLimitPort for HwmonPort {
    fn source(&self) -> &'static str {
        "hwmon:power1_cap"
    }

    fn limits(&self) -> Result<NativeLimits, PowerLimitError> {
        Ok(NativeLimits {
            min: self.read("power1_cap_min"),
            max: self.read("power1_cap_max"),
            // amdgpu stores the cap in whole watts.
            step: Some(UW_PER_W),
            default: self.read("power1_cap_default"),
            current: self.read("power1_cap"),
            enforced: None,
        })
    }

    fn set_uw(&self, microwatts: u64) -> Result<(), PowerLimitError> {
        let path = self.dir.join("power1_cap");
        if !is_writable_attr(&path) {
            return Err(PowerLimitError::NotSupported);
        }
        sysfs_write(&path, &microwatts.to_string()).map_err(|err| match err.raw_os_error() {
            Some(libc::EOPNOTSUPP) => PowerLimitError::NotSupported,
            Some(libc::EACCES | libc::EPERM) => PowerLimitError::PermissionDenied,
            _ => PowerLimitError::Other(err.to_string()),
        })
    }
}

/// The active profile's stored GPU power target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GpuPowerRequest {
    /// Zero means "leave the firmware default".
    pub watts: u16,
    /// False for built-in reference numbers nobody chose for this device.
    pub chosen: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Support {
    #[default]
    Unknown,
    Proven,
    Unsupported(String),
}

/// A limit this process changed and still has to put back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owned {
    /// Limit in force before our first change.
    original: u64,
    /// What we last wrote, as read back.
    value: u64,
    /// Where firmware moved it while `value` was outside a temporarily reduced range.
    clamped: Option<u64>,
}

impl Owned {
    /// False once somebody else has set the limit.
    fn is(&self, current: u64) -> bool {
        current == self.value || Some(current) == self.clamped
    }
}

/// Why an operation did not take effect. `Deferred` means the device could not be asked.
type Refusal = (ControlStatus, String);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Release {
    Done,
    /// The original is outside the current bounds. Ownership is kept until it fits again.
    Deferred(String),
}

#[derive(Debug, Default)]
pub(crate) struct GpuPowerController {
    identity: Option<String>,
    limits: Option<NativeLimits>,
    support: Support,
    owned: Option<Owned>,
    /// A write decision is due. Between triggers the device is only observed, so changes made
    /// by firmware or another tool are reported instead of being fought every second.
    pending: bool,
    /// Writability is still unknown and has not been tried under these bounds.
    probe_due: bool,
    /// Something other than us keeps this GPU awake, so trying it out does not prolong that.
    probe_allowed: bool,
    state: Option<ControlState>,
    warning: Option<String>,
}

fn watts(uw: u64) -> String {
    if uw.is_multiple_of(UW_PER_W) {
        format!("{} W", uw / UW_PER_W)
    } else {
        format!("{:.1} W", uw as f64 / UW_PER_W as f64)
    }
}

/// Reported values are milliwatts; bounds are rounded inwards separately.
fn nearest_mw(uw: u64) -> i64 {
    i64::try_from((uw + 500) / 1000).unwrap_or(i64::MAX)
}

fn check_range(request_w: u16, (min, max): (u64, u64)) -> Result<u64, String> {
    let uw = u64::from(request_w) * UW_PER_W;
    if (min..=max).contains(&uw) {
        Ok(uw)
    } else {
        Err(format!(
            "{request_w} W bu GPU'nun şu anki {} – {} aralığının dışında",
            watts(min),
            watts(max)
        ))
    }
}

impl GpuPowerController {
    /// Attaches to a device. A different device never inherits bounds, proof or ownership.
    pub fn bind(&mut self, identity: Option<String>) {
        if self.identity != identity {
            *self = Self {
                identity,
                pending: true,
                probe_due: true,
                ..Self::default()
            };
        }
    }

    /// Forgets the bounds after AC, resume or topology changes. They are unknown until the
    /// device is awake and can be asked again.
    pub fn invalidate(&mut self) {
        self.limits = None;
        self.support = Support::Unknown;
        self.pending = true;
        self.probe_due = true;
    }

    /// Whether the GPU is awake for a reason of its own. Only then may a write that changes
    /// nothing be used to find out if limits can be set at all.
    pub fn allow_probe(&mut self, allowed: bool) {
        self.probe_allowed = allowed;
    }

    pub fn request_apply(&mut self) {
        self.pending = true;
    }

    /// True until the stored request has been judged against the device.
    pub fn decision_due(&self) -> bool {
        self.pending
    }

    pub fn has_control(&self) -> bool {
        self.support == Support::Proven && self.range().is_some_and(|(min, max)| min < max)
    }

    pub fn owns_limit(&self) -> bool {
        self.owned.is_some()
    }

    pub fn state(&self) -> Option<&ControlState> {
        self.state.as_ref()
    }

    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    fn range(&self) -> Option<(u64, u64)> {
        self.limits.as_ref()?.range()
    }

    /// Whole-watt bounds for the legacy fields, rounded inwards so both ends are valid requests.
    pub fn range_watts(&self) -> Option<(u16, u16)> {
        let (min, max) = self.range()?;
        let clamp = |w: u64| u16::try_from(w).unwrap_or(u16::MAX);
        Some((clamp(min.div_ceil(UW_PER_W)), clamp(max / UW_PER_W)))
    }

    /// Checks a request against what is known right now. Unknown bounds are not an error: the
    /// request is stored and evaluated when the GPU is next awake.
    pub fn validate(&self, request_w: u16) -> Result<(), String> {
        if request_w == 0 {
            return Ok(());
        }
        if let Support::Unsupported(reason) = &self.support {
            return Err(reason.clone());
        }
        if let Some(state) = self.state.as_ref().filter(|s| s.status == ControlStatus::Unsupported)
        {
            return Err(state.reason.clone().unwrap_or_default());
        }
        match self.range() {
            Some(range) => check_range(request_w, range).map(|_| ()),
            None => Ok(()),
        }
    }

    fn publish(
        &mut self,
        request: GpuPowerRequest,
        source: &str,
        status: ControlStatus,
        reason: Option<String>,
    ) {
        let mut state = ControlState::new(
            control_id::GPU_POWER_LIMIT,
            self.identity.as_deref().unwrap_or_default(),
            "mW",
            source,
        );
        let limits = self.limits.unwrap_or_default();
        state.range = limits.range().map(|(min, max)| ControlRange {
            min: i64::try_from(min.div_ceil(1000)).unwrap_or(i64::MAX),
            max: i64::try_from(max / 1000).unwrap_or(i64::MAX),
            step: limits.step.map(nearest_mw),
            default: limits.default.map(nearest_mw),
        });
        state.requested =
            (request.watts > 0).then(|| ControlValue::from(u32::from(request.watts) * 1000));
        state.selected = matches!(
            status,
            ControlStatus::Applied
                | ControlStatus::ReadOnly
                | ControlStatus::Mismatch
                | ControlStatus::Failed
        )
        .then(|| state.requested.clone())
        .flatten();
        state.applied = self
            .owned
            .map(|o| o.clamped.unwrap_or(o.value))
            .or(limits.current.filter(|_| status == ControlStatus::Applied))
            .map(|uw| ControlValue::Number(nearest_mw(uw)));
        state.observed = limits.current.map(|uw| ControlValue::Number(nearest_mw(uw)));
        let problem = matches!(
            status,
            ControlStatus::Rejected
                | ControlStatus::Unsupported
                | ControlStatus::Mismatch
                | ControlStatus::Failed
        );
        self.warning = reason
            .as_ref()
            .filter(|_| problem && (request.chosen || self.owned.is_some()))
            .map(|r| format!("GPU güç hedefi etkin değil: {r}."));
        self.state = Some(state.finish(status, reason));
    }

    /// The device cannot be asked without waking it.
    pub fn defer(&mut self, request: GpuPowerRequest) {
        self.pending = true;
        let source = self.state.as_ref().map(|s| s.source.clone()).unwrap_or_default();
        if let Support::Unsupported(why) = &self.support {
            let why = why.clone();
            self.publish(request, &source, ControlStatus::Unsupported, Some(why));
        } else if request.chosen && request.watts > 0 {
            self.publish(
                request,
                &source,
                ControlStatus::Deferred,
                Some("GPU uykuda; istek, GPU kendiliğinden uyandığında değerlendirilecek".into()),
            );
        } else if self.owned.is_some() {
            self.publish(
                request,
                &source,
                ControlStatus::Deferred,
                Some("GPU uykuda; özgün sınır, GPU kendiliğinden uyandığında geri yüklenecek".into()),
            );
        } else {
            self.publish(
                request,
                &source,
                ControlStatus::FirmwareDefault,
                Some("GPU uykuda; firmware varsayılanı geçerli".into()),
            );
        }
        // A sleeping device has no observable limit.
        if let Some(state) = &mut self.state {
            state.observed = None;
        }
    }

    /// The interface needed to ask the device is missing right now. Not remembered as a property
    /// of the device: a driver may still be loading.
    pub fn unavailable(&mut self, request: GpuPowerRequest, reason: String) {
        self.limits = None;
        self.pending = true;
        self.publish(request, "", ControlStatus::Unsupported, Some(reason));
    }

    fn mark_unsupported(&mut self, request: GpuPowerRequest, source: &str, reason: String) {
        self.support = Support::Unsupported(reason.clone());
        self.pending = false;
        self.publish(request, source, ControlStatus::Unsupported, Some(reason));
    }

    /// Takes in freshly read limits. New bounds make a new decision due.
    fn learn(&mut self, limits: NativeLimits) {
        if self.range() != limits.range() {
            self.pending = true;
            self.probe_due = true;
            self.support = Support::Unknown;
        }
        if let (Some(owned), Some(current), true) =
            (&mut self.owned, limits.current, limits.range().is_some())
        {
            if !limits.fits(owned.value) && current != owned.value {
                // Our value no longer fits, so firmware lowered it. That is not a new owner.
                owned.clamped = Some(current);
            }
        }
        self.limits = Some(limits);
    }

    fn refresh(&mut self, port: &dyn PowerLimitPort) -> Result<NativeLimits, Refusal> {
        let limits = port.limits().map_err(|err| self.classify(err))?;
        self.learn(limits);
        Ok(limits)
    }

    /// Reads the device and, when a decision is due, applies the stored request to it.
    pub fn reconcile(
        &mut self,
        port: &dyn PowerLimitPort,
        request: GpuPowerRequest,
        read_only: bool,
    ) {
        let source = port.source();
        let limits = match port.limits() {
            Ok(limits) => limits,
            Err(PowerLimitError::Asleep) => return self.defer(request),
            Err(PowerLimitError::NotSupported) => {
                self.limits = None;
                let reason = PowerLimitError::NotSupported.describe();
                return self.mark_unsupported(request, source, reason);
            }
            Err(err) => {
                // Decided again as soon as the limits are readable; no need to keep asking.
                self.limits = None;
                self.pending = false;
                return self.publish(request, source, ControlStatus::Failed, Some(err.describe()));
            }
        };
        self.learn(limits);

        let (range, current) = match usable(&limits) {
            Ok(found) => found,
            Err(reason) => return self.mark_unsupported(request, source, reason),
        };

        let (target, status, reason) = self.plan(request, range);
        if read_only {
            let reason = reason.unwrap_or_else(|| "salt-okunur mod: yazılmadı".to_string());
            let status = if target.is_some() { ControlStatus::ReadOnly } else { status };
            return self.publish(request, source, status, Some(reason));
        }
        if let Support::Unsupported(why) = &self.support {
            let why = why.clone();
            return self.publish(request, source, ControlStatus::Unsupported, Some(why));
        }

        let probe = target.is_none() && self.probe_due && self.probe_allowed;
        if !self.pending && !(probe && self.owned.is_none()) {
            return self.observe(request, source, target, current, (status, reason));
        }
        // Set again below if the bounds turn out to have moved in the meantime.
        self.pending = false;

        let result = match target {
            Some(uw) => self
                .change(port, |ctl, l| {
                    (ctl.support != Support::Proven || l.current != Some(uw)).then_some(uw)
                })
                .map(|()| (status, self.limits.as_ref().and_then(enforced_note))),
            None => match self.release(port) {
                Ok(Release::Done) if probe && self.support == Support::Unknown => {
                    self.prove(port).map(|()| (status, reason))
                }
                Ok(Release::Done) => Ok((status, reason)),
                Ok(Release::Deferred(why)) if status == ControlStatus::Rejected => {
                    Ok((status, Some(format!("{}; {why}", reason.unwrap_or_default()))))
                }
                Ok(Release::Deferred(why)) => Ok((ControlStatus::Deferred, Some(why))),
                Err(refusal) => Err(refusal),
            },
        };
        match result {
            Ok((status, reason)) => self.publish(request, source, status, reason),
            Err((ControlStatus::Deferred, _)) => self.defer(request),
            Err((status, why)) => self.publish(request, source, status, Some(why)),
        }
    }

    /// Decides what a stored request means under the given bounds.
    fn plan(
        &self,
        request: GpuPowerRequest,
        range: (u64, u64),
    ) -> (Option<u64>, ControlStatus, Option<String>) {
        if request.watts == 0 {
            let why = "güç hedefi seçilmedi; firmware varsayılanı geçerli";
            return (None, ControlStatus::FirmwareDefault, Some(why.into()));
        }
        match check_range(request.watts, range) {
            Err(why) => (
                None,
                ControlStatus::Rejected,
                Some(format!("{why}; tercih saklandı, firmware varsayılanı korunuyor")),
            ),
            Ok(_) if !request.chosen => (
                None,
                ControlStatus::FirmwareDefault,
                Some(format!(
                    "{} W yerleşik referans değerdir, bu cihaz için seçilmedi; \
                     firmware varsayılanı geçerli",
                    request.watts
                )),
            ),
            Ok(uw) => (Some(uw), ControlStatus::Applied, None),
        }
    }

    /// Between triggers: report drift, do not write.
    fn observe(
        &mut self,
        request: GpuPowerRequest,
        source: &str,
        target: Option<u64>,
        current: u64,
        (status, reason): (ControlStatus, Option<String>),
    ) {
        let last = self.state.as_ref().map(|s| (s.status, s.reason.clone()));
        let (status, reason) = match (target, last) {
            (Some(_), Some((ControlStatus::Failed, why))) => (ControlStatus::Failed, why),
            (Some(uw), _) if uw != current => {
                (ControlStatus::Mismatch, Some(mismatch(uw, current)))
            }
            (Some(_), _) => (
                ControlStatus::Applied,
                self.limits.as_ref().and_then(enforced_note),
            ),
            (None, Some((ControlStatus::Failed, why))) => (ControlStatus::Failed, why),
            // An earlier restore did not succeed; keep saying so until the next trigger.
            (None, Some(last)) if self.owned.is_some() => last,
            (None, _) => (status, reason),
        };
        self.publish(request, source, status, reason);
    }

    /// The only place that writes. Asks for the limits right before the write, lets `choose`
    /// decide from those same values and refuses anything outside them. Returns the limit found
    /// and the value written, if any.
    fn guarded_set(
        &mut self,
        port: &dyn PowerLimitPort,
        choose: impl FnOnce(&Self, &NativeLimits) -> Option<u64>,
    ) -> Result<(u64, Option<u64>), Refusal> {
        let limits = self.refresh(port)?;
        let (range, before) =
            usable(&limits).map_err(|why| (ControlStatus::Unsupported, why))?;
        let Some(target) = choose(self, &limits) else {
            return Ok((before, None));
        };
        if !limits.fits(target) {
            let why = format!(
                "{} şu anki {} – {} aralığının dışında; yazılmadı",
                watts(target),
                watts(range.0),
                watts(range.1)
            );
            return Err((ControlStatus::Rejected, why));
        }
        self.probe_due = false;
        port.set_uw(target).map_err(|err| self.classify(err))?;
        Ok((before, Some(target)))
    }

    /// Writes a value, takes ownership of what actually changed and confirms the result.
    fn change(
        &mut self,
        port: &dyn PowerLimitPort,
        choose: impl FnOnce(&Self, &NativeLimits) -> Option<u64>,
    ) -> Result<(), Refusal> {
        let (before, Some(target)) = self.guarded_set(port, choose)? else {
            return Ok(());
        };
        let still_ours = |o: &Owned| {
            o.is(before) || self.limits.is_some_and(|l| !l.fits(o.original))
        };
        let original = self.owned.filter(still_ours).map_or(before, |o| o.original);
        // Take ownership before reading back, so a failed readback still gets restored.
        self.owned = Some(Owned { original, value: target, clamped: None });
        let observed = self.read_back(port)?;
        self.owned = (observed != original).then_some(Owned {
            original,
            value: observed,
            clamped: None,
        });
        if observed == target {
            self.support = Support::Proven;
            Ok(())
        } else {
            self.support = Support::Unknown;
            Err((ControlStatus::Mismatch, mismatch(target, observed)))
        }
    }

    /// Rewrites the value already in force. Nothing changes on a device that supports it, and
    /// drivers that expose bounds but refuse writes (common on laptops) are found out here.
    fn prove(&mut self, port: &dyn PowerLimitPort) -> Result<(), Refusal> {
        self.change(port, |_, l| l.current.filter(|uw| l.fits(*uw)))
    }

    /// Restores the limit found before our first change, if ours is still in force. While the
    /// original does not fit, the driver default stands in for it and ownership is kept.
    pub fn release(&mut self, port: &dyn PowerLimitPort) -> Result<Release, Refusal> {
        if self.owned.is_none() {
            return Ok(Release::Done);
        }
        if let Err(why) = usable(&self.refresh(port)?) {
            return Ok(Release::Deferred(format!("özgün sınır şimdilik geri yüklenemiyor: {why}")));
        }
        let (before, written) = self.guarded_set(port, |ctl, l| {
            let (owned, current) = (ctl.owned?, l.current?);
            let target = Some(owned.original)
                .filter(|uw| l.fits(*uw))
                .or(l.default.filter(|uw| l.fits(*uw)))?;
            (owned.is(current) && target != current).then_some(target)
        })?;
        let Some(owned) = self.owned.as_mut().filter(|o| o.is(before)) else {
            // Someone else changed the limit after us; it is no longer ours to restore.
            self.owned = None;
            return Ok(Release::Done);
        };
        let original = owned.original;
        let mut now = before;
        if let Some(target) = written {
            owned.clamped = Some(target);
            now = self.read_back(port)?;
            if now != target {
                self.owned = Some(Owned { original, value: now, clamped: None });
                let why = format!("{} sınırı geri yüklenemedi", watts(target));
                return Err((ControlStatus::Mismatch, why));
            }
        }
        if now == original {
            self.owned = None;
            return Ok(Release::Done);
        }
        Ok(Release::Deferred(format!(
            "özgün {} sınırı şu anki aralığın dışında; aralık genişleyince geri yüklenecek",
            watts(original)
        )))
    }

    fn read_back(&mut self, port: &dyn PowerLimitPort) -> Result<u64, Refusal> {
        self.refresh(port)?.current.ok_or_else(|| {
            (ControlStatus::Failed, "yazılan güç sınırı geri okunamadı".to_string())
        })
    }

    fn classify(&mut self, err: PowerLimitError) -> Refusal {
        let why = err.describe();
        match err {
            PowerLimitError::NotSupported => {
                self.support = Support::Unsupported(why.clone());
                (ControlStatus::Unsupported, why)
            }
            PowerLimitError::Asleep => {
                self.pending = true;
                (ControlStatus::Deferred, why)
            }
            _ => (ControlStatus::Failed, why),
        }
    }

    /// Judges a request by the limits in force right now, not by the last known ones: the
    /// adapter may have changed since. Falls back to those if the GPU just went to sleep.
    pub fn check_request(
        &mut self,
        port: &dyn PowerLimitPort,
        request_w: u16,
    ) -> Result<(), String> {
        let limits = match self.refresh(port) {
            Ok(limits) => limits,
            Err((ControlStatus::Deferred, _)) => return self.validate(request_w),
            Err((_, why)) => return Err(why),
        };
        if let Support::Unsupported(why) = &self.support {
            return Err(why.clone());
        }
        let (range, _) = usable(&limits)?;
        check_range(request_w, range).map(|_| ())
    }

    /// Applies an explicit user request; `0` returns control to the firmware. On any failure the
    /// caller keeps the old preference and reconciles again, which puts the previous limit back.
    /// A request that can only be carried out later is not a failure.
    pub fn set_explicit(
        &mut self,
        port: &dyn PowerLimitPort,
        request_w: u16,
        read_only: bool,
    ) -> Result<(), String> {
        self.pending = true;
        if request_w > 0 {
            self.check_request(port, request_w)?;
        }
        if read_only {
            return Ok(());
        }
        let uw = u64::from(request_w) * UW_PER_W;
        let result = if request_w == 0 {
            self.release(port).map(|_| ())
        } else {
            self.change(port, |ctl, l| {
                (ctl.support != Support::Proven || l.current != Some(uw)).then_some(uw)
            })
        };
        match result {
            Err((status, why)) if status != ControlStatus::Deferred => Err(why),
            _ => Ok(()),
        }
    }
}

/// Bounds and current value, or why this device cannot be controlled.
fn usable(limits: &NativeLimits) -> Result<((u64, u64), u64), String> {
    let range = limits.range().ok_or("sürücü güç sınırı aralığını bildirmiyor")?;
    let current = limits.current.ok_or("geçerli güç sınırı geri okunamıyor")?;
    if range.0 == range.1 {
        return Err(format!("GPU güç sınırı {} değerinde kilitli", watts(range.0)));
    }
    Ok((range, current))
}

fn mismatch(wanted: u64, observed: u64) -> String {
    format!("istenen {}, geri okunan {}", watts(wanted), watts(observed))
}

fn enforced_note(limits: &NativeLimits) -> Option<String> {
    let (enforced, current) = (limits.enforced?, limits.current?);
    (enforced < current).then(|| {
        format!(
            "firmware şu anda daha düşük bir sınır uyguluyor: {}",
            watts(enforced)
        )
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    pub(crate) const NO_REQUEST: GpuPowerRequest = GpuPowerRequest {
        watts: 0,
        chosen: false,
    };

    fn chosen(watts: u16) -> GpuPowerRequest {
        GpuPowerRequest {
            watts,
            chosen: true,
        }
    }

    struct FakePort {
        limits: Cell<PowerLimits>,
        writes: RefCell<Vec<u32>>,
        set_error: RefCell<Option<PowerLimitError>>,
        /// Driver accepts the call but settles on another value.
        settles_at: Cell<Option<u32>>,
        /// After this many reads the maximum drops to the given value.
        shrink_after_reads: Cell<Option<(u32, u32)>>,
    }

    impl FakePort {
        fn new(min_w: u32, max_w: u32, default_w: u32) -> Self {
            Self {
                limits: Cell::new(PowerLimits {
                    min_mw: Some(min_w * 1000),
                    max_mw: Some(max_w * 1000),
                    default_mw: Some(default_w * 1000),
                    current_mw: Some(default_w * 1000),
                    ..PowerLimits::default()
                }),
                writes: RefCell::default(),
                set_error: RefCell::default(),
                settles_at: Cell::default(),
                shrink_after_reads: Cell::default(),
            }
        }

        fn update(&self, f: impl FnOnce(&mut PowerLimits)) {
            let mut l = self.limits.get();
            f(&mut l);
            self.limits.set(l);
        }

        fn current(&self) -> u32 {
            self.limits.get().current_mw.unwrap()
        }
    }

    impl PowerLimitPort for FakePort {
        fn source(&self) -> &'static str {
            "fake"
        }
        fn limits(&self) -> Result<NativeLimits, PowerLimitError> {
            let seen = self.limits.get();
            match self.shrink_after_reads.get() {
                Some((1, max)) => {
                    self.update(|l| l.max_mw = Some(max));
                    self.shrink_after_reads.set(None);
                }
                Some((n, max)) => self.shrink_after_reads.set(Some((n - 1, max))),
                None => {}
            }
            Ok(seen.into())
        }
        fn set_uw(&self, uw: u64) -> Result<(), PowerLimitError> {
            assert_eq!(uw % 1000, 0);
            let mw = u32::try_from(uw / 1000).unwrap();
            self.writes.borrow_mut().push(mw);
            if let Some(err) = self.set_error.borrow().clone() {
                return Err(err);
            }
            let l = self.limits.get();
            assert!(
                (l.min_mw.unwrap()..=l.max_mw.unwrap()).contains(&mw),
                "out-of-range write: {mw} mW"
            );
            self.update(|l| l.current_mw = Some(self.settles_at.get().unwrap_or(mw)));
            Ok(())
        }
    }

    fn controller() -> GpuPowerController {
        let mut c = GpuPowerController::default();
        c.bind(Some("pci:test".into()));
        c.allow_probe(true);
        c
    }

    fn status(c: &GpuPowerController) -> ControlStatus {
        c.state().unwrap().status
    }

    #[test]
    fn old_140w_profile_on_80w_gpu_is_not_written_and_firmware_default_stays() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(140), false);
        assert_eq!(status(&c), ControlStatus::Rejected);
        assert_eq!(port.current(), 80_000);
        // Only the no-op capability check touched the driver.
        assert_eq!(*port.writes.borrow(), [80_000]);
        let state = c.state().unwrap();
        assert_eq!(state.requested, Some(ControlValue::Number(140_000)));
        assert_eq!(state.selected, None);
        assert!(state.reason.as_ref().unwrap().contains("140 W"));
        assert!(c.warning().unwrap().contains("140 W"));
        assert!(c.has_control());
        assert_eq!(c.range_watts(), Some((35, 80)));
    }

    #[test]
    fn builtin_reference_value_never_caps_a_larger_gpu() {
        let (port, mut c) = (FakePort::new(60, 175, 175), controller());
        let builtin = GpuPowerRequest {
            watts: 140,
            chosen: false,
        };
        c.reconcile(&port, builtin, false);
        assert_eq!(status(&c), ControlStatus::FirmwareDefault);
        assert_eq!(port.current(), 175_000);
        assert_eq!(c.warning(), None);

        // Above the old 140 W ceiling is an ordinary request here.
        c.request_apply();
        c.reconcile(&port, chosen(160), false);
        assert_eq!(status(&c), ControlStatus::Applied);
        assert_eq!(port.current(), 160_000);
    }

    #[test]
    fn applied_limit_is_read_back_and_original_restored_when_request_ends() {
        let (port, mut c) = (FakePort::new(35, 80, 75), controller());
        c.reconcile(&port, chosen(50), false);
        assert_eq!(status(&c), ControlStatus::Applied);
        assert_eq!(c.state().unwrap().observed, Some(ControlValue::Number(50_000)));
        c.reconcile(&port, chosen(50), false);
        assert_eq!(*port.writes.borrow(), [50_000], "no rewrite between triggers");

        c.request_apply();
        c.reconcile(&port, chosen(60), false);
        c.request_apply();
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(port.current(), 75_000);
        assert!(!c.owns_limit());
    }

    #[test]
    fn sub_watt_bounds_are_not_truncated() {
        let port = FakePort::new(1, 1, 1);
        port.update(|l| {
            l.min_mw = Some(35_500);
            l.max_mw = Some(80_400);
            l.current_mw = Some(80_400);
            l.default_mw = Some(80_400);
        });
        let mut c = controller();
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(c.range_watts(), Some((36, 80)));
        assert_eq!(*port.writes.borrow(), [80_400]);
        assert!(c.validate(35).is_err());
        assert!(c.validate(36).is_ok());
    }

    #[test]
    fn unsupported_setter_is_found_by_noop_write_and_not_retried() {
        let (port, mut c) = (FakePort::new(5, 140, 140), controller());
        *port.set_error.borrow_mut() = Some(PowerLimitError::NotSupported);
        for _ in 0..3 {
            c.request_apply();
            c.reconcile(&port, chosen(90), false);
        }
        assert_eq!(status(&c), ControlStatus::Unsupported);
        assert!(!c.has_control());
        assert_eq!(port.writes.borrow().len(), 1);
        assert!(c.validate(90).is_err());
        assert!(c.set_explicit(&port, 90, false).is_err());
        assert_eq!(port.writes.borrow().len(), 1);
    }

    #[test]
    fn locked_and_unknown_bounds_leave_firmware_in_control() {
        let locked = FakePort::new(60, 60, 60);
        let unknown = FakePort::new(1, 1, 60);
        unknown.update(|l| {
            l.min_mw = None;
            l.max_mw = None;
        });
        let zero_min = FakePort::new(0, 200, 200);
        for port in [locked, unknown, zero_min] {
            let mut c = controller();
            c.reconcile(&port, chosen(60), false);
            assert_eq!(status(&c), ControlStatus::Unsupported);
            assert!(!c.has_control());
            assert!(c.set_explicit(&port, 60, false).is_err());
            assert!(port.writes.borrow().is_empty());
        }
    }

    #[test]
    fn readback_mismatch_is_reported_and_is_not_proof_of_control() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        port.settles_at.set(Some(65_000));
        c.reconcile(&port, chosen(50), false);
        assert_eq!(status(&c), ControlStatus::Mismatch);
        assert!(!c.has_control());
        assert_eq!(c.state().unwrap().observed, Some(ControlValue::Number(65_000)));
        assert!(c.warning().unwrap().contains("65 W"));

        // An explicit request reports the same thing as an error, and the next decision restores.
        assert!(c.set_explicit(&port, 45, false).unwrap_err().contains("65 W"));
        port.settles_at.set(None);
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(port.current(), 80_000);
    }

    #[test]
    fn shrinking_bounds_after_unplugging_drop_the_request_and_return_later() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(70), false);
        assert_eq!(status(&c), ControlStatus::Applied);

        port.update(|l| {
            l.max_mw = Some(55_000);
            l.default_mw = Some(55_000);
            l.current_mw = Some(55_000);
        });
        c.invalidate();
        assert!(!c.has_control(), "bounds are unknown until asked again");
        c.reconcile(&port, chosen(70), false);
        assert_eq!(status(&c), ControlStatus::Rejected);
        assert_eq!(port.current(), 55_000);

        // Bounds growing back without any trigger are noticed too.
        port.update(|l| l.max_mw = Some(80_000));
        c.reconcile(&port, chosen(70), false);
        assert_eq!(status(&c), ControlStatus::Applied);
        assert_eq!(port.current(), 70_000);
    }

    #[test]
    fn external_changes_are_reported_not_fought() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(50), false);
        port.update(|l| l.current_mw = Some(62_000));
        c.reconcile(&port, chosen(50), false);
        assert_eq!(status(&c), ControlStatus::Mismatch);
        assert_eq!(port.writes.borrow().len(), 1);
        // The other tool's limit is not "restored" away either.
        c.request_apply();
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(port.current(), 62_000);
    }

    #[test]
    fn sleeping_gpu_defers_and_read_only_never_writes() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.defer(chosen(50));
        assert_eq!(status(&c), ControlStatus::Deferred);
        assert!(c.validate(500).is_ok(), "unknown bounds cannot reject");
        c.reconcile(&port, chosen(50), true);
        assert_eq!(status(&c), ControlStatus::ReadOnly);
        assert!(!c.has_control());
        assert!(c.validate(500).is_err());
        assert!(c.set_explicit(&port, 500, true).is_err());
        assert!(c.set_explicit(&port, 50, true).is_ok());
        assert!(port.writes.borrow().is_empty());
    }

    #[test]
    fn failed_restore_keeps_ownership_for_a_later_attempt() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(50), false);
        *port.set_error.borrow_mut() = Some(PowerLimitError::PermissionDenied);
        c.request_apply();
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(status(&c), ControlStatus::Failed);
        assert!(c.owns_limit() && c.warning().is_some());
        *port.set_error.borrow_mut() = None;
        c.release(&port).unwrap();
        assert_eq!(port.current(), 80_000);
    }

    #[test]
    fn bounds_shrinking_between_reads_are_never_exceeded() {
        // The driver lowers its maximum after the decision was made, before the write.
        let (port, mut c) = (FakePort::new(35, 80, 55), controller());
        port.shrink_after_reads.set(Some((1, 50_000)));
        c.reconcile(&port, NO_REQUEST, false);
        assert!(port.writes.borrow().is_empty(), "{:?}", port.writes.borrow());

        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        port.shrink_after_reads.set(Some((1, 50_000)));
        assert!(c.set_explicit(&port, 55, false).is_err());
        assert!(port.writes.borrow().is_empty());
    }

    #[test]
    fn a_limit_that_already_matched_is_not_ours_to_restore() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        port.update(|l| l.current_mw = Some(60_000));
        c.reconcile(&port, chosen(60), false);
        assert!(!c.owns_limit());
        let _ = c.release(&port);
        assert_eq!(port.current(), 60_000);
    }

    #[test]
    fn a_temporary_restriction_defers_the_restore_instead_of_forgetting_it() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(50), false);
        port.update(|l| {
            l.max_mw = Some(45_000);
            l.default_mw = Some(45_000);
            l.current_mw = Some(45_000);
        });
        c.invalidate();
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(status(&c), ControlStatus::Deferred);
        assert!(c.owns_limit());

        // The adapter is back; firmware left its lower value in place.
        port.update(|l| l.max_mw = Some(80_000));
        c.reconcile(&port, NO_REQUEST, false);
        assert_eq!(port.current(), 80_000);
        assert!(!c.owns_limit());
    }

    #[test]
    fn ownership_during_a_restriction_ends_only_with_a_foreign_change() {
        // Restricted to 45 W with 50 W in force, then `after` is found under the full range.
        for (after, expected) in [(45, 80), (50, 80), (62, 62)] {
            let (port, mut c) = (FakePort::new(35, 80, 80), controller());
            c.reconcile(&port, chosen(50), false);
            port.update(|l| (l.max_mw, l.current_mw) = (Some(45_000), Some(45_000)));
            // Nothing can be written now, but asking for the reset is not an error.
            c.set_explicit(&port, 0, false).unwrap();
            c.reconcile(&port, NO_REQUEST, false);
            assert_eq!(status(&c), ControlStatus::Deferred);
            assert_eq!(c.warning(), None);

            port.update(|l| (l.max_mw, l.current_mw) = (Some(80_000), Some(after * 1000)));
            c.reconcile(&port, NO_REQUEST, false);
            assert_eq!(port.current(), expected * 1000);
            assert!(!c.owns_limit());
        }

        // Pinned to one value: the reset is still only postponed.
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(50), false);
        port.update(|l| (l.max_mw, l.current_mw) = (Some(35_000), Some(35_000)));
        c.set_explicit(&port, 0, false).unwrap();
        assert!(c.owns_limit());
    }

    #[test]
    fn a_request_changed_under_a_restriction_still_restores_the_first_original() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(50), false);
        port.update(|l| (l.max_mw, l.current_mw) = (Some(45_000), Some(45_000)));
        c.set_explicit(&port, 40, false).unwrap();
        port.update(|l| l.max_mw = Some(80_000));
        c.release(&port).unwrap();
        assert_eq!(port.current(), 80_000);
    }

    #[test]
    fn writability_is_probed_once_the_gpu_is_awake_for_another_reason() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.allow_probe(false);
        c.reconcile(&port, NO_REQUEST, false);
        c.reconcile(&port, NO_REQUEST, false);
        assert!(port.writes.borrow().is_empty() && !c.has_control());
        c.allow_probe(true);
        for _ in 0..3 {
            c.reconcile(&port, NO_REQUEST, false);
        }
        assert_eq!(*port.writes.borrow(), [80_000]);
        assert!(c.has_control());
    }

    #[test]
    fn another_device_inherits_nothing() {
        let (port, mut c) = (FakePort::new(35, 80, 80), controller());
        c.reconcile(&port, chosen(50), false);
        c.bind(Some("pci:other".into()));
        assert!(!c.has_control() && !c.owns_limit());
        assert_eq!(c.range_watts(), None);
    }
}
