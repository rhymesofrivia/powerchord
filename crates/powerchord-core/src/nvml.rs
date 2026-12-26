use std::ffi::{c_char, c_uint, c_ulonglong, c_void, CStr, CString};

use libloading::Library;

use crate::gpu_power::{PowerLimitError, PowerLimits};

const NVML_SUCCESS: c_uint = 0;
const NVML_ERROR_NOT_SUPPORTED: c_uint = 3;
const NVML_ERROR_NO_PERMISSION: c_uint = 4;
const NVML_ERROR_INSUFFICIENT_SIZE: c_uint = 7;
const NVML_TEMPERATURE_GPU: c_uint = 0;
const NVML_CLOCK_GRAPHICS: c_uint = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlProcessInfo {
    pid: c_uint,
    used_gpu_memory: c_ulonglong,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

type NvmlDevice = *mut c_void;

type FnInit = unsafe extern "C" fn() -> c_uint;
type FnShutdown = unsafe extern "C" fn() -> c_uint;
type FnDeviceGetHandleByPciBusId = unsafe extern "C" fn(*const c_char, *mut NvmlDevice) -> c_uint;
/// Name and UUID.
type FnDeviceGetText = unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> c_uint;
type FnDeviceGetTemperature = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> c_uint;
type FnDeviceGetPowerUsage = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> c_uint;
type FnDeviceGetUtilizationRates =
    unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> c_uint;
type FnDeviceGetPowerLimitConstraints =
    unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut c_uint) -> c_uint;
type FnDeviceSetPowerLimit = unsafe extern "C" fn(NvmlDevice, c_uint) -> c_uint;
type FnDeviceGetMilliwatts = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> c_uint;
type FnDeviceGetMaxClockInfo = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> c_uint;
type FnDeviceSetGpuLockedClocks = unsafe extern "C" fn(NvmlDevice, c_uint, c_uint) -> c_uint;
type FnDeviceResetGpuLockedClocks = unsafe extern "C" fn(NvmlDevice) -> c_uint;
type FnDeviceGetRunningProcesses =
    unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut NvmlProcessInfo) -> c_uint;

/// Live telemetry queried from `libnvidia-ml.so.1` ONLY when the dGPU is already `D0` (`active`).
/// `None` means the driver did not provide the reading.
#[derive(Debug, Clone, Default)]
pub struct NvmlTelemetry {
    pub name: Option<String>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
    pub gpu_usage_pct: Option<f32>,
    pub processes: Vec<(u32, u32)>, // (pid, vram_mb)
}

/// NVML operations used by the backend, so tests can run against a fake driver.
///
/// Callers MUST verify PCI `runtime_status == "active"` before every call: even a read can wake
/// a suspended GPU. All power values are milliwatts, exactly as the driver reports them.
pub trait NvmlApi: Send {
    fn query_telemetry(&self, pci_bdf: &str) -> Option<NvmlTelemetry>;
    /// Identifies this one board, unlike its PCI ids.
    fn uuid(&self, pci_bdf: &str) -> Option<String>;
    fn power_limits(&self, pci_bdf: &str) -> Result<PowerLimits, PowerLimitError>;
    fn set_power_limit_mw(&self, pci_bdf: &str, milliwatts: u32) -> Result<(), PowerLimitError>;
    /// Drops a clock lock left behind by an older PowerChord version or an opt-in MHz cap.
    fn reset_locked_clocks(&self, pci_bdf: &str) -> Result<(), PowerLimitError>;
    /// Maximum supported graphics clock in MHz, when reported by the driver.
    fn max_graphics_clock_mhz(&self, _pci_bdf: &str) -> Result<u32, PowerLimitError> {
        Err(PowerLimitError::NotSupported)
    }
    /// Sets an explicit opt-in graphics clock lock range `(min_mhz, max_mhz)`.
    fn set_locked_clocks_mhz(
        &self,
        _pci_bdf: &str,
        _min_mhz: u32,
        _max_mhz: u32,
    ) -> Result<(), PowerLimitError> {
        Err(PowerLimitError::NotSupported)
    }
}

/// Creates an NVML connection. Only called while the selected GPU is already active.
pub type NvmlLoader = Box<dyn Fn() -> Option<Box<dyn NvmlApi>> + Send>;

fn check(rc: c_uint) -> Result<(), PowerLimitError> {
    match rc {
        NVML_SUCCESS => Ok(()),
        NVML_ERROR_NOT_SUPPORTED => Err(PowerLimitError::NotSupported),
        NVML_ERROR_NO_PERMISSION => Err(PowerLimitError::PermissionDenied),
        code => Err(PowerLimitError::Other(format!("NVML hata kodu {code}"))),
    }
}

/// Dynamically loaded NVML wrapper. Safe to omit on non-NVIDIA systems.
pub struct NvmlClient {
    lib: Library,
    initialized: bool,
}

// `Library` is Send; NVML calls are serialized behind `&mut LinuxStandardBackend`.
unsafe impl Send for NvmlClient {}

impl NvmlClient {
    /// Loads `libnvidia-ml.so.1` and initializes NVML.
    /// Callers MUST verify PCI `runtime_status == "active"` before calling this!
    pub fn try_load() -> Option<Self> {
        let lib = unsafe { Library::new("libnvidia-ml.so.1") }
            .or_else(|_| unsafe { Library::new("/usr/lib/libnvidia-ml.so.1") })
            .ok()?;

        // v2 initializes GPUs on demand. The older entry point attaches to every GPU at once and
        // would wake other suspended ones, so it is not used as a fallback.
        let init: libloading::Symbol<'_, FnInit> =
            unsafe { lib.get(b"nvmlInit_v2\0") }.ok()?;

        if unsafe { init() } != NVML_SUCCESS {
            return None;
        }

        Some(Self {
            lib,
            initialized: true,
        })
    }

    fn device_handle(&self, pci_bdf: &str) -> Option<NvmlDevice> {
        let c_bdf = CString::new(pci_bdf).ok()?;
        let get_handle: libloading::Symbol<'_, FnDeviceGetHandleByPciBusId> =
            unsafe { self.lib.get(b"nvmlDeviceGetHandleByPciBusId_v2\0") }
                .or_else(|_| unsafe { self.lib.get(b"nvmlDeviceGetHandleByPciBusId\0") })
                .ok()?;

        let mut dev: NvmlDevice = std::ptr::null_mut();
        if unsafe { get_handle(c_bdf.as_ptr(), &mut dev) } == NVML_SUCCESS && !dev.is_null() {
            Some(dev)
        } else {
            None
        }
    }

    fn query_processes_with_sym(&self, dev: NvmlDevice, sym_name: &[u8]) -> Vec<(u32, u32)> {
        let Ok(func): Result<libloading::Symbol<'_, FnDeviceGetRunningProcesses>, _> =
            (unsafe { self.lib.get(sym_name) })
        else {
            return Vec::new();
        };

        let mut count: c_uint = 0;
        let rc = unsafe { func(dev, &mut count, std::ptr::null_mut()) };
        if rc != NVML_ERROR_INSUFFICIENT_SIZE || count == 0 {
            return Vec::new();
        }

        let mut buf = vec![NvmlProcessInfo::default(); count as usize];
        let rc = unsafe { func(dev, &mut count, buf.as_mut_ptr()) };
        if rc != NVML_SUCCESS {
            return Vec::new();
        }

        buf.truncate(count as usize);
        buf.into_iter()
            .filter(|p| p.pid > 0)
            .map(|p| {
                // NVML reports u64::MAX when VRAM usage is unavailable.
                let vram_mb = if p.used_gpu_memory == u64::MAX {
                    0
                } else {
                    (p.used_gpu_memory / (1024 * 1024)) as u32
                };
                (p.pid, vram_mb)
            })
            .collect()
    }

    fn require_handle(&self, pci_bdf: &str) -> Result<NvmlDevice, PowerLimitError> {
        self.device_handle(pci_bdf)
            .ok_or_else(|| PowerLimitError::Other(format!("NVML aygıtı açılamadı: {pci_bdf}")))
    }

    fn read_text(&self, dev: NvmlDevice, symbol: &[u8]) -> Option<String> {
        let get = unsafe { self.lib.get::<FnDeviceGetText>(symbol) }.ok()?;
        // As long as the longest one NVML documents.
        let mut buf = [0 as c_char; 96];
        if unsafe { get(dev, buf.as_mut_ptr(), buf.len() as c_uint) } != NVML_SUCCESS {
            return None;
        }
        let text = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().ok()?;
        Some(text.trim().to_string())
    }

    fn read_milliwatts(&self, dev: NvmlDevice, symbol: &[u8]) -> Option<u32> {
        let get = unsafe { self.lib.get::<FnDeviceGetMilliwatts>(symbol) }.ok()?;
        let mut mw: c_uint = 0;
        (unsafe { get(dev, &mut mw) } == NVML_SUCCESS).then_some(mw)
    }
}

impl NvmlApi for NvmlClient {
    /// Queries GPU temperature, wattage, utilization, and active PIDs.
    fn query_telemetry(&self, pci_bdf: &str) -> Option<NvmlTelemetry> {
        let dev = self.device_handle(pci_bdf)?;
        let mut out = NvmlTelemetry {
            name: self.read_text(dev, b"nvmlDeviceGetName\0"),
            ..NvmlTelemetry::default()
        };

        if let Ok(get_temp) =
            unsafe { self.lib.get::<FnDeviceGetTemperature>(b"nvmlDeviceGetTemperature\0") }
        {
            let mut temp: c_uint = 0;
            if unsafe { get_temp(dev, NVML_TEMPERATURE_GPU, &mut temp) } == NVML_SUCCESS {
                out.temp_c = Some(temp as f32);
            }
        }

        if let Ok(get_power) =
            unsafe { self.lib.get::<FnDeviceGetPowerUsage>(b"nvmlDeviceGetPowerUsage\0") }
        {
            let mut mw: c_uint = 0;
            if unsafe { get_power(dev, &mut mw) } == NVML_SUCCESS {
                out.power_w = Some(mw as f32 / 1000.0);
            }
        }

        if let Ok(get_util) = unsafe {
            self.lib
                .get::<FnDeviceGetUtilizationRates>(b"nvmlDeviceGetUtilizationRates\0")
        } {
            let mut util = NvmlUtilization::default();
            if unsafe { get_util(dev, &mut util) } == NVML_SUCCESS {
                out.gpu_usage_pct = Some(util.gpu as f32);
            }
        }

        let mut procs =
            self.query_processes_with_sym(dev, b"nvmlDeviceGetGraphicsRunningProcesses_v3\0");
        for item in self.query_processes_with_sym(dev, b"nvmlDeviceGetComputeRunningProcesses_v3\0")
        {
            if let Some(existing) = procs.iter_mut().find(|(pid, _)| *pid == item.0) {
                existing.1 = existing.1.max(item.1);
            } else {
                procs.push(item);
            }
        }
        out.processes = procs;

        Some(out)
    }

    fn uuid(&self, pci_bdf: &str) -> Option<String> {
        self.read_text(self.device_handle(pci_bdf)?, b"nvmlDeviceGetUUID\0")
            .filter(|uuid| !uuid.is_empty())
    }

    fn power_limits(&self, pci_bdf: &str) -> Result<PowerLimits, PowerLimitError> {
        let dev = self.require_handle(pci_bdf)?;
        let mut limits = PowerLimits {
            current_mw: self.read_milliwatts(dev, b"nvmlDeviceGetPowerManagementLimit\0"),
            default_mw: self.read_milliwatts(dev, b"nvmlDeviceGetPowerManagementDefaultLimit\0"),
            enforced_mw: self.read_milliwatts(dev, b"nvmlDeviceGetEnforcedPowerLimit\0"),
            ..PowerLimits::default()
        };
        let get = unsafe {
            self.lib.get::<FnDeviceGetPowerLimitConstraints>(
                b"nvmlDeviceGetPowerManagementLimitConstraints\0",
            )
        }
        .map_err(|_| PowerLimitError::NotSupported)?;
        let (mut min_mw, mut max_mw): (c_uint, c_uint) = (0, 0);
        check(unsafe { get(dev, &mut min_mw, &mut max_mw) })?;
        limits.min_mw = Some(min_mw);
        limits.max_mw = Some(max_mw);
        Ok(limits)
    }

    fn set_power_limit_mw(&self, pci_bdf: &str, milliwatts: u32) -> Result<(), PowerLimitError> {
        let dev = self.require_handle(pci_bdf)?;
        let set = unsafe {
            self.lib
                .get::<FnDeviceSetPowerLimit>(b"nvmlDeviceSetPowerManagementLimit\0")
        }
        .map_err(|_| PowerLimitError::NotSupported)?;
        check(unsafe { set(dev, milliwatts) })
    }

    fn reset_locked_clocks(&self, pci_bdf: &str) -> Result<(), PowerLimitError> {
        let dev = self.require_handle(pci_bdf)?;
        let reset = unsafe {
            self.lib
                .get::<FnDeviceResetGpuLockedClocks>(b"nvmlDeviceResetGpuLockedClocks\0")
        }
        .map_err(|_| PowerLimitError::NotSupported)?;
        check(unsafe { reset(dev) })
    }

    fn max_graphics_clock_mhz(&self, pci_bdf: &str) -> Result<u32, PowerLimitError> {
        let dev = self.require_handle(pci_bdf)?;
        let get = unsafe {
            self.lib
                .get::<FnDeviceGetMaxClockInfo>(b"nvmlDeviceGetMaxClockInfo\0")
        }
        .map_err(|_| PowerLimitError::NotSupported)?;
        let mut mhz: c_uint = 0;
        check(unsafe { get(dev, NVML_CLOCK_GRAPHICS, &mut mhz) })?;
        (mhz > 0)
            .then_some(mhz)
            .ok_or_else(|| PowerLimitError::Other("geçersiz azami GPU saat hızı".into()))
    }

    fn set_locked_clocks_mhz(
        &self,
        pci_bdf: &str,
        min_mhz: u32,
        max_mhz: u32,
    ) -> Result<(), PowerLimitError> {
        let dev = self.require_handle(pci_bdf)?;
        let set = unsafe {
            self.lib
                .get::<FnDeviceSetGpuLockedClocks>(b"nvmlDeviceSetGpuLockedClocks\0")
        }
        .map_err(|_| PowerLimitError::NotSupported)?;
        check(unsafe { set(dev, min_mhz, max_mhz) })
    }
}

impl Drop for NvmlClient {
    fn drop(&mut self) {
        if self.initialized {
            if let Ok(shutdown) = unsafe { self.lib.get::<FnShutdown>(b"nvmlShutdown\0") } {
                let _ = unsafe { shutdown() };
            }
        }
    }
}
