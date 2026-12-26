//! Finds out who has a particular GPU open, or admits that this cannot be known.

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use crate::control::read_trimmed;
use crate::gpu::{pci_dir, GpuDevice, VENDOR_AMD, VENDOR_NVIDIA};

/// Device files through which one GPU is used.
struct Nodes {
    /// `cardN` and `renderDN`, with device numbers in case a process sees them under other names.
    drm: Vec<(PathBuf, Option<(u32, u32)>)>,
    /// Compute interfaces that are shared by all GPUs of a vendor. Counted for each of them.
    shared: &'static [&'static str],
}

impl Nodes {
    fn of(sysfs_root: &Path, gpu: &GpuDevice) -> Result<Self, String> {
        let dir = pci_dir(sysfs_root, &gpu.bdf);
        let drm: Vec<_> = fs::read_dir(dir.join("drm"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_node = name.starts_with("card") || name.starts_with("renderD");
                let number = read_trimmed(&entry.path().join("dev")).and_then(|dev| {
                    let (major, minor) = dev.split_once(':')?;
                    Some((major.parse().ok()?, minor.parse().ok()?))
                });
                is_node.then(|| (Path::new("/dev/dri").join(name), number))
            })
            .collect();
        let driver = fs::read_link(dir.join("driver")).ok();
        let driver = driver.as_deref().and_then(Path::file_name).and_then(|n| n.to_str());
        // Without DRM nodes only NVIDIA's own driver has device files known here. Anything else,
        // such as a device passed through to a virtual machine, cannot be judged.
        if drm.is_empty() && driver != Some("nvidia") {
            return Err("GPU'nun aygıt dosyaları bilinmiyor".to_string());
        }
        let shared: &[&str] = match gpu.vendor_id.as_str() {
            VENDOR_NVIDIA => &["/dev/nvidia"],
            VENDOR_AMD => &["/dev/kfd"],
            _ => &[],
        };
        Ok(Self { drm, shared })
    }

    fn is_open_as(&self, fd: &Path, target: &Path) -> bool {
        let name = target.to_string_lossy();
        if self.shared.iter().any(|prefix| name.starts_with(prefix))
            || self.drm.iter().any(|(path, _)| path == target)
        {
            return true;
        }
        // Looked up only for device files, so an unresponsive network mount cannot block us.
        name.starts_with("/dev/")
            && fs::metadata(fd).is_ok_and(|m| {
                let number = (libc::major(m.rdev()), libc::minor(m.rdev()));
                m.file_type().is_char_device()
                    && self.drm.iter().any(|(_, known)| *known == Some(number))
            })
    }
}

/// A process or descriptor that ended while we were looking.
fn is_gone(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH)
}

/// Succeeds only if every process could be inspected and none of them has this GPU open.
pub(crate) fn ensure_unused(
    sysfs_root: &Path,
    proc_root: &Path,
    gpu: &GpuDevice,
) -> Result<(), String> {
    let nodes = Nodes::of(sysfs_root, gpu)?;
    let unknown = |what: String, err: io::Error| format!("{what} incelenemedi: {err}");
    let mut inspected = 0;
    for entry in fs::read_dir(proc_root).map_err(|e| unknown("süreç listesi".into(), e))? {
        let entry = entry.map_err(|e| unknown("süreç listesi".into(), e))?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let what = || format!("PID {pid}");
        let fds = match fs::read_dir(entry.path().join("fd")) {
            Ok(fds) => fds,
            Err(err) if is_gone(&err) && !entry.path().exists() => continue,
            Err(err) => return Err(unknown(what(), err)),
        };
        inspected += 1;
        for fd in fds {
            let fd = match fd {
                Ok(fd) => fd.path(),
                Err(err) if is_gone(&err) => continue,
                Err(err) => return Err(unknown(what(), err)),
            };
            match fs::read_link(&fd) {
                Ok(target) if nodes.is_open_as(&fd, &target) => {
                    return Err(format!("GPU, PID {pid} tarafından kullanılıyor"));
                }
                Err(err) if !is_gone(&err) => return Err(unknown(what(), err)),
                _ => {}
            }
        }
    }
    if inspected == 0 {
        return Err("başka hiçbir süreç görünmüyor; kullanım bilinemiyor".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{add_card, write_file, TempTree};
    use std::os::unix::fs::symlink;

    fn check(vendor: &str, setup: impl FnOnce(&TempTree, &Path)) -> Result<(), String> {
        let t = TempTree::new("gpu-usage");
        let bdf = "0000:03:00.0";
        let pci = add_card(&t.sys, "card1", bdf, vendor, &[]);
        fs::create_dir_all(t.proc.join("4000000/fd")).unwrap();
        setup(&t, &pci);
        let gpu = GpuDevice {
            bdf: bdf.into(),
            vendor_id: vendor.into(),
            ..GpuDevice::default()
        };
        ensure_unused(&t.sys, &t.proc, &gpu)
    }

    fn open(t: &TempTree, target: &str) {
        symlink(target, t.proc.join("4000000/fd/3")).unwrap();
    }

    fn with_drm(pci: &Path) {
        write_file(&pci.join("drm/card1/dev"), "226:1");
        write_file(&pci.join("drm/renderD129/dev"), "226:129");
    }

    #[test]
    fn only_nodes_of_this_gpu_count_as_use() {
        for vendor in [VENDOR_AMD, "0x8086", VENDOR_NVIDIA] {
            for (target, unused) in [
                ("/dev/dri/card1", false),
                ("/dev/dri/renderD129", false),
                ("/dev/dri/renderD128", true),
                ("/tmp/renderD129", true),
                ("/dev/kfd", vendor != VENDOR_AMD),
                ("/dev/nvidia-uvm", vendor != VENDOR_NVIDIA),
            ] {
                let result = check(vendor, |t, pci| {
                    with_drm(pci);
                    open(t, target);
                });
                assert_eq!(result.is_ok(), unused, "{vendor} {target}: {result:?}");
            }
        }
    }

    #[test]
    fn a_node_under_another_name_is_recognised_by_its_device_number() {
        // Every Linux system has /dev/null as character device 1:3.
        let result = check(VENDOR_AMD, |t, pci| {
            write_file(&pci.join("drm/renderD129/dev"), "1:3");
            open(t, "/dev/null");
        });
        assert!(result.unwrap_err().contains("4000000"));
    }

    #[test]
    fn missing_knowledge_is_never_taken_for_unused() {
        // No device nodes known: not bound, or handed to a virtual machine.
        assert!(check(VENDOR_NVIDIA, |_, _| {}).is_err());
        assert!(check(VENDOR_AMD, |_, _| {}).is_err());
        check(VENDOR_NVIDIA, |_, pci| symlink("/x/drivers/nvidia", pci.join("driver")).unwrap())
            .unwrap();
        // Processes hidden from us, or whose descriptors cannot be listed.
        assert!(check(VENDOR_AMD, |t, pci| {
            with_drm(pci);
            fs::remove_dir_all(t.proc.join("4000000")).unwrap();
        })
        .is_err());
        assert!(check(VENDOR_AMD, |t, pci| {
            with_drm(pci);
            write_file(&t.proc.join("50/fd"), "not a directory");
        })
        .is_err());
    }
}
