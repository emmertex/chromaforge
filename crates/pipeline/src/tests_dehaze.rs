//! Dehaze from process V3 (issue #1237): haze is estimated from a patch-minimum dark channel, the
//! response eases in, and no pixel is pushed to black; V1 and V2 keep their rendering.

use lcc_develop::{DevelopSettings, Process};

use crate::{finish::dehaze_v3_pixel, local};

#[test]
fn v3_pixel_never_goes_black_and_eases_in() {
    // a shadow (0.05) whose blurred dark channel is the sky's: V1 clipped it to 0 at +10
    let air = 0.8;
    for dz in [0.1, 0.25, 0.5, 1.0] {
        let c = dehaze_v3_pixel([0.05, 0.06, 0.07], dz, 0.9, air);
        assert!(c.iter().all(|v| *v > 0.0), "{dz}: {c:?}");
    }
    let small = dehaze_v3_pixel([0.4; 3], 0.1, 0.5, air)[0];
    let v1_t = 1.0 - 0.95 * 0.1 * 0.5;
    let v1 = (0.4 - air * (1.0 - v1_t)) / v1_t;
    assert!((0.4 - small) < 0.6 * (0.4 - v1), "eases in: {small} vs V1 {v1}");
    assert_eq!(dehaze_v3_pixel([0.3, 0.2, 0.1], 0.0, 0.7, air), [0.3, 0.2, 0.1]);
}

#[test]
fn v3_full_strength_keeps_channel_differences_bounded() {
    // +100 on a dense haze plane: the transmission floor limits how far colour differences are stretched
    let c = [0.30, 0.20, 0.12];
    let out = dehaze_v3_pixel(c, 1.0, 1.0, 0.8);
    let spread = |p: [f32; 3]| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
    assert!(spread(out) <= 3.4 * spread(c), "{c:?} -> {out:?}");
}

#[test]
fn patch_radius_only_from_v3_and_min_filter_erodes() {
    let s = |p: Process| DevelopSettings { process: p.version(), ..DevelopSettings::default() };
    assert_eq!(local::dehaze_patch_radius(&s(Process::V1), 3000.0), 0);
    assert_eq!(local::dehaze_patch_radius(&s(Process::V2), 3000.0), 0);
    assert_eq!(local::dehaze_patch_radius(&s(Process::V3), 3000.0), 15);
    assert_eq!(local::dehaze_patch_radius(&s(Process::V3), 1e9), local::DEHAZE_PATCH_MAX);
    let p = lcc_raster::Plane::from_fn(9, 5, |x, y| if (x, y) == (4, 2) { 0.0 } else { 1.0 });
    let m = local::min_hv(&p, 1);
    assert_eq!(m.get(3, 1), 0.0);
    assert_eq!(m.get(5, 3), 0.0);
    assert_eq!(m.get(6, 2), 1.0);
    assert_eq!(m.get(0, 0), 1.0);
}

#[test]
fn min_filter_matches_brute_force() {
    for (w, h, r) in [(1, 1, 3), (7, 3, 1), (13, 11, 2), (40, 9, 5), (5, 30, 9)] {
        let p = lcc_raster::Plane::from_fn(w, h, |x, y| ((x * 37 + y * 61) % 23) as f32);
        let m = local::min_hv(&p, r);
        for y in 0..h {
            for x in 0..w {
                let mut want = f32::INFINITY;
                for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                    for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                        want = want.min(p.get(xx, yy));
                    }
                }
                assert_eq!(m.get(x, y), want, "{w}x{h} r {r} at ({x}, {y})");
            }
        }
    }
}

/// Process V13 keeps negative values through the white balance (#1718): the smallest Dehaze (a mask's soft edge) must
/// not jump a negative channel to 0, so the result is continuous from no Dehaze, and a non-negative channel still never
/// goes below 0.
#[test]
fn dehaze_is_continuous_for_negative_channels() {
    let air = 0.8;
    let c = [0.02, 0.01, -0.004];
    for d in [0.0, 0.3, 0.9] {
        let tiny = dehaze_v3_pixel(c, 1e-6, d, air);
        for (a, b) in tiny.iter().zip(c) {
            assert!((a - b).abs() < 1e-5, "dz 1e-6, d {d}: {c:?} -> {tiny:?}");
        }
        let full = dehaze_v3_pixel(c, 1.0, d, air);
        assert!(full[2] >= c[2] && full[2] <= 0.0, "a negative channel stays where it was or above, never past 0 the wrong way: {full:?}");
        assert!(full[0] >= 0.0 && full[1] >= 0.0, "{full:?}");
    }
    assert_eq!(crate::finish::dehaze_floor(-0.5, 0.2), 0.0);
    assert_eq!(crate::finish::dehaze_floor(-0.5, -0.1), -0.1);
    assert_eq!(crate::finish::dehaze_floor(0.3, -0.1), 0.3);
}
