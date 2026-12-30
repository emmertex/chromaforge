//! The feel of a finger's scroll on the phone (fork-owned): how fast the finger was going when it
//! lifted, and how the content glides on after it. Both follow Android's, so a swipe here carries
//! as far as in any other app on the phone.
//!
//! - [`Tracker`] reads the release velocity as Android's `VelocityTracker` does (least squares over
//!   the touches of the last [`HORIZON`]), not as a per-frame blend: a frame without a move is no
//!   sample (it used to count as the finger standing still, and a flick measured half its speed
//!   or double it, depending on where the frames fell).
//! - [`Glide`] is `OverScroller`'s spline fling (`SplineOverScroller`): the content holds its speed
//!   for a while and then brakes, instead of the pure exponential that left it crawling for a second
//!   after it looked stopped. Android's physics are in density-independent points (its pixel
//!   coefficient grows with the density as the pixels do), so working in egui's points needs no
//!   density factor: a swipe of the same speed in points glides the same points on any screen.
//!
//! Own design (the constants and the curve are Android's published behaviour).

use std::sync::OnceLock;

use egui::{Pos2, Vec2};

/// The finger's path that counts for its speed (s): older touches are left out.
pub const HORIZON: f64 = 0.1;
/// A finger that has not moved for this long before it lifts was resting: no glide (s).
pub const STILL: f64 = 0.04;
/// Touches kept for the fit, at most.
const MAX_SAMPLES: usize = 24;
/// Glides slower than this stop at once (points a second; Android's minimum fling velocity, 50 dp/s).
pub const MIN_SPEED: f32 = 50.0;
/// The fastest glide (points a second; `ViewConfiguration`'s maximum fling velocity, 8000 dp/s).
pub const MAX_SPEED: f32 = 8000.0;

/// What a finger's touches say about its speed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracker {
    /// (time in s, position), oldest first: one per frame the finger moved in.
    samples: Vec<(f64, Pos2)>,
}

impl Tracker {
    /// Forget everything: a new touch.
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// The finger is at `pos` at `time`. Several moves in one frame share its time: the last one
    /// stands.
    pub fn add(&mut self, time: f64, pos: Pos2) {
        if !(time.is_finite() && pos.x.is_finite() && pos.y.is_finite()) {
            return;
        }
        match self.samples.last_mut() {
            Some(last) if last.0 == time => last.1 = pos,
            // time going back: a fresh start
            Some(last) if last.0 > time => self.samples = vec![(time, pos)],
            _ => self.samples.push((time, pos)),
        }
        if self.samples.len() > MAX_SAMPLES {
            self.samples.remove(0);
        }
    }

    /// The time of the finger's last touch.
    pub fn last_time(&self) -> Option<f64> {
        self.samples.last().map(|s| s.0)
    }

    /// The finger's velocity at `time`, when it lifted (points a second): a least-squares quadratic
    /// through the touches of the last [`HORIZON`] (a line when there are too few for a curve),
    /// read at the last of them. Zero when the finger had rested for [`STILL`] before it lifted, or
    /// when there are not touches enough to tell.
    pub fn velocity(&self, time: f64) -> Vec2 {
        let Some(&(last_t, _)) = self.samples.last() else { return Vec2::ZERO };
        if time - last_t > STILL {
            return Vec2::ZERO;
        }
        let recent: Vec<&(f64, Pos2)> = self.samples.iter().filter(|(t, _)| last_t - t <= HORIZON).collect();
        if recent.len() < 2 {
            return Vec2::ZERO;
        }
        let axis = |f: fn(&Pos2) -> f32| -> f32 {
            let pts: Vec<(f64, f64)> = recent.iter().map(|(t, p)| (t - last_t, f64::from(f(p)))).collect();
            let span = pts.first().map_or(0.0, |p| -p.0);
            let v = if pts.len() >= 3 && span >= 0.02 { quadratic_slope(&pts).or_else(|| line_slope(&pts)) } else { line_slope(&pts) };
            v.filter(|v| v.is_finite()).unwrap_or(0.0) as f32
        };
        let v = Vec2::new(axis(|p| p.x), axis(|p| p.y));
        // (a fit's overshoot is held to what the glide takes)
        if v.length() > MAX_SPEED { v * (MAX_SPEED / v.length()) } else { v }
    }
}

/// The slope at t = 0 of the least-squares parabola `x = a + b t + c t²` through `pts` (t ≤ 0).
fn quadratic_slope(pts: &[(f64, f64)]) -> Option<f64> {
    let n = pts.len() as f64;
    let (mut s1, mut s2, mut s3, mut s4) = (0.0, 0.0, 0.0, 0.0);
    let (mut y0, mut y1, mut y2) = (0.0, 0.0, 0.0);
    for &(t, y) in pts {
        let t2 = t * t;
        s1 += t;
        s2 += t2;
        s3 += t2 * t;
        s4 += t2 * t2;
        y0 += y;
        y1 += t * y;
        y2 += t2 * y;
    }
    // normal equations [n s1 s2; s1 s2 s3; s2 s3 s4] [a b c] = [y0 y1 y2], b by Cramer's rule
    let det = |m: [[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det([[n, s1, s2], [s1, s2, s3], [s2, s3, s4]]);
    if d.abs() < 1e-18 {
        return None;
    }
    Some(det([[n, y0, s2], [s1, y1, s3], [s2, y2, s4]]) / d)
}

/// The slope of the least-squares line through `pts`.
fn line_slope(pts: &[(f64, f64)]) -> Option<f64> {
    let n = pts.len() as f64;
    let (st, sy) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (mt, my) = (st / n, sy / n);
    let (num, den) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + (p.0 - mt) * (p.1 - my), a.1 + (p.0 - mt) * (p.0 - mt)));
    (den > 1e-12).then_some(num / den)
}

// Android's `SplineOverScroller`.
const INFLEXION: f32 = 0.35;
const START_TENSION: f32 = 0.5;
const END_TENSION: f32 = 1.0;
const P1: f32 = START_TENSION * INFLEXION;
const P2: f32 = 1.0 - END_TENSION * (1.0 - INFLEXION);
const NB_SAMPLES: usize = 100;
/// `ViewConfiguration.getScrollFriction()`.
const FLING_FRICTION: f32 = 0.015;

/// `ln(0.78) / ln(0.9)`.
fn deceleration_rate() -> f32 {
    (0.78f32).ln() / (0.9f32).ln()
}

/// The spline's position table: the share of the distance covered at i / `NB_SAMPLES` of the time.
fn spline() -> &'static [f32; NB_SAMPLES + 1] {
    static TABLE: OnceLock<[f32; NB_SAMPLES + 1]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut position = [1.0f32; NB_SAMPLES + 1];
        let mut x_min = 0.0f32;
        for (i, slot) in position.iter_mut().take(NB_SAMPLES).enumerate() {
            let alpha = i as f32 / NB_SAMPLES as f32;
            let mut x_max = 1.0f32;
            let (mut x, mut coef);
            // (bounded: the bisection settles in about 20 steps)
            let mut guard = 0;
            loop {
                x = x_min + (x_max - x_min) / 2.0;
                coef = 3.0 * x * (1.0 - x);
                let tx = coef * ((1.0 - x) * P1 + x * P2) + x * x * x;
                guard += 1;
                if (tx - alpha).abs() < 1e-5 || guard > 64 {
                    break;
                }
                if tx > alpha {
                    x_max = x;
                } else {
                    x_min = x;
                }
            }
            *slot = coef * ((1.0 - x) * START_TENSION + x) + x * x * x;
        }
        position
    })
}

/// A glide after a lift: the content's path along a direction, from the velocity it left with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glide {
    /// The direction of the finger's lift (unit).
    dir: Vec2,
    /// How long it lasts (s).
    duration: f32,
    /// How far it goes (points).
    distance: f32,
}

impl Glide {
    /// The glide of a finger that lifted at `velocity` (points a second); `None` when it is too
    /// slow or not a number.
    pub fn new(velocity: Vec2) -> Option<Glide> {
        let speed = velocity.length();
        if !speed.is_finite() || speed < MIN_SPEED {
            return None;
        }
        let speed = speed.min(MAX_SPEED);
        // Android's coefficient for a screen of `density` is 9.80665 g * 39.37 in/m * (160 * density
        // dpi) * 0.84, in pixels; in points (pixels / density) the density is gone
        let physical = 9.806_65 * 39.37 * 160.0 * 0.84;
        let rate = deceleration_rate();
        let l = (INFLEXION * speed / (FLING_FRICTION * physical)).ln();
        let duration = (l / (rate - 1.0)).exp();
        let distance = FLING_FRICTION * physical * (rate / (rate - 1.0) * l).exp();
        (duration.is_finite() && distance.is_finite() && duration > 0.0).then(|| Glide { dir: velocity / velocity.length(), duration, distance })
    }

    /// How long it lasts (s).
    #[cfg(test)]
    pub fn duration(&self) -> f32 {
        self.duration
    }

    /// How far it goes in all (points).
    #[cfg(test)]
    pub fn distance(&self) -> f32 {
        self.distance
    }

    /// The share of the distance covered `t` seconds after the lift (0 to 1).
    pub fn covered(&self, t: f32) -> f32 {
        let x = (t / self.duration).clamp(0.0, 1.0);
        let table = spline();
        let i = ((x * NB_SAMPLES as f32) as usize).min(NB_SAMPLES - 1);
        let (t0, t1) = (i as f32 / NB_SAMPLES as f32, (i + 1) as f32 / NB_SAMPLES as f32);
        let (d0, d1) = (table.get(i).copied().unwrap_or(1.0), table.get(i + 1).copied().unwrap_or(1.0));
        d0 + (x - t0) / (t1 - t0) * (d1 - d0)
    }

    /// Where the content is `t` seconds after the lift, from where it was (points, along the finger's way).
    pub fn offset(&self, t: f32) -> Vec2 {
        self.dir * (self.distance * self.covered(t))
    }

    /// Its speed `t` seconds after the lift (points a second).
    pub fn speed(&self, t: f32) -> f32 {
        let x = (t / self.duration).clamp(0.0, 1.0);
        if x >= 1.0 {
            return 0.0;
        }
        let table = spline();
        let i = ((x * NB_SAMPLES as f32) as usize).min(NB_SAMPLES - 1);
        let step = 1.0 / NB_SAMPLES as f32;
        let (d0, d1) = (table.get(i).copied().unwrap_or(1.0), table.get(i + 1).copied().unwrap_or(1.0));
        (d1 - d0) / step * self.distance / self.duration
    }

    /// Whether it has ended at `t` seconds.
    pub fn done(&self, t: f32) -> bool {
        t >= self.duration || self.speed(t) < MIN_SPEED / 4.0
    }
}

#[cfg(test)]
mod tests {
    use egui::pos2;

    use super::*;

    fn swipe(speed: f32, ms: &[u32]) -> Tracker {
        let mut t = Tracker::default();
        for &m in ms {
            let s = f64::from(m) / 1000.0;
            t.add(s, pos2(100.0, 500.0 - speed * s as f32));
        }
        t
    }

    #[test]
    fn a_steady_swipe_is_read_at_its_speed_whatever_the_frames_did() {
        // 1500 pt/s, frames every 8 ms
        let v = swipe(1500.0, &[0, 8, 16, 24, 32, 40, 48, 56, 64, 72, 80]).velocity(0.08);
        assert!((v.y + 1500.0).abs() < 15.0 && v.x.abs() < 1.0, "{v:?}");
        // the same swipe seen through uneven frames, some of them with no move
        let v = swipe(1500.0, &[0, 8, 33, 41, 66, 75, 80]).velocity(0.08);
        assert!((v.y + 1500.0).abs() < 30.0, "{v:?}");
    }

    #[test]
    fn several_moves_in_one_frame_count_once_and_the_last_one_stands() {
        let mut t = Tracker::default();
        t.add(0.0, pos2(0.0, 100.0));
        t.add(0.008, pos2(0.0, 90.0));
        t.add(0.016, pos2(0.0, 60.0));
        t.add(0.016, pos2(0.0, 80.0));
        assert_eq!(t.samples.len(), 3);
        assert_eq!(t.samples.last().map(|s| s.1), Some(pos2(0.0, 80.0)));
    }

    #[test]
    fn a_finger_that_rested_before_lifting_does_not_glide() {
        let t = swipe(2000.0, &[0, 8, 16, 24, 32]);
        assert!(t.velocity(0.034).length() > 1000.0, "lifted at once");
        assert_eq!(t.velocity(0.032 + STILL + 0.001), Vec2::ZERO, "rested {STILL} s");
    }

    #[test]
    fn only_the_last_tenth_of_a_second_counts() {
        let mut t = Tracker::default();
        // fast, then slow
        for (ms, y) in [(0, 0.0), (20, 60.0), (40, 120.0), (200, 128.0), (216, 130.0), (232, 132.0), (248, 134.0)] {
            t.add(f64::from(ms) / 1000.0, pos2(0.0, y));
        }
        let v = t.velocity(0.25);
        assert!(v.y > 50.0 && v.y < 300.0, "{v:?}");
    }

    #[test]
    fn nonsense_gives_no_velocity() {
        let mut t = Tracker::default();
        assert_eq!(t.velocity(1.0), Vec2::ZERO);
        t.add(0.0, pos2(f32::NAN, 0.0));
        t.add(f64::NAN, pos2(0.0, 0.0));
        t.add(0.0, pos2(0.0, 0.0));
        assert_eq!(t.velocity(0.0), Vec2::ZERO, "one touch is no speed");
        t.add(0.0, pos2(5.0, 5.0));
        assert_eq!(t.samples.len(), 1);
        assert!(Glide::new(Vec2::new(f32::NAN, 0.0)).is_none());
    }

    #[test]
    fn a_slow_lift_does_not_glide_and_a_fast_one_is_held_to_the_maximum() {
        assert!(Glide::new(Vec2::new(0.0, MIN_SPEED - 1.0)).is_none());
        assert!(Glide::new(Vec2::new(0.0, MIN_SPEED + 1.0)).is_some());
        let a = Glide::new(Vec2::new(0.0, 20_000.0)).unwrap();
        let b = Glide::new(Vec2::new(0.0, MAX_SPEED)).unwrap();
        assert_eq!(a, Glide { dir: Vec2::new(0.0, 1.0), ..b });
    }

    #[test]
    fn a_3000_point_fling_carries_about_as_far_as_android_does() {
        let g = Glide::new(Vec2::new(0.0, -3000.0)).unwrap();
        // (Android on this screen: 8,437 px/s → 1.25 s, 3,680 px = 1,308 points)
        assert!((0.8..1.8).contains(&g.duration()), "{}", g.duration());
        assert!((900.0..1800.0).contains(&g.distance()), "{}", g.distance());
        assert!(g.offset(g.duration()).y < 0.0, "it goes the way the finger went");
        assert!((g.offset(g.duration()).length() - g.distance()).abs() < 1.0);
        // a gentler one is shorter in both
        let slow = Glide::new(Vec2::new(0.0, -800.0)).unwrap();
        assert!(slow.duration() < g.duration() && slow.distance() < g.distance());
    }

    #[test]
    fn the_glide_holds_its_speed_and_then_brakes() {
        let g = Glide::new(Vec2::new(0.0, -3000.0)).unwrap();
        let steps = 200;
        let mut last = f32::INFINITY;
        let mut covered = 0.0;
        for i in 0..steps {
            let t = g.duration() * i as f32 / steps as f32;
            let s = g.speed(t);
            assert!(s <= last + 1e-2, "never speeds up: {s} after {last} at {t}");
            assert!(g.covered(t) >= covered, "never goes back");
            last = s;
            covered = g.covered(t);
        }
        let peak = g.speed(0.0);
        let half = g.speed(g.duration() / 2.0);
        assert!((peak - 3000.0).abs() < 100.0, "it starts at the finger's speed ({peak})");
        // the glide it replaced, an exponential falling by e every third of a second until it
        // stopped at the minimum speed: at half its time it had this share of its speed left
        let old = (MIN_SPEED / 3000.0).sqrt();
        assert!(half / peak > 1.5 * old, "{} of the peak at half time (the old glide: {old})", half / peak);
        assert!(g.speed(0.9 * g.duration()) < 0.1 * peak, "and it brakes at the end");
        assert!(g.speed(g.duration()) == 0.0);
        assert!(g.covered(0.0).abs() < 1e-3 && (g.covered(g.duration()) - 1.0).abs() < 1e-3);
    }
}
