//! The only way from the backend to the driver of the selected GPU.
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

/// Awake, and still the device we think it is.
fn is_ready(sysfs_root: &Path, gpu: &GpuDevice) -> bool {
    let status = pci_dir(sysfs_root, &gpu.bdf).join("power/runtime_status");
    read_trimmed(&status).as_deref() == Some("active")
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
    fn limits(&self) -> Result<NativeLimits, PowerLimitError> {
        self.check()?;
        self.port.limits()
    }
    fn set_uw(&self, microwatts: u64) -> Result<(), PowerLimitError> {
        self.check()?;
        self.port.set_uw(microwatts)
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

    /// Opens NVML for the awake GPU. Loading the library takes a while, so look again after it.
    pub(super) fn awake_nvml(&mut self) -> Result<(GpuDevice, &dyn NvmlApi), PortError> {
        let gpu = self.recheck_selected_gpu()?;
        self.ensure_nvml();
        if !is_ready(&self.sysfs_root, &gpu) {
            self.close_nvml();
            return Err(PortError::Asleep);
        }
        let api = self.nvml.as_deref().ok_or(PortError::Unavailable(
            "NVIDIA yönetim kitaplığı (NVML) kullanılamıyor",
        ))?;
        Ok((gpu, api))
    }

    /// Runs `f` against the selected GPU's limit interface, only if it is awake on its own.
    pub(super) fn with_power_port<R>(
        &mut self,
        f: impl FnOnce(&mut GpuPowerController, &dyn PowerLimitPort) -> R,
    ) -> Result<R, PortError> {
        let gpu = self.recheck_selected_gpu()?;
        let sysfs_root = self.sysfs_root.clone();
        let result = match gpu.vendor_id.as_str() {
            VENDOR_NVIDIA => {
                self.awake_nvml()?;
                let api = self.nvml.as_deref().ok_or(PortError::Asleep)?;
                let port = &NvmlPort { api, bdf: &gpu.bdf };
                let port = GuardedPort { port, sysfs_root: &sysfs_root, gpu: &gpu };
                f(&mut self.power.gpu_power, &port)
            }
            VENDOR_AMD => {
                let port = &HwmonPort::find(&sysfs_root, &gpu.bdf).ok_or(
                    PortError::Unavailable("amdgpu bu GPU için güç sınırı arayüzü sunmuyor"),
                )?;
                let port = GuardedPort { port, sysfs_root: &sysfs_root, gpu: &gpu };
                f(&mut self.power.gpu_power, &port)
            }
            _ => {
                return Err(PortError::Unavailable(
                    "bu GPU sürücüsü için sınırları bilinen bir güç arayüzü yok",
                ))
            }
        };
        if !is_ready(&sysfs_root, &gpu) {
            self.close_nvml();
        }
        Ok(result)
    }
}
