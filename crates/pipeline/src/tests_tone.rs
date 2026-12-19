//! Highlights / Shadows keep the local contrast of the tones they move (issue #632), from process
//! V2; V1 keeps the base it always had (`docs/process-versions.md`).

use std::sync::Arc;

use lcc_develop::{DevelopSettings, Process, ProcessVersion, controls};
use lcc_raster::{Plane, Rgb32f};

use crate::{Quality, RenderRequest, SourceInfo, StageCache, local, render, render_cached};

const W: usize = 1200;
const H: usize = 600;

/// Left half: a bright sky crossed by 1 px twigs (≈ 2.5 EV darker) and a little texture; right
/// half: a dark ground with 1 px light stalks. The two halves meet at x = W/2 (a strong edge).
fn scene() -> Rgb32f {
    Rgb32f::from_fn(W, H, |x, y| {
        let t = 1.0 + 0.06 * (((x * 7 + y * 13) % 5) as f32 - 2.0) / 2.0;
        let line = on_line(x, y);
        let v = if x < W / 2 {
            if line { 0.14 } else { 0.85 }
        } else if line {
            0.06
        } else {
            0.011
        };
        [v * t; 3]
    })
}

/// Thin lines in a chequer of 48 px cells: twigs where a branch crosses the sky, open sky between.
fn on_line(x: usize, y: usize) -> bool {
    (x / 48 + y / 48).is_multiple_of(2) && (x % 4 == 1 || y % 5 == 2)
}

/// Settings on `process`.
fn on(process: Process) -> DevelopSettings {
    DevelopSettings { process: process.version(), ..DevelopSettings::default() }
}

/// V2 settings with control `id` at `v`.
fn with(id: &str, v: f64) -> DevelopSettings {
    with_on(Process::V2, id, v)
}

fn with_on(process: Process, id: &str, v: f64) -> DevelopSettings {
    let mut s = on(process);
    controls::set(&mut s, id, v);
    s
}

#[test]
fn zero_highlights_and_shadows_render_without_the_base() {
    let mut s = on(Process::V2);
    s.light.highlights = 0.0;
    s.light.shadows = 0.0;
    controls::set(&mut s, "effects.clarity", 40.0);
    // no base plane is computed or read (the per-pixel stage sees log luminance): the render is
    // the one it always was
    assert_eq!(local::plane_sigmas(&s, 1200.0, 1200.0, Quality::Full, usize::MAX).base, None);
    assert!(local::plane_sigmas(&with("light.shadows", 1.0), 1200.0, 1200.0, Quality::Full, usize::MAX).base.is_some());
}

#[test]
fn median_matches_a_plain_per_pixel_median() {
    let p =
        Plane::from_fn(37, 23, |x, y| (((x * 31 + y * 17) * 2_654_435_761usize) % 1000) as f32 / 250.0 - 2.0 + if x % 5 == 0 { 0.5 } else { 0.0 });
    for r in [1, 2, 4, 9] {
        let med = |v: &mut Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v[r]
        };
        let rows = Plane::from_fn(37, 23, |x, y| med(&mut (0..=2 * r).map(|k| p.get((x + k).saturating_sub(r).min(36), y)).collect()));
        let want = Plane::from_fn(37, 23, |x, y| med(&mut (0..=2 * r).map(|k| rows.get(x, (y + k).saturating_sub(r).min(22))).collect()));
        assert_eq!(local::median_hv(&p, r).data, want.data, "r {r}");
    }
}

#[test]
fn median_orders_special_values_and_ties_like_total_cmp() {
    // the running window keeps keys in `f32::total_cmp` order: NaNs of either sign, signed zeros,
    // infinities and long runs of equal values come out bit for bit as a sorted per-pixel window
    // does, also on planes narrower or shorter than the window
    let special = [f32::NAN, -f32::NAN, 0.0, -0.0, f32::INFINITY, f32::NEG_INFINITY, f32::MIN_POSITIVE, -1.0, 1.0, 1.0, 1.0];
    let bits = |p: &Plane| p.data.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    for (w, h) in [(1, 1), (2, 3), (5, 1), (19, 7), (61, 9)] {
        let p = Plane::from_fn(w, h, |x, y| special[(x * 7 + y * 3 + (x * y) % 5) % special.len()]);
        for r in [1, 2, 9, 24] {
            let med = |v: &mut Vec<f32>| {
                v.sort_by(f32::total_cmp);
                v[r]
            };
            let rows = Plane::from_fn(w, h, |x, y| med(&mut (0..=2 * r).map(|k| p.get((x + k).saturating_sub(r).min(w - 1), y)).collect()));
            let want = Plane::from_fn(w, h, |x, y| med(&mut (0..=2 * r).map(|k| rows.get(x, (y + k).saturating_sub(r).min(h - 1))).collect()));
            assert_eq!(bits(&local::median_hv(&p, r)), bits(&want), "{w}x{h} r {r}");
        }
    }
}

#[test]
fn v1_keeps_the_base_it_always_had() {
    // V1's base is the edge-aware filter of log luminance itself, as before process V2: no median
    // radius, and `tone_base` at 0 is that filter bit for bit
    let v1 = with_on(Process::V1, "light.highlights", -100.0);
    assert_eq!(ProcessVersion::legacy().process(), Process::V1);
    for ppl in [300.0, 1200.0, 5568.0, 1e6] {
        for q in [Quality::Full, Quality::Draft] {
            let sig = local::plane_sigmas(&v1, ppl, ppl, q, usize::MAX);
            assert!(sig.base.is_some());
            assert_eq!(sig.base_detail, 0, "V1 at {ppl} px");
            assert_eq!(local::tone_base_detail(&v1, ppl), 0);
        }
    }
    let l =
        Plane::from_fn(301, 157, |x, y| (((x * 31 + y * 17) * 2_654_435_761usize) % 1000) as f32 / 250.0 - 2.0 + if x % 5 == 0 { 0.5 } else { 0.0 });
    for sg in [1.0f32, 4.5, 18.0] {
        assert_eq!(local::tone_base(&l, sg, 0).data, local::guided_fast(&l, sg, local::BASE_EPS).data, "sigma {sg}");
    }
    // V2 takes the median wherever the image is big enough for one
    let v2 = with("light.highlights", -100.0);
    assert_eq!(local::plane_sigmas(&v2, 5568.0, 5568.0, Quality::Full, usize::MAX).base_detail, local::base_detail_radius(5568.0));
    assert_eq!(local::plane_sigmas(&v2, 300.0, 300.0, Quality::Full, usize::MAX).base_detail, 0);
}

#[test]
fn the_base_plane_is_cached_per_process() {
    let s1 = with_on(Process::V1, "light.highlights", -100.0);
    let s2 = with("light.highlights", -100.0);
    // moving a photo between processes (Update to Current Process, then undo) with warm caches
    // renders what a fresh render does
    let src = Arc::new(scene());
    let (info, req) = (SourceInfo::default(), RenderRequest::fit(W, H));
    let cache = StageCache::default();
    for s in [&s1, &s2, &s1, &s2] {
        let warm = render_cached(&src, &info, s, &req, &cache).image;
        assert!(warm == render(&src, &info, s, &req).image, "process {:?}", s.process);
    }
    let sig = local::plane_sigmas(&s2, W as f64, W as f64, Quality::Full, usize::MAX);
    let sg = sig.base.unwrap();
    assert_ne!(local::base_key(&s1, sg, 0), local::base_key(&s2, sg, 0), "the process is part of the key");
    assert_ne!(local::base_key(&s2, sg, 0), local::base_key(&s2, sg, sig.base_detail));
}

/// Upstream #3783: past its last fitted knot (here 1.0 stop below the sensor's white, scene 1.0, at
/// 8-bit 233, as on the CC0 ILCE-7CR file) a raw's camera tone curve closed on white exponentially
/// in linear light, so Exposure +1 rendered the sensor's white at 255 and Exposure +2 left the top
/// stop it recorded (scene 0.5..1.0) under one 8-bit code. Process V8 rolls off in stops
/// and keeps both apart; V1 to V7 keep their look.
#[test]
fn exposure_keeps_the_highlights_a_camera_curve_recorded() {
    use lcc_color::transfer::linear_to_srgb;
    let knots = std::array::from_fn(|i| {
        let x = 0.003 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-3.3 * x).exp()]
    });
    let info = SourceInfo { raw: true, camera_tone: crate::tone::CameraTone::new(knots), ..SourceInfo::default() };
    let at = |process: Process, ev: f32, y: f32| {
        let o = crate::finish::base_tone(&on(process), &info, 1.0).apply(y * ev.exp2());
        (linear_to_srgb(o.clamp(0.0, 1.0)) * 255.0).round()
    };
    for ev in [0.0, 1.0, 2.0] {
        let (white, half) = (at(Process::V8, ev, 1.0), at(Process::V8, ev, 0.5));
        assert!(white <= 254.0, "Exposure {ev:+}: the sensor's white renders at {white}");
        assert!(white - half >= 1.5, "Exposure {ev:+}: the top stop spans {half}..{white}");
    }
    // the earlier processes are frozen: the sensor's white at 255 from Exposure +1
    for p in [Process::V1, Process::V2, Process::V3, Process::V4, Process::V5, Process::V6, Process::V7] {
        assert_eq!(at(p, 1.0, 1.0), 255.0, "{p:?}");
    }
    // up to the last knot every process renders the camera's curve
    for y in [0.003, 0.02, 0.18, 0.4, 0.5] {
        let (v7, v8) = (crate::finish::base_tone(&on(Process::V7), &info, 1.0), crate::finish::base_tone(&on(Process::V8), &info, 1.0));
        assert!((v7.apply(y) - v8.apply(y)).abs() < 1e-6, "{y}");
    }
}

/// Upstream #3783: a raw without a camera curve takes the generic curve, which reached white about ¼
/// stop past the sensor's white (scene 1.0) and clipped there, so Exposure +1 rendered the top stop
/// the sensor recorded (scene 0.5..1.0) at 8-bit 255 from its upper half. Process V8 rolls
/// off in stops from half a stop below the white point; V1 to V7 keep their look.
#[test]
fn exposure_keeps_the_highlights_the_generic_curve_recorded() {
    use lcc_color::transfer::linear_to_srgb;
    let info = SourceInfo { raw: true, ..SourceInfo::default() };
    let at = |process: Process, ev: f32, y: f32| {
        let o = crate::finish::base_tone(&on(process), &info, 1.0).apply(y * ev.exp2());
        (linear_to_srgb(o.clamp(0.0, 1.0)) * 255.0).round()
    };
    for ev in [0.0, 1.0, 2.0] {
        let (white, half) = (at(Process::V8, ev, 1.0), at(Process::V8, ev, 0.5));
        assert!(white <= 253.0, "Exposure {ev:+}: the sensor's white renders at {white}");
        assert!(white - half >= 3.0, "Exposure {ev:+}: the top stop spans {half}..{white}");
    }
    // the curve still reaches white, 5 stops past the sensor's
    assert_eq!(at(Process::V8, 5.0, 1.0), 255.0);
    // the earlier processes are frozen: the sensor's white at 255 from Exposure +1
    for p in [Process::V1, Process::V2, Process::V3, Process::V4, Process::V5, Process::V6, Process::V7] {
        assert_eq!(at(p, 1.0, 1.0), 255.0, "{p:?}");
    }
    assert_eq!(at(Process::V7, 0.0, 1.0), at(Process::V1, 0.0, 1.0));
    // below the knee every process renders the same curve
    let (v7, v8) = (crate::finish::base_tone(&on(Process::V7), &info, 1.0), crate::finish::base_tone(&on(Process::V8), &info, 1.0));
    for y in [0.003, 0.02, 0.18, 0.4, 0.6] {
        assert_eq!(v7.apply(y), v8.apply(y), "{y}");
    }
}

/// Process V16: a raw's bright colours keep their saturation near white, as Lightroom Classic's
/// renders do. Before, the tone map on luminance pushed a bright yellow's brightest channel over
/// white and the over-range step faded it to white. Greys, darker colours and JPEGs are unchanged.
#[test]
fn bright_colours_keep_their_saturation_near_white() {
    let shot = |process: Process, raw: bool, c: [f32; 3]| {
        let src = Rgb32f::from_fn(8, 8, |_, _| c);
        let info = SourceInfo { raw, ..SourceInfo::default() };
        let p = render(&src, &info, &on(process), &RenderRequest::fit(8, 8)).image.data[4 * 8 + 4];
        [i32::from(p[0]), i32::from(p[1]), i32::from(p[2])]
    };
    let spread = |p: [i32; 3]| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
    // the second number is the spread of these colours with V16's base tone and no shoulder
    for (c, without) in [([1.6, 1.3, 0.2], 9), ([2.4, 0.6, 0.45], 6), ([1.6, 0.6, 1.7], 9)] {
        let v9 = shot(Process::V16, true, c);
        assert!(spread(v9) >= without + 5, "{c:?}: V9 {v9:?}");
        // the brightness stays: the brightest channel at or near white
        assert!(v9[0].max(v9[1]).max(v9[2]) >= 250, "{c:?}: V9 {v9:?}");
        // a JPEG keeps its own colours: not toned per channel
        assert_eq!(shot(Process::V8, false, c), shot(Process::V16, false, c), "{c:?} as a JPEG");
    }
    // greys stay grey
    for c in [[0.9; 3], [0.4; 3]] {
        assert!(spread(shot(Process::V16, true, c)) <= 1, "{c:?}");
    }
}

/// Along an exposure ramp a saturated colour never renders darker as it gets brighter: where V16's curve per channel
/// came in, the brighter side was darker, a light rim around red and magenta highlights.
#[test]
fn a_saturated_ramp_never_gets_darker_as_it_gets_brighter() {
    let lin = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    for tint in [[1.0, 0.125, 0.015], [1.0, 0.3, 0.75], [1.0, 0.6, 0.05]] {
        let mut last = 0.0f32;
        for i in 0..80 {
            let x = 0.4 + i as f32 * 0.03;
            let c = tint.map(|t| t * x);
            let src = Rgb32f::from_fn(4, 4, |_, _| c);
            let info = SourceInfo { raw: true, ..SourceInfo::default() };
            let p = render(&src, &info, &on(Process::V16), &RenderRequest::fit(4, 4)).image.data[5];
            let y = 0.2126 * lin(p[0]) + 0.7152 * lin(p[1]) + 0.0722 * lin(p[2]);
            assert!(y >= last - 0.006, "{tint:?} at {x}: luminance {y} after {last}");
            last = last.max(y);
        }
    }
}
