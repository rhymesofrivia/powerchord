//! Power, GPU, battery and platform control paths of `LinuxStandardBackend`.
//!
//! Every entry point (CLI, IPC, D-Bus profile switches, automation, revalidation) ends up in the
//! same functions, so they share one set of validation and readback rules.

use std::sync::Arc;

use super::*;
use crate::acer::unsupported;
use crate::battery::{
    read_battery_summary, BatterySummary, ChargeLimitInfo, ChargeLimitKind,
};
use crate::control::{
    control_id, sysfs_write, write_verified, ControlRange, ControlReport, ControlState,
    ControlStatus, ControlValue, WriteResult,
};
use crate::cpu::{self, CpuPowerMonitor};
use crate::gpu::{
    enumerate_gpus, pci_dir, pci_identity, read_connectors, topology_fingerprint, GpuDevice, VENDOR_AMD,
    VENDOR_NVIDIA,
};
use crate::gpu_ownership::OwnershipFile;
use crate::gpu_power::{
    GpuPowerController, GpuPowerRequest, HwmonPort, NvmlPort, PowerLimitError, PowerLimitPort,
    Release,
};
use crate::gpu_usage::ensure_unused;
use crate::platform::{self, finish_write, validate_brightness, DeepPowerSave};
use crate::process::{not_owned, terminate_verified, ProcessIdentity, TerminateError};
use crate::wifi::{run_iw, WifiPowerSave};
use gpu_access::{restore_problem, FormerGpu, PortError};
use gpu_poll::GpuPoll;

mod gpu_access;
mod gpu_poll;

/// State owned by the power paths, kept apart from sensors, fans and displays.
pub(super) struct PowerRuntime {
    gpus: Vec<GpuDevice>,
    /// The GPU behind the legacy single-dGPU fields. Kept while it is removed from the bus on
    /// our own request, so it can be brought back.
    selected: Option<GpuDevice>,
    /// The GPU that the laptop's own GPU fan cools, if that is certain. Not always the selected one.
    fan_gpu: Option<GpuDevice>,
    gpu_power: GpuPowerController,
    /// Not selected any more, or left behind by an earlier run, with a limit of ours in force.
    former_gpus: Vec<FormerGpu>,
    ownership: Option<OwnershipFile>,
    /// What the shutdown could not restore.
    shutdown_notes: Vec<String>,
    gpu_clock_cap_applied: Option<u32>,
    gpu_clock_cap_chord: Option<ChordId>,
    gpu_clock_step_ticks: u8,
    gpu_max_clock_mhz: Option<u32>,
    gpu_clock_state: Option<ControlState>,
    gpu_poll: GpuPoll,
    /// The same for the sensors of the other GPUs, by PCI address.
    other_polls: BTreeMap<String, GpuPoll>,
    cpu_power: CpuPowerMonitor,
    battery: BatterySummary,
    /// Cached: some vendor drivers log every read of this attribute.
    charge_limit: Option<ChargeLimitInfo>,
    states: Vec<ControlState>,
    deep_power_save: DeepPowerSave,
    process_ids: BTreeMap<u32, ProcessIdentity>,
    topology: Vec<String>,
    last_ac: Option<bool>,
    pub(super) wifi: Option<WifiPowerSave>,
}

impl PowerRuntime {
    pub(super) fn new(
        sysfs_root: &Path,
        gpus: Vec<GpuDevice>,
        runtime_dir: Option<&Path>,
    ) -> Self {
        let ownership = runtime_dir.map(OwnershipFile::new);
        let mut runtime = Self {
            selected: None,
            fan_gpu: built_in_gpu(&gpus),
            gpus,
            gpu_power: GpuPowerController::attached(None, false, ownership.clone()),
            former_gpus: Vec::new(),
            ownership,
            shutdown_notes: Vec::new(),
            gpu_clock_cap_applied: None,
            gpu_clock_cap_chord: None,
            gpu_clock_step_ticks: 0,
            gpu_max_clock_mhz: None,
            gpu_clock_state: None,
            gpu_poll: GpuPoll::default(),
            other_polls: BTreeMap::new(),
            cpu_power: CpuPowerMonitor::default(),
            battery: BatterySummary::default(),
            charge_limit: None,
            states: Vec::new(),
            deep_power_save: DeepPowerSave::default(),
            process_ids: BTreeMap::new(),
            topology: topology_fingerprint(sysfs_root),
            last_ac: None,
            // Tools such as `iw` act on the live system, so never run them for a fake tree.
            wifi: (sysfs_root == Path::new("/sys"))
                .then(|| WifiPowerSave::new(sysfs_root.to_path_buf(), Arc::new(run_iw))),
        };
        runtime.select(runtime.gpus.iter().find(|g| g.selected).cloned());
        runtime.adopt_other_claims();
        runtime.cpu_power.rediscover(sysfs_root);
        runtime
    }

    fn controller_for(&mut self, gpu: &GpuDevice) -> GpuPowerController {
        let identity = gpu.identity();
        match self.former_gpus.iter().position(|f| f.gpu.identity() == identity) {
            Some(i) => {
                let mut controller = self.former_gpus.remove(i).controller;
                controller.invalidate();
                controller
            }
            None => {
                let file = self.ownership.clone();
                GpuPowerController::attached(Some(identity), gpu.removable, file)
            }
        }
    }

    /// An earlier run may have left limits on GPUs that are not the selected one.
    fn adopt_other_claims(&mut self) {
        let known = |former: &[FormerGpu], gpu: &GpuDevice| {
            former.iter().any(|f| f.gpu.identity() == gpu.identity())
        };
        for gpu in self.gpus.iter().filter(|g| !g.selected).cloned().collect::<Vec<_>>() {
            if !known(&self.former_gpus, &gpu) {
                let controller = self.controller_for(&gpu);
                self.keep_former(gpu, controller);
            }
        }
    }

    fn keep_former(&mut self, gpu: GpuDevice, controller: GpuPowerController) {
        if controller.owns_limit() {
            self.former_gpus.push(FormerGpu { gpu, controller, ticks_left: 0, problem: None });
        }
    }

    /// Changes the GPU being controlled. Nothing is carried over from one device to another, and
    /// a limit still in force on the old one is not forgotten.
    fn select(&mut self, gpu: Option<GpuDevice>) {
        let identity = gpu.as_ref().map(GpuDevice::identity);
        if self.gpu_power.identity() != identity.as_deref() {
            let next = match &gpu {
                Some(gpu) => self.controller_for(gpu),
                None => GpuPowerController::attached(None, false, self.ownership.clone()),
            };
            let old = std::mem::replace(&mut self.gpu_power, next);
            if let Some(gpu) = self.selected.take() {
                self.keep_former(gpu, old);
            }
        }
        self.selected = gpu;
    }

    pub(super) fn fan_gpu_bdf(&self) -> Option<&str> {
        self.fan_gpu.as_ref().map(|g| g.bdf.as_str())
    }

    /// External power as far as it is known. Unknown is neither AC nor battery.
    pub(super) fn external_power(&self) -> Option<bool> {
        self.battery.external_power
    }

    pub(super) fn is_nvidia(&self) -> bool {
        self.selected.as_ref().is_some_and(|g| g.vendor_id == VENDOR_NVIDIA)
    }

    /// Publishes what the Wi-Fi thread has done since the last tick.
    pub(super) fn collect_wifi_outcome(&mut self) {
        if let Some(states) = self.wifi.as_mut().and_then(WifiPowerSave::take_outcome) {
            self.publish(states);
        }
    }

    /// Replaces all states with the ids being published.
    fn publish(&mut self, states: Vec<ControlState>) {
        self.states.retain(|old| !states.iter().any(|new| new.id == old.id));
        self.states.extend(states);
    }
}

/// The one discrete GPU inside the laptop. The kernel marks what sits behind an external port, but
/// calls nothing built in, so with several unmarked ones it is anybody's guess.
fn built_in_gpu(gpus: &[GpuDevice]) -> Option<GpuDevice> {
    let mut inside = gpus.iter().filter(|g| g.role == GpuRole::Discrete && !g.removable);
    match (inside.next(), inside.next()) {
        (Some(gpu), None) => Some(gpu.clone()),
        _ => None,
    }
}

pub(super) fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

/// Name of a setting as it is spelled in the configuration file and on the wire.
pub(super) fn setting_name(value: &impl serde::Serialize) -> String {
    let value = serde_json::to_value(value).unwrap_or_default();
    value.as_str().unwrap_or_default().to_string()
}

impl LinuxStandardBackend {
    // ---- discovery ---------------------------------------------------------------------------

    /// Fills everything that needs a constructed backend. Performs no writes.
    pub(super) fn init_power(&mut self) {
        self.refresh_charge_limit();
        self.power.last_ac = self.power.external_power();
        self.power.cpu_power.sample(&self.sysfs_root, self.clock.monotonic());
    }

    /// Reacts to devices appearing or disappearing. Returns true when the set of GPUs changed.
    fn rediscover_devices(&mut self) -> bool {
        let mut gpus = enumerate_gpus(&self.sysfs_root);
        // A working GPU is not given up because a better placed one appeared.
        let current = self.power.selected.as_ref().map(GpuDevice::identity);
        let still_there =
            |g: &GpuDevice| g.role == GpuRole::Discrete && Some(g.identity()) == current;
        if let Some(i) = gpus.iter().position(still_there) {
            for (n, gpu) in gpus.iter_mut().enumerate() {
                gpu.selected = n == i;
            }
        }
        let ids = |list: &[GpuDevice]| list.iter().map(GpuDevice::identity).collect::<Vec<_>>();
        let gpus_changed = ids(&gpus) != ids(&self.power.gpus);
        let found = gpus.iter().find(|g| g.selected).cloned();
        self.power.gpus = gpus;
        self.power.forget_unidentified_boards();

        let removed_by_us = found.is_none()
            && self.config.allow_pcie_remove
            && self
                .dgpu_bdf
                .as_ref()
                .is_some_and(|bdf| !pci_dir(&self.sysfs_root, bdf).exists());
        if !removed_by_us {
            if gpus_changed {
                self.close_nvml();
                self.power.gpu_poll.reset();
                self.power.other_polls.clear();
                self.device.dgpu_model = dgpu_model_label(found.as_ref());
            }
            let fan_gpu = built_in_gpu(&self.power.gpus);
            let ids = [&fan_gpu, &self.power.fan_gpu].map(|g| g.as_ref().map(GpuDevice::identity));
            if ids[0] != ids[1] {
                // What was read so far is about another GPU. The firmware has the fan until the
                // next look.
                self.fan_gpu_power = GpuPower::Absent;
                self.gpu_temp_now = SensorSample::default();
            }
            self.power.fan_gpu = fan_gpu;
            self.dgpu_bdf = found.as_ref().map(|g| g.bdf.clone());
            self.dgpu_card_name = found.as_ref().and_then(|g| g.card.clone());
            self.dgpu_audio_bdf = find_dgpu_audio(&self.sysfs_root, self.dgpu_bdf.as_deref());
            self.capabilities.has_dgpu = found.is_some();
            self.capabilities.dgpu_wired_outputs = external_outputs(found.as_ref());
            self.power.select(found);
            self.power.adopt_other_claims();
            self.restore_former_gpus();
        }

        // Batteries can be inserted later. Vendor providers keep their own state and stay.
        let generic = self.vendor.as_ref().is_none_or(|v| v.name() == "GenericLaptopExtension");
        if generic {
            let probed = GenericLaptopExtension::probe(&self.sysfs_root);
            self.capabilities.has_battery_charge_limit = probed.is_some();
            self.vendor = probed.map(|ext| Box::new(ext) as Box<dyn VendorExtension>);
        }
        self.refresh_charge_limit();
        gpus_changed
    }

    /// Called every tick. Revalidates stored requests after a resume, an AC change or hotplug;
    /// otherwise it only observes.
    pub(super) fn revalidate_controls(&mut self, resumed: bool) {
        let ac = self.power.external_power();
        let ac_changed = matches!((self.power.last_ac, ac), (Some(a), Some(b)) if a != b);
        self.power.last_ac = ac.or(self.power.last_ac);

        let topology = topology_fingerprint(&self.sysfs_root);
        let gpus_changed = if topology != self.power.topology {
            self.power.topology = topology;
            self.rediscover_devices()
        } else {
            false
        };

        if resumed {
            // Driver handles from before the suspend may be stale.
            self.close_nvml();
        } else if self.tick_count.is_multiple_of(30) && self.nvml.is_none() {
            // The NVIDIA driver may have been loaded after the daemon started.
            self.nvml_load_attempted = false;
        }

        if resumed || ac_changed {
            self.power.cpu_power.rediscover(&self.sysfs_root);
            self.refresh_charge_limit();
        }
        self.restore_former_gpus();
        if resumed || ac_changed || gpus_changed {
            self.power.gpu_power.invalidate();
            let profile = self.config.active_profile().clone();
            if resumed || ac_changed {
                self.apply_power_controls(&profile);
            } else {
                self.apply_gpu_controls(&profile);
            }
        }
        self.power.cpu_power.sample(&self.sysfs_root, self.clock.monotonic());
    }

    // ---- profile application -----------------------------------------------------------------

    /// Plans and, unless read-only, applies every non-fan power control of a profile.
    pub(super) fn apply_power_controls(&mut self, profile: &ChordProfile) {
        let (root, read_only) = (&self.sysfs_root, self.read_only);

        // The platform profile goes first: firmware may reset CPU preferences when it changes. The
        // Acer driver also returns the fans to the firmware for the quiet ones.
        let platform = self.cooling.keep_external_max(self.vendor.as_deref_mut(), read_only, || {
            platform::apply_platform_profile(root, profile.platform_profile, read_only)
        });
        let mut states = vec![platform];
        states.extend(cpu::apply_epp(root, profile.cpu_epp, read_only));
        states.push(cpu::apply_boost(root, profile.cpu_boost, read_only));
        states.extend(self.power.deep_power_save.apply(
            root,
            profile.deep_power_save,
            read_only,
        ));
        if let Some(wifi) = self.power.wifi.as_mut().filter(|_| !read_only) {
            wifi.request(profile.deep_power_save);
        }
        self.power.publish(states);
        self.apply_gpu_controls(profile);
    }

    fn apply_gpu_controls(&mut self, profile: &ChordProfile) {
        self.apply_dgpu_policy(profile);
        self.power.gpu_power.request_apply();
        self.reconcile_gpu_power();
        self.reconcile_gpu_clock_cap();
        self.release_nvml_if_idle_policy();
    }

    pub(super) fn apply_brightness(&mut self, profile: &ChordProfile) {
        if let Some(pct) = profile.brightness_pct {
            let state = platform::apply_brightness(&self.sysfs_root, pct, self.read_only);
            self.power.publish(vec![state]);
        }
    }

    /// Publishes the outcome of a request made through the vendor provider.
    pub(super) fn record_vendor_control(
        &mut self,
        id: &str,
        requested: &str,
        result: &Result<(), CoreError>,
    ) {
        let caps = &self.capabilities;
        let (device, supported) = match id {
            control_id::LCD_OVERDRIVE => ("panel", caps.has_lcd_overdrive),
            control_id::USB_OFF_CHARGING => ("usb", caps.has_usb_off_charging),
            control_id::BOOT_SOUND => ("firmware", caps.has_boot_sound),
            control_id::KEYBOARD => ("keyboard", true),
            _ => return,
        };
        if !supported {
            return;
        }
        let mut state = ControlState::new(id, device, "choice", "vendor");
        state.requested = Some(requested.into());
        state.selected = state.requested.clone();
        let unverified = self.vendor.as_ref().is_some_and(|v| v.is_unverified(id));
        let state = match result {
            Err(CoreError::Unsupported(reason)) => {
                state.finish(ControlStatus::Unsupported, Some(reason.clone()))
            }
            Err(CoreError::ReadOnly(reason)) => {
                state.finish(ControlStatus::ReadOnly, Some(reason.clone()))
            }
            Err(err) => state.finish(ControlStatus::Failed, Some(err.to_string())),
            Ok(()) if self.read_only => {
                let why = "salt-okunur mod: yazılmadı".to_string();
                state.finish(ControlStatus::ReadOnly, Some(why))
            }
            Ok(()) if unverified => finish_write(state, WriteResult::Unverified),
            Ok(()) => {
                state.observed = state.requested.clone();
                finish_write(state, WriteResult::Confirmed)
            }
        };
        self.power.publish(vec![state]);
    }

    fn apply_dgpu_policy(&mut self, profile: &ChordProfile) {
        let Some(bdf) = self.dgpu_bdf.clone() else {
            self.power.states.retain(|s| s.id != control_id::GPU_RUNTIME_PM);
            return;
        };
        let policy = profile.dgpu_policy;
        let dir = pci_dir(&self.sysfs_root, &bdf);
        let mut state = ControlState::new(
            control_id::GPU_RUNTIME_PM,
            &self.power.selected.as_ref().map(GpuDevice::identity).unwrap_or_default(),
            "choice",
            "pci:power/control",
        );
        state.choices = vec!["auto".into(), "on".into()];
        let value = if policy == DgpuPolicy::Active { "on" } else { "auto" };
        state.requested = Some(value.into());
        state.selected = state.requested.clone();
        state.observed = read_trimmed(&dir.join("power/control")).map(Into::into);

        if policy != DgpuPolicy::Active {
            // An open driver handle would keep the GPU from suspending.
            self.close_nvml();
        }
        if self.read_only {
            let why = Some("salt-okunur mod: yazılmadı".to_string());
            self.power.publish(vec![state.finish(ControlStatus::ReadOnly, why)]);
            return;
        }

        if !dir.exists() && policy != DgpuPolicy::Sleep && self.config.allow_pcie_remove {
            if let Err(err) = sysfs_write(&self.sysfs_root.join("bus/pci/rescan"), "1") {
                let why = Some(format!("PCI yeniden taraması başarısız: {err}"));
                self.power.publish(vec![state.finish(ControlStatus::Failed, why)]);
                return;
            }
        }
        if !dir.exists() {
            let why = Some("GPU PCI veri yolunda değil".to_string());
            self.power.publish(vec![state.finish(ControlStatus::Deferred, why)]);
            return;
        }

        let result = write_verified(&dir.join("power/control"), value, read_trimmed);
        state.observed = read_trimmed(&dir.join("power/control")).map(Into::into);
        self.power.publish(vec![finish_write(state, result)]);

        if policy == DgpuPolicy::Sleep {
            if let Some(audio) = &self.dgpu_audio_bdf {
                let control = pci_dir(&self.sysfs_root, audio).join("power/control");
                let _ = write_verified(&control, "auto", read_trimmed);
            }
            if self.config.allow_pcie_remove {
                self.remove_unused_gpu(&dir);
            }
        }
    }

    /// Opt-in only. Refuses unless it is certain that nothing uses this GPU, and says why.
    fn remove_unused_gpu(&mut self, dir: &Path) {
        if self.read_dgpu_runtime_status().as_deref() == Some("suspended") {
            return;
        }
        self.refresh_gpu_facts();
        let result = match &self.power.selected {
            None => Err("GPU bulunamadı".to_string()),
            Some(gpu) if pci_identity(&self.sysfs_root, &gpu.bdf) != Some(gpu.identity()) => {
                Err("bu adreste artık başka bir aygıt var".to_string())
            }
            // Muxed internal panels included.
            Some(gpu) if gpu.boot_vga || gpu.connectors.iter().any(|c| c.connected) => {
                Err("GPU bir ekranı sürüyor".to_string())
            }
            Some(gpu) => ensure_unused(&self.sysfs_root, &self.proc_root, gpu),
        }
        .and_then(|()| sysfs_write(&dir.join("remove"), "1").map_err(|err| err.to_string()));
        if let Err(why) = result {
            let states = &mut self.power.states;
            for state in states.iter_mut().filter(|s| s.id == control_id::GPU_RUNTIME_PM) {
                let note = format!("GPU PCI veri yolundan kaldırılmadı: {why}");
                state.reason = Some(match state.reason.take() {
                    Some(reason) => format!("{reason}; {note}"),
                    None => note,
                });
            }
        }
    }

    // ---- GPU power ---------------------------------------------------------------------------

    pub(super) fn close_nvml(&mut self) {
        self.nvml = None;
        self.nvml_load_attempted = false;
    }

    fn gpu_power_request(&self) -> GpuPowerRequest {
        let profile = self.config.active_profile();
        GpuPowerRequest {
            watts: profile.dgpu_tgp_limit_w,
            chosen: profile.has_chosen_gpu_power(),
        }
    }

    /// Brings the stored request and the device together as far as its current limits allow and
    /// updates the legacy capability and range fields from proven facts only.
    pub(super) fn reconcile_gpu_power(&mut self) {
        let request = self.gpu_power_request();
        let read_only = self.read_only;
        let needed = self.gpu_is_needed();
        self.power.gpu_power.allow_probe(needed);
        if self.dgpu_bdf.is_some() {
            match self.with_power_port(|ctl, port| ctl.reconcile(port, request, read_only)) {
                Ok(()) => {}
                Err(PortError::Asleep) => {
                    // Waking up is worth an immediate look.
                    self.power.gpu_poll.reset();
                    self.power.gpu_power.defer(request);
                }
                Err(PortError::Unavailable(why)) => {
                    self.power.gpu_power.unavailable(request, why.to_string())
                }
            }
        }
        let (min, max) = self.power.gpu_power.range_watts().unwrap_or((0, 0));
        self.device.dgpu_min_tgp_w = min;
        self.device.dgpu_max_tgp_w = max;
        self.capabilities.has_dgpu_tgp_control = self.power.gpu_power.has_control();
    }

    /// Explicit request for the active profile. Stored only if it is valid for this device;
    /// `0` returns control to the firmware.
    pub(super) fn request_gpu_power(&mut self, watts: u16) -> Result<(), CoreError> {
        let read_only = self.read_only;
        let result = if self.dgpu_bdf.is_none() {
            Err("harici GPU bulunamadı".to_string())
        } else {
            match self.with_power_port(|ctl, port| ctl.set_explicit(port, watts, read_only)) {
                Ok(result) => result,
                Err(PortError::Asleep) => self.power.gpu_power.validate(watts),
                // Nothing of ours is in force, so there is nothing to give back.
                Err(PortError::Unavailable(_))
                    if watts == 0 && !self.power.gpu_power.owns_limit() =>
                {
                    Ok(())
                }
                Err(PortError::Unavailable(why)) => Err(why.to_string()),
            }
        };
        if result.is_ok() {
            let profile = self.config.active_profile_mut();
            profile.dgpu_tgp_limit_w = watts;
            profile.dgpu_tgp_user_set = watts > 0;
            self.persist_config();
        }
        // After a failure this puts the previously stored request back in force.
        self.power.gpu_power.request_apply();
        self.reconcile_gpu_power();
        self.release_nvml_if_idle_policy();
        result.map_err(|why| {
            CoreError::InvalidParameter(format!("GPU güç hedefi {watts} W uygulanamadı: {why}"))
        })
    }

    pub(super) fn reset_gpu_clock_lock(&mut self) -> Result<(), CoreError> {
        let fail = |why: String| Err(CoreError::InvalidParameter(why));
        if self.read_only {
            return fail("salt-okunur modda GPU saat kilidi sıfırlanamaz".into());
        }
        if !self.power.is_nvidia() {
            return fail("GPU saat kilidi yalnızca NVIDIA GPU'larda sıfırlanabilir".into());
        }
        let result = match self.awake_nvml() {
            Ok((gpu, api)) => api.reset_locked_clocks(&gpu.bdf).map_err(|err| err.describe()),
            Err(PortError::Asleep) => {
                return fail("GPU uykuda; uyandırmamak için saat kilidine dokunulmadı".into())
            }
            Err(PortError::Unavailable(why)) => Err(why.to_string()),
        };
        if result.is_ok() {
            self.power.gpu_clock_cap_applied = None;
            self.power.gpu_clock_cap_chord = None;
            self.power.gpu_clock_step_ticks = 0;
            if self.config.active_profile().dgpu_clock_cap_mhz.is_some() {
                self.config.active_profile_mut().dgpu_clock_cap_mhz = None;
                self.persist_config();
            }
            self.reconcile_gpu_clock_cap();
        }
        self.release_nvml_if_idle_policy();
        result.map_err(|why| {
            CoreError::InvalidParameter(format!("GPU saat kilidi sıfırlanamadı: {why}"))
        })
    }

    /// Reconciles either an explicit `dgpu_clock_cap_mhz` override or the universal per-profile
    /// thermal/clock pacing (`Orta`: ~62% / 75 °C, `Verimli Yüksek`: ~80% / ≤86 °C,
    /// `Unleashed`/`Düşük`: uncapped) without ever waking a sleeping GPU.
    pub(super) fn reconcile_gpu_clock_cap(&mut self) {
        const MIN_GPU_CLOCK_CAP_MHZ: u32 = 600;
        const DEFAULT_MAX_GPU_CLOCK_MHZ: u32 = 3000;
        const STEP_INTERVAL_TICKS: u8 = 3;

        let Some(gpu_identity) = self
            .power
            .selected
            .as_ref()
            .filter(|_| self.power.is_nvidia() && self.dgpu_bdf.is_some())
            .map(GpuDevice::identity)
        else {
            self.power.gpu_clock_state = None;
            return;
        };

        let chord = self.config.active_chord;
        let explicit = self.config.active_profile().dgpu_clock_cap_mhz;
        let auto_target = if explicit.is_none() && !self.power.gpu_power.has_control() {
            profile_clock_target(chord)
        } else {
            None
        };
        let chord_changed = self.power.gpu_clock_cap_chord != Some(chord);
        if chord_changed {
            self.power.gpu_clock_cap_chord = Some(chord);
            self.power.gpu_clock_step_ticks = STEP_INTERVAL_TICKS;
        }
        let max_mhz = self.power.gpu_max_clock_mhz.unwrap_or(DEFAULT_MAX_GPU_CLOCK_MHZ);
        let mut state = ControlState::new(control_id::GPU_CLOCK_LIMIT, &gpu_identity, "MHz", "nvml");
        state.range = Some(ControlRange {
            min: i64::from(MIN_GPU_CLOCK_CAP_MHZ),
            max: i64::from(max_mhz.max(MIN_GPU_CLOCK_CAP_MHZ)),
            step: Some(15),
            default: None,
        });

        let requested = if let Some(cap) = explicit {
            Some((cap, true))
        } else if let Some(target) = auto_target {
            if self.gpu_power == GpuPower::Active && self.power.gpu_max_clock_mhz.is_none() {
                if let Ok((gpu, api)) = self.awake_nvml() {
                    if let Ok(max) = api.max_graphics_clock_mhz(&gpu.bdf) {
                        self.power.gpu_max_clock_mhz = Some(max);
                        state.range = Some(ControlRange {
                            min: i64::from(MIN_GPU_CLOCK_CAP_MHZ),
                            max: i64::from(max.max(MIN_GPU_CLOCK_CAP_MHZ)),
                            step: Some(15),
                            default: None,
                        });
                    }
                }
            }
            if let Some(known_max) = self.power.gpu_max_clock_mhz {
                if !chord_changed {
                    self.power.gpu_clock_step_ticks =
                        self.power.gpu_clock_step_ticks.saturating_add(1);
                }
                let prev = if chord_changed { None } else { self.power.gpu_clock_cap_applied };
                if !chord_changed
                    && prev.is_some()
                    && self.power.gpu_clock_step_ticks < STEP_INTERVAL_TICKS
                {
                    prev.map(|cap| (cap, false))
                } else {
                    self.power.gpu_clock_step_ticks = 0;
                    let temp = (self.telemetry.gpu_temp_c > 0.0).then_some(self.telemetry.gpu_temp_c);
                    Some((compute_paced_clock_mhz(known_max, target, prev, temp), false))
                }
            } else {
                None
            }
        } else {
            None
        };
        state.requested = requested.map(|(cap, _)| ControlValue::from(cap));

        let state = if self.read_only {
            let (status, reason) = if requested.is_some() {
                (ControlStatus::ReadOnly, "salt-okunur mod: GPU saat tavanı yazılmadı")
            } else {
                (ControlStatus::FirmwareDefault, "otomatik (saat tavanı yok)")
            };
            state.finish(status, Some(reason.to_string()))
        } else {
            match requested {
                None => {
                    if self.power.gpu_clock_cap_applied.is_some() {
                        match self.awake_nvml() {
                            Ok((gpu, api)) => match api.reset_locked_clocks(&gpu.bdf) {
                                Ok(()) => {
                                    self.power.gpu_clock_cap_applied = None;
                                    state.finish(
                                        ControlStatus::FirmwareDefault,
                                        Some("otomatik (saat tavanı kaldırıldı)".to_string()),
                                    )
                                }
                                Err(err) => {
                                    state.finish(ControlStatus::Failed, Some(err.describe()))
                                }
                            },
                            Err(PortError::Asleep) => state.finish(
                                ControlStatus::Deferred,
                                Some("GPU uykuda; uyandığında saat tavanı sıfırlanacak".to_string()),
                            ),
                            Err(PortError::Unavailable(why)) => {
                                state.finish(ControlStatus::Failed, Some(why.to_string()))
                            }
                        }
                    } else {
                        let mut discovered_max = None;
                        if self.power.gpu_max_clock_mhz.is_none() && self.may_ask_gpu() {
                            if let Ok((gpu, api)) = self.awake_nvml() {
                                discovered_max = api.max_graphics_clock_mhz(&gpu.bdf).ok();
                            }
                        }
                        if let Some(max) = discovered_max {
                            self.power.gpu_max_clock_mhz = Some(max);
                            state.range = Some(ControlRange {
                                min: i64::from(MIN_GPU_CLOCK_CAP_MHZ),
                                max: i64::from(max.max(MIN_GPU_CLOCK_CAP_MHZ)),
                                step: Some(15),
                                default: None,
                            });
                        }
                        state.finish(
                            ControlStatus::FirmwareDefault,
                            Some("otomatik (saat tavanı yok)".to_string()),
                        )
                    }
                }
                Some((cap_mhz, _)) if cap_mhz < MIN_GPU_CLOCK_CAP_MHZ => state.finish(
                    ControlStatus::Rejected,
                    Some(format!("saat tavanı en az {MIN_GPU_CLOCK_CAP_MHZ} MHz olmalı")),
                ),
                Some((cap_mhz, is_explicit)) if self.power.gpu_clock_cap_applied == Some(cap_mhz) => {
                    state.selected = Some(ControlValue::from(cap_mhz));
                    state.applied = Some(ControlValue::from(cap_mhz));
                    let note = if is_explicit {
                        "kesin Watt garantisi değildir; çıkışta sıfırlanır"
                    } else {
                        profile_clock_note(chord)
                    };
                    state.finish(ControlStatus::Applied, Some(note.to_string()))
                }
                Some((cap_mhz, is_explicit)) => {
                    let cached_max = self.power.gpu_max_clock_mhz;
                    let mut discovered_max = None;
                    let mut applied_now = false;
                    let outcome = match self.awake_nvml() {
                        Ok((gpu, api)) => {
                            let max_res = cached_max.or_else(|| api.max_graphics_clock_mhz(&gpu.bdf).ok());
                            if let Some(max) = max_res {
                                discovered_max = Some(max);
                                if cap_mhz > max {
                                    Err((
                                        ControlStatus::Rejected,
                                        format!(
                                            "istenen {cap_mhz} MHz, GPU azami saatini ({max} MHz) aşıyor"
                                        ),
                                    ))
                                } else {
                                    api.set_locked_clocks_mhz(&gpu.bdf, 0, cap_mhz)
                                        .map(|()| applied_now = true)
                                        .map_err(|err| {
                                            let status = if matches!(err, PowerLimitError::NotSupported) {
                                                ControlStatus::Unsupported
                                            } else {
                                                ControlStatus::Failed
                                            };
                                            (status, err.describe())
                                        })
                                }
                            } else {
                                api.set_locked_clocks_mhz(&gpu.bdf, 0, cap_mhz)
                                    .map(|()| applied_now = true)
                                    .map_err(|err| {
                                        let status = if matches!(err, PowerLimitError::NotSupported) {
                                            ControlStatus::Unsupported
                                        } else {
                                            ControlStatus::Failed
                                        };
                                        (status, err.describe())
                                    })
                            }
                        }
                        Err(PortError::Asleep) => Err((
                            ControlStatus::Deferred,
                            "GPU uykuda; uyandığında uygulanacak".to_string(),
                        )),
                        Err(PortError::Unavailable(why)) => {
                            Err((ControlStatus::Failed, why.to_string()))
                        }
                    };
                    if let Some(max) = discovered_max {
                        self.power.gpu_max_clock_mhz = Some(max);
                        state.range = Some(ControlRange {
                            min: i64::from(MIN_GPU_CLOCK_CAP_MHZ),
                            max: i64::from(max.max(MIN_GPU_CLOCK_CAP_MHZ)),
                            step: Some(15),
                            default: None,
                        });
                    }
                    match outcome {
                        Ok(()) if applied_now => {
                            self.power.gpu_clock_cap_applied = Some(cap_mhz);
                            state.selected = Some(ControlValue::from(cap_mhz));
                            state.applied = Some(ControlValue::from(cap_mhz));
                            let note = if is_explicit {
                                "kesin Watt garantisi değildir; çıkışta sıfırlanır"
                            } else {
                                profile_clock_note(chord)
                            };
                            state.finish(ControlStatus::Applied, Some(note.to_string()))
                        }
                        Ok(()) => state.finish(ControlStatus::FirmwareDefault, None),
                        Err((status, why)) => state.finish(status, Some(why)),
                    }
                }
            }
        };
        self.power.gpu_clock_state = Some(state);
    }

    /// Puts the original power limit back on shutdown. A sleeping GPU is not woken for this.
    /// What stays changed is recorded for the next start where there is a runtime directory.
    pub(super) fn restore_gpu_power(&mut self) {
        self.power.shutdown_notes.clear();
        if self.read_only {
            return;
        }
        let mut left = Vec::new();
        if self.power.gpu_clock_cap_applied.is_some() {
            if let Ok((gpu, api)) = self.awake_nvml() {
                if api.reset_locked_clocks(&gpu.bdf).is_ok() {
                    self.power.gpu_clock_cap_applied = None;
                }
            }
        }
        if self.power.gpu_power.owns_limit() {
            let problem = restore_problem(self.with_power_port(|ctl, port| ctl.release(port)));
            let controller = &self.power.gpu_power;
            if let Some(id) = controller.identity().filter(|_| controller.owns_limit()) {
                left.push((id.to_string(), problem));
            }
        }
        for former in &mut self.power.former_gpus {
            former.ticks_left = 0;
        }
        self.restore_former_gpus();
        left.extend(
            self.power.former_gpus.iter().map(|f| (f.gpu.identity(), f.problem.clone())),
        );
        self.power.shutdown_notes = left
            .into_iter()
            .map(|(id, why)| {
                let why = why.unwrap_or_else(|| "GPU uyanık değil, bunun için uyandırılmadı".into());
                format!("{id}: özgün GPU güç sınırı geri yüklenmedi: {why}")
            })
            .collect();
    }

    pub(super) fn shutdown_notes(&self) -> Vec<String> {
        self.power.shutdown_notes.clone()
    }

    /// Per-tick refresh of facts that need no driver access.
    pub(super) fn refresh_gpu_facts(&mut self) {
        for gpu in &mut self.power.gpus {
            gpu.runtime_status =
                read_trimmed(&pci_dir(&self.sysfs_root, &gpu.bdf).join("power/runtime_status"));
            if let Some(card) = &gpu.card {
                gpu.connectors = read_connectors(&self.sysfs_root, card);
            }
        }
        if let Some(gpu) = self.power.gpus.iter().find(|g| g.selected) {
            self.power.selected = Some(gpu.clone());
        }
    }

    /// A connected output can be disabled. Keep the session only while DRM says the selected
    /// GPU is driving a display, so polling it every tick need not reinitialize NVML.
    pub(super) fn dgpu_drives_display(&self) -> bool {
        let Some(gpu) = self.power.selected.as_ref() else {
            return false;
        };
        let Some(card) = gpu.card.as_deref() else {
            return false;
        };
        let drm = self.sysfs_root.join("class/drm");
        gpu.connectors.iter().any(|connector| {
            connector.connected
                && read_trimmed(&drm.join(format!("{card}-{}", connector.name)).join("enabled"))
                    .as_deref()
                    == Some("enabled")
        })
    }

    /// Connected outputs of the selected dGPU: external ones, and a panel routed to it by a mux.
    pub(super) fn connected_dgpu_outputs(&self, internal: bool) -> Vec<String> {
        self.power
            .gpus
            .iter()
            .filter(|g| g.selected)
            .flat_map(|g| &g.connectors)
            .filter(|c| c.connected && c.internal == internal)
            .map(|c| c.name.clone())
            .collect()
    }

    // ---- profile validation ------------------------------------------------------------------

    /// Asks an awake GPU for its current limits; a sleeping one is judged by the last known ones.
    fn validate_gpu_power(&mut self, watts: u16) -> Result<(), String> {
        if watts == 0 {
            return Ok(());
        }
        if self.dgpu_bdf.is_none() {
            return Err("harici GPU bulunamadı".to_string());
        }
        let result = match self.with_power_port(|ctl, port| ctl.check_request(port, watts)) {
            Ok(result) => result,
            Err(PortError::Asleep) => self.power.gpu_power.validate(watts),
            Err(PortError::Unavailable(why)) => Err(why.to_string()),
        };
        self.release_nvml_if_idle_policy();
        result
    }

    /// Checks the fields a client changed against this machine. Unchanged fields are never
    /// judged: a profile saved elsewhere stays editable and keeps its stored preferences.
    pub(super) fn validate_profile_update(
        &mut self,
        new: &mut ChordProfile,
    ) -> Result<(), CoreError> {
        let old = self.config.profile(new.id).clone();
        let mut checks: Vec<Result<(), String>> = Vec::new();

        if new.dgpu_tgp_limit_w == old.dgpu_tgp_limit_w {
            new.dgpu_tgp_user_set |= old.dgpu_tgp_user_set;
        } else {
            new.dgpu_tgp_user_set = new.dgpu_tgp_limit_w > 0;
            checks.push(self.validate_gpu_power(new.dgpu_tgp_limit_w));
        }
        let root = &self.sysfs_root;
        if new.cpu_epp != old.cpu_epp {
            checks.push(cpu::validate_epp(root, new.cpu_epp));
        }
        if new.cpu_boost != old.cpu_boost && !cpu::has_boost_control(root) {
            checks.push(Err("işlemci turbo/boost denetimi desteklenmiyor".to_string()));
        }
        if new.platform_profile != old.platform_profile {
            checks.push(platform::validate_platform_profile(root, new.platform_profile));
        }
        if new.brightness_pct != old.brightness_pct {
            checks.extend(new.brightness_pct.map(|pct| validate_brightness(root, pct)));
        }
        checks
            .into_iter()
            .collect::<Result<(), String>>()
            .map_err(CoreError::InvalidParameter)
    }

    // ---- batteries ---------------------------------------------------------------------------

    pub(super) fn refresh_battery(&mut self) {
        self.power.battery = read_battery_summary(&self.sysfs_root);
        self.device.battery_design_wh =
            (self.power.battery.design_wh.unwrap_or(0.0) * 10.0).round() / 10.0;
    }

    pub(super) fn battery(&self) -> &BatterySummary {
        &self.power.battery
    }

    pub(super) fn refresh_charge_limit(&mut self) {
        self.power.charge_limit = self.vendor.as_ref().and_then(|v| v.charge_limit_info());
    }

    pub(super) fn request_charge_limit(&mut self, enabled: bool) -> Result<(), CoreError> {
        let read_only = self.read_only;
        let vendor = self.vendor.as_mut().ok_or_else(unsupported)?;
        let result = vendor.set_battery_charge_limit_80(enabled, read_only);
        self.refresh_charge_limit();
        result?;
        self.config.battery_charge_limit_80 = enabled;
        self.persist_config();
        Ok(())
    }

    /// The stored preference is compared, not re-applied: older versions saved a default nobody
    /// chose, and switching a charge limit on by itself would be a surprise.
    fn charge_limit_state(&self) -> Option<ControlState> {
        let info = self.power.charge_limit.as_ref()?;
        let kind = serde_json::to_value(info.kind).ok()?;
        let mut state = ControlState::new(
            control_id::BATTERY_CHARGE_LIMIT,
            &info.devices.join(", "),
            "switch",
            kind.as_str().unwrap_or_default(),
        );
        state.choices = vec!["off".into(), "on".into()];
        state.requested = Some(on_off(self.config.battery_charge_limit_80).into());
        let wanted = self.config.battery_charge_limit_80;
        let matches: Vec<Option<bool>> = info.matches(wanted).collect();
        if matches.contains(&None) {
            let why = format!("bataryanın durumu okunamıyor: {}", info.describe());
            return Some(state.finish(ControlStatus::Unverified, Some(why)));
        }
        let matching = matches.iter().flatten().filter(|matches| **matches).count();
        state.observed = Some(if matching == matches.len() {
            on_off(wanted).into()
        } else if info.matches(!wanted).all(|matches| matches == Some(true)) {
            on_off(!wanted).into()
        } else {
            info.describe().into()
        });
        let explicit = info.kind == ChargeLimitKind::PercentThreshold;
        let same = info.observations.windows(2).all(|pair| {
            (pair[0].percent, pair[0].enabled) == (pair[1].percent, pair[1].enabled)
        });
        Some(if matching == matches.len() {
            state.selected = state.requested.clone();
            state.applied = state.requested.clone();
            let note = (!explicit)
                .then(|| "şarjın durduğu yüzdeyi firmware belirler; %80 olmayabilir".to_string());
            state.finish(ControlStatus::Applied, note)
        } else if same {
            let why = "kayıtlı tercih donanımdaki durumdan farklı; istenirse yeniden ayarlayın";
            state.finish(ControlStatus::Deferred, Some(why.to_string()))
        } else {
            let status =
                if matching > 0 { ControlStatus::Partial } else { ControlStatus::Mismatch };
            let why = format!("bataryalar birbirinden farklı ayarlı: {}", info.describe());
            state.finish(status, Some(why))
        })
    }

    // ---- processes ---------------------------------------------------------------------------

    /// Remembers who the listed PIDs are, so a later release request cannot hit a reused PID.
    pub(super) fn remember_dgpu_processes(&mut self, processes: &mut [DgpuProcess]) {
        self.power.process_ids = processes
            .iter()
            .filter_map(|p| Some((p.pid, ProcessIdentity::read(&self.proc_root, p.pid)?)))
            .filter(|(pid, id)| processes.iter().any(|p| p.pid == *pid && p.name == id.name))
            .collect();
        for process in processes {
            process.start_time = self.power.process_ids.get(&process.pid).map(|id| id.start_ticks);
        }
    }

    pub(super) fn terminate_dgpu_process(
        &self,
        pid: u32,
        owner: Option<u32>,
    ) -> Result<(), CoreError> {
        let expected = self.power.process_ids.get(&pid).ok_or(CoreError::ProcessNotFound(pid))?;
        terminate_verified(&self.proc_root, pid, expected, owner).map_err(|err| match err {
            TerminateError::Gone => CoreError::ProcessNotFound(pid),
            TerminateError::NotOwner => not_owned(pid),
            TerminateError::NoPidfd(err) => CoreError::InvalidParameter(format!(
                "PID {pid} güvenle sonlandırılamıyor: çekirdek veya sistem kısıtlamaları pidfd \
                 kullanımına izin vermiyor ({err}); süreci kendiniz kapatın"
            )),
            TerminateError::Io(err) => CoreError::Io(err),
        })
    }

    // ---- reporting ---------------------------------------------------------------------------

    pub(super) fn control_warnings(&self) -> Vec<String> {
        let mut warnings: Vec<String> = self
            .power
            .states
            .iter()
            .filter(|s| s.is_problem())
            .map(|s| format!("{}: {}", s.id, s.reason.as_deref().unwrap_or("uygulanamadı")))
            .collect();
        warnings.extend(self.power.gpu_power.warnings().cloned());
        warnings.extend(self.power.former_gpus.iter().filter_map(|f| {
            let why = f.problem.as_ref()?;
            Some(format!("{}: özgün güç sınırı geri yüklenemedi: {why}.", f.gpu.identity()))
        }));
        for unit in &self.power.battery.units {
            if unit.charge_behaviour.as_deref().is_some_and(|b| b.starts_with("inhibit-charge")) {
                warnings.push(format!(
                    "{} için şarj tamamen durdurulmuş (inhibit-charge). Bu bir %80 sınırı değildir.",
                    unit.name
                ));
            }
        }
        warnings
    }

    pub(super) fn control_report(&self) -> ControlReport {
        let mut controls = self.power.states.clone();
        controls.extend(self.power.gpu_power.state().cloned());
        if let Some(gpu) = self.power.selected.as_ref().filter(|_| self.power.is_nvidia()) {
            controls.push(self.power.gpu_clock_state.clone().unwrap_or_else(|| {
                ControlState::new(control_id::GPU_CLOCK_LIMIT, &gpu.identity(), "MHz", "nvml")
                    .finish(
                        ControlStatus::FirmwareDefault,
                        Some("otomatik (isteğe bağlı saat tavanı kapalı)".to_string()),
                    )
            }));
        }
        controls.extend(self.power.cpu_power.states());
        controls.extend(self.charge_limit_state());
        ControlReport {
            controls,
            gpus: self.power.gpus.clone(),
            cpu_power: self.power.cpu_power.domains().to_vec(),
            battery: BatterySummary {
                charge_limit: self.power.charge_limit.clone(),
                ..self.power.battery.clone()
            },
        }
    }
}

// ---- helpers shared with initial discovery ---------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
struct ProfileClockTarget {
    /// Percentage of the GPU's own `max_graphics_clock_mhz`.
    base_pct: u32,
    /// Temperature ceiling (°C) above which the clock steps down gently.
    temp_target_c: f32,
}

fn profile_clock_target(chord: ChordId) -> Option<ProfileClockTarget> {
    match chord {
        ChordId::Medium => Some(ProfileClockTarget {
            base_pct: 62,
            temp_target_c: 75.0,
        }),
        ChordId::MaxLlm => Some(ProfileClockTarget {
            base_pct: 80,
            temp_target_c: 84.0,
        }),
        ChordId::Low | ChordId::Max => None,
    }
}

fn profile_clock_note(chord: ChordId) -> &'static str {
    match chord {
        ChordId::Medium => "serin hedef (~75 °C)",
        ChordId::MaxLlm => "verimli tavan (≤86 °C)",
        _ => "otomatik (saat tavanı yok)",
    }
}

fn round_15(mhz: u32) -> u32 {
    ((mhz + 7) / 15) * 15
}

fn compute_paced_clock_mhz(
    max_mhz: u32,
    target: ProfileClockTarget,
    current_cap: Option<u32>,
    gpu_temp_c: Option<f32>,
) -> u32 {
    let min_mhz = 600u32.min(max_mhz);
    let base_mhz = round_15((max_mhz.saturating_mul(target.base_pct) / 100).clamp(min_mhz, max_mhz));
    let mut cur = current_cap.unwrap_or(base_mhz).min(base_mhz);
    if let Some(temp) = gpu_temp_c {
        if temp >= target.temp_target_c {
            cur = cur.saturating_sub(45).max(min_mhz);
        } else if temp <= target.temp_target_c - 4.0 && cur < base_mhz {
            cur = cur.saturating_add(30).min(base_mhz);
        }
    }
    round_15(cur.clamp(min_mhz, max_mhz))
}

pub(super) fn dgpu_model_label(gpu: Option<&GpuDevice>) -> String {
    gpu.map_or("Harici GPU Bulunamadı", GpuDevice::model_label).to_string()
}

pub(super) fn external_outputs(gpu: Option<&GpuDevice>) -> Vec<String> {
    gpu.map(|g| {
        g.connectors.iter().filter(|c| !c.internal).map(|c| c.name.clone()).collect()
    })
    .unwrap_or_default()
}

pub(super) fn find_dgpu_audio(sysfs_root: &Path, bdf: Option<&str>) -> Option<String> {
    let audio = format!("{}.1", bdf?.strip_suffix(".0")?);
    pci_dir(sysfs_root, &audio).exists().then_some(audio)
}

#[cfg(test)]
mod tests;
