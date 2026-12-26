//! A message bus that never answers must not keep the daemon from serving or stopping.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use powerchord_ipc::{send_request, IpcRequest, IpcResponse};

#[test]
fn requests_and_signals_do_not_wait_for_the_bus() {
    let dir = std::env::temp_dir().join(format!("powerchord-stalled-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Connecting works, but nobody ever reads or answers.
    let _bus = UnixListener::bind(dir.join("bus")).unwrap();
    let socket = dir.join("powerchord.sock");
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_powerchordd"))
        .args(["--mock", "--dbus-session", "--socket"])
        .arg(&socket)
        .arg("--config")
        .arg(dir.join("config.toml"))
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.join("bus").display()))
        .env("RUST_LOG", "info")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(daemon.stdout.take().unwrap()).lines();
    let started = log.any(|line| line.unwrap().contains("powerchordd started"));

    let answer = send_request(&socket, &IpcRequest::GetSnapshot);
    // SAFETY: the child has not been waited for, so the PID is still its own.
    unsafe { libc::kill(daemon.id() as libc::pid_t, libc::SIGTERM) };
    let (sender, stopped) = mpsc::channel();
    let pid = daemon.id() as libc::pid_t;
    let waiter = thread::spawn(move || {
        // Reads the log to its end, so that the daemon can write it.
        let restored = log.map_while(Result::ok).any(|line| line.contains("backend shut down"));
        let _ = sender.send((restored, daemon.wait().unwrap()));
    });
    let stopped = stopped.recv_timeout(Duration::from_secs(10));
    if stopped.is_err() {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    waiter.join().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(started);
    assert!(matches!(answer, Ok(IpcResponse::Ok { .. })), "{answer:?}");
    let (restored, status) = stopped.expect("did not stop");
    assert!(restored && status.success(), "{status}");
}
