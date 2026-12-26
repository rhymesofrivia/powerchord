//! Wi-Fi power saving through `iw`, on a thread of its own.
//!
//! The tool talks to the network driver and may take long or hang. The backend is locked while a
//! profile is applied, so waiting there would stop the fan control. Requests are queued instead,
//! only the latest one counts, and the backend picks up the outcome with a later tick.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use crate::control::{control_id, ControlState, ControlStatus, WriteResult};
use crate::display::{CommandRunner, CommandSpec, SystemRunner};
use crate::platform::{finish_write, remember, wireless_interfaces, UNKNOWN_ORIGINAL};

/// Runs `iw` with the given arguments and returns its output, or a failure description.
pub(crate) type IwRunner = Arc<dyn Fn(&[&str]) -> Result<String, String> + Send + Sync>;

/// Runs the real tool. It is killed with everything it started if it does not finish in time.
pub(crate) fn run_iw(args: &[&str]) -> Result<String, String> {
    let output = SystemRunner::default().run(&CommandSpec::new("iw", args.iter().copied()))?;
    if output.success {
        return Ok(output.stdout);
    }
    Err(format!("iw: {}", output.stderr.lines().next().unwrap_or("başarısız")))
}

pub(crate) struct WifiPowerSave {
    sysfs_root: PathBuf,
    iw: IwRunner,
    /// Present once the thread runs, which is when power saving was first switched on.
    requests: Option<Sender<bool>>,
    outcome: (Sender<Vec<ControlState>>, Receiver<Vec<ControlState>>),
    stopped: Arc<AtomicBool>,
}

impl WifiPowerSave {
    pub fn new(sysfs_root: PathBuf, iw: IwRunner) -> Self {
        Self {
            sysfs_root,
            iw,
            requests: None,
            outcome: channel(),
            stopped: Arc::default(),
        }
    }

    /// Asks for power saving to be switched on, or back to what it was before. Never waits.
    pub fn request(&mut self, enabled: bool) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        if self.requests.is_none() {
            if !enabled {
                return; // Never switched on, so there is nothing to put back.
            }
            let (requests, queue) = channel();
            let worker = Worker {
                sysfs_root: self.sysfs_root.clone(),
                iw: Arc::clone(&self.iw),
                stopped: Arc::clone(&self.stopped),
                originals: BTreeMap::new(),
            };
            let results = self.outcome.0.clone();
            let spawned = thread::Builder::new()
                .name("wifi-power-save".to_string())
                .spawn(move || worker.run(&queue, &results));
            if let Err(err) = spawned {
                let state = new_state("").finish(ControlStatus::Failed, Some(err.to_string()));
                let _ = self.outcome.0.send(vec![state]);
                return;
            }
            self.requests = Some(requests);
        }
        if let Some(requests) = &self.requests {
            let _ = requests.send(enabled);
        }
    }

    /// Outcome of the last request that was completed since the previous call.
    pub fn take_outcome(&mut self) -> Option<Vec<ControlState>> {
        self.outcome.1.try_iter().last()
    }

    /// Starts no further command. One that is running already is not waited for.
    pub fn stop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.requests = None;
    }
}

impl Drop for WifiPowerSave {
    fn drop(&mut self) {
        self.stop();
    }
}

fn new_state(iface: &str) -> ControlState {
    ControlState::new(control_id::WIFI_POWER_SAVE, iface, "switch", "iw:power_save")
}

struct Worker {
    sysfs_root: PathBuf,
    iw: IwRunner,
    stopped: Arc<AtomicBool>,
    originals: BTreeMap<String, String>,
}

impl Worker {
    fn run(mut self, queue: &Receiver<bool>, results: &Sender<Vec<ControlState>>) {
        while let Ok(request) = queue.recv() {
            let enabled = queue.try_iter().last().unwrap_or(request);
            let states = wireless_interfaces(&self.sysfs_root)
                .iter()
                .filter_map(|iface| self.toggle(iface, enabled))
                .collect();
            if results.send(states).is_err() {
                return;
            }
        }
    }

    fn iw(&self, args: &[&str]) -> Result<String, String> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err("PowerChord kapanıyor".to_string());
        }
        (self.iw)(args)
    }

    fn read(&self, iface: &str) -> Result<String, String> {
        let out = self.iw(&["dev", iface, "get", "power_save"])?;
        Ok(out.rsplit(':').next().unwrap_or_default().trim().to_string())
    }

    fn toggle(&mut self, iface: &str, enabled: bool) -> Option<ControlState> {
        let value = if enabled {
            "on".to_string()
        } else {
            self.originals.get(iface)?.clone()
        };
        let mut state = new_state(iface);
        state.requested = Some(value.as_str().into());
        state.selected = state.requested.clone();
        let current = match self.read(iface) {
            Ok(current) => current,
            Err(err) => return Some(state.finish(ControlStatus::Unsupported, Some(err))),
        };
        if !["on", "off"].contains(&current.as_str()) {
            let why = UNKNOWN_ORIGINAL.to_string();
            return Some(state.finish(ControlStatus::Unsupported, Some(why)));
        }
        let mut now = Some(current.clone());
        let result = if current == value {
            WriteResult::Confirmed
        } else {
            let written = self.iw(&["dev", iface, "set", "power_save", &value]);
            now = self.read(iface).ok();
            match written {
                Err(err) => WriteResult::Failed(err),
                Ok(_) if now.as_ref() == Some(&value) => WriteResult::Confirmed,
                Ok(_) => now.clone().map_or(WriteResult::Unverified, WriteResult::Mismatch),
            }
        };
        remember(
            &mut self.originals,
            iface.to_string(),
            enabled,
            Some(current),
            now.as_ref(),
            &result,
        );
        state.observed = now.map(Into::into);
        Some(finish_write(state, result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempTree;
    use std::fs;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Fake tool with one interface. Every call is announced and then waits to be let through.
    struct Iw {
        wifi: WifiPowerSave,
        calls: Receiver<String>,
        proceed: Sender<()>,
        _tree: TempTree,
    }

    impl Iw {
        fn new(label: &str) -> Self {
            let tree = TempTree::new(label);
            fs::create_dir_all(tree.sys.join("class/net/wlan0/wireless")).unwrap();
            let (announce, calls) = channel();
            let (proceed, gate) = channel::<()>();
            let state = Mutex::new((announce, gate, "off".to_string()));
            let run = move |args: &[&str]| {
                let mut state = state.lock().unwrap();
                state.0.send(args[2..].join(" ")).unwrap();
                state.1.recv().map_err(|_| "test ended".to_string())?;
                if args[2] == "set" {
                    state.2 = args[4].to_string();
                    return Ok(String::new());
                }
                Ok(format!("Power save: {}\n", state.2))
            };
            let wifi = WifiPowerSave::new(tree.sys.clone(), Arc::new(run));
            Self { wifi, calls, proceed, _tree: tree }
        }

        fn next_call(&self) -> Option<String> {
            self.calls.recv_timeout(Duration::from_secs(10)).ok()
        }

        /// Lets `count` calls through and returns them.
        fn run(&self, count: usize) -> Vec<String> {
            let step = |_| {
                self.proceed.send(()).unwrap();
                self.next_call().unwrap()
            };
            (0..count).map(step).collect()
        }

        fn outcome(&self) -> ControlState {
            let mut states = self.wifi.outcome.1.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(states.len(), 1);
            states.remove(0)
        }
    }

    #[test]
    fn the_original_setting_is_restored_and_nothing_runs_without_a_change() {
        let mut iw = Iw::new("wifi-restore");
        iw.wifi.request(false);
        assert!(iw.wifi.requests.is_none(), "nothing to restore, so not even a look");
        iw.wifi.request(true);
        assert_eq!(iw.run(3), ["get power_save", "set power_save on", "get power_save"]);
        let state = iw.outcome();
        assert_eq!((state.status, state.device.as_str()), (ControlStatus::Applied, "wlan0"));

        iw.wifi.request(false);
        assert_eq!(iw.run(3), ["get power_save", "set power_save off", "get power_save"]);
        assert_eq!(iw.outcome().observed, Some("off".into()));
        iw.wifi.request(false);
        let nothing = iw.wifi.outcome.1.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(nothing.is_empty());
        assert!(iw.calls.try_recv().is_err(), "restored already");
    }

    #[test]
    fn requests_made_meanwhile_are_reduced_to_the_last_one() {
        let mut iw = Iw::new("wifi-latest");
        iw.wifi.request(true);
        assert_eq!(iw.next_call().as_deref(), Some("get power_save"));
        for enabled in [false, true, false] {
            iw.wifi.request(enabled);
        }
        for _ in 0..3 {
            iw.proceed.send(()).unwrap();
        }
        assert_eq!(iw.outcome().observed, Some("on".into()));
        for _ in 0..3 {
            iw.proceed.send(()).unwrap();
        }
        assert_eq!(iw.outcome().observed, Some("off".into()));
        drop(iw.wifi);
        let calls: Vec<String> = iw.calls.iter().collect();
        assert_eq!(calls.iter().filter(|c| c.starts_with("set")).count(), 2, "{calls:?}");
    }

    #[test]
    fn nothing_is_changed_after_a_stop() {
        let mut iw = Iw::new("wifi-stop");
        iw.wifi.request(true);
        assert_eq!(iw.next_call().as_deref(), Some("get power_save"));
        iw.wifi.stop();
        iw.wifi.request(true);
        iw.proceed.send(()).unwrap();
        assert_ne!(iw.outcome().status, ControlStatus::Applied);
        drop(iw.wifi);
        assert_eq!(iw.calls.iter().next(), None, "the write was not started");
    }
}
