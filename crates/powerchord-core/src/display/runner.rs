//! Injectable, time-bounded execution of external tools.

use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// How long pipes may stay open after the tool exited, in case a helper inherited them.
const HELPER_GRACE: Duration = Duration::from_millis(100);

/// A tool invocation. Never passed through a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: &'static str,
    pub args: Vec<String>,
}

impl CommandSpec {
    pub fn new<S: Into<String>>(
        program: &'static str,
        args: impl IntoIterator<Item = S>,
    ) -> Self {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    pub fn command_line(&self) -> String {
        let mut line = self.program.to_string();
        for arg in &self.args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner {
    fn run(&self, command: &CommandSpec) -> Result<CommandOutput, String>;

    /// Waits between read-back attempts; compositors apply modes asynchronously.
    fn pause(&self, duration: Duration);

    /// Is the laptop lid known to be closed? A closed lid turns the panel off on purpose.
    fn lid_closed(&self) -> bool {
        false
    }
}

/// Runs real processes with a timeout.
pub struct SystemRunner {
    timeout: Duration,
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            timeout: COMMAND_TIMEOUT,
        }
    }
}

impl SystemRunner {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

/// Read end of a child's pipe that never blocks. Closed at end of file.
struct Pipe {
    source: Option<std::fs::File>,
    data: Vec<u8>,
}

impl Pipe {
    fn new(fd: impl Into<OwnedFd>) -> std::io::Result<Self> {
        let source = std::fs::File::from(fd.into());
        // SAFETY: fcntl on a descriptor owned by `source`.
        let result = unsafe {
            let flags = libc::fcntl(source.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(source.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
        };
        if result < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            source: Some(source),
            data: Vec::new(),
        })
    }

    /// Takes what is available. `Err` when the output limit is exceeded.
    fn drain(&mut self) -> Result<(), ()> {
        let mut chunk = [0; 16 * 1024];
        while let Some(source) = &mut self.source {
            match source.read(&mut chunk) {
                Ok(0) => self.source = None,
                Ok(count) if self.data.len() + count > MAX_OUTPUT_BYTES => return Err(()),
                Ok(count) => self.data.extend_from_slice(&chunk[..count]),
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(_) => self.source = None,
            }
        }
        Ok(())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.data).into_owned()
    }
}

/// Sleeps until one of the open pipes is readable, at most `limit`.
fn wait_readable(pipes: [&Pipe; 2], limit: Duration) {
    let mut fds: Vec<libc::pollfd> = pipes
        .iter()
        .filter_map(|pipe| pipe.source.as_ref())
        .map(|source| libc::pollfd {
            fd: source.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let millis = limit.as_millis().clamp(1, 1000) as libc::c_int;
    // SAFETY: `fds` is a valid array of the given length for the whole call.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
}

/// Has the child exited? It is left unreaped, so its process group id stays reserved.
fn has_exited(child: &Child) -> bool {
    // SAFETY: a zeroed siginfo_t is valid, and waitid only writes to it.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, child.id(), &mut info, flags) == 0 && info.si_pid() != 0
    }
}

/// Collects output until the child is done. The error is the reason for giving up.
fn supervise(
    child: &Child,
    stdout: &mut Pipe,
    stderr: &mut Pipe,
    deadline: Instant,
) -> Result<(), &'static str> {
    let mut exited_at = None;
    loop {
        if exited_at.is_none() && has_exited(child) {
            exited_at = Some(Instant::now());
        }
        // After the exit check, so that everything the tool wrote is included.
        if stdout.drain().and(stderr.drain()).is_err() {
            return Err("çok uzun çıktı üretti");
        }
        let closed = stdout.source.is_none() && stderr.source.is_none();
        if exited_at.is_some_and(|at| closed || at.elapsed() >= HELPER_GRACE) {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() && exited_at.is_none() {
            return Err("zaman aşımına uğradı");
        }
        wait_readable([stdout, stderr], left.min(Duration::from_millis(10)));
    }
}

impl CommandRunner for SystemRunner {
    fn run(&self, command: &CommandSpec) -> Result<CommandOutput, String> {
        let program = command.program;
        // Qt requires UTF-8. Keep locale-independent numbers for all display tools.
        let locale = if program == "kscreen-doctor" {
            "C.UTF-8"
        } else {
            "C"
        };
        let mut child = Command::new(program)
            .args(&command.args)
            .env("LC_ALL", locale)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Own process group, so that helpers started by the tool can be ended with it.
            .process_group(0)
            .spawn()
            .map_err(|err| match err.kind() {
                ErrorKind::NotFound => format!("{program} bulunamadı"),
                _ => format!("{program} çalıştırılamadı: {err}"),
            })?;
        let pipes = (child.stdout.take(), child.stderr.take());
        let result = match pipes {
            (Some(stdout), Some(stderr)) => Pipe::new(stdout)
                .and_then(|stdout| Ok((stdout, Pipe::new(stderr)?)))
                .map_err(|_| "çıktısı okunamadı")
                .and_then(|(mut stdout, mut stderr)| {
                    let deadline = Instant::now() + self.timeout;
                    supervise(&child, &mut stdout, &mut stderr, deadline)?;
                    Ok((stdout.text(), stderr.text()))
                }),
            _ => Err("çıktısı okunamadı"),
        };
        // SAFETY: plain syscall. The child is not reaped before `wait` below, so its id, which
        // is also the group id, cannot have been reused.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let status = child
            .wait()
            .map_err(|err| format!("{program} beklenemedi: {err}"))?;
        let (stdout, stderr) = result.map_err(|reason| format!("{program} {reason}"))?;
        Ok(CommandOutput {
            success: status.success(),
            stdout,
            stderr,
        })
    }

    fn pause(&self, duration: Duration) {
        thread::sleep(duration);
    }

    fn lid_closed(&self) -> bool {
        std::fs::read_dir("/proc/acpi/button/lid")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|lid| std::fs::read_to_string(lid.path().join("state")).ok())
            .any(|state| state.contains("closed"))
    }
}
