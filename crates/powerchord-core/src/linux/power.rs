//! Power, GPU, battery and platform control paths of `LinuxStandardBackend`.
//!
//! Every entry point (CLI, IPC, D-Bus profile switches, automation, revalidation) ends up in the
//! same functions, so they share one set of validation and readback rules.

use super::*;
use crate::acer::unsupported;
use crate::battery::{read_battery_summary, BatterySummary, ChargeLimitInfo};
use crate::control::{
    control_id, sysfs_write, write_verified, ControlReport, ControlState, ControlStatus,
    WriteResult,
};
use crate::cpu::{self, CpuPowerMonitor};
use crate::gpu::{
    enumerate_gpus, pci_dir, pci_identity, read_connectors, topology_fingerprint, GpuDevice, VENDOR_AMD,
    VENDOR_NVIDIA,
};
use crate::gpu_power::{
    GpuPowerController, GpuPowerRequest, HwmonPort, NvmlPort, PowerLimitPort,
};
use crate::gpu_usage::ensure_unused;
use crate::platform::{
    self, finish_write, run_command, validate_brightness, CommandRunner, DeepPowerSave,
};
use crate::process::{terminate_verified, ProcessIdentity, TerminateError};
use gpu_access::PortError;
use gpu_poll::GpuPoll;

mod gpu_access;
mod gpu_poll;

/// State owned by the power paths, kept apart from sensors, fans and displays.
pub(super) struct PowerRuntime {
    gpus: Vec<GpuDevice>,
    /// The GPU behind the legacy single-dGPU fields. Kept while it is removed from the bus on
    /// our own request, so it can be brought back.
    selected: Option<GpuDevice>,
    gpu_power: GpuPowerController,
    gpu_poll: GpuPoll,
    cpu_power: CpuPowerMonitor,
    battery: BatterySummary,
    /// Cached: some vendor drivers log every read of this attribute.
    charge_limit: Option<ChargeLimitInfo>,
    states: Vec<ControlState>,
    deep_power_save: DeepPowerSave,
    process_ids: BTreeMap<u32, ProcessIdentity>,
    topology: Vec<String>,
    last_ac: Option<bool>,
    runner: Option<CommandRunner>,
}

impl PowerRuntime {
    pub(super) fn new(sysfs_root: &Path, gpus: Vec<GpuDevice>) -> Self {
        let mut runtime = Self {
            selected: gpus.iter().find(|g| g.selected).cloned(),
            gpus,
            gpu_power: GpuPowerController::default(),
            gpu_poll: GpuPoll::default(),
            cpu_power: CpuPowerMonitor::default(),
            battery: BatterySummary::default(),
            charge_limit: None,
            states: Vec::new(),
            deep_power_save: DeepPowerSave::default(),
            process_ids: BTreeMap::new(),
            topology: topology_fingerprint(sysfs_root),
            last_ac: None,
            // Tools such as `iw` act on the live system, so never run them for a fake tree.
            runner: (sysfs_root == Path::new("/sys")).then_some(run_command as CommandRunner),
        };
        runtime.gpu_power.bind(runtime.selected.as_ref().map(GpuDevice::identity));
        runtime.cpu_power.rediscover(sysfs_root);
        runtime
    }

    /// External power as far as it is known. Unknown is neither AC nor battery.
    pub(super) fn external_power(&self) -> Option<bool> {
        self.battery.external_power
    }

    pub(super) fn is_nvidia(&self) -> bool {
        self.selected.as_ref().is_some_and(|g| g.vendor_id == VENDOR_NVIDIA)
    }

    /// Replaces all states with the ids being published.
    fn publish(&mut self, states: Vec<ControlState>) {
        self.states.retain(|old| !states.iter().any(|new| new.id == old.id));
        self.states.extend(states);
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
        let gpus = enumerate_gpus(&self.sysfs_root);
        let ids = |list: &[GpuDevice]| list.iter().map(GpuDevice::identity).collect::<Vec<_>>();
        let gpus_changed = ids(&gpus) != ids(&self.power.gpus);
        let found = gpus.iter().find(|g| g.selected).cloned();
        self.power.gpus = gpus;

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
                self.device.dgpu_model = dgpu_model_label(found.as_ref());
            }
            self.dgpu_bdf = found.as_ref().map(|g| g.bdf.clone());
            self.dgpu_card_name = found.as_ref().and_then(|g| g.card.clone());
            self.dgpu_audio_bdf = find_dgpu_audio(&self.sysfs_root, self.dgpu_bdf.as_deref());
            self.capabilities.has_dgpu = found.is_some();
            self.capabilities.dgpu_wired_outputs = external_outputs(found.as_ref());
            self.power.gpu_power.bind(found.as_ref().map(GpuDevice::identity));
            self.power.selected = found;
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

        // The platform profile goes first: firmware may reset CPU preferences when it changes.
        let mut states =
            vec![platform::apply_platform_profile(root, profile.platform_profile, read_only)];
        states.extend(cpu::apply_epp(root, profile.cpu_epp, read_only));
        states.push(cpu::apply_boost(root, profile.cpu_boost, read_only));
        states.extend(self.power.deep_power_save.apply(
            root,
            profile.deep_power_save,
            read_only,
            self.power.runner,
        ));
        self.power.publish(states);
        self.apply_gpu_controls(profile);
    }

    fn apply_gpu_controls(&mut self, profile: &ChordProfile) {
        self.apply_dgpu_policy(profile);
        self.power.gpu_power.request_apply();
        self.reconcile_gpu_power();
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
            _ => ("keyboard", caps.has_four_zone_rgb),
        };
        if !supported {
            return;
        }
        let mut state = ControlState::new(id, device, "choice", "vendor");
        state.requested = Some(requested.into());
        state.selected = state.requested.clone();
        let unverified = self.vendor.as_ref().is_some_and(|v| v.is_unverified(id));
        let state = match result {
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
        self.release_nvml_if_idle_policy();
        result.map_err(|why| {
            CoreError::InvalidParameter(format!("GPU saat kilidi sıfırlanamadı: {why}"))
        })
    }

    /// Puts the original power limit back on shutdown. A sleeping GPU is not woken for this.
    pub(super) fn restore_gpu_power(&mut self) {
        if !self.read_only && self.power.gpu_power.owns_limit() {
            let _ = self.with_power_port(|ctl, port| ctl.release(port));
        }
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
        state.observed = info.enabled.map(|e| on_off(e).into());
        let explicit = info.kind == crate::battery::ChargeLimitKind::PercentThreshold;
        let note = (!explicit)
            .then(|| "şarjın durduğu yüzdeyi firmware belirler; %80 olmayabilir".to_string());
        Some(if state.observed.is_none() {
            let why = "bataryanın durumu okunamıyor veya bataryalar birbirinden farklı";
            state.finish(ControlStatus::Unverified, Some(why.to_string()))
        } else if state.observed == state.requested {
            state.selected = state.requested.clone();
            state.applied = state.requested.clone();
            state.finish(ControlStatus::Applied, note)
        } else {
            let why = "kayıtlı tercih donanımdaki durumdan farklı; istenirse yeniden ayarlayın";
            state.finish(ControlStatus::Deferred, Some(why.to_string()))
        })
    }

    // ---- processes ---------------------------------------------------------------------------

    /// Remembers who the listed PIDs are, so a later release request cannot hit a reused PID.
    pub(super) fn remember_dgpu_processes(&mut self, processes: &[DgpuProcess]) {
        self.power.process_ids = processes
            .iter()
            .filter_map(|p| Some((p.pid, ProcessIdentity::read(&self.proc_root, p.pid)?)))
            .filter(|(pid, id)| processes.iter().any(|p| p.pid == *pid && p.name == id.name))
            .collect();
    }

    pub(super) fn terminate_dgpu_process(&self, pid: u32) -> Result<(), CoreError> {
        let expected = self.power.process_ids.get(&pid).ok_or(CoreError::ProcessNotFound(pid))?;
        terminate_verified(&self.proc_root, pid, expected).map_err(|err| match err {
            TerminateError::Gone => CoreError::ProcessNotFound(pid),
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
        warnings.extend(self.power.gpu_power.warning().map(str::to_string));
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
            controls.push(
                ControlState::new(control_id::GPU_CLOCK_LIMIT, &gpu.identity(), "MHz", "nvml")
                    .finish(
                        ControlStatus::FirmwareDefault,
                        Some(
                            "PowerChord saat sınırı yazmaz; eski bir sürümden kalan kilit \
                             'powerchord gpu-reset-clocks' ile kaldırılabilir"
                                .to_string(),
                        ),
                    ),
            );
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
