//! File operations relative to one opened directory.
//!
//! Resolving a path again for every step lets whoever controls a parent directory redirect a later
//! step. An opened directory always stays the same one.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Names passed to its methods are single path components.
pub(crate) struct Directory(File);

fn c_name(name: &OsStr) -> io::Result<CString> {
    debug_assert!(!name.as_bytes().contains(&b'/'));
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file name contains NUL"))
}

fn check(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut options = File::options();
        options.read(true).custom_flags(libc::O_DIRECTORY).open(path).map(Self)
    }

    /// The directory itself, for its metadata and `sync_all`.
    pub fn handle(&self) -> &File {
        &self.0
    }

    /// Opens an entry with `openat(2)` flags. Never follows a symlink.
    pub fn open_file(&self, name: &OsStr, flags: libc::c_int, mode: u32) -> io::Result<File> {
        let name = c_name(name)?;
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the descriptor and the NUL-terminated name are valid during the call.
        let fd = check(unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags, mode) })?;
        // SAFETY: the kernel just returned this descriptor and nothing else owns it.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// Creates a second name for a file. Never overwrites.
    pub fn hard_link(&self, existing: &OsStr, new: &OsStr) -> io::Result<()> {
        let (existing, new) = (c_name(existing)?, c_name(new)?);
        let fd = self.0.as_raw_fd();
        // SAFETY: as in `open_file`.
        check(unsafe { libc::linkat(fd, existing.as_ptr(), fd, new.as_ptr(), 0) }).map(drop)
    }

    pub fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let (from, to) = (c_name(from)?, c_name(to)?);
        let fd = self.0.as_raw_fd();
        // SAFETY: as in `open_file`.
        check(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) }).map(drop)
    }

    pub fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        let name = c_name(name)?;
        // SAFETY: as in `open_file`.
        check(unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) }).map(drop)
    }
}
