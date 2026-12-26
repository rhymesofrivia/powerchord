//! The only way from the backend to the driver of a GPU, usually the selected one.
//!
//! A GPU can suspend or be swapped at any moment, so runtime status and PCI identity are read
//! again right before every single driver operation. Both come from cached kernel state; reading
//! them wakes nothing.

use super::*;
use crate::gpu_power::{NativeLimits, PowerLimitError};

pub(super) enum PortError {
    Asleep,
    Unavailable(&'static str),
}

/// Ticks between attempts to restore an awake GPU that would not take its limit back.
const FORMER_RETRY_TICKS: u32 = 60;

/// A GPU that was the selected one and still has a limit of ours in force.
pub(super) struct FormerGpu {
    pub gpu: GpuDevice,
    pub controller: GpuPowerController,
    pub ticks_left: u32,
    pub problem: Option<String>,
}

/// Why a limit is still ours after an attempt to restore it. Sleeping is not a problem: the
/// device is not woken for this.
pub(super) fn restore_problem(
    result: Result<Result<Release, (ControlStatus, String)>, PortError>,
) -> Option<String> {
    match result {
        Ok(Ok(Release::Done)) | Err(PortError::Asleep) => None,
        Ok(Err((ControlStatus::Deferred, _))) => None,
        Ok(Ok(Release::Deferred(why)) | Err((_, why))) => Some(why),
        Err(PortError::Unavailable(why)) => Some(why.to_string()),
    }
}

/// Awake, and still the device we think it is.
fn is_ready(sysfs_root: &Path, gpu: &GpuDevice) -> bool {
    let status = read_trimmed(&pci_dir(sysfs_root, &gpu.bdf).join("power/runtime_status"));
    GpuPower::from_runtime_status(status.as_deref(), true) == GpuPower::Active
        && pci_identity(sysfs_root, &gpu.bdf) == Some(gpu.identity())
}

/// Checks the device again before each operation of the wrapped port.
struct GuardedPort<'a> {
    port: &'a dyn PowerLimitPort,
    sysfs_root: &'a Path,
    gpu: &'a GpuDevice,
}

impl GuardedPort<'_> {
    fn check(&self) -> Result<(), PowerLimitError> {
        is_ready(self.sysfs_root, self.gpu).then_some(()).ok_or(PowerLimitError::Asleep)
    }
}

impl PowerLimitPort for GuardedPort<'_> {
    fn source(&self) -> &'static str {
        self.port.source()
    }
    fn board(&self) -> Result<Option<String>, PowerLimitError> {
        self.check()?;
        self.port.board()
    }
    fn limits(&self) -> Result<NativeLimits, PowerLimitError> {
        self.check()?;
        self.port.limits()
    }
    fn set_uw(&self, microwatts: u64) -> Result<(), PowerLimitError> {
        self.check()?;
        self.port.set_uw(microwatts)
    }
}

impl PowerRuntime {
    /// To be called when the bus was looked at again.
    pub(super) fn forget_unidentified_boards(&mut self) {
        let gpus = &self.gpus;
        let gone = |gpu: &GpuDevice| !gpus.iter().any(|g| g.identity() == gpu.identity());
        self.former_gpus.retain_mut(|former| {
            if gone(&former.gpu) {
                former.controller.unplugged();
            }
            former.controller.owns_limit()
        });
        if self.selected.as_ref().is_some_and(gone) {
            self.gpu_power.unplugged();
        }
    }
}

impl LinuxStandardBackend {
    /// Notices a device swapped at the same address before its driver is asked anything, so the
    /// old one's bounds, handles and ownership are gone by then.
    fn recheck_selected_gpu(&mut self) -> Result<GpuDevice, PortError> {
        let known = self.power.selected.as_ref().map(|g| (g.bdf.clone(), g.identity()));
        if let Some((bdf, identity)) = known {
            let present = pci_identity(&self.sysfs_root, &bdf);
            if present.is_some_and(|now| now != identity) {
                self.rediscover_devices();
            }
        }
        self.power
            .selected
            .clone()
            .filter(|gpu| is_ready(&self.sysfs_root, gpu))
            .ok_or(PortError::Asleep)
    }

    /// Opens NVML for the selected GPU, only if it is awake on its own.
    pub(super) fn awake_nvml(&mut self) -> Result<(GpuDevice, &dyn NvmlApi), PortError> {
        let gpu = self.recheck_selected_gpu()?;
        let api = self.open_nvml(&gpu)?;
        Ok((gpu, api))
    }

    /// Opens NVML while `gpu` is awake, if that is an NVIDIA device.
    pub(super) fn open_nvml(&mut self, gpu: &GpuDevice) -> Result<&dyn NvmlApi, PortError> {
        let wanted = self.enable_nvml && gpu.vendor_id == VENDOR_NVIDIA;
        if wanted && !self.nvml_load_attempted && is_ready(&self.sysfs_root, gpu) {
            self.nvml_load_attempted = true;
            self.nvml = (self.nvml_loader)();
        }
        // Loading the library takes a while, so look again after it.
        if !is_ready(&self.sysfs_root, gpu) {
            self.close_nvml();
            return Err(PortError::Asleep);
        }
        self.nvml.as_deref().filter(|_| wanted).ok_or(PortError::Unavailable(
            "NVIDIA yönetim kitaplığı (NVML) kullanılamıyor",
        ))
    }

    /// Runs `f` against the selected GPU's limit interface, only if it is awake on its own.
    pub(super) fn with_power_port<R>(
        &mut self,
        f: impl FnOnce(&mut GpuPowerController, &dyn PowerLimitPort) -> R,
    ) -> Result<R, PortError> {
        let gpu = self.recheck_selected_gpu()?;
        let mut controller = std::mem::take(&mut self.power.gpu_power);
        let result = self.with_port_of(&gpu, |port| f(&mut controller, port));
        self.power.gpu_power = controller;
        result
    }

    /// Puts back the limits of GPUs that are no longer the selected one, as they become awake.
    pub(super) fn restore_former_gpus(&mut self) {
        let mut former = std::mem::take(&mut self.power.former_gpus);
        let mut asked = false;
        former.retain_mut(|former| {
            if !is_ready(&self.sysfs_root, &former.gpu) {
                former.ticks_left = 0;
                return true;
            }
            if former.ticks_left > 0 {
                former.ticks_left -= 1;
                return true;
            }
            former.ticks_left = FORMER_RETRY_TICKS;
            asked = true;
            let controller = &mut former.controller;
            let result = self.with_port_of(&former.gpu, |port| controller.release(port));
            former.problem = restore_problem(result);
            controller.owns_limit()
        });
        self.power.former_gpus = former;
        if asked {
            // An open driver handle would keep that GPU from suspending.
            self.close_nvml();
        }
    }

    /// Runs `f` against the limit interface of `gpu`, only if it is awake on its own.
    pub(super) fn with_port_of<R>(
        &mut self,
        gpu: &GpuDevice,
        f: impl FnOnce(&dyn PowerLimitPort) -> R,
    ) -> Result<R, PortError> {
        let sysfs_root = self.sysfs_root.clone();
        if !is_ready(&sysfs_root, gpu) {
            return Err(PortError::Asleep);
        }
        let result = match gpu.vendor_id.as_str() {
            VENDOR_NVIDIA => {
                let api = self.open_nvml(gpu)?;
                let port = &NvmlPort { api, bdf: &gpu.bdf };
                f(&GuardedPort { port, sysfs_root: &sysfs_root, gpu })
            }
            VENDOR_AMD => {
                let port = &HwmonPort::find(&sysfs_root, &gpu.bdf).ok_or(
                    PortError::Unavailable("amdgpu bu GPU için güç sınırı arayüzü sunmuyor"),
                )?;
                f(&GuardedPort { port, sysfs_root: &sysfs_root, gpu })
            }
            _ => {
                return Err(PortError::Unavailable(
                    "bu GPU sürücüsü için sınırları bilinen bir güç arayüzü yok",
                ))
            }
        };
        if !is_ready(&sysfs_root, gpu) {
            self.close_nvml();
        }
        Ok(result)
    }
}
