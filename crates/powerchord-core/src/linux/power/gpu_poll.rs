//! How often an awake GPU is asked anything.
//!
//! Every driver query restarts the autosuspend timer, so asking once a second would by itself
//! keep an unused GPU awake for good. Without a reason to look, the pause grows step by step.

use super::*;

/// Ticks (about seconds) between looks at a GPU nobody seems to use.
const BACKOFF_TICKS: [u32; 3] = [15, 30, 60];

#[derive(Default)]
pub(super) struct GpuPoll {
    step: usize,
    ticks_left: u32,
    due: bool,
    /// Last sample, shown until the next one.
    sample: Option<NvmlTelemetry>,
    /// When it was taken.
    sampled_at: Duration,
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
    /// Whether the GPU stays awake regardless of us: policy, an attached screen or a client.
    /// Desktop components keep device files open without using the GPU, so they do not count.
    pub(super) fn gpu_is_needed(&self) -> bool {
        self.config.active_profile().dgpu_policy == DgpuPolicy::Active
            || self
                .power
                .selected
                .as_ref()
                .is_some_and(|g| g.connectors.iter().any(|c| c.connected))
            || self
                .telemetry
                .dgpu_processes
                .iter()
                .any(|p| p.releasable && !p.name.starts_with("nvidia-"))
    }

    /// Telemetry of the awake GPU. Returns the previous sample while backing off.
    pub(in crate::linux) fn poll_gpu_telemetry(&mut self) -> Option<NvmlTelemetry> {
        let curve_needs_temperature = self.capabilities.has_custom_fan_curve
            && self.config.active_profile().fan_mode == FanMode::Custom;
        let wanted = curve_needs_temperature || self.gpu_is_needed();
        self.power.gpu_poll.advance(wanted);
        if self.power.gpu_poll.due {
            self.power.gpu_poll.sampled_at = self.sampled_at;
            self.power.gpu_poll.sample = match self.awake_nvml() {
                Ok((gpu, api)) => api.query_telemetry(&gpu.bdf),
                Err(_) => None,
            };
        } else if let Some(sample) = &mut self.power.gpu_poll.sample {
            let proc_root = &self.proc_root;
            sample.processes.retain(|(pid, _)| proc_root.join(pid.to_string()).exists());
        }
        self.power.gpu_poll.sample.clone()
    }

    /// Age of what `poll_gpu_telemetry` returned.
    pub(in crate::linux) fn gpu_telemetry_age(&self) -> Duration {
        self.sampled_at.saturating_sub(self.power.gpu_poll.sampled_at)
    }

    /// Per-tick look at the power limit, as often as the telemetry or when a decision is due.
    pub(in crate::linux) fn observe_gpu_power(&mut self) {
        if self.power.gpu_poll.due || self.power.gpu_power.decision_due() {
            self.reconcile_gpu_power();
        }
    }
}
