//! Glow (beyond Lightroom, after DaVinci Resolve's Glow): the bright parts above a threshold,
//! spread as a halo over the picture. Behaviour and invariants, not pixel goldens.

use lcc_develop::{DevelopSettings, Glow, GlowComposite};
use lcc_raster::Rgb32f;

use crate::{RenderRequest, SourceInfo, render};

fn glow(mut f: impl FnMut(&mut Glow)) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    f(&mut s.glow);
    s
}

fn out(src: &Rgb32f, s: &DevelopSettings) -> lcc_raster::Rgba8 {
    render(src, &SourceInfo::default(), s, &RenderRequest::fit(src.width, src.height)).image
}

fn mean(img: &lcc_raster::Rgba8) -> f32 {
    img.data.iter().map(|p| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32).sum::<f32>() / img.len() as f32
}

/// A bright patch on a dark field: glow sources worth spreading, and darkness to receive it.
fn bright_patch() -> Rgb32f {
    Rgb32f::from_fn(240, 160, |x, y| {
        let inside = (90..150).contains(&x) && (60..100).contains(&y);
        if inside { [0.9, 0.85, 0.7] } else { [0.02, 0.025, 0.03] }
    })
}

#[test]
fn glow_off_changes_nothing() {
    let src = bright_patch();
    let a = out(&src, &DevelopSettings::default());
    // every slider at its neutral amount (0), however the others are set
    let mut other = glow(|g| {
        g.threshold = 0.0;
        g.spread = 100.0;
        g.gain = 100.0;
        g.gamma = 100.0;
        g.ratio = 100.0;
        g.recovery = 100.0;
    });
    other.glow.amount = 0.0;
    let b = out(&src, &other);
    assert_eq!(a.data, b.data, "Glow at Amount 0 must leave the render alone");
}

#[test]
fn glow_brightens_and_stays_bounded() {
    let src = bright_patch();
    let base = out(&src, &DevelopSettings::default());
    let lit = out(
        &src,
        &glow(|g| {
            g.amount = 100.0;
            g.spread = 100.0;
        }),
    );
    assert!(mean(&lit) > mean(&base), "the halo adds light: {} vs {}", mean(&lit), mean(&base));
    assert_eq!(lit.len(), src.len(), "the render completes whole");
    // the dark field next to the patch takes some halo, but never more light than the patch holds
    let (x, y) = (70, 80);
    let dark = lit.get(x, y)[1] as i32;
    assert!(dark > base.get(x, y)[1] as i32, "halo reaches into the dark field");
    assert!(dark < 200, "the halo is a veil, not a flood: {dark}");
}

#[test]
fn threshold_gates_the_glow() {
    let src = bright_patch();
    let base = out(&src, &DevelopSettings::default());
    let at = |threshold: f64| {
        out(
            &src,
            &glow(|g| {
                g.amount = 100.0;
                g.threshold = threshold;
                g.spread = 60.0;
            }),
        )
    };
    // a pixel just beside the patch (10 px from its edge, in the halo) takes light from a patch that is above the threshold
    // (the patch's encoded luminance is about 0.95) and none from one that is below it: at 90 (0.88) the patch glows, at 99
    // (0.97) it does not, and the render is the plain one there
    let beside = (80, 80);
    let (below, above) = (at(99.0), at(90.0));
    assert!(above.get(beside.0, beside.1)[1] > base.get(beside.0, beside.1)[1] + 5, "a patch over the threshold glows");
    assert_eq!(below.get(beside.0, beside.1), base.get(beside.0, beside.1), "a patch under the threshold does not");
    assert_eq!(below.data, base.data, "nothing glows under the threshold: the render is the plain one");
    // and a low threshold makes more of the picture glow than a high one
    let (low, high) = (at(0.0), at(60.0));
    assert!(mean(&low) > mean(&high), "lower thresholds take in more sources");
}

#[test]
fn screen_is_softer_than_add() {
    let src = bright_patch();
    let s = |mode| {
        glow(|g| {
            g.amount = 100.0;
            g.gain = 100.0;
            g.mode = mode;
        })
    };
    let (screen, add) = (out(&src, &s(GlowComposite::Screen)), out(&src, &s(GlowComposite::Add)));
    assert!(mean(&add) > mean(&screen), "Add is the hotter composite: {} vs {}", mean(&add), mean(&screen));
}

#[test]
fn recovery_brings_detail_back() {
    // bright stripes: detail the halo smears, that Recovery is meant to give back
    let src = Rgb32f::from_fn(240, 160, |x, _| {
        let stripe = (x / 4) % 2 == 0;
        if stripe { [0.85, 0.85, 0.85] } else { [0.55, 0.55, 0.55] }
    });
    let variance = |r: &lcc_raster::Rgba8| {
        let v: Vec<f32> = r.data.iter().map(|p| p[1] as f32).collect();
        let m = v.iter().sum::<f32>() / v.len() as f32;
        v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32
    };
    let off = glow(|g| g.amount = 100.0);
    let on = glow(|g| {
        g.amount = 100.0;
        g.recovery = 100.0;
    });
    let (a, b) = (variance(&out(&src, &off)), variance(&out(&src, &on)));
    assert!(b > a, "Recovery keeps the bright regions' detail: {b} vs {a}");
}

#[test]
fn glow_scales_with_the_frame() {
    // the halo is measured against the long edge: a preview and an export lift the dark field
    // beside the patch (a fortieth of the long edge from its edge) by the same amount
    // (not by their pixel counts)
    let lift_at = |w: usize| {
        let h = w * 2 / 3;
        let src = Rgb32f::from_fn(w, h, |x, y| {
            let (sx, sy) = (x as f32 * 240.0 / w as f32, y as f32 * 160.0 / h as f32);
            let inside = (90..150).contains(&(sx as usize)) && (60..100).contains(&(sy as usize));
            if inside { [0.9, 0.85, 0.7] } else { [0.02, 0.025, 0.03] }
        });
        let lit = out(
            &src,
            &glow(|g| {
                g.amount = 100.0;
                g.spread = 70.0;
            }),
        );
        let x = w * 90 / 240 - w / 40;
        lit.get(x, h / 2)[1] as i32 - out(&src, &DevelopSettings::default()).get(x, h / 2)[1] as i32
    };
    let sizes = [(480, lift_at(480)), (960, lift_at(960)), (1440, lift_at(1440))];
    assert!(sizes.iter().all(|&(_, lift)| lift > 20), "the halo lifts the dark field beside the patch: {sizes:?}");
    // (a third of the size is the proxy on another lattice: 1 level measured, 2 allowed)
    let (min, max) = sizes.iter().fold((i32::MAX, i32::MIN), |(lo, hi), &(_, l)| (lo.min(l), hi.max(l)));
    assert!(max - min <= 2, "the halo's lift is relative to the frame: {sizes:?}");
}

#[test]
fn hostile_values_never_panic() {
    let src = bright_patch();
    for (amount, threshold, spread, gain, gamma, ratio, recovery) in [
        (f64::NAN, 50.0, 25.0, 50.0, 50.0, 50.0, 0.0),
        (100.0, f64::NAN, 25.0, 50.0, 50.0, 50.0, 0.0),
        (100.0, 50.0, f64::INFINITY, 50.0, 50.0, 50.0, 0.0),
        (1e308, -1e308, 1e308, -1e308, 1e308, -1e308, 1e308),
        (-100.0, 200.0, -50.0, 300.0, -20.0, 400.0, -10.0),
    ] {
        let s = glow(|g| {
            g.amount = amount;
            g.threshold = threshold;
            g.spread = spread;
            g.gain = gain;
            g.gamma = gamma;
            g.ratio = ratio;
            g.recovery = recovery;
        });
        let r = out(&src, &s);
        assert_eq!((r.width, r.height), (src.width, src.height), "renders whole for {:?}", s.glow);
    }
}

#[test]
fn the_section_eye_switches_glow_off() {
    let src = bright_patch();
    let mut s = glow(|g| g.amount = 100.0);
    let lit = out(&src, &s);
    s.disabled_sections.push("effects".into());
    let off = out(&src, &s);
    assert!(mean(&off) < mean(&lit), "the Effects eye turns Glow off with the panel");
}

#[test]
fn a_small_render_glows_on_every_side() {
    // a render smaller than the halo's proxy would be (a thumbnail): the halo still sits around
    // its source, the same to the right of the patch as to the left
    let src = bright_patch();
    let base = out(&src, &DevelopSettings::default());
    let lit = out(
        &src,
        &glow(|g| {
            g.amount = 100.0;
            g.spread = 100.0;
        }),
    );
    let lift = |x: usize| lit.get(x, 80)[1] as i32 - base.get(x, 80)[1] as i32;
    // the patch spans 90..150: 80 and 159 are its mirror images
    let (left, right) = (lift(80), lift(159));
    assert!(left > 0 && right > 0, "both sides take the halo: {left} vs {right}");
    assert!((left - right).abs() <= 1, "the halo is centred on its source: {left} vs {right}");
}

#[test]
fn a_zoomed_window_shows_the_whole_renders_halo() {
    // the halo's width is a fraction of the frame, not of the window being drawn
    let src = Rgb32f::from_fn(1200, 800, |x, y| {
        let inside = (450..750).contains(&x) && (300..500).contains(&y);
        if inside { [0.9, 0.85, 0.7] } else { [0.02, 0.025, 0.03] }
    });
    let s = glow(|g| {
        g.amount = 100.0;
        g.spread = 70.0;
    });
    let info = SourceInfo::default();
    let whole = render(&src, &info, &s, &RenderRequest::fit(1200, 800)).image;
    let win = crate::PixelWindow { x: 300, y: 320, w: 160, h: 120 };
    let part = render(&src, &info, &s, &RenderRequest { window: Some(win), ..RenderRequest::fit(1200, 800) }).image;
    assert_eq!((part.width, part.height), (win.w, win.h));
    let mut worst = 0;
    for y in 0..win.h {
        for x in 0..win.w {
            let (a, b) = (whole.get(win.x + x, win.y + y), part.get(x, y));
            worst = worst.max((a[1] as i32 - b[1] as i32).abs());
        }
    }
    assert!(whole.get(win.x + 100, win.y + 60)[1] > 20, "the window lies in the halo");
    assert!(worst <= 2, "the window matches the whole render within the proxy's tolerance: {worst}");
}

#[test]
fn glow_only_adds_light_and_recovery_gives_sources_back() {
    // straight on the post-pass: an HDR window (values past 1) with a dark surround
    let (w, h) = (96usize, 64usize);
    let window = || -> Vec<[f32; 3]> {
        (0..w * h).map(|i| if (30..60).contains(&(i % w)) && (20..40).contains(&(i / w)) { [2.5, 2.0, 1.5] } else { [0.05; 3] }).collect()
    };
    let params = |mode, recovery| {
        crate::glow::Params::of(&Glow { amount: 100.0, gain: 100.0, spread: 100.0, mode, recovery, ..Glow::default() }).expect("glow is on")
    };
    for mode in [GlowComposite::Screen, GlowComposite::Add] {
        let (before, mut after) = (window(), window());
        crate::glow::apply(&mut after, w, h, &params(mode, 0.0), w as f64);
        assert!(before.iter().zip(&after).all(|(b, a)| (0..3).all(|k| a[k] >= b[k] - 1e-6)), "{mode:?} never darkens, past 1 either");
        assert!(after[32 * w + 20][1] > before[32 * w + 20][1], "{mode:?} lights the surround");
        // full Recovery: the sources come back as they were, the halo around them stays
        let mut kept = window();
        crate::glow::apply(&mut kept, w, h, &params(mode, 100.0), w as f64);
        let i = 30 * w + 45;
        assert!((0..3).all(|k| (kept[i][k] - before[i][k]).abs() < 1e-4), "{mode:?}: a source keeps its own values");
        assert!(kept[32 * w + 20][1] > before[32 * w + 20][1], "{mode:?}: the halo stays with Recovery");
    }
}

// ---- The halo's shape, straight on the post-pass ----------------------------------------------------------------

/// A `w × h` window of dark grey with a white square of `size` px at its centre: one glow source, a point to the halo.
fn point_source(w: usize, h: usize, size: usize) -> Vec<[f32; 3]> {
    let (cx, cy) = (w / 2, h / 2);
    (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            if x.abs_diff(cx) < size / 2 && y.abs_diff(cy) < size / 2 { [1.0; 3] } else { [0.02; 3] }
        })
        .collect()
}

/// The halo (the light Glow adds, Add mode at Amount 100, only the sources glow) of a source of `size` px, as the green
/// channel of a `w × h` field, for `glow`'s Spread, Gain, Gamma and H/V Ratio.
fn halo_of(w: usize, h: usize, size: usize, glow: Glow) -> Vec<f32> {
    let g = Glow { amount: 100.0, threshold: 50.0, mode: GlowComposite::Add, recovery: 0.0, ..glow };
    let params = crate::glow::Params::of(&g).expect("glow is on");
    let before = point_source(w, h, size);
    let mut after = before.clone();
    crate::glow::apply(&mut after, w, h, &params, w as f64);
    before.iter().zip(&after).map(|(b, a)| a[1] - b[1]).collect()
}

/// The root mean square distance (px) of a halo's light from the window's centre along row `h / 2` (`horizontal`) or
/// column `w / 2`, past the source's own pixels: the width of the halo on that axis (a Gaussian's sigma).
fn halo_width(halo: &[f32], w: usize, h: usize, horizontal: bool) -> f32 {
    let (n, centre) = if horizontal { (w, w / 2) } else { (h, h / 2) };
    let at = |i: usize| if horizontal { halo[(h / 2) * w + i] } else { halo[i * w + w / 2] };
    let (mut sum, mut second) = (0.0f32, 0.0f32);
    for i in 0..n {
        let d = i as f32 - centre as f32;
        sum += at(i);
        second += at(i) * d * d;
    }
    (second / sum.max(1e-9)).sqrt()
}

// Given a point source, Gamma sets the falloff of the halo in the documented direction: at 0 the exponent is 2 (the
// halo is the square of the even one, a tight falloff), at 50 it is 1, at 100 it is a half (the halo's square root:
// a wide, shallow one)
#[test]
fn gamma_sets_the_falloff_of_the_halo() {
    let (w, h) = (600, 600);
    let at = |g: Glow| halo_of(w, h, 80, Glow { spread: 60.0, ..g });
    let (tight, even, wide) = (at(Glow { gamma: 0.0, ..Glow::default() }), at(Glow::default()), at(Glow { gamma: 100.0, ..Glow::default() }));
    for dx in [45usize, 55, 70] {
        let i = (h / 2) * w + w / 2 + dx;
        let (t, e, v) = (tight[i], even[i], wide[i]);
        assert!(0.0 < t && t < e && e < v && v < 1.0, "{dx} px from the source: Gamma 0 {t}, 50 {e}, 100 {v}");
        assert!((t - e * e).abs() <= 0.02 * e.max(1e-3) + 1e-4, "{dx} px: the tight falloff squares the even halo ({t} vs {})", e * e);
        assert!((v - e.sqrt()).abs() <= 0.02 * v, "{dx} px: the wide falloff takes its square root ({v} vs {})", e.sqrt());
    }
}

// Given a point source, H/V Ratio at 100 spreads the halo horizontally (the ratio of the widths is 4: the slider's
// 0.25..4), at 0 vertically, at 50 evenly
#[test]
fn the_hv_ratio_stretches_the_halo_the_documented_way() {
    let (w, h) = (1200, 1200);
    let width = |ratio: f64| {
        let halo = halo_of(w, h, 4, Glow { ratio, spread: 40.0, ..Glow::default() });
        (halo_width(&halo, w, h, true), halo_width(&halo, w, h, false))
    };
    let (even_h, even_v) = width(50.0);
    assert!((even_h / even_v - 1.0).abs() < 0.05, "an even halo: {even_h} wide, {even_v} high");
    let (wide_h, wide_v) = width(100.0);
    assert!((3.2..=4.8).contains(&(wide_h / wide_v)), "Ratio 100: {wide_h} wide, {wide_v} high (4 times)");
    let (tall_h, tall_v) = width(0.0);
    assert!((3.2..=4.8).contains(&(tall_v / tall_h)), "Ratio 0: {tall_h} wide, {tall_v} high (a quarter)");
    // the geometric mean stays the even halo's: the ratio spreads one axis as much as it narrows the other
    assert!(((wide_h * wide_v).sqrt() / (even_h * even_v).sqrt() - 1.0).abs() < 0.1);
}

// Given a point source, Spread is 0.25 % of the long edge at 0 to 10 % at 100, exponentially between
#[test]
fn spread_sets_the_halos_width_against_the_long_edge() {
    let (w, h) = (1200, 1200);
    for (spread, sigma) in [(0.0, 0.0025), (50.0, 0.0025 * 40f32.sqrt()), (100.0, 0.1)] {
        let halo = halo_of(w, h, 4, Glow { spread, ..Glow::default() });
        let width = halo_width(&halo, w, h, true) / w as f32;
        // (the source's own 4 px add to it: sigma of a 4-px square is 1.2 px)
        let expected = (sigma * sigma + (1.2 / w as f32).powi(2)).sqrt();
        assert!((width / expected - 1.0).abs() < 0.2, "Spread {spread}: the halo is {width} of the long edge wide, {expected} expected");
        let tall = halo_width(&halo, w, h, false) / w as f32;
        assert!((tall / width - 1.0).abs() < 0.05, "an even halo at Spread {spread}: {width} wide, {tall} high");
    }
}

// Given a small window (a thumbnail, a draft preview: under about 768 px on its long side) the H/V Ratio gives the
// halo the same shape as in a large one: the proxy's cells keep their ratio instead of being cut to the window's pixels
// on one axis (a 300 px window at Ratio 100 had a halo twice as wide as it was high, not four times)
#[test]
fn the_hv_ratio_holds_in_a_small_window() {
    for (w, h) in [(300usize, 300usize), (200, 150), (500, 300)] {
        for (ratio, wide) in [(100.0, true), (0.0, false)] {
            let halo = halo_of(w, h, 2, Glow { ratio, spread: 60.0, ..Glow::default() });
            let (across, up) = (halo_width(&halo, w, h, true), halo_width(&halo, w, h, false));
            let shape = if wide { across / up } else { up / across };
            assert!((3.2..=4.8).contains(&shape), "{w}x{h} at Ratio {ratio}: {across} wide, {up} high (4 times the other way)");
        }
    }
}

// Given Ratio 0 or 100, the window grows by the halo's widest axis: the same room both ways, twice the even halo's
#[test]
fn a_windows_room_is_the_halos_widest_axis_at_both_ends_of_the_ratio() {
    let room = |ratio: f64| {
        let s = DevelopSettings { glow: Glow { amount: 100.0, spread: 40.0, ratio, ..Glow::default() }, ..DevelopSettings::default() };
        crate::glow::reach(&s, 1000.0)
    };
    let (tall, even, wide) = (room(0.0), room(50.0), room(100.0));
    assert!(even > 10.0, "{even}");
    assert!((tall / even - 2.0).abs() < 1e-3 && (wide / even - 2.0).abs() < 1e-3, "room at Ratio 0 {tall}, 50 {even}, 100 {wide}");
}

// Given a zoomed window of a halo that stretches vertically (Ratio 0) or horizontally (100), above or beside a source
// that is within the widest axis' reach but outside the narrow one's, the window shows the whole render's halo
#[test]
fn a_zoomed_window_shows_the_halos_that_reach_in_along_the_stretched_axis() {
    let src = Rgb32f::from_fn(1200, 800, |x, y| {
        let inside = (550..650).contains(&x) && (350..450).contains(&y);
        if inside { [0.9, 0.85, 0.7] } else { [0.02, 0.025, 0.03] }
    });
    let info = SourceInfo::default();
    for (ratio, win) in [(0.0, crate::PixelWindow { x: 560, y: 250, w: 80, h: 60 }), (100.0, crate::PixelWindow { x: 450, y: 380, w: 60, h: 40 })] {
        let s = glow(|g| {
            g.amount = 100.0;
            g.spread = 40.0;
            g.ratio = ratio;
        });
        let whole = render(&src, &info, &s, &RenderRequest::fit(1200, 800)).image;
        let part = render(&src, &info, &s, &RenderRequest { window: Some(win), ..RenderRequest::fit(1200, 800) }).image;
        let (mut worst, mut lift) = (0, 0);
        for y in 0..win.h {
            for x in 0..win.w {
                let (a, b) = (whole.get(win.x + x, win.y + y), part.get(x, y));
                worst = worst.max((a[1] as i32 - b[1] as i32).abs());
                lift = lift.max(a[1] as i32 - 20);
            }
        }
        assert!(lift > 8, "Ratio {ratio}: the window lies in the halo ({lift} levels over the dark field)");
        assert!(worst <= 2, "Ratio {ratio}: the window differs from the whole render by {worst} levels");
    }
}

// Given a buffer the post-pass cannot work on, it leaves it exactly as it is: no width or height, a buffer shorter than
// `w × h`, a `w × h` that overflows; and a pixel that is not a number stays as it is, with no light around it going
// missing or turning into NaN
#[test]
fn the_post_pass_leaves_a_degenerate_buffer_and_non_finite_pixels_alone() {
    let params = crate::glow::Params::of(&Glow { amount: 100.0, spread: 60.0, gain: 100.0, ..Glow::default() }).expect("glow is on");
    let (w, h) = (96usize, 64usize);
    let apply = |img: &mut Vec<[f32; 3]>, w: usize, h: usize| crate::glow::apply(img, w, h, &params, w as f64);
    let mut empty: Vec<[f32; 3]> = vec![];
    apply(&mut empty, 0, 5);
    apply(&mut empty, 5, 0);
    apply(&mut empty, usize::MAX, 2);
    assert!(empty.is_empty());
    for (len, (w, h)) in [(w * h - 1, (w, h)), (w * h, (w, h + 1)), (w * h, (usize::MAX / 2 + 1, 2)), (0, (w, h))] {
        let mut img = point_source(w.min(96), h.min(64), 8);
        img.resize(len, [0.3; 3]);
        let before = img.clone();
        apply(&mut img, w, h);
        assert_eq!(img, before, "a buffer of {len} for {w}x{h}");
    }
    // a NaN and an infinity beside the source: left as they are, and the halo elsewhere is the clean image's
    let clean = {
        let mut img = point_source(w, h, 8);
        apply(&mut img, w, h);
        img
    };
    let mut img = point_source(w, h, 8);
    let (nan, inf) = (10 * w + 20, 50 * w + 70);
    img[nan] = [f32::NAN, 0.5, 0.5];
    img[inf] = [0.5, f32::INFINITY, 0.5];
    let before = img.clone();
    apply(&mut img, w, h);
    assert!(img[nan][0].is_nan() && img[nan][1..] == before[nan][1..], "a NaN pixel is left alone: {:?}", img[nan]);
    assert!(img[inf][1].is_infinite() && img[inf][0] == 0.5 && img[inf][2] == 0.5, "an infinite pixel is left alone: {:?}", img[inf]);
    for (i, (a, c)) in img.iter().zip(&clean).enumerate() {
        if i != nan && i != inf {
            assert!(a.iter().all(|v| v.is_finite()), "pixel {i} is {a:?}");
            assert!((0..3).all(|k| (a[k] - c[k]).abs() < 0.02), "pixel {i}: {a:?} against the clean image's {c:?}");
        }
    }
}
