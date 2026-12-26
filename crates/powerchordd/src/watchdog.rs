//! The control loop, and the sign of life it gives to systemd.
//!
//! A tick that never ends leaves the fans at their last speed. The unit's `WatchdogSec=` then has
//! systemd kill the daemon, and its `ExecStopPost=` returns the fans to the firmware. This is the
//! part of sd_notify(3) that is needed for that: one datagram after every completed tick.

use std::ffi::OsStr;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use crate::server::Daemon;

pub struct Watchdog {
    socket: UnixDatagram,
    manager: SocketAddr,
    failing: bool,
}

impl Watchdog {
    /// `None` when no service manager is waiting for messages.
    pub fn from_env() -> Option<Self> {
        let address = std::env::var_os("NOTIFY_SOCKET").filter(|address| !address.is_empty())?;
        Self::new(&address)
            .map_err(|err| warn!(?address, "service manager cannot be notified: {err}"))
            .ok()
    }

    /// `address` is a path, or a name in the abstract namespace if it starts with `@`.
    fn new(address: &OsStr) -> io::Result<Self> {
        let manager = match address.as_bytes() {
            [b'@', name @ ..] => SocketAddr::from_abstract_name(name)?,
            [b'/', ..] => SocketAddr::from_pathname(address)?,
            _ => return Err(io::Error::from(io::ErrorKind::Unsupported)),
        };
        let socket = UnixDatagram::unbound()?;
        // A busy service manager must not hold up the control loop.
        socket.set_nonblocking(true)?;
        Ok(Self { socket, manager, failing: false })
    }

    fn ping(&mut self) {
        let result = self.socket.send_to_addr(b"WATCHDOG=1", &self.manager);
        if let (Err(err), false) = (&result, self.failing) {
            warn!("service manager could not be notified: {err}");
        }
        self.failing = result.is_err();
    }
}

/// Ticks once a second, forever.
pub async fn control_loop(daemon: Arc<Daemon>, mut watchdog: Option<Watchdog>) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;
        daemon.tick().await;
        if let Some(watchdog) = &mut watchdog {
            watchdog.ping();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::FakeSessions;
    use crate::auth::Authorizer;
    use crate::server::Limits;
    use powerchord_core::MockNitro16Backend;
    use tokio::time::timeout;

    /// Receiving end like systemd's, under a name that is unique to `label`.
    fn manager(label: &str) -> (String, tokio::net::UnixDatagram) {
        let name = format!("powerchord-{label}-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(&name).unwrap();
        let socket = UnixDatagram::bind_addr(&address).unwrap();
        socket.set_nonblocking(true).unwrap();
        (format!("@{name}"), tokio::net::UnixDatagram::from_std(socket).unwrap())
    }

    fn daemon() -> Arc<Daemon> {
        let auth = Authorizer::new(0, Box::new(FakeSessions::default()));
        Daemon::new(Box::new(MockNitro16Backend::in_memory()), auth, Limits::default())
    }

    #[tokio::test]
    async fn only_completed_ticks_are_reported() {
        let (address, manager) = manager("ticks");
        let daemon = daemon();
        let stuck = daemon.backend.lock().await;
        let watchdog = Some(Watchdog::new(OsStr::new(&address)).unwrap());
        let control = tokio::spawn(control_loop(Arc::clone(&daemon), watchdog));
        let mut message = [0; 32];
        // The first tick is due at once, but cannot complete.
        let early = timeout(Duration::from_millis(50), manager.recv(&mut message)).await;
        assert!(early.is_err());
        drop(stuck);
        let length = manager.recv(&mut message).await.unwrap();
        assert_eq!(&message[..length], b"WATCHDOG=1");
        assert_eq!(daemon.backend.lock().await.snapshot().tick_count, 1);
        control.abort();
    }

    #[tokio::test]
    async fn the_control_loop_survives_without_a_listening_service_manager() {
        for watchdog in [None, Some("@powerchord-nobody"), Some("/nonexistent/notify")] {
            let watchdog = watchdog.map(|a| Watchdog::new(OsStr::new(a)).unwrap());
            let daemon = daemon();
            let control = tokio::spawn(control_loop(Arc::clone(&daemon), watchdog));
            while daemon.backend.lock().await.snapshot().tick_count == 0 {
                tokio::task::yield_now().await;
            }
            tokio::task::yield_now().await;
            assert!(!control.is_finished());
            control.abort();
        }
        assert!(Watchdog::new(OsStr::new("vsock:2:1234")).is_err());
    }
}
