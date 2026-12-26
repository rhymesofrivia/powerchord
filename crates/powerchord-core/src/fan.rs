use serde::{Deserialize, Serialize};

/// Single temperature-to-fan-duty control point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanPoint {
    pub temp_c: u8,
    pub speed_pct: u8,
}

impl FanPoint {
    pub const fn new(temp_c: u8, speed_pct: u8) -> Self {
        Self { temp_c, speed_pct }
    }
}

/// Upper bounds accepted from clients and config files.
pub const MAX_FAN_POINTS: usize = 32;
pub const MAX_HYSTERESIS_C: u8 = 20;

/// Lowest duty any curve may command at a given temperature.
///
/// The curve editor can draw a flat or even all-zero curve, so a hot machine is protected here
/// rather than by rejecting the curve. The ramp stays below every built-in curve.
fn thermal_floor_pct(temp_c: f32) -> u8 {
    const START: (f32, f32) = (75.0, 30.0);
    const END: (f32, f32) = (95.0, 90.0);
    if temp_c < START.0 {
        0
    } else if temp_c < END.0 {
        let ratio = (temp_c - START.0) / (END.0 - START.0);
        (START.1 + ratio * (END.1 - START.1)).round() as u8
    } else {
        // Also reached by NaN, which must never slow a fan down.
        END.1 as u8
    }
}

/// Piecewise-linear fan curve with cooling hysteresis to prevent rapid speed hunting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve {
    pub points: Vec<FanPoint>,
    #[serde(default = "default_hysteresis_c")]
    pub hysteresis_c: u8,
}

const fn default_hysteresis_c() -> u8 {
    3
}

impl FanCurve {
    /// Creates a new fan curve, sorting control points by temperature and clamping speeds.
    pub fn new(points: Vec<FanPoint>, hysteresis_c: u8) -> Self {
        let mut curve = Self {
            points,
            hysteresis_c,
        };
        curve.normalize();
        curve
    }

    /// Sorts points ascending by temperature, deduplicates equal temperatures (keeping last),
    /// and clamps temperature and speed percentages to valid ranges.
    pub fn normalize(&mut self) {
        for point in &mut self.points {
            point.temp_c = point.temp_c.min(100);
            point.speed_pct = point.speed_pct.min(100);
        }
        self.points.sort_by_key(|p| p.temp_c);
        let mut deduped: Vec<FanPoint> = Vec::with_capacity(self.points.len());
        for point in self.points.drain(..) {
            if let Some(last) = deduped.last_mut() {
                if last.temp_c == point.temp_c {
                    *last = point;
                    continue;
                }
            }
            deduped.push(point);
        }
        self.points = deduped;
    }

    /// Returns a normalized copy of this curve.
    pub fn normalized(&self) -> Self {
        let mut clone = self.clone();
        clone.normalize();
        clone
    }

    /// Checks the shape of a curve received from a client or read from disk.
    pub fn validate(&self) -> Result<(), String> {
        if self.points.len() > MAX_FAN_POINTS {
            return Err(format!("fan eğrisi en fazla {MAX_FAN_POINTS} nokta içerebilir"));
        }
        if self.hysteresis_c > MAX_HYSTERESIS_C {
            return Err(format!("fan histerezisi en fazla {MAX_HYSTERESIS_C}°C olabilir"));
        }
        let points = self.normalized().points;
        if points.len() < 2 {
            return Err("fan eğrisi farklı sıcaklıklarda en az 2 nokta içermeli".to_string());
        }
        if points.windows(2).any(|pair| pair[1].speed_pct < pair[0].speed_pct) {
            return Err("fan hızı sıcaklık arttıkça azalamaz".to_string());
        }
        Ok(())
    }

    /// Balanced CPU fan curve for everyday use.
    pub fn default_cpu() -> Self {
        Self::new(
            vec![
                FanPoint::new(35, 20),
                FanPoint::new(50, 35),
                FanPoint::new(65, 58),
                FanPoint::new(75, 78),
                FanPoint::new(85, 100),
            ],
            3,
        )
    }

    /// Balanced GPU fan curve for everyday use.
    pub fn default_gpu() -> Self {
        Self::new(
            vec![
                FanPoint::new(40, 20),
                FanPoint::new(55, 38),
                FanPoint::new(68, 60),
                FanPoint::new(78, 82),
                FanPoint::new(86, 100),
            ],
            3,
        )
    }

    /// Quiet, sustainable CPU curve tuned for GPU-bound local LLM inference.
    pub fn quiet_llm_cpu() -> Self {
        Self::new(
            vec![
                FanPoint::new(40, 22),
                FanPoint::new(55, 32),
                FanPoint::new(68, 48),
                FanPoint::new(78, 68),
                FanPoint::new(86, 92),
            ],
            3,
        )
    }

    /// Sustainable GPU curve tuned for 90W RTX 4060 local LLM inference.
    pub fn quiet_llm_gpu() -> Self {
        Self::new(
            vec![
                FanPoint::new(40, 25),
                FanPoint::new(55, 40),
                FanPoint::new(66, 56),
                FanPoint::new(75, 72),
                FanPoint::new(84, 95),
            ],
            3,
        )
    }

    /// Fan duty cycle (%) for a raw temperature value without hysteresis, never below the
    /// thermal safety floor.
    pub fn interpolate(&self, temp_c: f32) -> u8 {
        self.interpolate_points(temp_c).max(thermal_floor_pct(temp_c))
    }

    fn interpolate_points(&self, temp_c: f32) -> u8 {
        let normalized = self.normalized();
        if normalized.points.is_empty() {
            return 35;
        }
        if temp_c <= normalized.points[0].temp_c as f32 {
            return normalized.points[0].speed_pct;
        }
        let last = normalized.points[normalized.points.len() - 1];
        if temp_c >= last.temp_c as f32 {
            return last.speed_pct;
        }

        for pair in normalized.points.windows(2) {
            let p0 = pair[0];
            let p1 = pair[1];
            let t0 = p0.temp_c as f32;
            let t1 = p1.temp_c as f32;
            if temp_c >= t0 && temp_c <= t1 {
                let span = (t1 - t0).max(f32::EPSILON);
                let ratio = (temp_c - t0) / span;
                let pct = p0.speed_pct as f32 + ratio * (p1.speed_pct as f32 - p0.speed_pct as f32);
                return pct.round().clamp(0.0, 100.0) as u8;
            }
        }

        last.speed_pct
    }
}

/// Target duty per fan. `None` leaves that fan to the firmware, which is not the same as 0 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanCommand {
    pub cpu: Option<u8>,
    pub gpu: Option<u8>,
}

impl FanCommand {
    /// The firmware controls every fan.
    pub const FIRMWARE: Self = Self {
        cpu: None,
        gpu: None,
    };
    pub const MAX: Self = Self {
        cpu: Some(100),
        gpu: Some(100),
    };
}

/// Stateful evaluator applying cooling hysteresis to a `FanCurve`.
#[derive(Debug, Clone, Default)]
pub struct FanCurveState {
    effective_temp_c: Option<f32>,
}

impl FanCurveState {
    pub fn new() -> Self {
        Self {
            effective_temp_c: None,
        }
    }

    /// Evaluates target fan percentage (%) with immediate rise and hysteresis-gated fall.
    pub fn evaluate(&mut self, curve: &FanCurve, current_temp_c: f32) -> u8 {
        let next_effective = match self.effective_temp_c {
            None => current_temp_c,
            Some(prev) if current_temp_c > prev => current_temp_c,
            Some(prev) if current_temp_c <= prev - curve.hysteresis_c as f32 => current_temp_c,
            Some(prev) => prev,
        };
        self.effective_temp_c = Some(next_effective);
        curve.interpolate(next_effective)
    }

    pub fn effective_temp_c(&self) -> Option<f32> {
        self.effective_temp_c
    }

    pub fn reset(&mut self) {
        self.effective_temp_c = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_linearly_between_points() {
        let curve = FanCurve::new(
            vec![
                FanPoint::new(40, 20),
                FanPoint::new(60, 60),
                FanPoint::new(80, 100),
            ],
            3,
        );
        assert_eq!(curve.interpolate(30.0), 20);
        assert_eq!(curve.interpolate(40.0), 20);
        assert_eq!(curve.interpolate(50.0), 40);
        assert_eq!(curve.interpolate(70.0), 80);
        assert_eq!(curve.interpolate(95.0), 100);
    }

    #[test]
    fn normalizes_unsorted_and_duplicate_points() {
        let curve = FanCurve::new(
            vec![
                FanPoint::new(80, 120),
                FanPoint::new(40, 20),
                FanPoint::new(40, 25),
                FanPoint::new(60, 55),
            ],
            3,
        );
        assert_eq!(curve.points.len(), 3);
        assert_eq!(curve.points[0], FanPoint::new(40, 25));
        assert_eq!(curve.points[2], FanPoint::new(80, 100));
    }

    #[test]
    fn hysteresis_holds_speed_on_small_temp_drop_and_steps_down_past_threshold() {
        let curve = FanCurve::new(vec![FanPoint::new(40, 20), FanPoint::new(80, 100)], 3);
        let mut state = FanCurveState::new();

        // Rise immediately to 70°C -> 80%
        assert_eq!(state.evaluate(&curve, 60.0), 60);
        assert_eq!(state.evaluate(&curve, 70.0), 80);
        assert_eq!(state.effective_temp_c(), Some(70.0));

        // Drop by 2°C (< 3°C hysteresis): stay at 70°C effective (80%)
        assert_eq!(state.evaluate(&curve, 68.0), 80);
        assert_eq!(state.effective_temp_c(), Some(70.0));

        // Drop by 2.9°C (< 3°C hysteresis): still hold
        assert_eq!(state.evaluate(&curve, 67.1), 80);

        // Drop by 3°C (<= 67°C): step down immediately
        assert_eq!(state.evaluate(&curve, 67.0), 74);
        assert_eq!(state.effective_temp_c(), Some(67.0));
    }

    #[test]
    fn independent_cpu_and_gpu_curve_states() {
        let cpu_curve = FanCurve::default_cpu();
        let gpu_curve = FanCurve::default_gpu();
        let mut cpu_state = FanCurveState::new();
        let mut gpu_state = FanCurveState::new();

        let cpu_pct = cpu_state.evaluate(&cpu_curve, 75.0);
        let gpu_pct = gpu_state.evaluate(&gpu_curve, 40.0);
        assert_eq!(cpu_pct, 78);
        assert_eq!(gpu_pct, 20);
    }

    #[test]
    fn empty_curve_returns_safe_fallback() {
        let curve = FanCurve::new(vec![], 3);
        assert_eq!(curve.interpolate(65.0), 35);
    }
    #[test]
    fn built_in_curves_are_valid_and_unchanged_by_the_floor() {
        for curve in [
            FanCurve::default_cpu(),
            FanCurve::default_gpu(),
            FanCurve::quiet_llm_cpu(),
            FanCurve::quiet_llm_gpu(),
        ] {
            assert_eq!(curve.validate(), Ok(()));
            for temp in 0..=110 {
                let temp = temp as f32;
                assert_eq!(curve.interpolate(temp), curve.interpolate_points(temp), "{temp}°C");
            }
        }
    }

    #[test]
    fn no_curve_can_command_low_speed_when_hot() {
        let editor_flat_zero = FanCurve::new(vec![FanPoint::new(30, 0), FanPoint::new(95, 0)], 3);
        assert_eq!(editor_flat_zero.validate(), Ok(()), "the editor can produce this");
        for curve in [
            editor_flat_zero,
            FanCurve::new(vec![], 3),
            FanCurve::new(vec![FanPoint::new(50, 10)], 3),
            FanCurve::new(vec![FanPoint::new(40, 100), FanPoint::new(90, 0)], 3),
        ] {
            assert!(curve.interpolate(85.0) >= 60);
            assert!(curve.interpolate(95.0) >= 90);
            assert!(curve.interpolate(f32::NAN) >= 90);
        }
    }

    #[test]
    fn rejects_malformed_curves() {
        let ramp = |n: u8| (0..n).map(|i| FanPoint::new(i, i)).collect::<Vec<_>>();
        assert!(FanCurve::new(vec![], 3).validate().is_err());
        assert!(FanCurve::new(ramp(1), 3).validate().is_err());
        let duplicates = vec![FanPoint::new(50, 10), FanPoint::new(50, 20)];
        assert!(FanCurve { points: duplicates, hysteresis_c: 3 }.validate().is_err());
        let falling = vec![FanPoint::new(40, 50), FanPoint::new(80, 40)];
        assert!(FanCurve::new(falling, 3).validate().is_err());
        assert!(FanCurve::new(ramp(33), 3).validate().is_err());
        assert!(FanCurve::new(ramp(32), 200).validate().is_err());
        assert!(FanCurve::new(ramp(32), 3).validate().is_ok());
    }
}
