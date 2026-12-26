//! Returns the fans to the firmware when nobody looks after a manual speed any more.
//!
//! The fan policy runs in the same loop as GPU driver calls, and such a call can block for minutes.
//! A speed chosen for a cool CPU would then stay in force however hot it gets. So a manual speed is
//! only good for [`LEASE`]: every evaluation of the policy renews it, and a thread that calls no GPU
//! driver hands the fans over when that does not happen.
//!
//! The policy decides and writes while it holds the lock of the lease, and so does the thread. A
//! late tick therefore either finds out about the handover before it writes, or was not late.
//!
//! Time does not pass for the lease during system suspend. The policy looks after that itself.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::cooling::{hand_over_fans, HandOver};

/// Several missed ticks, but short against the time in which a laptop heats up.
const LEASE: Duration = Duration::from_secs(4);
/// Pause between attempts to hand the fans over.
const RETRY: Duration = Duration::from_secs(1);

pub(super) struct FanGuard {
    shared: Arc<Shared>,
    sysfs_root: PathBuf,
    running: bool,
    pub(super) lease: Duration,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// When the speed in force has to be given up. `None` if it is safe to leave alone.
    expires: Option<Instant>,
    handed_over: bool,
    closed: bool,
}

impl Shared {
    /// A panic in the policy is a reason to go on, not to stop.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The policy writes speeds only while it holds this, and the thread writes nothing meanwhile.
pub(super) struct Watch<'a> {
    state: MutexGuard<'a, State>,
    guard: &'a FanGuard,
}

impl Watch<'_> {
    /// Whether the fans were handed over since the last call.
    pub(super) fn take_handover(&mut self) -> bool {
        std::mem::take(&mut self.state.handed_over)
    }

    /// Ends an evaluation. `perishable` tells whether what is in force depends on its inputs.
    pub(super) fn finish(mut self, perishable: bool) {
        let expires = perishable.then(|| Instant::now() + self.guard.lease);
        // Otherwise the thread looks again by itself when the previous lease ends.
        let is_earlier = expires.is_some_and(|at| self.state.expires.is_none_or(|old| at < old));
        self.state.expires = expires;
        if is_earlier {
            self.guard.shared.changed.notify_one();
        }
    }
}

impl FanGuard {
    pub(super) fn new(sysfs_root: &Path) -> Self {
        Self {
            shared: Arc::default(),
            sysfs_root: sysfs_root.to_path_buf(),
            running: false,
            lease: LEASE,
        }
    }

    /// Starts the thread unless it runs already. Without it no manual speed may be set.
    pub(super) fn start(&mut self) -> bool {
        if !self.running {
            let (shared, sysfs_root) = (self.shared.clone(), self.sysfs_root.clone());
            let thread = std::thread::Builder::new().name("fan-guard".to_string());
            self.running = thread.spawn(move || run(&shared, &sysfs_root)).is_ok();
        }
        self.running
    }

    pub(super) fn watch(&self) -> Watch<'_> {
        Watch { state: self.shared.lock(), guard: self }
    }
}

#[cfg(test)]
impl FanGuard {
    pub(super) fn is_idle(&self) -> bool {
        self.shared.lock().expires.is_none()
    }
    pub(super) fn is_running(&self) -> bool {
        self.running
    }
    pub(super) fn users(&self) -> std::sync::Weak<impl Sized> {
        Arc::downgrade(&self.shared)
    }
}

impl Drop for FanGuard {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_one();
    }
}

fn run(shared: &Shared, sysfs_root: &Path) {
    let mut state = shared.lock();
    while !state.closed {
        let left = state.expires.map(|at| at.saturating_duration_since(Instant::now()));
        state = match left {
            None => shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(left) if !left.is_zero() => {
                let waited = shared.changed.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
            Some(_) => {
                let result = hand_over_fans(sysfs_root);
                state.handed_over = true;
                state.expires = result.is_err().then(|| Instant::now() + RETRY);
                match result {
                    Ok(HandOver::Firmware) => {
                        eprintln!("fan policy is stuck, fans returned to firmware control");
                    }
                    Ok(HandOver::FullSpeed) => {}
                    Err(err) => eprintln!("fan policy is stuck, fans not returned: {err}"),
                }
                state
            }
        };
    }
}
