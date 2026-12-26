//! Allowlists for text that leaves the machine in snapshots and diagnostics.
//!
//! Driver names, device paths and labels can contain serial numbers, Bluetooth addresses or names
//! chosen by the user. There is no reliable way to recognise those, so only text that is known to
//! come from kernel code or bus topology is published and everything else is replaced.

use std::fs;
use std::path::Path;

use crate::sensors::is_pci_address;

const HIDDEN: &str = "x";

/// hwmon names that differ from their module's name.
const DRIVERS: &[&str] = &[
    "acer", "acpitz", "amdgpu", "applesmc", "asus", "asusec", "coretemp", "cpu_thermal",
    "dell_smm", "drivetemp", "hp", "i915", "iwlwifi_1", "jc42", "k10temp", "lenovo_wmi_other",
    "nouveau", "nvme", "radeon", "spd5118", "thinkpad", "xe", "zenpower",
];

const PLATFORM_DEVICES: &[&str] = &[
    "acer-wmi", "applesmc.768", "asus-ec-sensors", "asus-nb-wmi", "dell_smm_hwmon", "hp-wmi",
    "thinkpad_hwmon",
];

const ZONE_TYPES: &[&str] = &[
    "x86_pkg_temp", "acpitz", "TCPU", "TCPU_PCI", "TMEM", "TSKN", "INT3400 Thermal", "iwlwifi_1",
    "pch_cannonlake", "pch_skylake", "soc-thermal", "soc_thermal", "gpu-thermal", "gpu_thermal",
    "cpu-thermal", "cpu_thermal", "mem-thermal", "ddr-thermal",
];

const LABEL_WORDS: &[&str] = &[
    "agent", "ambient", "aux", "auxtin", "battery", "board", "case", "ccd", "chassis", "chip",
    "chipset", "composite", "core", "cpu", "cputin", "die", "dimm", "drive", "edge", "fan", "gfx",
    "gpu", "hdd", "hotspot", "id", "in", "junction", "left", "mainboard", "mem", "memory", "mid",
    "middle", "motherboard", "nvme", "opt", "optional", "other", "out", "package", "pch", "peci",
    "pkg", "processor", "pump", "ram", "right", "sensor", "smbusmaster", "soc", "sodimm", "ssd",
    "sys", "system", "systin", "t", "tccd", "tctl", "tdie", "temp", "vga", "video", "vram", "vrm",
    "water",
];

/// The driver name, if it is a known one or belongs to a kernel module or bound driver.
pub(crate) fn public_driver_name(sysfs_root: &Path, device: &Path, name: &str) -> String {
    let is_identifier = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    let is_module = || sysfs_root.join("module").join(name.replace('-', "_")).is_dir();
    let is_bound_driver = || {
        fs::read_link(device.join("driver")).is_ok_and(|link| link.file_name() == Some(name.as_ref()))
    };
    if DRIVERS.contains(&name) || (is_identifier && (is_module() || is_bound_driver())) {
        name.to_string()
    } else {
        "unknown".to_string()
    }
}

/// The path with every component hidden that is not plain bus topology.
pub(crate) fn public_device_path(path: &str) -> String {
    path.split('/')
        .map(|part| if is_topology(part) { part } else { HIDDEN })
        .collect::<Vec<_>>()
        .join("/")
}

fn is_topology(part: &str) -> bool {
    let digits = |s: &str| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    let numbered = |prefixes: &[&str]| {
        prefixes
            .iter()
            .any(|prefix| part.strip_prefix(prefix).is_some_and(digits))
    };
    // `pci0000:00`
    let pci_root = || {
        part.strip_prefix("pci")
            .and_then(|rest| rest.split_once(':'))
            .is_some_and(|(domain, bus)| hex(domain, 4) && hex(bus, 2))
    };
    // I2C client `3-0050`
    let i2c_client =
        || part.split_once('-').is_some_and(|(bus, addr)| digits(bus) && hex(addr, 4));
    // `PNP0C14:03`, also as `wmi_bus-PNP0C14:03`
    let acpi = || {
        let id = part.strip_prefix("wmi_bus-").unwrap_or(part);
        ["PNP", "LNXSY", "ACPI"].iter().any(|vendor| id.starts_with(vendor))
            && id.split_once(':').is_some_and(|(id, n)| {
                id.len() <= 8
                    && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                    && hex(n, 2)
            })
    };
    matches!(
        part,
        "platform" | "virtual" | "thermal" | "hwmon" | "nvme" | "class" | "external" | "wmi_bus"
    ) || PLATFORM_DEVICES.contains(&part)
        || numbered(&["nvme", "i2c-", "thermal_zone", "usb", "coretemp."])
        || is_pci_address(part)
        || pci_root()
        || i2c_client()
        || acpi()
}

/// The thermal zone type, if it is a known one or a numbered CPU, GPU or cluster zone.
pub(crate) fn public_zone_type(kind: &str) -> &str {
    let numbered = kind.strip_suffix("-thermal").is_some_and(|stem| {
        let stem = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-');
        kind.len() <= 24 && matches!(stem, "cpu" | "gpu" | "cpuss" | "gpuss" | "cluster")
    });
    if ZONE_TYPES.contains(&kind) || numbered {
        kind
    } else {
        "unknown"
    }
}

/// The label, if it consists of common hardware terms and small numbers.
pub(crate) fn public_label(label: &str) -> String {
    let known = |word: &str| {
        let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
        let number = word.len() - stem.len();
        number <= 3 && (stem.is_empty() || LABEL_WORDS.contains(&stem))
    };
    let lower = label.to_ascii_lowercase();
    let plain = lower
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, '_' | '-' | '/' | '.' | '#'))
        .all(known);
    let numbers = lower.bytes().filter(u8::is_ascii_digit).count();
    if plain && numbers <= 4 {
        label.to_string()
    } else {
        "redacted".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_stays_readable_and_everything_else_is_hidden() {
        for path in [
            "pci0000:00/0000:00:14.0/i2c-3/3-0050",
            "pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme0",
            "platform/PNP0C14:03/wmi_bus/wmi_bus-PNP0C14:03",
            "platform/coretemp.0",
            "virtual/thermal/thermal_zone0",
        ] {
            assert_eq!(public_device_path(path), path);
        }
        for (path, expected) in [
            ("platform/SN123456", "platform/x"),
            ("virtual/misc/uhid/0005:046D:B342.0004/hid-aa:bb-battery", "virtual/x/x/x/x"),
            ("platform/PNPSERIAL99:03", "platform/x"),
            ("platform/usb1234567", "platform/x"),
        ] {
            assert_eq!(public_device_path(path), expected);
        }
    }

    #[test]
    fn labels_are_published_only_when_every_word_is_known() {
        for label in ["Tctl", "Tccd1", "Package id 0", "Core 12", "CPU Fan", "Sensor 1", "cpu_fan"] {
            assert_eq!(public_label(label), label);
        }
        for label in ["alice-laptop", "CPU alice", "SN 1234", "12 34 56", "cpu12345", "Fan é"] {
            assert_eq!(public_label(label), "redacted", "{label}");
        }
    }

    #[test]
    fn zone_types_and_drivers_need_a_known_origin() {
        assert_eq!(public_zone_type("cpu0-thermal"), "cpu0-thermal");
        assert_eq!(public_zone_type("cpu-1-0-thermal"), "cpu-1-0-thermal");
        assert_eq!(public_zone_type("alice-thermal"), "unknown");
        let nowhere = Path::new("/nonexistent");
        assert_eq!(public_driver_name(nowhere, nowhere, "k10temp"), "k10temp");
        for name in ["hid_aabbcc_battery", "", "..", "."] {
            assert_eq!(public_driver_name(nowhere, nowhere, name), "unknown");
        }
    }
}
