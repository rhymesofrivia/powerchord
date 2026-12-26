//! Injectable time source and suspend detection.

use std::time::Duration;

/// Two views of time since boot. Their difference only grows while the system is suspended.
pub trait Clock: Send {
    /// `CLOCK_MONOTONIC`: stops during system suspend.
    fn monotonic(&self) -> Duration;
    /// `CLOCK_BOOTTIME`: keeps counting during system suspend. Used for sample ages.
    fn boottime(&self) -> Duration;
}

/// Kernel clocks.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

fn clock_gettime(id: libc::clockid_t) -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
    if unsafe { libc::clock_gettime(id, &mut ts) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

impl Clock for SystemClock {
    fn monotonic(&self) -> Duration {
        clock_gettime(libc::CLOCK_MONOTONIC)
    }

    fn boottime(&self) -> Duration {
        clock_gettime(libc::CLOCK_BOOTTIME)
    }
}

/// Reports a resume when the suspended time grew since the previous poll.
///
/// The clocks are read one after the other, so a long preemption between the reads can cause a
/// false positive. That only leads to one redundant fan write.
#[derive(Debug, Clone)]
pub struct ResumeDetector {
    suspended: Duration,
}

impl ResumeDetector {
    const THRESHOLD: Duration = Duration::from_millis(100);

    pub fn new(clock: &dyn Clock) -> Self {
        Self {
            suspended: Self::suspended_time(clock),
        }
    }

    fn suspended_time(clock: &dyn Clock) -> Duration {
        let monotonic = clock.monotonic();
        clock.boottime().saturating_sub(monotonic)
    }

    /// Returns `true` once for each suspend/resume cycle completed since the last call.
    pub fn poll(&mut self, clock: &dyn Clock) -> bool {
        let now = Self::suspended_time(clock);
        let resumed = now.saturating_sub(self.suspended) > Self::THRESHOLD;
        self.suspended = now;
        resumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fake(Cell<u64>, Cell<u64>);

    impl Clock for Fake {
        fn monotonic(&self) -> Duration {
            Duration::from_secs(self.0.get())
        }
        fn boottime(&self) -> Duration {
            Duration::from_secs(self.1.get())
        }
    }

    #[test]
    fn only_suspended_time_counts_as_a_resume() {
        let clock = Fake(Cell::new(10), Cell::new(500));
        let mut detector = ResumeDetector::new(&clock);
        assert!(!detector.poll(&clock));
        clock.0.set(60);
        clock.1.set(550);
        assert!(!detector.poll(&clock), "a slow tick is not a resume");
        clock.0.set(61);
        clock.1.set(9000);
        assert!(detector.poll(&clock));
        assert!(!detector.poll(&clock), "one resume is reported once");
    }

    #[test]
    fn kernel_clocks_advance_and_agree() {
        let clock = SystemClock;
        // In this order: on a machine that never slept, the later reading is the larger one.
        let monotonic = clock.monotonic();
        assert!(monotonic > Duration::ZERO);
        assert!(clock.boottime() >= monotonic);
    }
}
