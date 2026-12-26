//! Safe termination of a process that was listed earlier.
//!
//! A PID alone is not an identity: it can be reused between the moment a process is shown to the
//! user and the moment the user asks to close it.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use crate::control::read_trimmed;

/// Start time (clock ticks since boot) and name of a process at the time it was listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub name: String,
    pub start_ticks: u64,
}

impl ProcessIdentity {
    pub fn read(proc_root: &Path, pid: u32) -> Option<Self> {
        let dir = proc_root.join(pid.to_string());
        let stat = fs::read_to_string(dir.join("stat")).ok()?;
        // The name may contain spaces and parentheses; fields are counted after the last one.
        let start_ticks = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
        Some(Self {
            name: read_trimmed(&dir.join("comm"))?,
            start_ticks,
        })
    }
}

#[derive(Debug)]
pub(crate) enum TerminateError {
    /// The listed process has exited, or its PID now belongs to another one.
    Gone,
    Io(io::Error),
}

/// Sends SIGTERM only if `pid` still is the expected process.
pub(crate) fn terminate_verified(
    proc_root: &Path,
    pid: u32,
    expected: &ProcessIdentity,
) -> Result<(), TerminateError> {
    let is_same = || ProcessIdentity::read(proc_root, pid).as_ref() == Some(expected);
    let raw = libc::pid_t::try_from(pid).ok().filter(|p| *p > 1).ok_or(TerminateError::Gone)?;
    if !is_same() {
        return Err(TerminateError::Gone);
    }

    // SAFETY: plain syscall without pointers.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw, 0) };
    let rc = if fd >= 0 {
        // SAFETY: the kernel just returned this descriptor and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        // The descriptor pins one process. If the identity still matches now, it is that one.
        if !is_same() {
            return Err(TerminateError::Gone);
        }
        // SAFETY: valid descriptor, null siginfo as documented for pidfd_send_signal(2).
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        }
    } else {
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ESRCH) => return Err(TerminateError::Gone),
            // Kernel or sandbox without pidfd: the check above is the best available.
            // SAFETY: plain syscall without pointers.
            Some(libc::ENOSYS | libc::EPERM) => unsafe { libc::kill(raw, libc::SIGTERM).into() },
            _ => return Err(TerminateError::Io(err)),
        }
    };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    Err(match err.raw_os_error() {
        Some(libc::ESRCH) => TerminateError::Gone,
        _ => TerminateError::Io(err),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{write_file, TempTree};
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    #[test]
    fn start_time_is_parsed_after_a_hostile_name() {
        let t = TempTree::new("proc-stat");
        let fields: Vec<String> = (4..=30).map(|n| n.to_string()).collect();
        write_file(&t.proc.join("77/stat"), &format!("77 (a) S 1 (b) S {}", fields.join(" ")));
        write_file(&t.proc.join("77/comm"), "a) S 1 (b\n");
        let id = ProcessIdentity::read(&t.proc, 77).unwrap();
        assert_eq!(id.start_ticks, 22);
        assert_eq!(id.name, "a) S 1 (b");
    }

    #[test]
    fn reused_pid_is_not_signalled_and_the_right_process_is() {
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let proc_root = Path::new("/proc");
        // `comm` changes at exec; wait for it instead of racing the child.
        let expected = loop {
            let id = ProcessIdentity::read(proc_root, child.id()).unwrap();
            if id.name == "sleep" {
                break id;
            }
            std::thread::yield_now();
        };

        for stale in [
            ProcessIdentity { start_ticks: expected.start_ticks - 1, ..expected.clone() },
            ProcessIdentity { name: "game".into(), ..expected.clone() },
        ] {
            let result = terminate_verified(proc_root, child.id(), &stale);
            assert!(matches!(result, Err(TerminateError::Gone)));
            assert!(child.try_wait().unwrap().is_none(), "must still be running");
        }

        terminate_verified(proc_root, child.id(), &expected).unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    }
}
