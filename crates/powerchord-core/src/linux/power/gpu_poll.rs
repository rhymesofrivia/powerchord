//! How often an awake GPU is asked anything.
//!
//! Every driver query restarts the autosuspend timer, so asking once a second would by itself
//! keep an unused GPU awake for good. Without a reason to look, the pause grows step by step.

use std::collections::BTreeSet;

use super::*;

/// Ticks (about seconds) between looks at a GPU nobody seems to use.
const BACKOFF_TICKS: [u32; 3] = [15, 30, 60];
/// Minimum GPU utilization percent counted as active use.
const ACTIVE_GPU_USAGE_PCT: f32 = 1.0;

#[derive(Default)]
pub(super) struct GpuPoll {
    step: usize,
    ticks_left: u32,
    due: bool,
    /// Last sample, shown until the next one.
    sample: Option<NvmlTelemetry>,
    /// When it was taken.
    sampled_at: Duration,
    /// Releasable client PIDs already checked by an NVML query in the current awake period.
    checked_pids: BTreeSet<u32>,
}

impl GpuPoll {
    /// Forget everything: the GPU slept, was swapped, or somebody started using it.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn advance(&mut self, wanted: bool) {
        if wanted {
            (self.step, self.ticks_left, self.due) = (0, 0, true);
            return;
        }
        self.due = self.ticks_left == 0;
        if self.due {
            self.ticks_left = BACKOFF_TICKS[self.step];
            self.step = (self.step + 1).min(BACKOFF_TICKS.len() - 1);
        }
        self.ticks_left -= 1;
    }
}

impl LinuxStandardBackend {
    /// Whether the GPU stays awake regardless of us: policy, an attached screen or a client
    /// showing real activity. Desktop components and idle 0 MB fd-only apps do not count.
    pub(super) fn gpu_is_needed(&self) -> bool {
        if self.config.active_profile().dgpu_policy == DgpuPolicy::Active
            || self
                .power
                .selected
                .as_ref()
                .is_some_and(|g| g.connectors.iter().any(|c| c.connected))
        {
            return true;
        }
        let sample = self.power.gpu_poll.sample.as_ref();
        if sample.and_then(|s| s.gpu_usage_pct).is_some_and(|u| u >= ACTIVE_GPU_USAGE_PCT) {
            return true;
        }
        self.telemetry
            .dgpu_processes
            .iter()
            .filter(|p| p.releasable && !p.name.starts_with("nvidia-"))
            .any(|p| {
                p.vram_mb > 0
                    || !self.power.gpu_poll.checked_pids.contains(&p.pid)
                    || sample.is_some_and(|s| s.processes.iter().any(|(pid, _)| *pid == p.pid))
            })
    }

    /// Whether a fan curve is to be followed. One that cannot be written needs no temperature. An
    /// interface that refused a speed is tried again and does need it.
    fn curve_needs_temperature(&self) -> bool {
        !self.read_only
            && self.config.active_profile().fan_mode == FanMode::Custom
            && self.fan_interface_answers()
    }

    /// Telemetry of the awake GPU. Returns the previous sample while backing off.
    pub(in crate::linux) fn poll_gpu_telemetry(&mut self) -> Option<NvmlTelemetry> {
        let is_cooled = self.power.fan_gpu_bdf() == self.dgpu_bdf.as_deref();
        let wanted = (is_cooled && self.curve_needs_temperature()) || self.gpu_is_needed();
        self.power.gpu_poll.advance(wanted);
        if self.power.gpu_poll.due {
            self.power.gpu_poll.sampled_at = self.sampled_at;
            self.power.gpu_poll.sample = match self.awake_nvml() {
                Ok((gpu, api)) => api.query_telemetry(&gpu.bdf),
                Err(_) => None,
            };
            self.power.gpu_poll.checked_pids = self
                .scan_proc_nvidia_processes()
                .into_iter()
                .filter(|p| p.releasable && !p.name.starts_with("nvidia-"))
                .map(|p| p.pid)
                .collect();
        } else if let Some(sample) = &mut self.power.gpu_poll.sample {
            let proc_root = &self.proc_root;
            sample.processes.retain(|(pid, _)| proc_root.join(pid.to_string()).exists());
            self.power.gpu_poll.checked_pids.retain(|pid| proc_root.join(pid.to_string()).exists());
        }
        self.power.gpu_poll.sample.clone()
    }

    /// Whether anything may be read from the GPU in this pass, by driver or through its sensors.
    pub(in crate::linux) fn may_ask_gpu(&self) -> bool {
        self.gpu_power == GpuPower::Active && self.power.gpu_poll.due
    }

    /// The other GPUs whose sensors may be read in this pass. Each has a pace of its own. Call once
    /// per pass.
    pub(in crate::linux) fn other_gpus_to_ask(&mut self) -> Vec<String> {
        let mut due = Vec::new();
        let cooled = self.power.fan_gpu_bdf().filter(|_| self.curve_needs_temperature());
        let cooled = cooled.map(str::to_string);
        for gpu in &self.power.gpus {
            if Some(&gpu.bdf) == self.dgpu_bdf.as_ref() {
                continue;
            }
            let poll = self.power.other_polls.entry(gpu.bdf.clone()).or_default();
            let status = gpu.runtime_status.as_deref();
            if GpuPower::from_runtime_status(status, true) != GpuPower::Active {
                // Waking up is worth an immediate look.
                poll.reset();
                continue;
            }
            // A screen keeps it awake anyway.
            let has_screen = gpu.connectors.iter().any(|c| c.connected);
            poll.advance(has_screen || Some(&gpu.bdf) == cooled.as_ref());
            if poll.due {
                due.push(gpu.bdf.clone());
            }
        }
        due
    }

    /// Power state and current driver temperature of the GPU that the laptop's own fan cools.
    /// `selected_temp` is that of the selected GPU, which usually is the same one.
    pub(in crate::linux) fn read_fan_gpu(
        &mut self,
        selected_temp: Option<(f32, Duration)>,
    ) -> (GpuPower, Option<(f32, Duration)>) {
        let Some(gpu) = self.power.fan_gpu.clone() else {
            return (GpuPower::Absent, None);
        };
        if Some(&gpu.bdf) == self.dgpu_bdf.as_ref() {
            return (self.gpu_power, selected_temp);
        }
        let known = self.power.gpus.iter().find(|g| g.bdf == gpu.bdf);
        let power = known.map_or(GpuPower::Suspended, |g| {
            GpuPower::from_runtime_status(g.runtime_status.as_deref(), true)
        });
        if power != GpuPower::Active || !self.curve_needs_temperature() {
            return (power, None);
        }
        let telemetry = self.open_nvml(&gpu).ok().and_then(|api| api.query_telemetry(&gpu.bdf));
        self.release_nvml_if_idle_policy();
        (power, telemetry.and_then(|t| t.temp_c).map(|temp| (temp, Duration::ZERO)))
    }

    /// Age of what `poll_gpu_telemetry` returned.
    pub(in crate::linux) fn gpu_telemetry_age(&self) -> Duration {
        self.sampled_at.saturating_sub(self.power.gpu_poll.sampled_at)
    }

    /// Per-tick look at the power limit, as often as the telemetry or when a decision is due.
    pub(in crate::linux) fn observe_gpu_power(&mut self) {
        if self.power.gpu_poll.due || self.power.gpu_power.decision_due() {
            self.reconcile_gpu_power();
            self.reconcile_gpu_clock_cap();
        }
    }
}
