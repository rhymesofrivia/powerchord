//! Shared helpers for fake sysfs/procfs trees. Compiled for tests only.

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Temporary `sys` and `proc` roots, removed on drop.
pub struct TempTree {
    pub base: PathBuf,
    pub sys: PathBuf,
    pub proc: PathBuf,
}

impl TempTree {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        crate::control::fault::clear();
        let base = std::env::temp_dir().join(format!(
            "powerchord-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let (sys, proc) = (base.join("sys"), base.join("proc"));
        fs::create_dir_all(&sys).unwrap();
        fs::create_dir_all(&proc).unwrap();
        // It also stands in for the runtime directory, whatever the umask is.
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        Self { base, sys, proc }
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

pub fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Creates a PCI display device with a DRM node and connectors; returns the PCI directory.
pub fn add_card(
    sys: &Path,
    card: &str,
    bdf: &str,
    vendor: &str,
    connectors: &[(&str, bool)],
) -> PathBuf {
    let pci = sys.join("bus/pci/devices").join(bdf);
    write_file(&pci.join("vendor"), vendor);
    write_file(&pci.join("device"), "0x0001");
    write_file(&pci.join("class"), "0x030000");
    let drm = sys.join("class/drm");
    fs::create_dir_all(drm.join(card)).unwrap();
    symlink(&pci, drm.join(card).join("device")).unwrap();
    for (name, connected) in connectors {
        write_file(
            &drm.join(format!("{card}-{name}")).join("status"),
            if *connected { "connected" } else { "disconnected" },
        );
    }
    pci
}
