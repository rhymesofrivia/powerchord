//! Safe termination of a process that was listed earlier.
//!
//! A PID alone is not an identity: it can be reused between the moment a process is shown to the
//! user and the moment the user asks to close it.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use crate::backend::CoreError;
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

/// The user this process acts as. Asks the kernel, because `/proc` may be missing or hidden.
pub fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[derive(Debug)]
pub(crate) enum TerminateError {
    /// The listed process has exited, or its PID now belongs to another one.
    Gone,
    NotOwner,
    /// The kernel or a sandbox offers no process descriptors.
    NoPidfd(io::Error),
    Io(io::Error),
}

/// True only when the real, effective, saved and filesystem UIDs of `pid` all equal `uid`.
///
/// `/proc/<pid>` directory ownership is not enough: setuid programs started by a user run with
/// other privileges. Anything unreadable or malformed counts as not owned.
pub fn runs_entirely_as(proc_root: &Path, pid: u32, uid: u32) -> bool {
    let Ok(status) = fs::read_to_string(proc_root.join(pid.to_string()).join("status")) else {
        return false;
    };
    let Some(uids) = status.lines().find_map(|line| line.strip_prefix("Uid:")) else {
        return false;
    };
    let uids: Vec<_> = uids.split_whitespace().map(str::parse::<u32>).collect();
    uids.len() == 4 && uids.iter().all(|value| *value == Ok(uid))
}

pub(crate) fn not_owned(pid: u32) -> CoreError {
    CoreError::InvalidParameter(format!(
        "PID {pid} size ait değil; yalnızca kendi süreçlerinizi sonlandırabilirsiniz"
    ))
}

fn open_pidfd(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: plain syscall without pointers.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel just returned this descriptor and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Sends SIGTERM only if `pid` still is the expected process and, with an `owner`, runs entirely as
/// that user.
///
/// Without a process descriptor nothing is sent: a signal to a bare PID could reach a process that
/// got the number after the last check.
pub(crate) fn terminate_verified(
    proc_root: &Path,
    pid: u32,
    expected: &ProcessIdentity,
    owner: Option<u32>,
) -> Result<(), TerminateError> {
    terminate_with(open_pidfd, proc_root, pid, expected, owner)
}

fn terminate_with(
    open_pidfd: impl Fn(libc::pid_t) -> io::Result<OwnedFd>,
    proc_root: &Path,
    pid: u32,
    expected: &ProcessIdentity,
    owner: Option<u32>,
) -> Result<(), TerminateError> {
    let check = || {
        // Ownership first: an identity that still matches afterwards covers both answers.
        let owned = owner.is_none_or(|uid| runs_entirely_as(proc_root, pid, uid));
        if ProcessIdentity::read(proc_root, pid).as_ref() != Some(expected) {
            Err(TerminateError::Gone)
        } else if !owned {
            Err(TerminateError::NotOwner)
        } else {
            Ok(())
        }
    };
    let raw = libc::pid_t::try_from(pid).ok().filter(|p| *p > 1).ok_or(TerminateError::Gone)?;
    check()?;

    let fd = open_pidfd(raw).map_err(|err| match err.raw_os_error() {
        Some(libc::ESRCH) => TerminateError::Gone,
        Some(libc::ENOSYS | libc::EPERM) => TerminateError::NoPidfd(err),
        _ => TerminateError::Io(err),
    })?;
    // The descriptor pins one process. If the identity still matches now, it is that one.
    check()?;
    // SAFETY: valid descriptor, null siginfo as documented for pidfd_send_signal(2).
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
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
            let result = terminate_verified(proc_root, child.id(), &stale, None);
            assert!(matches!(result, Err(TerminateError::Gone)));
            assert!(child.try_wait().unwrap().is_none(), "must still be running");
        }

        let uid = effective_uid();
        let result = terminate_verified(proc_root, child.id(), &expected, Some(uid + 1));
        assert!(matches!(result, Err(TerminateError::NotOwner)));
        assert!(child.try_wait().unwrap().is_none(), "must still be running");

        // An old kernel (ENOSYS) or a sandbox (EPERM): refuse instead of signalling the number.
        for errno in [libc::ENOSYS, libc::EPERM] {
            let unavailable = |_| Err(io::Error::from_raw_os_error(errno));
            for owner in [None, Some(uid)] {
                let result = terminate_with(unavailable, proc_root, child.id(), &expected, owner);
                assert!(matches!(result, Err(TerminateError::NoPidfd(_))), "{result:?}");
                assert!(child.try_wait().unwrap().is_none(), "must still be running");
            }
        }

        terminate_verified(proc_root, child.id(), &expected, Some(uid)).unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn every_uid_must_match() {
        let root = std::env::temp_dir().join(format!("powerchord-owner-{}", std::process::id()));
        for (pid, status) in [
            ("10", "Name:\tapp\nUid:\t1000\t1000\t1000\t1000\nGid:\t0\t0\t0\t0\n"),
            ("11", "Name:\tsu\nUid:\t1000\t0\t0\t0\n"),
            ("12", "Name:\tbroken\nUid:\t1000\n"),
            ("13", "Name:\tUid: 1000\n"),
        ] {
            fs::create_dir_all(root.join(pid)).unwrap();
            fs::write(root.join(pid).join("status"), status).unwrap();
        }
        assert!(runs_entirely_as(&root, 10, 1000));
        assert!(!runs_entirely_as(&root, 10, 1001));
        for pid in [11, 12, 13, 14] {
            assert!(!runs_entirely_as(&root, pid, 1000), "pid {pid}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn recognises_the_current_process() {
        let uid = effective_uid();
        assert!(runs_entirely_as(Path::new("/proc"), std::process::id(), uid));
        assert!(!runs_entirely_as(Path::new("/proc"), std::process::id(), uid + 1));
    }
}
