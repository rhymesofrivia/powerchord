//! Sensor discovery, identity and validity.
//!
//! Every hwmon temperature and fan channel is identified by driver name, resolved device path and
//! channel index, never by its `hwmonN` number, which changes across boots and resume.
//!
//! # Validity
//!
//! sysfs values carry no timestamp, so freshness is the time since the last successful read:
//!
//! - [`SampleStatus::Valid`]: read and plausible in this pass. A fan at 0 RPM is valid.
//! - [`SampleStatus::Stale`]: the attribute exists but the read failed, and the last good value is
//!   at most [`STALE_RETENTION`] old. That value is kept for display only. A whole snapshot also
//!   becomes stale when it was sampled more than [`SNAPSHOT_STALE_AFTER`] ago. Sensors on a GPU
//!   are stale, at any age, while they are left alone so that the GPU can go to sleep.
//! - [`SampleStatus::Missing`]: no such attribute, or it has been unreadable for longer than that.
//! - [`SampleStatus::Invalid`]: malformed, implausible, or flagged by the driver's `_fault` file.
//! - [`SampleStatus::Suspended`]: the owning device is runtime suspended and was not touched.
//!
//! A value that merely stays constant is not stale: an idle machine does that legitimately, and
//! sysfs gives no way to tell it apart from a stuck driver. Fan control accepts `Valid` only.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cooling::FanControlStatus;
use crate::public_names::{
    public_device_path, public_driver_name, public_label, public_zone_type,
};

/// How long the last good value of an unreadable channel is still shown, marked stale.
pub const STALE_RETENTION: Duration = Duration::from_secs(10);
/// Age after which samples in an unrefreshed snapshot (stalled tick, resume) become stale.
pub const SNAPSHOT_STALE_AFTER: Duration = Duration::from_secs(5);
/// How long a driver reading is displayed as current. An idle GPU is asked less often than every
/// tick. Fans may only be controlled from a reading of the same evaluation, that is of age zero.
pub const NVML_FRESH_FOR: Duration = Duration::from_secs(2);

/// Plausible temperature range. Zero is excluded on purpose: firmware reports it for absent
/// sensors, and rejecting it only means the firmware keeps control of the fans. The 1 °C floor
/// also catches drivers reporting degrees where millidegrees are expected.
const TEMP_RANGE_C: std::ops::RangeInclusive<f32> = 1.0..=125.0;
/// Above any laptop fan, and below the 0xFFFF "no reading" marker of common controllers.
const MAX_PLAUSIBLE_RPM: i64 = 20_000;
/// `fanN_max` below this is an alarm threshold or an unset register rather than a top speed.
const MIN_PLAUSIBLE_MAX_RPM: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SampleStatus {
    Valid,
    #[default]
    Missing,
    Stale,
    Invalid,
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SensorQuantity {
    Temperature,
    FanSpeed,
}

/// What a channel measures, as far as the driver, a label or a vendor provider documents it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SensorClass {
    CpuPackage,
    CpuCore,
    Gpu,
    Storage,
    Memory,
    Board,
    CpuFan,
    GpuFan,
    /// Present, but nothing says what it belongs to.
    Unassigned,
}

/// One discovered channel. All strings are allowlisted (see `public_names`) and safe to share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorReading {
    /// Stable identity: `driver@device/channel`.
    pub id: String,
    pub driver: String,
    /// Device path relative to the sysfs root.
    pub device: String,
    /// Attribute stem, for example `temp1` or `fan10`.
    pub channel: String,
    #[serde(default)]
    pub label: Option<String>,
    pub quantity: SensorQuantity,
    pub class: SensorClass,
    /// `°C` or `RPM`.
    pub unit: String,
    /// Last good value when stale, `None` when missing, invalid or suspended.
    pub value: Option<f32>,
    pub status: SampleStatus,
    /// Time since the last successful read of this channel.
    #[serde(default)]
    pub age_ms: Option<u64>,
    /// Driver-provided maximum fan speed.
    #[serde(default)]
    pub max_rpm: Option<u32>,
}

/// The reading chosen for a role such as "CPU temperature".
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SensorSample {
    pub value: Option<f32>,
    pub status: SampleStatus,
    #[serde(default)]
    pub age_ms: Option<u64>,
    /// Sensor id, `nvml` or `simulation`. `None` when no source exists.
    #[serde(default)]
    pub source: Option<String>,
    /// Fan speed relative to a known maximum. `None` when that maximum is unknown.
    #[serde(default)]
    pub percent: Option<u8>,
}

impl SensorSample {
    pub fn valid(value: f32, source: impl Into<String>) -> Self {
        Self {
            value: Some(value),
            status: SampleStatus::Valid,
            age_ms: Some(0),
            source: Some(source.into()),
            percent: None,
        }
    }

    pub fn unavailable(status: SampleStatus) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    /// The value, only if it is valid.
    pub fn valid_value(&self) -> Option<f32> {
        self.value.filter(|_| self.status == SampleStatus::Valid)
    }

    fn from_reading(reading: &SensorReading) -> Self {
        let percent = match (reading.status, reading.value, reading.max_rpm) {
            (SampleStatus::Valid, Some(rpm), Some(max)) => {
                Some((rpm / max as f32 * 100.0).round().clamp(0.0, 100.0) as u8)
            }
            _ => None,
        };
        Self {
            value: reading.value,
            status: reading.status,
            age_ms: reading.age_ms,
            source: Some(reading.id.clone()),
            percent,
        }
    }
}

/// Additive sensor section of the telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SensorTelemetry {
    pub cpu_temp: SensorSample,
    pub gpu_temp: SensorSample,
    pub cpu_fan: SensorSample,
    pub gpu_fan: SensorSample,
    /// The channels behind the samples above and all other fans, including unassigned ones.
    /// `powerchord diagnostics` lists the remaining sensors, which the daemon does not poll.
    #[serde(default)]
    pub readings: Vec<SensorReading>,
    #[serde(default)]
    pub fan_control: FanControlStatus,
}

impl SensorTelemetry {
    /// Ages all samples by the time passed since they were taken.
    pub fn age_by(&mut self, elapsed: Duration) {
        fn age(status: &mut SampleStatus, age_ms: &mut Option<u64>, elapsed: Duration) {
            if let Some(ms) = age_ms {
                *ms = ms.saturating_add(elapsed.as_millis() as u64);
            }
            if *status == SampleStatus::Valid && elapsed > SNAPSHOT_STALE_AFTER {
                *status = SampleStatus::Stale;
            }
        }
        for sample in [
            &mut self.cpu_temp,
            &mut self.gpu_temp,
            &mut self.cpu_fan,
            &mut self.gpu_fan,
        ] {
            age(&mut sample.status, &mut sample.age_ms, elapsed);
        }
        for reading in &mut self.readings {
            age(&mut reading.status, &mut reading.age_ms, elapsed);
        }
    }
}

/// Documented channel meaning for one vendor's hwmon driver.
///
/// Matching is by driver name, i.e. by the probed interface, never by laptop model.
pub struct VendorHwmonMap {
    pub driver: &'static str,
    pub class: fn(SensorQuantity, u32) -> Option<SensorClass>,
}

/// Vendor providers with documented channel meaning. Add new vendors here.
const VENDOR_HWMON_MAPS: &[VendorHwmonMap] = &[crate::acer::HWMON_MAP];

/// How well a channel is known to have its class. Lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Evidence {
    /// The driver only ever measures this kind of device.
    NativeDriver,
    /// CPU cores or dies of a native driver, used when it has no package channel.
    NativeCore,
    VendorMap,
    Label,
    ThermalZone,
    ThermalZoneCore,
    None,
}

/// A reading plus the selection data that does not leave the process.
#[derive(Debug, Clone)]
pub struct SensorChannel {
    pub reading: SensorReading,
    evidence: Evidence,
    index: u32,
    /// Address of the PCI device the sensor sits on.
    owner_pci: Option<String>,
}

impl SensorChannel {
    /// A GPU temperature measured by the laptop itself, so it is about the built-in GPU.
    pub(crate) fn is_embedded_gpu_temp(&self) -> bool {
        self.reading.class == SensorClass::Gpu && self.evidence == Evidence::VendorMap
    }

    fn is_cpu_temp(&self) -> bool {
        matches!(
            self.reading.class,
            SensorClass::CpuPackage | SensorClass::CpuCore
        )
    }

    /// Whether this can be the temperature of the discrete GPU at `bdf`: either a sensor on that
    /// very device, or one that a vendor provider documents as such. A thermal zone or label that
    /// merely says "GPU" may well mean the integrated one.
    fn may_measure_gpu(&self, bdf: Option<&str>) -> bool {
        self.reading.class == SensorClass::Gpu
            && match &self.owner_pci {
                Some(owner) => Some(owner.as_str()) == bdf,
                None => self.evidence == Evidence::VendorMap,
            }
    }
}

/// The best documented CPU temperature source among `channels`.
///
/// This depends on which channels exist, not on which ones are readable, so a failing package
/// sensor is reported as failing instead of being papered over by a cooler substitute.
fn best_cpu_evidence<'a>(channels: impl Iterator<Item = &'a SensorChannel>) -> Option<Evidence> {
    channels.filter(|c| c.is_cpu_temp()).map(|c| c.evidence).min()
}

/// Power state of the discrete GPU as far as its temperature is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuPower {
    /// This machine has no discrete GPU.
    Absent,
    /// Suspended, changing state, or removed from the bus. It has no temperature.
    Suspended,
    Active,
    /// Present, but the kernel does not say whether it is running.
    Unknown,
}

impl GpuPower {
    /// Classifies a `power/runtime_status` value. `present` tells an unreadable status apart from
    /// a GPU that was removed from the bus.
    pub fn from_runtime_status(status: Option<&str>, present: bool) -> Self {
        match status {
            // Without runtime PM support the device is never powered down.
            Some("active" | "unsupported") => Self::Active,
            Some("suspended" | "suspending" | "resuming") => Self::Suspended,
            None if !present => Self::Suspended,
            _ => Self::Unknown,
        }
    }
}

/// Which channels to read. The others are left alone and not reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleScope<'a> {
    /// Everything. For one-shot diagnostics.
    All,
    /// Fans, the best CPU source and the temperatures of `gpus`. For the 1 Hz loop: polling the
    /// rest costs battery life by interrupting idle cores (coretemp), the NVMe controller's power
    /// saving and disk spin-down (drivetemp).
    Control {
        /// PCI addresses.
        gpus: &'a [&'a str],
        /// The GPUs that may be touched in this pass. Nothing is read on any other one, not even
        /// its fans; the last values are reported as stale.
        ask: &'a [&'a str],
    },
}

/// Samples sensors and remembers the last good value of each one.
#[derive(Debug, Default)]
pub struct SensorTracker {
    last_good: HashMap<String, (f32, Duration)>,
    /// Labels and fan maxima do not change while a device exists.
    labels: HashMap<String, String>,
    max_rpm: HashMap<String, u32>,
    /// Published identity per device. Kept after removal, so an id never moves to another device.
    identities: HashMap<String, PublicIdentity>,
    devices: Vec<String>,
    devices_changed: bool,
}

/// Allowlisted names of a device, safe to share.
#[derive(Debug, Clone)]
struct PublicIdentity {
    id: String,
    driver: String,
    device: String,
}

/// A classified channel that has not been read yet.
struct Pending {
    key: String,
    channel: SensorChannel,
    input: PathBuf,
    fault: Option<PathBuf>,
    /// Why the device must not be accessed.
    untouched: Option<Outcome>,
}

struct HwmonDevice {
    dir: PathBuf,
    driver: String,
    device: PathBuf,
    /// Path relative to the sysfs root, not redacted.
    device_key: String,
}

impl SensorTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the channels in `scope` once. `now` must come from a clock that includes suspended
    /// time.
    pub fn sample(
        &mut self,
        sysfs_root: &Path,
        scope: SampleScope<'_>,
        now: Duration,
    ) -> Vec<SensorChannel> {
        let ask = match scope {
            SampleScope::Control { ask, .. } => Some(ask),
            SampleScope::All => None,
        };
        let mut pending = self.discover(sysfs_root, ask);
        self.last_good
            .retain(|key, _| pending.iter().any(|p| &p.key == key));
        self.labels
            .retain(|key, _| pending.iter().any(|p| &p.key == key));
        self.max_rpm
            .retain(|key, _| pending.iter().any(|p| &p.key == key));

        if let SampleScope::Control { gpus, .. } = scope {
            let cpu_source = best_cpu_evidence(pending.iter().map(|p| &p.channel));
            pending.retain(|p| match p.channel.reading.class {
                _ if p.channel.reading.quantity == SensorQuantity::FanSpeed => true,
                SensorClass::CpuPackage | SensorClass::CpuCore => {
                    Some(p.channel.evidence) == cpu_source
                }
                SensorClass::Gpu => {
                    p.channel.may_measure_gpu(None)
                        || gpus.iter().any(|bdf| p.channel.may_measure_gpu(Some(bdf)))
                }
                _ => false,
            });
        }
        pending
            .into_iter()
            .map(|p| {
                let mut channel = p.channel;
                let outcome = if let Some(reason) = p.untouched {
                    reason
                } else if p.fault.is_some_and(|path| has_fault(&path)) {
                    Outcome::Invalid
                } else {
                    read_channel(&p.input, channel.reading.quantity)
                };
                let (value, status, age_ms) = self.resolve(&p.key, outcome, now);
                channel.reading.value = value;
                channel.reading.status = status;
                channel.reading.age_ms = age_ms;
                channel
            })
            .collect()
    }

    /// Finds and classifies all channels without reading any measurement. `ask` limits the GPUs
    /// that may be touched.
    fn discover(&mut self, sysfs_root: &Path, ask: Option<&[&str]>) -> Vec<Pending> {
        let root = fs::canonicalize(sysfs_root).unwrap_or_else(|_| sysfs_root.to_path_buf());
        let mut devices: Vec<HwmonDevice> = list_dir(&root.join("class/hwmon"))
            .into_iter()
            .map(|dir| {
                let device = resolve_device(&dir);
                HwmonDevice {
                    driver: read_text(&dir.join("name")).unwrap_or_else(|_| "unknown".to_string()),
                    device_key: relative_to(&root, &device),
                    device,
                    dir,
                }
            })
            .collect();
        // The kernel registration order is not stable. The final key separates twins without a
        // device link, which no other property can tell apart.
        devices.sort_by(|a, b| {
            (&a.driver, &a.device_key, numeric_suffix(&a.dir)).cmp(&(
                &b.driver,
                &b.device_key,
                numeric_suffix(&b.dir),
            ))
        });

        let mut seen: HashMap<String, u32> = HashMap::new();
        let mut pending = Vec::new();
        let mut keys = Vec::new();
        for hwmon in &devices {
            let device_id = format!("{}@{}", hwmon.driver, hwmon.device_key);
            let twin = seen.entry(device_id.clone()).or_insert(0);
            *twin += 1;
            let key = match *twin {
                1 => device_id,
                n => format!("{device_id}#{n}"),
            };
            self.discover_hwmon(&root, hwmon, &key, ask, &mut pending);
            keys.push(key);
        }
        self.discover_thermal_zones(&root, &devices, &mut pending);
        self.devices_changed |= self.devices != keys;
        self.devices = keys;
        pending
    }

    /// Whether hwmon devices appeared or disappeared since the last call.
    pub fn take_device_change(&mut self) -> bool {
        std::mem::take(&mut self.devices_changed)
    }

    fn publish(&mut self, key: &str, driver: String, device: String) -> PublicIdentity {
        if let Some(known) = self.identities.get(key) {
            return known.clone();
        }
        let base = format!("{driver}@{device}");
        let id = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}#{n}")))
            .find(|id| self.identities.values().all(|other| &other.id != id))
            .unwrap_or(base);
        let identity = PublicIdentity { id, driver, device };
        self.identities.insert(key.to_string(), identity.clone());
        identity
    }

    fn discover_hwmon(
        &mut self,
        root: &Path,
        hwmon: &HwmonDevice,
        device_key: &str,
        ask: Option<&[&str]>,
        out: &mut Vec<Pending>,
    ) {
        let owner_pci = pci_ancestor(&hwmon.device).map(|(_, bdf)| bdf);
        // Must precede every attribute read except `name`, which the hwmon core answers itself.
        let untouched = if is_runtime_suspended(root, &hwmon.device) {
            Some(Outcome::Suspended)
        } else if !may_touch_gpu(&hwmon.device, ask) {
            Some(Outcome::NotAsked)
        } else {
            None
        };
        let identity = match self.identities.get(device_key) {
            Some(known) => known.clone(),
            None => self.publish(
                device_key,
                public_driver_name(root, &hwmon.device, &hwmon.driver),
                public_device_path(&hwmon.device_key),
            ),
        };

        let mut found: Vec<(SensorQuantity, u32)> = list_dir(&hwmon.dir)
            .iter()
            .filter_map(|p| parse_input_name(p.file_name()?.to_str()?))
            .collect();
        found.sort_unstable();

        for (quantity, index) in found {
            let channel = match quantity {
                SensorQuantity::Temperature => format!("temp{index}"),
                SensorQuantity::FanSpeed => format!("fan{index}"),
            };
            let key = format!("{device_key}/{channel}");
            let attr = |suffix: &str| hwmon.dir.join(format!("{channel}_{suffix}"));
            if untouched.is_none() && !self.labels.contains_key(&key) {
                if let Ok(label) = read_text(&attr("label")) {
                    if !label.is_empty() {
                        self.labels.insert(key.clone(), label);
                    }
                }
            }
            let is_fan = quantity == SensorQuantity::FanSpeed;
            if is_fan && untouched.is_none() && !self.max_rpm.contains_key(&key) {
                let max = read_text(&attr("max")).ok().and_then(|s| s.parse::<i64>().ok());
                if let Some(max) =
                    max.filter(|m| (MIN_PLAUSIBLE_MAX_RPM..=MAX_PLAUSIBLE_RPM).contains(m))
                {
                    self.max_rpm.insert(key.clone(), max as u32);
                }
            }
            let label = self.labels.get(&key).map(String::as_str);
            let (class, evidence) = classify_hwmon(&hwmon.driver, quantity, index, label);
            let mut reading = unread(&identity, &channel, quantity, class);
            reading.label = label.map(public_label);
            reading.max_rpm = self.max_rpm.get(&key).copied();
            let (input, fault) = (attr("input"), attr("fault"));
            out.push(Pending {
                channel: SensorChannel {
                    reading,
                    evidence,
                    index,
                    owner_pci: owner_pci.clone(),
                },
                input,
                fault: Some(fault),
                untouched,
                key,
            });
        }
    }

    fn discover_thermal_zones(
        &mut self,
        root: &Path,
        hwmon: &[HwmonDevice],
        out: &mut Vec<Pending>,
    ) {
        let mut zones: Vec<(u32, String, PathBuf)> = list_dir(&root.join("class/thermal"))
            .into_iter()
            .filter(|p| file_name(p).starts_with("thermal_zone"))
            .filter_map(|p| {
                let kind = read_text(&p.join("type")).ok()?;
                let dir = fs::canonicalize(&p).unwrap_or(p);
                Some((numeric_suffix(&dir), kind, dir))
            })
            // A zone mirrored to hwmon is already listed there.
            .filter(|(_, _, dir)| !hwmon.iter().any(|h| &h.device == dir))
            // Policy zone without a sensor behind it.
            .filter(|(_, kind, _)| kind != "INT3400 Thermal")
            .collect();
        zones.sort();

        let mut seen: HashMap<String, u32> = HashMap::new();
        for (_, kind, dir) in zones {
            let twin = seen.entry(kind.clone()).or_insert(0);
            *twin += 1;
            let index = *twin;
            let device_key = match index {
                1 => format!("{kind}@thermal"),
                n => format!("{kind}@thermal#{n}"),
            };
            let name = public_zone_type(&kind).to_string();
            let identity = self.publish(&device_key, name, "thermal".to_string());
            let (class, evidence) = classify_zone(&kind);
            out.push(Pending {
                channel: SensorChannel {
                    reading: unread(&identity, "temp", SensorQuantity::Temperature, class),
                    evidence,
                    index,
                    owner_pci: None,
                },
                input: dir.join("temp"),
                fault: None,
                untouched: None,
                key: format!("{device_key}/temp"),
            });
        }
    }

    fn resolve(
        &mut self,
        key: &str,
        outcome: Outcome,
        now: Duration,
    ) -> (Option<f32>, SampleStatus, Option<u64>) {
        let last = self.last_good.get(key).copied();
        let age = last.map(|(_, at)| now.saturating_sub(at));
        let age_ms = age.map(|a| a.as_millis() as u64);
        match outcome {
            Outcome::Value(value) => {
                self.last_good.insert(key.to_string(), (value, now));
                (Some(value), SampleStatus::Valid, Some(0))
            }
            Outcome::Unreadable => match (last, age) {
                (Some((value, _)), Some(age)) if age <= STALE_RETENTION => {
                    (Some(value), SampleStatus::Stale, age_ms)
                }
                _ => (None, SampleStatus::Missing, age_ms),
            },
            Outcome::NotAsked => match last {
                Some((value, _)) => (Some(value), SampleStatus::Stale, age_ms),
                None => (None, SampleStatus::Missing, None),
            },
            Outcome::Absent => (None, SampleStatus::Missing, age_ms),
            Outcome::Invalid => (None, SampleStatus::Invalid, age_ms),
            Outcome::Suspended => (None, SampleStatus::Suspended, age_ms),
        }
    }
}

fn unread(
    identity: &PublicIdentity,
    channel: &str,
    quantity: SensorQuantity,
    class: SensorClass,
) -> SensorReading {
    SensorReading {
        id: format!("{}/{channel}", identity.id),
        driver: identity.driver.clone(),
        device: identity.device.clone(),
        channel: channel.to_string(),
        label: None,
        quantity,
        class,
        unit: match quantity {
            SensorQuantity::Temperature => "°C",
            SensorQuantity::FanSpeed => "RPM",
        }
        .to_string(),
        value: None,
        status: SampleStatus::Missing,
        age_ms: None,
        max_rpm: None,
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Value(f32),
    /// Left alone on purpose, or not known to be running.
    NotAsked,
    Absent,
    Unreadable,
    Invalid,
    Suspended,
}

/// Reads one attribute, bounded because sysfs never returns more than a page.
pub(crate) fn read_text(path: &Path) -> io::Result<String> {
    let mut buf = Vec::new();
    fs::File::open(path)?.take(4096).read_to_end(&mut buf)?;
    String::from_utf8(buf)
        .map(|s| s.trim().to_string())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// Only an absent flag or a clean 0 vouches for the reading.
fn has_fault(path: &Path) -> bool {
    match read_text(path) {
        Ok(flag) => flag != "0",
        Err(err) => err.kind() != io::ErrorKind::NotFound,
    }
}

fn read_channel(path: &Path, quantity: SensorQuantity) -> Outcome {
    let text = match read_text(path) {
        Ok(text) => text,
        Err(err) => {
            return match err.kind() {
                io::ErrorKind::NotFound => Outcome::Absent,
                io::ErrorKind::InvalidData => Outcome::Invalid,
                _ => Outcome::Unreadable,
            }
        }
    };
    let Ok(raw) = text.parse::<i64>() else {
        return Outcome::Invalid;
    };
    match quantity {
        SensorQuantity::Temperature => match plausible_temp(raw as f32 / 1000.0) {
            Some(value) => Outcome::Value(value),
            None => Outcome::Invalid,
        },
        SensorQuantity::FanSpeed if (0..=MAX_PLAUSIBLE_RPM).contains(&raw) => {
            Outcome::Value(raw as f32)
        }
        SensorQuantity::FanSpeed => Outcome::Invalid,
    }
}

/// Returns the temperature if a laptop component could have it.
pub fn plausible_temp(temp_c: f32) -> Option<f32> {
    TEMP_RANGE_C.contains(&temp_c).then_some(temp_c)
}

fn list_dir(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn numeric_suffix(path: &Path) -> u32 {
    let name = file_name(path);
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    name[name.len() - digits..].parse().unwrap_or(u32::MAX)
}

fn parse_input_name(name: &str) -> Option<(SensorQuantity, u32)> {
    let stem = name.strip_suffix("_input")?;
    let (quantity, digits) = if let Some(digits) = stem.strip_prefix("temp") {
        (SensorQuantity::Temperature, digits)
    } else {
        (SensorQuantity::FanSpeed, stem.strip_prefix("fan")?)
    };
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())?
        .map(|index| (quantity, index))
}

/// Resolves the device behind a hwmon directory. Without a `device` link the location of the
/// hwmon directory itself is used, minus the unstable `hwmonN` component.
fn resolve_device(hwmon_dir: &Path) -> PathBuf {
    fs::canonicalize(hwmon_dir.join("device")).unwrap_or_else(|_| {
        let real = fs::canonicalize(hwmon_dir).unwrap_or_else(|_| hwmon_dir.to_path_buf());
        real.parent().map(Path::to_path_buf).unwrap_or(real)
    })
}

fn relative_to(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(Path::new("external"));
    let text = relative.to_string_lossy();
    text.strip_prefix("devices/").unwrap_or(&text).to_string()
}

/// `dddd:bb:dd.f`, with the wider domains of some hybrid graphics setups allowed.
pub(crate) fn is_pci_address(name: &str) -> bool {
    let mut parts = name.split([':', '.']);
    let hex = |part: Option<&str>, lens: std::ops::RangeInclusive<usize>| {
        part.is_some_and(|p| lens.contains(&p.len()) && p.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    name.matches(':').count() == 2
        && name.matches('.').count() == 1
        && hex(parts.next(), 4..=8)
        && hex(parts.next(), 2..=2)
        && hex(parts.next(), 2..=2)
        && hex(parts.next(), 1..=1)
}

fn pci_ancestor(device: &Path) -> Option<(PathBuf, String)> {
    device
        .ancestors()
        .map(|dir| (dir, file_name(dir)))
        .find(|(_, name)| is_pci_address(name))
        .map(|(dir, name)| (dir.to_path_buf(), name))
}

/// Whether reading a sensor on `device` would wake hardware.
///
/// Checks the device and the PCI function it sits on. An idle I2C controller is exempt: it
/// autosuspends between transfers, and using it wakes nothing but itself. GPUs never are.
fn is_runtime_suspended(root: &Path, device: &Path) -> bool {
    let asleep = |dir: &Path| {
        dir.starts_with(root)
            && matches!(
                read_text(&dir.join("power/runtime_status")).as_deref(),
                Ok("suspended" | "suspending" | "resuming")
            )
    };
    if asleep(device) {
        return true;
    }
    let Some((pci, _)) = pci_ancestor(device) else {
        return false;
    };
    let behind_i2c = device
        .strip_prefix(&pci)
        .is_ok_and(|rest| rest.iter().any(|part| part.to_string_lossy().starts_with("i2c-")));
    let is_display = read_text(&pci.join("class")).map_or(true, |class| class.starts_with("0x03"));
    (!behind_i2c || is_display) && asleep(&pci)
}

/// Whether nothing speaks against reading a sensor of a GPU. The kernel has to say that it runs, or
/// that it cannot be powered down, and it has to be among those to `ask`, if given. Always true for
/// other devices.
fn may_touch_gpu(device: &Path, ask: Option<&[&str]>) -> bool {
    let Some((pci, bdf)) = pci_ancestor(device) else {
        return true;
    };
    if !read_text(&pci.join("class")).is_ok_and(|class| class.starts_with("0x03")) {
        return true;
    }
    if ask.is_some_and(|ask| !ask.contains(&bdf.as_str())) {
        return false;
    }
    let status = read_text(&pci.join("power/runtime_status"));
    GpuPower::from_runtime_status(status.ok().as_deref(), true) == GpuPower::Active
}

const GPU_DRIVERS: &[&str] = &["amdgpu", "radeon", "nouveau", "nvidia", "i915", "xe"];
const CPU_DRIVERS: &[&str] = &["k10temp", "zenpower", "coretemp"];

fn classify_hwmon(
    driver: &str,
    quantity: SensorQuantity,
    index: u32,
    label: Option<&str>,
) -> (SensorClass, Evidence) {
    use SensorClass::*;
    let fan = quantity == SensorQuantity::FanSpeed;
    if GPU_DRIVERS.contains(&driver) {
        return (if fan { GpuFan } else { Gpu }, Evidence::NativeDriver);
    }
    if !fan {
        if CPU_DRIVERS.contains(&driver) {
            // Tctl/Tdie and "Package id N" cover the whole CPU. Tccd and "Core N" do not. The AMD
            // drivers define temp1 as the package; an unlabelled coretemp channel may be a core.
            let package = match label {
                Some(label) => {
                    label.starts_with("Package") || matches!(label, "Tctl" | "Tdie")
                }
                None => driver != "coretemp" && index == 1,
            };
            return if package {
                (CpuPackage, Evidence::NativeDriver)
            } else {
                (CpuCore, Evidence::NativeCore)
            };
        }
        match driver {
            "nvme" | "drivetemp" => return (Storage, Evidence::NativeDriver),
            "spd5118" | "jc42" => return (Memory, Evidence::NativeDriver),
            _ => {}
        }
    }
    if let Some(map) = VENDOR_HWMON_MAPS.iter().find(|m| m.driver == driver) {
        if let Some(class) = (map.class)(quantity, index) {
            return (class, Evidence::VendorMap);
        }
    }
    if let Some(class) = label.and_then(|label| classify_label(label, fan)) {
        return (class, Evidence::Label);
    }
    if fan {
        return (Unassigned, Evidence::None);
    }
    classify_zone(driver)
}

fn classify_label(label: &str, fan: bool) -> Option<SensorClass> {
    let lower = label.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |names: &[&str]| {
        words.iter().any(|word| {
            names.contains(word)
                || names.contains(&word.trim_end_matches(|c: char| c.is_ascii_digit()))
        })
    };
    let cpu = has(&["cpu", "processor"]);
    let gpu = has(&["gpu", "video", "vga"]);
    match (cpu, gpu, fan) {
        // Shared by both, or a regulator next to one of them.
        (true, true, _) => None,
        (_, _, false) if has(&["vrm", "vr", "mos"]) => Some(SensorClass::Board),
        (true, _, true) => Some(SensorClass::CpuFan),
        (_, true, true) => Some(SensorClass::GpuFan),
        (true, _, false) => Some(SensorClass::CpuPackage),
        (_, true, false) => Some(SensorClass::Gpu),
        (_, _, false) if has(&["dimm", "sodimm", "memory", "ram"]) => Some(SensorClass::Memory),
        (_, _, false) if has(&["ssd", "hdd", "nvme"]) => Some(SensorClass::Storage),
        (_, _, false) if has(&["motherboard", "mainboard", "ambient", "chipset", "pch"]) => {
            Some(SensorClass::Board)
        }
        _ => None,
    }
}

/// Classifies a thermal zone type, or the hwmon name derived from it (`-` becomes `_`).
fn classify_zone(kind: &str) -> (SensorClass, Evidence) {
    let kind = kind.replace('-', "_");
    let thermal = kind.ends_with("_thermal");
    match kind.as_str() {
        "x86_pkg_temp" | "TCPU" | "cpu_thermal" => {
            (SensorClass::CpuPackage, Evidence::ThermalZone)
        }
        _ if thermal && kind.starts_with("cpu") => {
            (SensorClass::CpuCore, Evidence::ThermalZoneCore)
        }
        _ if thermal && kind.starts_with("gpu") => (SensorClass::Gpu, Evidence::ThermalZone),
        // ACPI zones carry no component identity and are often constant.
        "acpitz" => (SensorClass::Board, Evidence::ThermalZone),
        _ => (SensorClass::Unassigned, Evidence::None),
    }
}

/// Picks the CPU temperature: the hottest channel of the best documented source.
pub fn select_cpu_temp(channels: &[SensorChannel]) -> SensorSample {
    let Some(best) = best_cpu_evidence(channels.iter()) else {
        return SensorSample::default();
    };
    let group: Vec<&SensorChannel> = channels
        .iter()
        .filter(|c| c.is_cpu_temp() && c.evidence == best)
        .collect();
    let mut sample = match group.iter().find(|c| c.reading.status != SampleStatus::Valid) {
        Some(broken) => SensorSample::from_reading(&broken.reading),
        None => group
            .iter()
            .map(|c| SensorSample::from_reading(&c.reading))
            .max_by(|a, b| a.value.unwrap_or(0.0).total_cmp(&b.value.unwrap_or(0.0)))
            .unwrap_or_default(),
    };
    // Name all members: the source must not change with the hottest one, but losing a member can
    // hide the hottest spot and has to count as a different source.
    if group.len() > 1 {
        let members: Vec<&str> = group.iter().map(|c| c.reading.id.as_str()).collect();
        sample.source = Some(format!("max({})", members.join(", ")));
    }
    sample
}

/// Picks the discrete GPU temperature.
///
/// `nvml` is the last driver reading of the running GPU and its age, if any. Without a current one
/// the GPU's own hwmon device is used, then a vendor or labelled embedded controller sensor. A
/// driver reading older than `max_age` is only reported as stale. Control needs zero, because an
/// idle GPU is not asked on every tick; see [`NVML_FRESH_FOR`] for what may be displayed.
pub fn select_gpu_temp(
    channels: &[SensorChannel],
    power: GpuPower,
    bdf: Option<&str>,
    nvml: Option<(f32, Duration)>,
    max_age: Duration,
) -> SensorSample {
    match power {
        GpuPower::Suspended => return SensorSample::unavailable(SampleStatus::Suspended),
        GpuPower::Absent => return SensorSample::default(),
        GpuPower::Active | GpuPower::Unknown => {}
    }
    let nvml = nvml.and_then(|(temp, age)| {
        let mut sample = SensorSample::valid(plausible_temp(temp)?, "nvml");
        sample.age_ms = Some(age.as_millis() as u64);
        if age > max_age {
            sample.status = SampleStatus::Stale;
        }
        Some(sample)
    });
    if let Some(sample) = nvml.as_ref().filter(|s| s.valid_value().is_some()) {
        return sample.clone();
    }
    let other = channels
        .iter()
        .filter(|c| c.may_measure_gpu(bdf))
        .min_by_key(|c| (c.evidence, c.index))
        .map(|c| SensorSample::from_reading(&c.reading));
    match (other, nvml) {
        (Some(other), _) if other.valid_value().is_some() => other,
        (_, Some(stale)) => stale,
        (other, None) => other.unwrap_or_default(),
    }
}

/// Picks the fan tied to `class` (`CpuFan` or `GpuFan`). Unassigned fans are never used.
pub fn select_fan(channels: &[SensorChannel], class: SensorClass) -> SensorSample {
    channels
        .iter()
        .filter(|c| c.reading.quantity == SensorQuantity::FanSpeed && c.reading.class == class)
        .min_by_key(|c| (c.evidence, c.index))
        .map(|c| SensorSample::from_reading(&c.reading))
        .unwrap_or_default()
}

/// Like [`select_fan`] for `GpuFan`, but never a fan on another graphics card than the one at `bdf`.
pub fn select_gpu_fan(channels: &[SensorChannel], bdf: Option<&str>) -> SensorSample {
    let elsewhere = |c: &SensorChannel| {
        c.evidence == Evidence::NativeDriver && bdf.is_some() && c.owner_pci.as_deref() != bdf
    };
    let own: Vec<_> = channels.iter().filter(|c| !elsewhere(c)).cloned().collect();
    select_fan(&own, SensorClass::GpuFan)
}

/// Marks vendor-provided GPU temperatures as suspended while the GPU itself is off. The
/// controller stays readable then, but what it returns describes no running GPU.
pub fn mark_gpu_suspended(channels: &mut [SensorChannel]) {
    for channel in channels {
        if channel.is_embedded_gpu_temp() {
            channel.reading.value = None;
            channel.reading.status = SampleStatus::Suspended;
        }
    }
}
