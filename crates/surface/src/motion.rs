use std::collections::BTreeMap;

use crate::binding::Modifier;
use crate::settings::{MotionSettings, Tuning};

pub const MAX_ACCELERATION: f64 = 25.0;
pub const MAX_TICKS: i32 = 1000;

#[derive(Clone, Debug, Default)]
pub struct Accelerator {
    last_tick_ms: BTreeMap<String, f64>,
}

impl Accelerator {
    pub fn acceleration(&mut self, target: &str, now_ms: f64, tuning: &Tuning, motion: &MotionSettings) -> f64 {
        let t = tuning.sanitized();
        let min = t.acceleration_min.max(0.1);
        let global = if motion.acceleration.is_finite() { motion.acceleration.clamp(0.1, 4.0) } else { 1.0 };
        let max = (t.acceleration_max * t.acceleration * global).clamp(min, MAX_ACCELERATION.max(min));
        let prev = self.last_tick_ms.insert(target.to_string(), now_ms);
        let Some(prev) = prev else { return min };
        let gap = now_ms - prev;
        if !gap.is_finite() {
            return min;
        }
        let (fast, slow) = (f64::from(t.fast_ms), f64::from(t.slow_ms));
        if gap >= slow {
            return min;
        }
        if gap <= fast {
            return max;
        }
        let x = (slow - gap) / (slow - fast);
        min + (max - min) * x * x
    }

    pub fn reset(&mut self, target: &str) {
        self.last_tick_ms.remove(target);
    }
}

pub fn modifier_factor(held: &[Modifier], motion: &MotionSettings) -> f64 {
    let d = MotionSettings::default();
    if held.contains(&Modifier::Fine) {
        if motion.fine.is_finite() { motion.fine.clamp(0.01, 1.0) } else { d.fine }
    } else if held.contains(&Modifier::Coarse) {
        if motion.coarse.is_finite() { motion.coarse.clamp(1.0, 20.0) } else { d.coarse }
    } else {
        1.0
    }
}

pub fn delta(ticks: i32, step: f64, acceleration: f64, modifier: f64, tuning: &Tuning, motion: &MotionSettings, max_delta: f64) -> f64 {
    let t = tuning.sanitized();
    let ticks = ticks.clamp(-MAX_TICKS, MAX_TICKS);
    let invert = motion.invert ^ t.invert;
    let ticks = f64::from(if invert { -ticks } else { ticks });
    let global = if motion.speed.is_finite() { motion.speed } else { 1.0 };
    let speed = (global * t.speed).clamp(0.01, 5.0);
    let d = ticks * step * speed * acceleration * modifier;
    if !d.is_finite() {
        return 0.0;
    }
    let lim = if max_delta.is_finite() && max_delta > 0.0 { max_delta } else { 0.0 };
    d.clamp(-lim, lim)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit() -> MotionSettings {
        MotionSettings { speed: 1.0, acceleration: 1.0, ..MotionSettings::default() }
    }

    #[test]
    fn first_and_slow_ticks_get_the_floor_fast_ticks_the_ceiling() {
        let (t, m) = (Tuning::default(), unit());
        let mut a = Accelerator::default();
        assert_eq!(a.acceleration("x", 0.0, &t, &m), 1.0, "first tick");
        assert_eq!(a.acceleration("x", 1000.0, &t, &m), 1.0, "slow");
        assert_eq!(a.acceleration("x", 1010.0, &t, &m), 10.0, "fast");
        let mid = a.acceleration("x", 1010.0 + 110.0, &t, &m);
        assert!((mid - (1.0 + 9.0 * 0.25)).abs() < 1e-9, "{mid}");
        assert_eq!(a.acceleration("y", 1121.0, &t, &m), 1.0);
        a.reset("x");
        assert_eq!(a.acceleration("x", 1122.0, &t, &m), 1.0);
    }

    #[test]
    fn ceiling_scales_with_both_multipliers_and_is_capped() {
        let t = Tuning { acceleration: 4.0, acceleration_max: 15.0, ..Tuning::default() };
        let m = MotionSettings { acceleration: 4.0, ..unit() };
        let mut a = Accelerator::default();
        a.acceleration("x", 0.0, &t, &m);
        assert_eq!(a.acceleration("x", 1.0, &t, &m), MAX_ACCELERATION);
        let calm = Tuning { acceleration: 0.1, acceleration_max: 1.0, acceleration_min: 2.0, ..Tuning::default() };
        a.acceleration("y", 0.0, &calm, &m);
        assert_eq!(a.acceleration("y", 1.0, &calm, &m), 2.0, "never below the floor");
    }

    #[test]
    fn time_going_backwards_or_nan_is_harmless() {
        let (t, m) = (Tuning::default(), unit());
        let mut a = Accelerator::default();
        a.acceleration("x", 100.0, &t, &m);
        assert_eq!(a.acceleration("x", 50.0, &t, &m), 10.0, "negative gap counts as fast");
        assert_eq!(a.acceleration("x", f64::NAN, &t, &m), 1.0);
        assert_eq!(a.acceleration("x", 10.0, &t, &m), 1.0, "after NaN: no usable gap");
    }

    #[test]
    fn deltas_speed_invert_modifiers_and_limits() {
        let (t, m) = (Tuning::default(), unit());
        assert!((delta(3, 0.01, 1.0, 1.0, &t, &m, 10.0) - 0.03).abs() < 1e-12);
        let slow = Tuning { speed: 0.5, ..t.clone() };
        assert!((delta(2, 1.0, 1.0, 1.0, &slow, &m, 100.0) - 1.0).abs() < 1e-12);
        let inv = Tuning { invert: true, ..t.clone() };
        assert_eq!(delta(1, 1.0, 1.0, 1.0, &inv, &m, 100.0), -1.0);
        let both = MotionSettings { invert: true, ..m.clone() };
        assert_eq!(delta(1, 1.0, 1.0, 1.0, &inv, &both, 100.0), 1.0, "global XOR per value");
        assert_eq!(delta(1, 1.0, 1.0, modifier_factor(&[Modifier::Fine], &m), &t, &m, 100.0), 0.25);
        assert_eq!(delta(1, 1.0, 1.0, modifier_factor(&[Modifier::Coarse, Modifier::Fine], &m), &t, &m, 100.0), 0.25);
        assert_eq!(delta(1, 1.0, 1.0, modifier_factor(&[Modifier::Coarse], &m), &t, &m, 100.0), 4.0);
        assert_eq!(delta(i32::MAX, 1.0, 25.0, 4.0, &t, &m, 200.0), 200.0, "limited to the range");
        assert_eq!(delta(i32::MIN, 1.0, 25.0, 4.0, &t, &m, 200.0), -200.0);
        assert_eq!(delta(1, f64::NAN, 1.0, 1.0, &t, &m, 200.0), 0.0);
        assert_eq!(delta(1, 1.0, 1.0, 1.0, &t, &m, f64::NAN), 0.0);
        let fast_global = MotionSettings { speed: 100.0, ..m.clone() };
        assert_eq!(delta(1, 1.0, 1.0, 1.0, &t, &fast_global, 100.0), 5.0, "speed product capped at 5");
    }

    #[test]
    fn slow_speeds_are_not_raised_to_a_floor() {
        let m = MotionSettings { speed: 0.3, ..unit() };
        let t = Tuning { speed: 0.1, ..Tuning::default() };
        let d = delta(1, 1.0, 1.0, 1.0, &t, &m, 100.0);
        assert!((d - 0.03).abs() < 1e-9, "{d}");
        let mut a = Accelerator::default();
        let shipped = MotionSettings::default();
        a.acceleration("wb.tint", 0.0, &Tuning::default(), &shipped);
        assert!((a.acceleration("wb.tint", 1.0, &Tuning::default(), &shipped) - 2.0).abs() < 1e-9);
    }
}
