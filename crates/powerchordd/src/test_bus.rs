//! Private `dbus-daemon` for tests. Never touches the real system or session bus.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

pub struct TestBus {
    daemon: Child,
    address: String,
}

impl TestBus {
    pub fn start() -> Self {
        const DAEMON: &str = "exec dbus-daemon --session --nofork --print-address";
        let uid = unsafe { libc::getuid() };
        let mut command = if unsafe { libc::getpwuid(uid) }.is_null() {
            // dbus-daemon insists on an account for its own UID, which bare containers lack.
            // Give it one in a private mount namespace.
            let account = format!(
                "f=$(mktemp) && echo 'test:x:{uid}:{uid}::/:/bin/sh' >$f && \
                 mount --bind $f /etc/passwd && rm -f $f; {DAEMON}"
            );
            let mut command = Command::new("unshare");
            command
                .args(["--user", "--map-current-user", "--keep-caps", "--mount"])
                .args(["sh", "-c", account.as_str()]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", DAEMON]);
            command
        };
        let mut daemon = command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("tests need dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        assert!(!address.trim().is_empty(), "dbus-daemon did not start");
        Self {
            daemon,
            address: address.trim().to_string(),
        }
    }

    pub fn address(&self) -> String {
        self.address.clone()
    }

    pub async fn connect(&self) -> zbus::Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    pub fn stop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        self.stop();
    }
}
