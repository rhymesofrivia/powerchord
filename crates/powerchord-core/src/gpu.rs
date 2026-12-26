//! GPU enumeration by PCI address and evidence-based integrated/discrete classification.
//!
//! `cardN` numbering and the vendor name are not evidence: a machine can hold an AMD iGPU and an
//! AMD dGPU, an Intel Arc card, several NVIDIA cards, or no discrete GPU at all.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::control::{read_trimmed, read_u64};
use crate::display::is_internal_panel_name;

pub(crate) const VENDOR_NVIDIA: &str = "0x10de";
pub(crate) const VENDOR_AMD: &str = "0x1002";
const VENDOR_INTEL: &str = "0x8086";
const GIB: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuRole {
    Integrated,
    Discrete,
    /// Not enough evidence. Never treated as a dGPU.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuConnector {
    pub name: String,
    /// eDP/LVDS/DSI. On a dGPU this is the internal panel behind a mux, not an external output.
    pub internal: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuDevice {
    pub bdf: String,
    pub vendor_id: String,
    pub device_id: String,
    /// `vendor:device` of the board maker, when the device has one.
    pub subsystem_id: Option<String>,
    /// DRM node at the time of discovery. Informational: numbering can change.
    pub card: Option<String>,
    pub role: GpuRole,
    pub evidence: Vec<String>,
    pub boot_vga: bool,
    pub removable: bool,
    pub runtime_status: Option<String>,
    pub connectors: Vec<GpuConnector>,
    /// The one discrete GPU represented by the legacy single-dGPU fields.
    pub selected: bool,
}

impl GpuDevice {
    /// Identity that survives `cardN` renumbering and changes when the hardware does.
    pub fn identity(&self) -> String {
        identity(&self.bdf, &self.vendor_id, &self.device_id, self.subsystem_id.as_deref())
    }

    pub(crate) fn model_label(&self) -> &'static str {
        match (self.role, self.vendor_id.as_str()) {
            (GpuRole::Integrated, VENDOR_AMD) => "AMD Radeon Graphics",
            (GpuRole::Integrated, VENDOR_INTEL) => "Intel Integrated Graphics",
            (GpuRole::Discrete, VENDOR_NVIDIA) => "NVIDIA Discrete GPU",
            (GpuRole::Discrete, VENDOR_AMD) => "AMD Discrete GPU",
            (GpuRole::Discrete, VENDOR_INTEL) => "Intel Discrete GPU",
            _ => "GPU",
        }
    }
}

fn identity(bdf: &str, vendor: &str, device: &str, subsystem: Option<&str>) -> String {
    let hex = |id: &str| id.trim_start_matches("0x").to_string();
    let subsystem = subsystem.map(|id| format!("/{id}")).unwrap_or_default();
    format!("pci:{bdf}/{}:{}{subsystem}", hex(vendor), hex(device))
}

fn read_id(dir: &Path, name: &str) -> Option<String> {
    read_trimmed(&dir.join(name)).map(|id| id.to_ascii_lowercase())
}

fn read_subsystem(dir: &Path) -> Option<String> {
    let (vendor, device) = (read_id(dir, "subsystem_vendor")?, read_id(dir, "subsystem_device")?);
    let hex = |id: &str| id.trim_start_matches("0x").to_string();
    Some(format!("{}:{}", hex(&vendor), hex(&device)))
}

/// Identity of whatever is at this address right now, comparable to `GpuDevice::identity`. The
/// kernel keeps these IDs in memory, so a sleeping device stays asleep.
pub(crate) fn pci_identity(sysfs_root: &Path, bdf: &str) -> Option<String> {
    let dir = pci_dir(sysfs_root, bdf);
    let (vendor, device) = (read_id(&dir, "vendor")?, read_id(&dir, "device")?);
    Some(identity(bdf, &vendor, &device, read_subsystem(&dir).as_deref()))
}

/// `dddd:bb:dd.f`
fn is_bdf(name: &str) -> bool {
    let b = name.as_bytes();
    name.len() >= 12
        && b[b.len() - 2] == b'.'
        && b[b.len() - 5] == b':'
        && b[b.len() - 8] == b':'
        && name
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
}

pub(crate) fn pci_dir(sysfs_root: &Path, bdf: &str) -> PathBuf {
    sysfs_root.join("bus/pci/devices").join(bdf)
}

fn dir_names(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Cheap fingerprint used to notice hotplug, docking, mux and battery changes. Directory names
/// plus the IDs of display devices, so a GPU swapped at the same address is a change too.
pub(crate) fn topology_fingerprint(sysfs_root: &Path) -> Vec<String> {
    ["bus/pci/devices", "class/drm", "class/power_supply"]
        .iter()
        .flat_map(|dir| dir_names(&sysfs_root.join(dir)))
        .map(|name| match read_trimmed(&pci_dir(sysfs_root, &name).join("class")) {
            Some(class) if is_bdf(&name) && class.starts_with("0x03") => {
                pci_identity(sysfs_root, &name).unwrap_or(name)
            }
            _ => name,
        })
        .collect()
}

/// Connectors of one DRM card, read from the kernel's cached state (does not probe the port).
pub(crate) fn read_connectors(sysfs_root: &Path, card: &str) -> Vec<GpuConnector> {
    let drm = sysfs_root.join("class/drm");
    let prefix = format!("{card}-");
    dir_names(&drm)
        .into_iter()
        .filter_map(|entry| {
            let name = entry.strip_prefix(&prefix)?.to_string();
            if name.starts_with("Writeback") {
                return None;
            }
            Some(GpuConnector {
                internal: is_internal_panel_name(&name),
                connected: read_trimmed(&drm.join(&entry).join("status")).as_deref()
                    == Some("connected"),
                name,
            })
        })
        .collect()
}

/// Lists every PCI display device and marks one discrete GPU as selected.
pub(crate) fn enumerate_gpus(sysfs_root: &Path) -> Vec<GpuDevice> {
    let drm = sysfs_root.join("class/drm");
    let mut cards: Vec<(String, String)> = Vec::new();
    for card in dir_names(&drm) {
        if !card.starts_with("card") || card.contains('-') {
            continue;
        }
        let bdf = fs::canonicalize(drm.join(&card).join("device"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        if let Some(bdf) = bdf.filter(|b| is_bdf(b)) {
            cards.push((bdf, card));
        }
    }

    let mut bdfs: BTreeSet<String> = cards.iter().map(|(bdf, _)| bdf.clone()).collect();
    // A GPU without a DRM node (no modesetting, driver not bound) is still a GPU.
    for name in dir_names(&sysfs_root.join("bus/pci/devices")) {
        let class = read_trimmed(&pci_dir(sysfs_root, &name).join("class")).unwrap_or_default();
        if is_bdf(&name) && class.starts_with("0x03") {
            bdfs.insert(name);
        }
    }

    let count = bdfs.len();
    let mut gpus: Vec<(GpuDevice, i32)> = bdfs
        .into_iter()
        .map(|bdf| {
            let card = cards.iter().find(|(b, _)| *b == bdf).map(|(_, c)| c.clone());
            inspect(sysfs_root, bdf, card, count)
        })
        .collect();

    // A CPU package carries one integrated GPU, so a second device that already leans discrete
    // needs less evidence once the integrated one is identified.
    let has_integrated = gpus.iter().any(|(_, s)| role_for(*s) == GpuRole::Integrated);
    for (gpu, score) in &mut gpus {
        if has_integrated && *score == 1 {
            *score += 1;
            gpu.evidence.push("integrated-gpu-found-elsewhere".to_string());
        }
        gpu.role = role_for(*score);
    }

    let mut gpus: Vec<GpuDevice> = gpus.into_iter().map(|(gpu, _)| gpu).collect();
    // Built-in before removable, then lowest PCI address: stable across boots and renumbering.
    let selected = gpus
        .iter()
        .enumerate()
        .filter(|(_, g)| g.role == GpuRole::Discrete)
        .min_by_key(|(_, g)| (g.removable, g.bdf.clone()))
        .map(|(i, _)| i);
    if let Some(i) = selected {
        gpus[i].selected = true;
    }
    gpus
}

fn role_for(score: i32) -> GpuRole {
    match score {
        2.. => GpuRole::Discrete,
        ..=-2 => GpuRole::Integrated,
        _ => GpuRole::Unknown,
    }
}

/// Positive scores lean discrete, negative lean integrated. Topology outweighs everything else.
fn inspect(
    sysfs_root: &Path,
    bdf: String,
    card: Option<String>,
    gpu_count: usize,
) -> (GpuDevice, i32) {
    let dir = pci_dir(sysfs_root, &bdf);
    let attr = |name: &str| read_trimmed(&dir.join(name));
    let vendor_id = attr("vendor").unwrap_or_default().to_ascii_lowercase();
    let mut gpu = GpuDevice {
        vendor_id,
        device_id: attr("device").unwrap_or_default().to_ascii_lowercase(),
        subsystem_id: read_subsystem(&dir),
        boot_vga: attr("boot_vga").as_deref() == Some("1"),
        removable: attr("removable").as_deref() == Some("removable"),
        runtime_status: attr("power/runtime_status"),
        connectors: card
            .as_deref()
            .map(|c| read_connectors(sysfs_root, c))
            .unwrap_or_default(),
        card,
        bdf,
        ..GpuDevice::default()
    };

    let mut score = 0;
    let mut add = |gpu: &mut GpuDevice, points: i32, why: &str| {
        score += points;
        gpu.evidence.push(why.to_string());
    };

    let known_vendor = [VENDOR_NVIDIA, VENDOR_AMD, VENDOR_INTEL].contains(&gpu.vendor_id.as_str());
    if !known_vendor {
        // Virtual and server management adapters: list them, never control them.
        gpu.evidence.push("unrecognised-display-vendor".to_string());
        return (gpu, 0);
    }

    let on_root_bus = gpu.bdf.split(':').nth(1) == Some("00");
    if gpu.removable {
        add(&mut gpu, 20, "removable-pcie");
    }
    if on_root_bus {
        add(&mut gpu, -10, "root-complex-device");
    } else if gpu.vendor_id != VENDOR_AMD {
        // Intel integrated graphics always sit on the root bus and NVIDIA ships no integrated
        // PCI GPU, so a device behind a port is a separate chip. AMD APUs do sit behind a port.
        add(&mut gpu, 10, "behind-pcie-port");
    }

    if gpu.vendor_id == VENDOR_AMD && !on_root_bus {
        let parent_vendor = fs::canonicalize(&dir).ok().and_then(|p| {
            let parent = p.parent()?;
            let name = parent.file_name()?.to_string_lossy().into_owned();
            is_bdf(&name).then(|| read_trimmed(&parent.join("vendor")))?
        });
        // An APU exposes its security processor as a sibling function of the GPU.
        let slot = gpu.bdf[..gpu.bdf.len() - 1].to_string();
        let has_soc_sibling = (1..8).any(|f| {
            read_trimmed(&pci_dir(sysfs_root, &format!("{slot}{f}")).join("class"))
                .is_some_and(|c| c.starts_with("0x1080"))
        });
        if has_soc_sibling {
            add(&mut gpu, -10, "soc-sibling-functions");
        } else if parent_vendor.as_deref() == Some(VENDOR_AMD) {
            add(&mut gpu, 10, "gpu-internal-pcie-switch");
        } else if parent_vendor.is_some() {
            add(&mut gpu, 2, "no-soc-sibling-functions");
        }
        match read_u64(&dir.join("mem_info_vram_total")) {
            Some(vram) if vram <= GIB => add(&mut gpu, -2, "small-memory-carve-out"),
            Some(vram) if vram >= 6 * GIB => add(&mut gpu, 1, "large-vram"),
            _ => {}
        }
        // The remaining hints are only meaningful when comparing several GPUs.
        if gpu_count > 1 && gpu.boot_vga {
            add(&mut gpu, -1, "boot-vga");
        }
        if gpu_count > 1 && gpu.connectors.iter().any(|c| c.internal && c.connected) {
            add(&mut gpu, -1, "drives-internal-panel");
        }
        if gpu.runtime_status.as_deref() == Some("suspended") {
            add(&mut gpu, 1, "runtime-suspended");
        }
    }
    (gpu, score)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{add_card, write_file, TempTree};
    use std::os::unix::fs::symlink;

    fn roles(gpus: &[GpuDevice]) -> Vec<(&str, GpuRole, bool)> {
        gpus.iter()
            .map(|g| (g.bdf.as_str(), g.role, g.selected))
            .collect()
    }

    #[test]
    fn hybrid_lenovo_layout_selects_nvidia_and_keeps_muxed_panel_internal() {
        // Shape observed read-only on a Lenovo hybrid laptop (no identifiers recorded).
        let t = TempTree::new("gpu-hybrid");
        let igpu = add_card(&t.sys, "card1", "0000:c4:00.0", VENDOR_AMD, &[("eDP-1", true)]);
        write_file(&igpu.join("boot_vga"), "1");
        write_file(&pci_dir(&t.sys, "0000:c4:00.2").join("class"), "0x108000");
        let dgpu = add_card(
            &t.sys,
            "card2",
            "0000:64:00.0",
            VENDOR_NVIDIA,
            &[("eDP-2", false), ("HDMI-A-1", false), ("DP-1", false)],
        );
        write_file(&dgpu.join("power/runtime_status"), "suspended");

        let gpus = enumerate_gpus(&t.sys);
        assert_eq!(
            roles(&gpus),
            [
                ("0000:64:00.0", GpuRole::Discrete, true),
                ("0000:c4:00.0", GpuRole::Integrated, false),
            ]
        );
        let edp = gpus[0].connectors.iter().find(|c| c.name == "eDP-2").unwrap();
        assert!(edp.internal && !edp.connected);
    }

    #[test]
    fn dual_amd_is_classified_by_evidence_not_card_order() {
        for (igpu_card, dgpu_card) in [("card0", "card1"), ("card1", "card0")] {
            let t = TempTree::new("gpu-dual-amd");
            let igpu =
                add_card(&t.sys, igpu_card, "0000:c5:00.0", VENDOR_AMD, &[("eDP-1", true)]);
            write_file(&igpu.join("boot_vga"), "1");
            write_file(&igpu.join("mem_info_vram_total"), "536870912");
            let dgpu =
                add_card(&t.sys, dgpu_card, "0000:03:00.0", VENDOR_AMD, &[("HDMI-A-1", false)]);
            write_file(&dgpu.join("mem_info_vram_total"), "8573157376");

            let gpus = enumerate_gpus(&t.sys);
            assert_eq!(
                roles(&gpus),
                [
                    ("0000:03:00.0", GpuRole::Discrete, true),
                    ("0000:c5:00.0", GpuRole::Integrated, false),
                ]
            );
        }
    }

    #[test]
    fn amd_topology_identifies_a_card_behind_its_own_switch() {
        let t = TempTree::new("gpu-amd-switch");
        let bridge = t.sys.join("devices/pci0000:00/0000:00:01.1/0000:01:00.0/0000:02:00.0");
        let real = bridge.join("0000:03:00.0");
        write_file(&bridge.join("vendor"), VENDOR_AMD);
        write_file(&real.join("vendor"), VENDOR_AMD);
        write_file(&real.join("class"), "0x030000");
        write_file(&real.join("boot_vga"), "1");
        fs::create_dir_all(t.sys.join("bus/pci/devices")).unwrap();
        symlink(&real, pci_dir(&t.sys, "0000:03:00.0")).unwrap();
        // Desktop: single AMD card driving everything, found without any DRM node.
        let gpus = enumerate_gpus(&t.sys);
        assert_eq!(roles(&gpus), [("0000:03:00.0", GpuRole::Discrete, true)]);
        assert_eq!(gpus[0].card, None);
    }

    #[test]
    fn integrated_only_machines_have_no_discrete_gpu() {
        // AMD APU next to an Intel iGPU is impossible in practice but was mislabelled before; two
        // integrated-looking devices must not produce a dGPU either.
        let t = TempTree::new("gpu-igpu-only");
        add_card(&t.sys, "card0", "0000:00:02.0", VENDOR_INTEL, &[("eDP-1", true)]);
        let amd = add_card(&t.sys, "card1", "0000:c1:00.0", VENDOR_AMD, &[]);
        write_file(&pci_dir(&t.sys, "0000:c1:00.2").join("class"), "0x108000");
        write_file(&amd.join("mem_info_vram_total"), "17179869184");
        let gpus = enumerate_gpus(&t.sys);
        assert!(gpus.iter().all(|g| g.role == GpuRole::Integrated && !g.selected));
    }

    #[test]
    fn desktop_amd_card_with_intel_igpu_and_intel_arc_are_discrete() {
        let t = TempTree::new("gpu-desktop");
        add_card(&t.sys, "card0", "0000:00:02.0", VENDOR_INTEL, &[]);
        add_card(&t.sys, "card1", "0000:04:00.0", VENDOR_INTEL, &[("DP-1", true)]);
        let gpus = enumerate_gpus(&t.sys);
        assert_eq!(
            roles(&gpus),
            [
                ("0000:00:02.0", GpuRole::Integrated, false),
                ("0000:04:00.0", GpuRole::Discrete, true),
            ]
        );
    }

    #[test]
    fn several_discrete_gpus_select_the_lowest_builtin_address() {
        let t = TempTree::new("gpu-multi");
        add_card(&t.sys, "card0", "0000:41:00.0", VENDOR_NVIDIA, &[]);
        add_card(&t.sys, "card3", "0000:21:00.0", VENDOR_NVIDIA, &[]);
        let egpu = add_card(&t.sys, "card1", "0000:05:00.0", VENDOR_NVIDIA, &[]);
        write_file(&egpu.join("removable"), "removable");
        let gpus = enumerate_gpus(&t.sys);
        assert!(gpus.iter().all(|g| g.role == GpuRole::Discrete));
        let selected: Vec<_> = gpus.iter().filter(|g| g.selected).collect();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].bdf, "0000:21:00.0");
    }

    #[test]
    fn virtual_and_ambiguous_adapters_stay_unknown() {
        let t = TempTree::new("gpu-virtual");
        add_card(&t.sys, "card0", "0000:00:01.0", "0x1af4", &[]);
        add_card(&t.sys, "card1", "0000:07:00.0", VENDOR_AMD, &[]);
        let gpus = enumerate_gpus(&t.sys);
        assert!(gpus.iter().all(|g| g.role == GpuRole::Unknown && !g.selected));
    }
}
