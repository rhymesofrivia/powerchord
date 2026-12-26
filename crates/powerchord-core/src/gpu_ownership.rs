//! Remembers across daemon restarts which GPU power limits are ours to restore.
//!
//! The daemon can be killed, or stop while the GPU sleeps, with a changed limit still in force.
//! A small file in its runtime directory holds the original for the next start. `/run` is emptied
//! on boot, just like the limits themselves.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::Metadata;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::directory::Directory;
use crate::process::effective_uid;

const FILE_NAME: &str = "gpu-power-limits.json";
const TMP_NAME: &str = "gpu-power-limits.json.tmp";
/// Far more than one short record for every GPU a machine can hold.
const MAX_BYTES: u64 = 64 * 1024;

/// Microwatts, like everything in `gpu_power`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LimitRecord {
    /// Limit in force before our first change.
    pub original: u64,
    /// Last value we set. A value in force that is not named here belongs to somebody else.
    pub last_set: u64,
    /// Our value before that. Set until `last_set` was read back, as either may be in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<u64>,
    /// Where firmware was seen to move `last_set` when the range no longer had room for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clamped: Option<u64>,
    /// Tells this board from an identical one in the same slot, if the driver can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
}

/// The file, keyed by GPU identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnershipFile {
    dir: PathBuf,
    /// The only user whose directory and file are believed: the one this process runs as.
    owner: u32,
}

/// Nobody but `owner` can have put it there or changed it.
fn is_private(meta: &Metadata, owner: u32) -> bool {
    meta.uid() == owner && meta.mode() & 0o022 == 0
}

fn absent_is_fine(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl OwnershipFile {
    pub fn new(runtime_dir: &Path) -> Self {
        Self { dir: runtime_dir.to_path_buf(), owner: effective_uid() }
    }

    fn open_dir(&self) -> io::Result<Directory> {
        let dir = Directory::open(&self.dir)?;
        if is_private(&dir.handle().metadata()?, self.owner) {
            Ok(dir)
        } else {
            let why = format!("{} başka kullanıcılara açık", self.dir.display());
            Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
        }
    }

    /// A file that is unreadable, damaged or open to others holds no usable claim.
    pub fn load(&self) -> BTreeMap<String, LimitRecord> {
        self.open_dir().and_then(|dir| self.read(&dir)).unwrap_or_default()
    }

    fn read(&self, dir: &Directory) -> io::Result<BTreeMap<String, LimitRecord>> {
        // O_NONBLOCK: a FIFO must not block the daemon.
        let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY;
        let file = dir.open_file(FILE_NAME.as_ref(), flags, 0)?;
        let meta = file.metadata()?;
        if !meta.is_file() || !is_private(&meta, self.owner) || meta.len() > MAX_BYTES {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut content = Vec::new();
        file.take(MAX_BYTES).read_to_end(&mut content)?;
        Ok(serde_json::from_slice(&content)?)
    }

    /// Replaces or removes the record of one GPU. The file never holds half of an update.
    pub fn update(&self, identity: &str, record: Option<LimitRecord>) -> io::Result<()> {
        let (name, tmp) = (OsStr::new(FILE_NAME), OsStr::new(TMP_NAME));
        let dir = self.open_dir()?;
        let mut records = self.read(&dir).unwrap_or_default();
        match record {
            Some(record) => records.insert(identity.to_string(), record),
            None => records.remove(identity),
        };
        if records.is_empty() {
            return absent_is_fine(dir.remove_file(name));
        }
        // Only a crash of an earlier run can have left one behind.
        absent_is_fine(dir.remove_file(tmp))?;
        let written = (|| {
            let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
            let mut file = dir.open_file(tmp, flags, 0o600)?;
            file.write_all(&serde_json::to_vec(&records)?)?;
            file.sync_all()?;
            dir.rename(tmp, name)
        })();
        if written.is_err() {
            let _ = dir.remove_file(tmp);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempTree;
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const RECORD: LimitRecord =
        LimitRecord { original: 1, last_set: 5, previous: None, clamped: None, board: None };

    #[test]
    fn records_are_kept_per_gpu_and_the_file_goes_with_the_last_one() {
        let t = TempTree::new("ownership");
        let file = OwnershipFile::new(&t.base);
        let path = t.base.join(FILE_NAME);
        let record = |original| LimitRecord { original, ..RECORD };
        file.update("a", Some(record(1))).unwrap();
        file.update("b", Some(record(2))).unwrap();
        file.update("a", Some(record(3))).unwrap();
        assert_eq!(file.load()["a"], record(3));
        file.update("a", None).unwrap();
        assert_eq!(file.load().into_iter().collect::<Vec<_>>(), [("b".to_string(), record(2))]);
        assert_eq!(fs::read_dir(&t.base).unwrap().count(), 3, "sys, proc and one file");
        file.update("b", None).unwrap();
        file.update("b", None).unwrap();
        assert!(!path.exists());

        fs::write(&path, "{\"a\":{\"original\":").unwrap();
        assert!(file.load().is_empty());
        file.update("a", Some(record(1))).unwrap();
        assert_eq!(file.load()["a"], record(1));
    }

    #[test]
    fn only_a_private_regular_file_is_believed() {
        let t = TempTree::new("ownership-trust");
        let file = OwnershipFile::new(&t.base);
        let path = t.base.join(FILE_NAME);
        let elsewhere = t.sys.join("planted.json");
        let record = || Some(RECORD);
        let chmod = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let believed = |case: &str| {
            let believed = !file.load().is_empty();
            // Whatever it was gives way to a proper file.
            let _ = fs::remove_dir(&path);
            file.update("b", record()).unwrap();
            assert!(fs::symlink_metadata(&path).unwrap().is_file(), "{case}");
            assert_eq!(file.load().contains_key("a"), believed, "{case}");
            file.update("a", record()).unwrap();
            believed
        };
        file.update("a", record()).unwrap();
        assert!(believed("own file"));

        fs::rename(&path, &elsewhere).unwrap();
        symlink(&elsewhere, &path).unwrap();
        assert!(!believed("symlink"));
        assert!(elsewhere.exists());

        for mode in [0o620, 0o602] {
            chmod(&path, mode);
            assert!(!believed("writable by others"));
        }

        let mut long = fs::read(&path).unwrap();
        long.resize(1 << 20, b' ');
        fs::write(&path, long).unwrap();
        assert!(!believed("size"));

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(!believed("directory"));

        fs::remove_file(&path).unwrap();
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the name is a valid C string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(!believed("FIFO"));

        // The same file and directory, seen as another user.
        assert!(OwnershipFile { owner: file.owner + 1, ..file.clone() }.load().is_empty());

        chmod(&t.base, 0o777);
        assert!(file.load().is_empty());
        assert!(file.update("a", None).is_err());
        assert!(path.exists());
        chmod(&t.base, 0o755);
        assert!(believed("own directory"));
    }
}
