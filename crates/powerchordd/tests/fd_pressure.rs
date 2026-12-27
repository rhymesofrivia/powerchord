//! Persistent descriptor exhaustion must let the service manager recover the daemon.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn persistent_accept_exhaustion_exits_through_backend_shutdown() {
    let dir = std::env::temp_dir().join(format!("powerchord-fd-pressure-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let endpoint = dir.join("daemon.sock");
    let log_path = dir.join("daemon.log");
    let mut command = Command::new(env!("CARGO_BIN_EXE_powerchordd"));
    command
        .args(["--mock", "--no-dbus", "--socket"])
        .arg(&endpoint)
        .arg("--config")
        .arg(dir.join("config.toml"))
        .env("RUST_LOG", "info")
        .stdout(Stdio::from(std::fs::File::create(&log_path).unwrap()));
    // SAFETY: the callback performs only setrlimit in the forked child.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 18,
                rlim_max: 18,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut daemon = command.spawn().unwrap();
    let start = Instant::now();
    let mut clients = Vec::new();
    let status = loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > Duration::from_secs(12) {
            let _ = daemon.kill();
            let _ = daemon.wait();
            break None;
        }
        if clients.len() < 25 {
            if let Ok(client) = UnixStream::connect(&endpoint) {
                clients.push(client);
            }
        }
        thread::sleep(Duration::from_millis(20));
    };
    let log = std::fs::read_to_string(&log_path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(status.and_then(|status| status.code()), Some(1), "{log}");
    assert!(log.contains("Too many open files"), "{log}");
    assert!(log.contains("backend shut down"), "{log}");
}
