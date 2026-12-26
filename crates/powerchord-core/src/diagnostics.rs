//! One-shot, read-only sensor report that needs no daemon and is safe to share.
//!
//! The report is built from named fields only and contains no serial numbers, user or host names,
//! processes. Names, paths and labels are allowlisted by `public_names`.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::clock::{Clock, SystemClock};
use crate::cooling::probe_fan_provider;
use crate::sensors::{
    is_pci_address, mark_gpu_suspended, read_text, select_cpu_temp, select_fan, SampleScope, SensorClass,
    SensorReading, SensorSample, SensorTracker,
};

/// Increased when fields change meaning or disappear.
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub schema_version: u32,
    /// The channels PowerChord uses for its CPU temperature and fan displays.
    pub cpu_temp: SensorSample,
    pub cpu_fan: SensorSample,
    pub gpu_fan: SensorSample,
    pub gpus: Vec<GpuReport>,
    /// `None` when no supported fan interface exists.
    pub fan_interface: Option<FanInterfaceReport>,
    pub sensors: Vec<SensorReading>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuReport {
    pub pci_address: String,
    pub pci_vendor: Option<String>,
    /// Kernel runtime PM status. A suspended GPU is not touched.
    pub runtime_status: Option<String>,
    pub boot_display: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanInterfaceReport {
    pub provider: String,
    pub readable: bool,
    /// Commanded duty as reported by the driver. `None` means firmware control.
    pub cpu_duty_pct: Option<u8>,
    pub gpu_duty_pct: Option<u8>,
}

impl DiagnosticsReport {
    /// Reads every sensor below `sysfs_root` once. Writes nothing and wakes no suspended GPU.
    pub fn collect(sysfs_root: &Path) -> Self {
        let mut channels =
            SensorTracker::new().sample(sysfs_root, SampleScope::All, SystemClock.boottime());
        let gpus = list_gpus(sysfs_root);
        let mut secondary = gpus.iter().filter(|gpu| !gpu.boot_display).peekable();
        if secondary.peek().is_some()
            && secondary.all(|gpu| gpu.runtime_status.as_deref() == Some("suspended"))
        {
            mark_gpu_suspended(&mut channels);
        }
        Self {
            schema_version: SCHEMA_VERSION,
            cpu_temp: select_cpu_temp(&channels),
            cpu_fan: select_fan(&channels, SensorClass::CpuFan),
            gpu_fan: select_fan(&channels, SensorClass::GpuFan),
            gpus,
            fan_interface: probe_fan_provider(sysfs_root).map(|provider| {
                let command = provider.read_fan_command();
                FanInterfaceReport {
                    provider: provider.name().to_string(),
                    readable: command.is_some(),
                    cpu_duty_pct: command.and_then(|c| c.cpu),
                    gpu_duty_pct: command.and_then(|c| c.gpu),
                }
            }),
            sensors: channels.into_iter().map(|c| c.reading).collect(),
        }
    }
}

/// Lists display controllers from attributes the PCI core caches, which wakes nothing.
fn list_gpus(sysfs_root: &Path) -> Vec<GpuReport> {
    let Ok(entries) = fs::read_dir(sysfs_root.join("bus/pci/devices")) else {
        return Vec::new();
    };
    let mut gpus: Vec<GpuReport> = entries
        .flatten()
        .map(|entry| (entry.file_name(), entry.path()))
        .filter(|(_, dir)| read_text(&dir.join("class")).is_ok_and(|c| c.starts_with("0x03")))
        .map(|(name, dir)| (name.to_string_lossy().into_owned(), dir))
        .filter(|(address, _)| is_pci_address(address))
        .map(|(pci_address, dir)| GpuReport {
            pci_address,
            pci_vendor: read_text(&dir.join("vendor")).ok(),
            runtime_status: read_text(&dir.join("power/runtime_status")).ok(),
            boot_display: read_text(&dir.join("boot_vga")).is_ok_and(|v| v == "1"),
        })
        .collect();
    gpus.sort_by(|a, b| a.pci_address.cmp(&b.pci_address));
    gpus
}
