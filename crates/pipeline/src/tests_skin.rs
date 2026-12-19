//! Smooth Skin: its bands, what it may touch, and that a preview matches an export.

use lcc_develop::{DevelopSettings, SegMask, SkinAnalysis, SkinFace, SkinSmoothing};
use lcc_geom::Orientation;
use lcc_raster::Rgb32f;

use crate::geometry::Frame;
use crate::skin;

/// Linear skin colour.
const SKIN: [f32; 3] = [0.42, 0.27, 0.20];

/// Settings with Smooth Skin at `k`, its skin `inside(x, y)` (normalized) on a 256 grid, one face
/// at the centre with eyes `eyes` of the long edge apart.
pub(crate) fn settings(k: SkinSmoothing, eyes: f64, inside: impl Fn(f64, f64) -> bool) -> DevelopSettings {
    settings_soft(k, eyes, |x, y| if inside(x, y) { 12.0 } else { -12.0 })
}

/// [`settings`] with the segmentation's logit at `(x, y)` given (a real model's edge is soft: -4..+4 and beyond), one
/// face at the centre with eyes `eyes` of the long edge apart.
pub(crate) fn settings_soft(k: SkinSmoothing, eyes: f64, logit: impl Fn(f64, f64) -> f32) -> DevelopSettings {
    let side = 256;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = (((i % side) as f64 + 0.5) / side as f64, ((i / side) as f64 + 0.5) / side as f64);
            logit(x, y)
        })
        .collect();
    let seg = SegMask::from_logits(side, &logits);
    DevelopSettings {
        skin: k,
        skin_analysis: Some(SkinAnalysis {
            area: k.area,
            person: k.person,
            orientation: Orientation::Normal,
            frame: lcc_develop::AnalysisFrame::Photo,
            seg,
            faces: vec![SkinFace { x: 0.5, y: 0.5, eyes }],
        }),
        ..Default::default()
    }
}

fn smooth(img: &mut Rgb32f, s: &DevelopSettings) {
    let frame = Frame::new(img.width, img.height, s, true);
    let ppl = frame.px_per_long(img.width);
    skin::apply(img, s, &frame, ppl);
}

/// The largest difference (8-bit levels) between the window `win` of the whole render of `src` and a render of the window
/// alone (which the pipeline grows by each stage's reach and cuts back): a stage that reads less than it declares shows here.
fn window_error(src: &Rgb32f, s: &DevelopSettings, win: crate::PixelWindow) -> u8 {
    use crate::{RenderRequest, SourceInfo, render};
    let (w, h) = (src.width, src.height);
    let info = SourceInfo::default();
    let full = render(src, &info, s, &RenderRequest::fit(w, h)).image;
    let part = render(src, &info, s, &RenderRequest { window: Some(win), ..RenderRequest::fit(w, h) }).image;
    let mut worst = 0u8;
    for y in 0..win.h {
        for x in 0..win.w {
            let (a, b) = (full.data[(win.y + y) * w + win.x + x], part.data[y * win.w + x]);
            for k in 0..3 {
                worst = worst.max(a[k].abs_diff(b[k]));
            }
        }
    }
    worst
}

/// A skin-coloured image with a step of one stop at column `at` (a shadow's edge, the side of a nose).
fn stepped(w: usize, h: usize, at: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, _| SKIN.map(|c| if x < at { c } else { c * 0.5 }))
}

/// A skin-coloured image whose luminance carries `bands` (wavelength in eye distances, relative
/// amplitude) as sinusoids along x, eyes `eyes_px` apart.
fn banded(w: usize, h: usize, eyes_px: f64, bands: &[(f64, f32)]) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let mut g = 1.0f32;
        for (k, (wl, amp)) in bands.iter().enumerate() {
            let phase = k as f64 * 1.3 + (y as f64 * 0.0);
            g *= 1.0 + amp * ((x as f64 / (wl * eyes_px) * std::f64::consts::TAU + phase).sin() as f32);
        }
        SKIN.map(|c| c * g)
    })
}

/// Amplitude (relative) of the sinusoid of wavelength `wl_px` in row `y` of the luminance,
/// between columns `x0..x1` (a single-frequency projection).
fn amplitude(img: &Rgb32f, y: usize, x0: usize, x1: usize, wl_px: f64) -> f64 {
    let lum: Vec<f64> = (x0..x1).map(|x| img.data[y * img.width + x]).map(|p| (0.2627 * p[0] + 0.678 * p[1] + 0.0593 * p[2]) as f64).collect();
    let mean = lum.iter().sum::<f64>() / lum.len() as f64;
    let (mut s, mut c) = (0.0, 0.0);
    for (i, v) in lum.iter().enumerate() {
        let a = (x0 + i) as f64 / wl_px * std::f64::consts::TAU;
        s += (v - mean) * a.sin();
        c += (v - mean) * a.cos();
    }
    2.0 * (s * s + c * c).sqrt() / lum.len() as f64 / mean
}

#[test]
fn the_middle_band_softens_while_pores_and_the_faces_shape_stay() {
    // eyes 300 px apart: pores of 0.006 d, uneven texture of 0.06 d, the face's shape at 1 d
    let (w, h, d) = (1200, 300, 300.0);
    let bands = [(0.006, 0.04f32), (0.06, 0.04), (1.0, 0.15)];
    let before = banded(w, h, d, &bands);
    let s = settings(SkinSmoothing { amount: 100.0, ..Default::default() }, d / w as f64, |_, _| true);
    let mut after = before.clone();
    smooth(&mut after, &s);
    let (y, x0, x1) = (h / 2, 300, 900);
    let ratio = |wl: f64| amplitude(&after, y, x0, x1, wl * d) / amplitude(&before, y, x0, x1, wl * d);
    let (pores, middle, shape) = (ratio(0.006), ratio(0.06), ratio(1.0));
    assert!(middle < 0.5, "the middle band is softened: {middle:.3}");
    assert!((0.85..1.15).contains(&pores), "pores stay: {pores:.3}");
    assert!((0.93..1.07).contains(&shape), "the face's shape stays: {shape:.3}");
}

/// Texture is a two-way slider on the pores (the fine band): above 0 it brings them out, below 0 it softens them,
/// at 0 it keeps them as they are (Amount does not touch them).
#[test]
fn texture_softens_pores_below_zero_and_brings_them_out_above() {
    let (w, h, d) = (1200, 300, 300.0);
    let before = banded(w, h, d, &[(0.006, 0.04)]);
    let (y, x0, x1) = (h / 2, 300, 900);
    let pores = |texture: f64| {
        let s = settings(SkinSmoothing { texture, ..Default::default() }, d / w as f64, |_, _| true);
        let mut after = before.clone();
        smooth(&mut after, &s);
        amplitude(&after, y, x0, x1, 0.006 * d) / amplitude(&before, y, x0, x1, 0.006 * d)
    };
    let (soft, plain, sharp) = (pores(-100.0), pores(0.0), pores(100.0));
    assert!(soft < 0.3 * plain, "Texture -100 takes the pores out: {soft:.3} vs {plain:.3}");
    assert!(sharp > 1.4 * plain, "Texture +100 brings the pores out: {sharp:.3} vs {plain:.3}");
    // and it is a slider: half way is between
    let half = pores(-50.0);
    assert!(soft < half && half < plain, "-100 {soft:.3} < -50 {half:.3} < 0 {plain:.3}");
}

#[test]
fn strong_edges_inside_the_skin_stay() {
    // a step of a stop (a shadow edge, the side of the nose) in the middle of the skin
    let (w, h, d) = (800, 200, 250.0);
    let before = Rgb32f::from_fn(w, h, |x, _| SKIN.map(|c| if x < w / 2 { c } else { c * 0.5 }));
    let s = settings(SkinSmoothing { amount: 100.0, even_tone: 100.0, ..Default::default() }, d / w as f64, |_, _| true);
    let mut after = before.clone();
    smooth(&mut after, &s);
    let y = h / 2;
    let edge = |img: &Rgb32f| (img.data[y * w + w / 2 - 20][1] / img.data[y * w + w / 2 + 20][1]).log2();
    assert!(edge(&after) > 0.85 * edge(&before), "{} vs {}", edge(&after), edge(&before));
}

#[test]
fn even_tone_and_redness_reduce_blotches() {
    // a skin with a red blotch of 0.1 d (a pimple's halo, a patch of redness), strong or mild
    let (w, h, d) = (800, 800, 300.0);
    let (cx, cy, r) = (400.0, 400.0, 30.0);
    let blotch = |red: f32| {
        Rgb32f::from_fn(w, h, |x, y| {
            let q = (((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)).sqrt() / r).min(3.0);
            let t = (-q * q / 2.0).exp() as f32;
            [SKIN[0] * (1.0 + red * t), SKIN[1] * (1.0 - red / 5.0 * t), SKIN[2]]
        })
    };
    let redness = |img: &Rgb32f| {
        let c = img.data[400 * w + 400];
        let o = img.data[400 * w + 700];
        (c[0] / c[1]).log2() - (o[0] / o[1]).log2()
    };
    // Redness takes any patch redder than the skin around it; Even Tone the mild ones (a strong
    // colour difference is more likely light, or a feature, than a blotch)
    for (k, red, most) in [
        (SkinSmoothing { redness: 100.0, ..Default::default() }, 0.25, 0.5),
        (SkinSmoothing { redness: 100.0, ..Default::default() }, 0.06, 0.5),
        (SkinSmoothing { even_tone: 100.0, ..Default::default() }, 0.06, 0.7),
    ] {
        let before = blotch(red);
        let mut after = before.clone();
        smooth(&mut after, &settings(k, d / w as f64, |_, _| true));
        assert!(redness(&after) < most * redness(&before), "{k:?} {red}: {} vs {}", redness(&after), redness(&before));
        assert!(redness(&after) > 0.0, "{k:?}: towards the skin around it, not past it");
    }
}

#[test]
fn nothing_outside_the_skin_changes() {
    // skin: a disc with the eyes and the mouth cut out
    let (w, h) = (600, 600);
    let hole = |x: f64, y: f64| ((x - 0.4).hypot(y - 0.42) < 0.05) || ((x - 0.6).hypot(y - 0.42) < 0.05) || ((x - 0.5).hypot(y - 0.62) < 0.06);
    let inside = move |x: f64, y: f64| (x - 0.5).hypot(y - 0.5) < 0.3 && !hole(x, y);
    let before = banded(w, h, 120.0, &[(0.006, 0.05), (0.05, 0.08), (0.2, 0.1)]);
    let s = settings(SkinSmoothing { amount: 100.0, texture: -50.0, even_tone: 100.0, redness: 100.0, ..Default::default() }, 0.2, inside);
    let mut after = before.clone();
    smooth(&mut after, &s);
    let mut changed_inside = 0;
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = ((x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64);
            let (a, b) = (after.data[y * w + x], before.data[y * w + x]);
            // well outside the skin (or inside a hole), beyond the stored grid's soft edge
            let far = (nx - 0.5).hypot(ny - 0.5) > 0.31
                || ((nx - 0.4).hypot(ny - 0.42) < 0.04)
                || ((nx - 0.6).hypot(ny - 0.42) < 0.04)
                || ((nx - 0.5).hypot(ny - 0.62) < 0.05);
            if far {
                assert!(a.iter().zip(&b).all(|(p, q)| (p - q).abs() <= 1e-4 * q.abs().max(1e-3)), "{x},{y} changed: {a:?} vs {b:?}");
            } else if inside(nx, ny) && a != b {
                changed_inside += 1;
            }
        }
    }
    assert!(changed_inside > 50_000, "the skin itself is smoothed ({changed_inside} pixels)");
}

#[test]
fn off_another_orientation_or_damaged_data_change_nothing() {
    let before = banded(300, 200, 80.0, &[(0.05, 0.1)]);
    let check = |s: &DevelopSettings| {
        let mut after = before.clone();
        smooth(&mut after, s);
        assert_eq!(after.data, before.data, "{:?}", s.skin);
    };
    check(&settings(SkinSmoothing::default(), 0.2, |_, _| true));
    let mut rotated = settings(SkinSmoothing::SUBTLE, 0.2, |_, _| true);
    rotated.orientation = Orientation::Rotate90;
    check(&rotated);
    let mut other = settings(SkinSmoothing::SUBTLE, 0.2, |_, _| true);
    other.skin.person = 2;
    check(&other);
    let mut off = settings(SkinSmoothing::SUBTLE, 0.2, |_, _| true);
    off.set_section_enabled("skin", false);
    check(&off);
    let mut damaged = settings(SkinSmoothing::SUBTLE, 0.2, |_, _| true);
    if let Some(a) = damaged.skin_analysis.as_mut() {
        a.seg.data = "not base64!".into();
    }
    check(&damaged);
    // hostile faces and sizes don't panic
    let mut weird = settings(SkinSmoothing { amount: 100.0, ..Default::default() }, 0.2, |_, _| true);
    if let Some(a) = weird.skin_analysis.as_mut() {
        a.faces = vec![
            SkinFace { x: f64::NAN, y: 1e300, eyes: f64::INFINITY },
            SkinFace { x: -5.0, y: 0.5, eyes: -1.0 },
            SkinFace { x: 0.5, y: 0.5, eyes: 1e-12 },
        ];
    }
    let mut img = before.clone();
    smooth(&mut img, &weird);
    assert!(img.data.iter().flatten().all(|v| v.is_finite()));
    for (w, h) in [(0, 0), (1, 1), (1, 500), (3, 2)] {
        let mut tiny = Rgb32f::new(w, h);
        smooth(&mut tiny, &settings(SkinSmoothing::SUBTLE, 0.2, |_, _| true));
    }
    // out-of-gamut and non-finite pixels are left as they are
    let mut odd = Rgb32f::from_fn(64, 64, |x, _| if x % 2 == 0 { [-0.1, 0.2, 0.3] } else { [f32::NAN, 0.2, 0.1] });
    let copy = odd.clone();
    smooth(&mut odd, &settings(SkinSmoothing { amount: 100.0, ..Default::default() }, 0.2, |_, _| true));
    assert!(odd.data.iter().zip(&copy.data).all(|(a, b)| a.iter().zip(b).all(|(p, q)| p == q || (p.is_nan() && q.is_nan()))));
}

#[test]
fn a_preview_matches_an_export() {
    // the same photo at a third of the size (a 2.5 MP loupe of a 24 MP export), smoothed: compare
    // after shrinking the big one; eyes a quarter of the width apart
    let s = settings(SkinSmoothing::SUBTLE, 0.25, |x, y| (x - 0.5).hypot(y - 0.5) < 0.35);
    let make = |w: usize| {
        let f = w as f64 / 1800.0;
        banded(w, w * 3 / 4, 450.0 * f, &[(0.03, 0.04), (0.06, 0.06), (0.15, 0.08)])
    };
    let mut big = make(1800);
    let mut small = make(600);
    let (big0, small0) = (big.clone(), small.clone());
    smooth(&mut big, &s);
    smooth(&mut small, &s);
    // the change each made, the big one's averaged down 3 × 3
    let mut err = 0.0f64;
    let mut sum = 0.0f64;
    for y in 0..small.height {
        for x in 0..small.width {
            let mut d_big = 0.0f64;
            for yy in 0..3 {
                for xx in 0..3 {
                    let i = (y * 3 + yy) * big.width + x * 3 + xx;
                    d_big += f64::from(big.data[i][1] - big0.data[i][1]) / 9.0;
                }
            }
            let i = y * small.width + x;
            let d_small = f64::from(small.data[i][1] - small0.data[i][1]);
            err += (d_big - d_small).abs();
            sum += d_small.abs();
        }
    }
    assert!(sum > 1.0, "something was smoothed");
    assert!(err / sum < 0.15, "the preview's change matches the export's (relative error {:.3})", err / sum);
}

#[test]
fn faces_of_different_sizes_get_their_own_bands() {
    // a big face at the left (eyes 200 px apart), a small one at the right (30 px)
    let (w, h) = (1000, 500);
    let mut s = settings(SkinSmoothing { amount: 100.0, ..Default::default() }, 0.2, |_, _| true);
    if let Some(a) = s.skin_analysis.as_mut() {
        a.faces = vec![SkinFace { x: 0.25, y: 0.5, eyes: 0.2 }, SkinFace { x: 0.85, y: 0.5, eyes: 0.03 }];
    }
    // texture of 30 px everywhere: the big face's middle band, but the small face's shape
    let before = banded(w, h, 200.0, &[(0.15, 0.05)]);
    let mut after = before.clone();
    smooth(&mut after, &s);
    let big = amplitude(&after, 250, 100, 400, 30.0) / amplitude(&before, 250, 100, 400, 30.0);
    let small = amplitude(&after, 250, 820, 880, 30.0) / amplitude(&before, 250, 820, 880, 30.0);
    assert!(big < 0.6, "softened on the big face: {big:.3}");
    assert!(small > 0.9, "on the small face it is its shape, kept: {small:.3}");
}

#[test]
fn a_windowed_render_reads_the_room_it_needs() {
    let s = settings(SkinSmoothing::SUBTLE, 0.1, |_, _| true);
    assert!((skin::reach(&s, 1000.0) - (3.0 * skin::LOW * 100.0).ceil()).abs() < 1e-9);
    assert_eq!(skin::reach(&DevelopSettings::default(), 1000.0), 0.0);
    assert!(skin::key(&s).is_some() && skin::key(&DevelopSettings::default()).is_none());
    let mut t = s.clone();
    t.skin.amount += 1.0;
    assert_ne!(skin::key(&s), skin::key(&t), "a slider changes the key");
}

/// Pixel by pixel, not by the formula: a window whose edge is 30 px from a one-stop step reads the step across the
/// evening band's reach (a face 100 px between the eyes: its low band is 22 px wide, 3 sigma 66 px), so it matches the
/// whole render. A reach under about 30 px leaves the step out of the window and changes its edge pixels by a few levels.
#[test]
fn a_window_matches_the_whole_render_across_a_strong_edge_within_the_bands_reach() {
    let (w, h) = (800, 300);
    let s = settings(SkinSmoothing { amount: 100.0, even_tone: 100.0, ..Default::default() }, 0.125, |_, _| true);
    assert!(skin::reach(&s, w as f64) >= 60.0, "the fixture's skin reads {} px around a pixel", skin::reach(&s, w as f64));
    let win = crate::PixelWindow { x: 430, y: 100, w: 60, h: 40 };
    let error = window_error(&stepped(w, h, 400), &s, win);
    assert!(error <= 1, "the window differs from the whole render by {error} levels");
    // the same on the step's other side
    let win = crate::PixelWindow { x: 310, y: 100, w: 60, h: 40 };
    let error = window_error(&stepped(w, h, 400), &s, win);
    assert!(error <= 1, "the window left of the step differs from the whole render by {error} levels");
}

/// Texture works on faces of every size, down to the 40 px between the eyes of a group photo at fit view (the fine
/// band was 0.01 of the eye distance wide: under about 58 px that is under the narrowest blur there is, the band was
/// empty and Texture did nothing; at 58 px and more it is untouched).
#[test]
fn texture_acts_on_small_faces_too() {
    let (w, h) = (1200usize, 200usize);
    let before = banded(w, h, 3.0, &[(1.0, 0.04)]);
    let wave = |eyes_px: f64, k: SkinSmoothing| {
        let s = settings(k, eyes_px / w as f64, |_, _| true);
        let mut after = before.clone();
        smooth(&mut after, &s);
        amplitude(&after, h / 2, 300, 900, 3.0) / amplitude(&before, h / 2, 300, 900, 3.0)
    };
    for eyes in [40.0, 58.0, 116.0] {
        let (soft, sharp) =
            (wave(eyes, SkinSmoothing { texture: -100.0, ..Default::default() }), wave(eyes, SkinSmoothing { texture: 100.0, ..Default::default() }));
        assert!(soft < 0.9, "{eyes} px between the eyes: Texture -100 softens the finest detail: {soft:.3}");
        assert!(sharp > 1.1, "{eyes} px between the eyes: Texture +100 brings it out: {sharp:.3}");
    }
}

/// A preview of a small face is a smaller export of it. A skin texture of the finest detail (noise, pixel to pixel), an
/// export three times the preview's size, shrunk 3 × 3: the preview's retouch agrees with it better than "the band is
/// empty" does (which has Texture do nothing and Amount soften what the export keeps: 100 % and more of the export's
/// change at 40 px between the eyes).
#[test]
fn a_small_faces_preview_agrees_with_its_export_in_the_finest_detail() {
    let hash = |x: usize, y: usize| -> f32 {
        let mut v = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        v ^= v >> 29;
        v = v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        v ^= v >> 32;
        (v & 0xffff) as f32 / 65535.0 - 0.5
    };
    let (bw, bh) = (1200usize, 900usize);
    let export = Rgb32f::from_fn(bw, bh, |x, y| SKIN.map(|c| c * (1.0 + 0.10 * hash(x, y) + 0.05 * (x as f32 / 25.0).sin())));
    let preview = Rgb32f::from_fn(bw / 3, bh / 3, |x, y| {
        let mut a = [0f32; 3];
        for p in (0..9).map(|i| export.data[(y * 3 + i / 3) * bw + x * 3 + i % 3]) {
            a = std::array::from_fn(|k| a[k] + p[k] / 9.0);
        }
        a
    });
    let eyes = 40.0; // px between the eyes in the preview, 120 in the export
    for (name, k) in [
        ("Amount", SkinSmoothing { amount: 100.0, ..Default::default() }),
        ("Texture +100", SkinSmoothing { texture: 100.0, ..Default::default() }),
        ("Texture -100", SkinSmoothing { texture: -100.0, ..Default::default() }),
    ] {
        let (mut big, mut small) = (export.clone(), preview.clone());
        smooth(&mut big, &settings(k, 3.0 * eyes / bw as f64, |_, _| true));
        smooth(&mut small, &settings(k, eyes / preview.width as f64, |_, _| true));
        let (mut error, mut change) = (0.0f64, 0.0f64);
        for y in 8..preview.height - 8 {
            for x in 8..preview.width - 8 {
                let shrunk = (0..9).map(|i| f64::from(big.data[(y * 3 + i / 3) * bw + x * 3 + i % 3][1]) / 9.0).sum::<f64>();
                error += (shrunk - f64::from(small.data[y * preview.width + x][1])).abs();
                change += (shrunk - f64::from(preview.data[y * preview.width + x][1])).abs();
            }
        }
        assert!(change > 10.0, "{name}: the export is retouched ({change:.1})");
        assert!(error < 0.8 * change, "{name}: the preview's retouch agrees with the export's: error {error:.1} of a change of {change:.1}");
    }
}

/// The fine band's blur by the face's size: under the narrowest blur there is ([`skin::NARROWEST_BLUR`], about 82 px between
/// the eyes) the narrowest blur at the share that keeps the variance, growing with the face up to 1, and from there the
/// blur wanted. The variance the band really takes out ([`gaussian`]'s boxes are whole pixels) does not jump as a face
/// grows past 58 px, where the blur used to switch from a half share to twice the variance wanted.
#[test]
fn the_fine_bands_blur_follows_the_faces_size() {
    let bucket = |d: f64| skin::Bucket { members: vec![0], all: true, d, region: [0, 0, 1, 1] };
    // the narrowest blur's standard deviation is what `gaussian` really makes, for it and for anything up to about 1 px
    assert!((lcc_raster::blur::box_sigma(0.6) as f64 - skin::NARROWEST_BLUR).abs() < 1e-3);
    assert!((lcc_raster::blur::box_sigma(skin::NARROWEST_BLUR as f32) as f64 - skin::NARROWEST_BLUR).abs() < 1e-3);
    // from the narrowest blur's width on: the blur wanted, whole
    let at = skin::NARROWEST_BLUR / skin::FINE;
    for d in [at, at * 1.0001, 100.0, 116.0, 400.0, 3000.0] {
        let (sigma, share) = bucket(d).fine();
        assert!((f64::from(sigma) - skin::FINE * d).abs() < 1e-4 * f64::from(sigma), "{d}: {sigma}");
        assert_eq!(share, 1.0, "{d} px between the eyes: the band is blurred by {sigma}");
    }
    // below it: the narrowest blur at a share that grows with the face, reaching 1 where the blur wanted is that narrow
    let mut last = 0.0f32;
    for d in [1.0, 5.0, 20.0, 40.0, 50.0, 57.0, 58.0, 60.0, 70.0, 80.0, at * 0.9999] {
        let (sigma, share) = bucket(d).fine();
        assert!(f64::from(sigma) > 0.58, "the blur is one that blurs: {sigma}");
        let wanted = (skin::FINE * d / skin::NARROWEST_BLUR).powi(2) as f32;
        assert!((share - wanted).abs() < 1e-6 && share > last && share < 1.0, "{d}: share {share}, wanted {wanted}, last {last}");
        last = share;
    }
    // the variance the band takes out, by the blur `gaussian` really makes, is continuous as the face grows across 58 px and on
    // up to the narrowest blur's width (finer than the box blur's own steps further up, which are not this fix's)
    let taken = |d: f64| {
        let (sigma, share) = bucket(d).fine();
        f64::from(share) * f64::from(lcc_raster::blur::box_sigma(sigma)).powi(2)
    };
    let mut d = 30.0;
    while d < at {
        let (a, b) = (taken(d), taken(d + 0.25));
        assert!(b >= a * 0.999 && b <= a * 1.03, "the variance taken out jumps between {d} and {} px: {a} → {b}", d + 0.25);
        d += 0.25;
    }
    // and it is the variance wanted (0.01 d)² wherever the blur is the narrowest one
    for d in [30.0, 58.0, 70.0, 80.0] {
        let wanted = (skin::FINE * d).powi(2);
        assert!((taken(d) / wanted - 1.0).abs() < 1e-3, "{d}: takes out {} of the {wanted} wanted", taken(d));
    }
    // a degenerate face: no fine band, no NaN, no infinity
    for d in [0.0, f64::NAN, -3.0, f64::INFINITY, f64::NEG_INFINITY] {
        let (sigma, share) = bucket(d).fine();
        assert!(sigma.is_finite() && share == 0.0, "{d}: {sigma} {share}");
    }
}

/// A real segmentation's edge is soft (logits -4 to +4): the retouch fades out with the skin's coverage down to the
/// cells whose logit is -4 (2 %), it does not stop at a hard edge where the coverage is still a quarter.
#[test]
fn the_retouch_fades_out_over_the_segmentations_soft_edge() {
    let (w, h, d) = (800usize, 300usize, 100.0);
    // logit -4 at x = 0.4, 0 at 0.5, +4 at 0.6, then on up to the full skin (a ramp of 40 per unit of the long edge)
    let ramp = |x: f64, _: f64| ((x - 0.5) * 40.0) as f32;
    let s = settings_soft(SkinSmoothing { amount: 100.0, ..Default::default() }, d / w as f64, ramp);
    let before = banded(w, h, d, &[(0.06, 0.05)]);
    let frame = Frame::new(w, h, &s, true);
    let work = skin::plan(w, h, &s, &frame, frame.px_per_long(w)).expect("skin is found");
    // the coverage plane reaches out to where the logit is about -4 (x = 320), not to where it is -1 (x = 380)
    assert!(work.origin.0 <= 330, "the coverage starts at column {}, the skin's soft edge at 320", work.origin.0);
    let mut after = before.clone();
    smooth(&mut after, &s);
    // the mean change per column band: some at 5 % coverage (x = 340), a good deal less than inside the skin (x = 600)
    let change = |x0: usize, x1: usize| {
        let mut sum = 0.0f64;
        for y in 0..h {
            for x in x0..x1 {
                sum += f64::from((after.data[y * w + x][1] - before.data[y * w + x][1]).abs());
            }
        }
        sum / ((x1 - x0) * h) as f64
    };
    let (edge, inside) = (change(334, 346), change(594, 606));
    assert!(edge > 0.0, "the soft edge's few percent of skin is retouched too");
    assert!(edge < 0.2 * inside, "and by that share: {edge:.5} against {inside:.5} inside");
}

/// Pixels with less skin coverage than 1/256 are left exactly as they are; at and above it they are retouched. A hard
/// edge's far side and the box around a skin shape sit at a coverage of 1e-5 and below, a soft edge crosses the floor
/// between the logits -5.5 and -4.1.
#[test]
fn pixels_below_the_coverage_floor_are_left_alone_and_those_above_it_are_retouched() {
    let (w, h, d) = (800usize, 300usize, 100.0);
    // full skin up to x = 0.5, then a ramp of 120 logits per unit down to -12 at 0.6; a spot of skin in the far corner
    // makes the box cover the ramp's whole length
    let skin = |x: f64, y: f64| if x > 0.95 && y > 0.8 { 12.0 } else { (12.0 - (x - 0.5).max(0.0) * 240.0).max(-12.0) as f32 };
    let s = settings_soft(SkinSmoothing { amount: 100.0, ..Default::default() }, d / w as f64, skin);
    let before = banded(w, h, d, &[(0.06, 0.05), (0.01, 0.05)]);
    let frame = Frame::new(w, h, &s, true);
    let work = skin::plan(w, h, &s, &frame, frame.px_per_long(w)).expect("skin is found");
    let mut after = before.clone();
    smooth(&mut after, &s);
    let floor = 1.0f32 / 256.0; // the documented floor: a coverage under 1/256 is left alone
    let (mut below, mut above, mut unchanged_below, mut changed_above, mut in_the_band, mut changed_in_the_band) = (0, 0, 0, 0, 0, 0);
    for (i, c) in work.cover.data.iter().enumerate() {
        let (x, y) = (i % work.cover.width + work.origin.0, i / work.cover.width + work.origin.1);
        let moved = after.data[y * w + x] != before.data[y * w + x];
        if *c < floor * 0.999 {
            below += 1;
            unchanged_below += usize::from(!moved);
        } else if *c > floor * 1.001 {
            above += 1;
            changed_above += usize::from(moved);
            if *c < 4.0 * floor {
                in_the_band += 1;
                changed_in_the_band += usize::from(moved);
            }
        }
    }
    assert!(below > 1000 && in_the_band > 100, "the fixture has pixels below the floor ({below}) and just above it ({in_the_band})");
    assert_eq!(unchanged_below, below, "a pixel under the floor is left exactly as it is");
    assert!(changed_above >= above * 99 / 100, "pixels above the floor are retouched: {changed_above} of {above}");
    assert!(changed_in_the_band >= in_the_band * 95 / 100, "and those just above it: {changed_in_the_band} of {in_the_band}");
}

/// A skin coverage of exactly the floor (1/256, [`skin::MIN_COVER`]) is retouched, the next float below it is not, and the next
/// above it is: the contract is `coverage < floor` leaves a pixel alone. All three places that apply the floor (the box
/// of the pixels a group changes, the bands' input, the combine step) hold it, since a pixel the bands' input leaves out
/// has no weight and is not retouched at all.
#[test]
fn a_coverage_of_exactly_the_floor_is_retouched_and_just_under_it_is_not() {
    let (w, h, d) = (200usize, 120usize, 40.0);
    let before = banded(w, h, d, &[(0.2, 0.08), (0.06, 0.06)]);
    let p = skin::Params::of(&SkinSmoothing { amount: 100.0, ..Default::default() });
    let floor = skin::MIN_COVER;
    let below = f32::from_bits(floor.to_bits() - 1);
    let above = f32::from_bits(floor.to_bits() + 1);
    let changed_with = |coverage: f32| {
        let cover = lcc_raster::Plane::from_fn(w, h, |_, _| coverage);
        let faces = vec![skin::FacePx { x: w as f64 / 2.0, y: h as f64 / 2.0, d }];
        let work = skin::work_of(cover, (0, 0), faces, p, w, h);
        let mut after = before.clone();
        skin::apply_work(&mut after, &work);
        after.data.iter().zip(&before.data).filter(|(a, b)| a != b).count()
    };
    assert_eq!(changed_with(below), 0, "a coverage just under the floor leaves everything alone");
    assert!(changed_with(floor) > w * h / 2, "a coverage of exactly the floor is retouched");
    assert!(changed_with(above) > w * h / 2, "and one just above it");
}

/// Faces whose eye distances are within the ratio share their bands: a face exactly the ratio larger than the smallest
/// is in its bucket, one float more is not.
#[test]
fn faces_exactly_the_bucket_ratio_apart_share_their_bands_and_one_float_more_do_not() {
    let face = |d: f64| skin::FacePx { x: 0.0, y: 0.0, d };
    let small = 40.0;
    let exactly = small * skin::BUCKET_RATIO;
    let more = f64::from_bits(exactly.to_bits() + 1);
    let less = f64::from_bits(exactly.to_bits() - 1);
    assert_eq!(skin::buckets(&[face(small), face(exactly)]), vec![vec![0, 1]], "exactly the ratio: one bucket");
    assert_eq!(skin::buckets(&[face(small), face(less)]), vec![vec![0, 1]], "just under it: one bucket");
    assert_eq!(skin::buckets(&[face(small), face(more)]), vec![vec![0], vec![1]], "one float over it: two");
    // (the order faces are given in does not matter, the smallest anchors the group)
    assert_eq!(skin::buckets(&[face(exactly), face(small)]), vec![vec![1, 0]]);
}

/// A face the correction cannot place (its centre is far outside the photo: a damaged stored analysis) does not make the
/// skin "somebody facing away": the skin is still measured by the face's own size, at the middle of the skin; a face that can be placed
/// keeps its own place, and the unplaceable one is left out beside it.
#[test]
fn a_face_the_correction_cannot_place_still_gives_the_skin_its_scale() {
    let (w, h) = (400usize, 300usize);
    let k = SkinSmoothing { amount: 100.0, ..Default::default() };
    let with_faces = |faces: Vec<SkinFace>| {
        let mut s = settings(k, 0.1, |x, y| ((x - 0.5) / 0.3).hypot((y - 0.5) / 0.4) < 0.5);
        s.optics.distortion = 100.0;
        s.skin_analysis.as_mut().expect("an analysis").faces = faces;
        let frame = Frame::new(w, h, &s, false);
        let ppl = frame.px_per_long(w);
        (skin::plan(w, h, &s, &frame, ppl).expect("skin is found"), ppl)
    };
    // (the probe: 1e4 of the photo's size away is a place the lens cannot invert)
    let (work, ppl) = with_faces(vec![SkinFace { x: 1e4, y: 1e4, eyes: 0.1 }]);
    assert_eq!(work.faces.len(), 1);
    let eyes = work.faces[0].d / ppl;
    assert!((eyes - 0.1).abs() < 1e-9, "measured by the face's own eye distance, not the average portrait's ({eyes})");
    let (cx, cy) = (work.origin.0 as f64 + work.cover.width as f64 / 2.0, work.origin.1 as f64 + work.cover.height as f64 / 2.0);
    assert!((work.faces[0].x - cx).abs() < 1.0 && (work.faces[0].y - cy).abs() < 1.0, "at the middle of the skin");
    // beside a face that can be placed it is left out, as before
    let (work, _) = with_faces(vec![SkinFace { x: 0.5, y: 0.5, eyes: 0.07 }, SkinFace { x: 1e4, y: 1e4, eyes: 0.1 }]);
    assert_eq!(work.faces.len(), 1);
    assert!((work.faces[0].x - w as f64 / 2.0).abs() < 2.0, "the placed one is where it is");
    // no faces at all: the average portrait's, as before
    let (work, ppl) = with_faces(vec![]);
    assert!((work.faces[0].d / ppl - skin::NO_FACE_EYES).abs() < 1e-9);
}

/// Skin without a face (somebody facing away): the bands are measured by an average portrait's eye distance
/// ([`skin::NO_FACE_EYES`] of the long edge), the skin is smoothed at that scale and a window reads that scale's room.
#[test]
fn skin_without_a_face_is_smoothed_at_an_average_portraits_scale() {
    // 1000 px wide: the assumed eye distance is 40 px (0.04). Bumps of 0.2 d (8 px) are the middle band, blotches of
    // 0.5 d (20 px) the low band, which Amount leaves alone
    let (w, h, d) = (1000usize, 300usize, 40.0);
    let amount = SkinSmoothing { amount: 100.0, ..Default::default() };
    let mut faceless = settings(amount, 0.2, |_, _| true);
    if let Some(a) = faceless.skin_analysis.as_mut() {
        a.faces = vec![];
    }
    let kept = |wl: f64| {
        let before = banded(w, h, d, &[(wl, 0.04)]);
        let mut after = before.clone();
        smooth(&mut after, &faceless);
        amplitude(&after, h / 2, 300, 700, wl * d) / amplitude(&before, h / 2, 300, 700, wl * d)
    };
    for wl in [0.1, 0.15, 0.2, 0.25, 0.35, 0.5, 0.8] {
        eprintln!("DBG wl {wl}: {:.3}", kept(wl));
    }
    let (bumps, blotches) = (kept(0.2), kept(0.5));
    assert!(bumps < 0.5, "the middle band is softened without a face too: {bumps:.3}");
    assert!(blotches > 0.75, "a face this size keeps blotches of its own size: {blotches:.3}");
    // a windowed render asks for room around the window
    let reach = skin::reach(&faceless, w as f64);
    assert!(reach > 0.0, "a faceless analysis still reads around a pixel: {reach}");
    // and a window of it matches the whole render: the stop's edge 12 px left of the window (the assumed face's low band
    // is 7 px wide) is within the room the window reads
    let evened = SkinSmoothing { amount: 100.0, even_tone: 100.0, ..Default::default() };
    let mut faceless = settings(evened, 0.2, |_, _| true);
    if let Some(a) = faceless.skin_analysis.as_mut() {
        a.faces = vec![];
    }
    let win = crate::PixelWindow { x: 412, y: 100, w: 60, h: 40 };
    let error = window_error(&stepped(w, h, 400), &faceless, win);
    assert!(error <= 1, "a window of faceless skin differs from the whole render by {error} levels");
}

#[test]
fn a_whole_render_with_smooth_skin_matches_a_windowed_one() {
    use crate::{PixelWindow, RenderRequest, SourceInfo, render};
    let src = banded(800, 600, 100.0, &[(0.05, 0.08), (0.2, 0.05)]);
    let s = settings(SkinSmoothing { amount: 80.0, even_tone: 60.0, ..Default::default() }, 0.125, |x, y| (x - 0.5).hypot(y - 0.5) < 0.3);
    let info = SourceInfo::default();
    let full = render(&src, &info, &s, &RenderRequest::fit(800, 600)).image;
    let win = PixelWindow { x: 380, y: 280, w: 64, h: 48 };
    let part = render(&src, &info, &s, &RenderRequest { window: Some(win), ..RenderRequest::fit(800, 600) }).image;
    let mut worst = 0u8;
    for y in 0..win.h {
        for x in 0..win.w {
            let a = full.data[(win.y + y) * 800 + win.x + x];
            let b = part.data[y * win.w + x];
            for k in 0..3 {
                worst = worst.max(a[k].abs_diff(b[k]));
            }
        }
    }
    assert!(worst <= 2, "window differs by {worst}");
    // and the smoothing shows in the render at all
    let plain = render(&src, &info, &DevelopSettings::default(), &RenderRequest::fit(800, 600)).image;
    assert_ne!(plain.data, full.data);
}

#[test]
#[ignore = "timing: cargo test -p lcc-pipeline --release smooth_skin_speed -- --ignored --nocapture"]
fn smooth_skin_speed() {
    // a 2.5 MP portrait whose face and neck are a third of the frame
    let (w, h) = (1936, 1290);
    let s = settings(SkinSmoothing::SUBTLE, 0.09, |x, y| ((x - 0.5) / 0.6).hypot((y - 0.5) / 0.9) < 0.5);
    let img = banded(w, h, 0.09 * w as f64, &[(0.006, 0.03), (0.05, 0.05), (0.2, 0.05)]);
    for _ in 0..3 {
        let mut a = img.clone();
        let t = std::time::Instant::now();
        smooth(&mut a, &s);
        eprintln!("smooth skin {w}×{h}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    }
}

/// Smooth Skin, the retouch of people's parts and Find Blemishes read a stored grid through one loop, so they agree on
/// where the skin is: the same coverage at every pixel, and none outside the grid's own rectangle (a stored grid's edge
/// cells are not extended over the rest of the photo).
#[test]
fn smooth_skin_the_parts_retouch_and_blemishes_agree_on_the_coverage_of_a_stored_grid() {
    use crate::{blemish, masks::SegGrid, retouch};
    // a grid over part of the photo only (a person's region), skin all the way to its edge cells, under a lens correction
    let side = 64;
    let rect = [0.25, 0.2, 0.7, 0.8];
    let seg = SegMask::from_logits_in(side, &vec![12.0; side * side], rect);
    let mut s = DevelopSettings { skin: SkinSmoothing::SUBTLE, ..Default::default() };
    s.optics.distortion = 40.0;
    s.skin_analysis = Some(SkinAnalysis {
        area: s.skin.area,
        person: s.skin.person,
        orientation: s.orientation,
        frame: lcc_develop::AnalysisFrame::Photo,
        seg: seg.clone(),
        faces: vec![SkinFace { x: 0.45, y: 0.4, eyes: 0.1 }],
    });
    let frame = Frame::new(400, 300, &s, false);
    let (nw, nh) = frame.native_size();
    let (w, h) = (nw.round() as usize, nh.round() as usize);
    let work = skin::plan(w, h, &s, &frame, frame.px_per_long(w)).expect("a plan");
    let plane = blemish::skin_plane(&seg, &frame, w, h).expect("a plane");
    let grid = SegGrid::new(&seg).expect("a grid");
    let (rx, ry, part) = retouch::coverage(&grid, &frame, w, h).expect("a part");
    assert_eq!((rx, ry, part.width, part.height), (work.origin.0, work.origin.1, work.cover.width, work.cover.height), "the same box");
    let to_photo = frame.for_mask(true).out_to_mask(w, h);
    let (mut inside, mut outside) = (0, 0);
    for y in 0..work.cover.height {
        for x in 0..work.cover.width {
            let (a, b, c) =
                (work.cover.data[y * work.cover.width + x], part.data[y * part.width + x], plane.data[(work.origin.1 + y) * w + work.origin.0 + x]);
            assert!((a - b).abs() < 1e-6 && (a - c).abs() < 1e-6, "({x}, {y}): plan {a}, parts {b}, blemishes {c}");
            let n = to_photo.apply(lcc_geom::Point::new((work.origin.0 + x) as f64 + 0.5, (work.origin.1 + y) as f64 + 0.5));
            if n.x >= rect[0] && n.x <= rect[2] && n.y >= rect[1] && n.y <= rect[3] {
                inside += 1;
                assert!(a > 0.99, "({x}, {y}) is in the grid, on skin: {a}");
            } else {
                outside += 1;
                assert_eq!(a, 0.0, "({x}, {y}) is outside the grid: no skin");
            }
        }
    }
    assert!(inside > 1000 && outside > 50, "the box holds both ({inside} inside, {outside} outside)");
    // and Find Blemishes' whole-render plane has none anywhere outside the rectangle either
    for (i, c) in plane.data.iter().enumerate() {
        let n = to_photo.apply(lcc_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5));
        if !(n.x >= rect[0] && n.x <= rect[2] && n.y >= rect[1] && n.y <= rect[3]) {
            assert_eq!(*c, 0.0, "pixel {i} is outside the grid");
        }
    }
}

#[test]
#[ignore = "timing: cargo test -p lcc-pipeline --release the_coverage_loop_speed -- --ignored --nocapture"]
fn the_coverage_loop_speed() {
    use lcc_geom::Point;
    // a 24 MP export: the person box is most of the frame; without a warp and under a lens correction
    let (w, h) = (6000usize, 4000usize);
    for (name, edit) in [("no warp", (|_: &mut DevelopSettings| {}) as fn(&mut DevelopSettings)), ("lens distortion", |s| s.optics.distortion = 40.0)]
    {
        let mut s = settings(SkinSmoothing::SUBTLE, 0.09, |x, y| ((x - 0.5) / 0.6).hypot((y - 0.5) / 0.9) < 0.5);
        edit(&mut s);
        let frame = Frame::new(w, h, &s, false);
        let grid = crate::masks::SegGrid::new(&s.skin_analysis.as_ref().expect("an analysis").seg).expect("a grid");
        let b = grid.bounds_above(skin::MIN_LOGIT).expect("skin");
        let bx = skin::photo_box_in_output(&frame, b, w, h).expect("a box");
        for round in 0..3 {
            let t = std::time::Instant::now();
            let cover = skin::grid_coverage(&grid, &frame, w, h, bx);
            let shared = t.elapsed().as_secs_f64() * 1e3;
            // the affine row step the loops used before the warp was applied to them (valid without one only)
            let t = std::time::Instant::now();
            let a = frame.out_to_norm(w, h);
            let (mw, mh) = (bx.1 - bx.0, bx.3 - bx.2);
            let mut rows = lcc_raster::Plane::new(mw, mh);
            lcc_raster::par_rows(&mut rows.data, mw, |y, row| {
                let n0 = a.apply(Point::new(bx.0 as f64 + 0.5, (bx.2 + y) as f64 + 0.5));
                for (x, v) in row.iter_mut().enumerate() {
                    let n = Point::new(n0.x + a.0[0] * x as f64, n0.y + a.0[1] * x as f64);
                    *v = if grid.contains(n) { 1.0 / (1.0 + skin::fast_exp2(-grid.logit(n) * std::f32::consts::LOG2_E)) } else { 0.0 };
                }
            });
            let step = t.elapsed().as_secs_f64() * 1e3;
            let worst = cover.data.iter().zip(&rows.data).map(|(p, q)| (p - q).abs()).fold(0.0f32, f32::max);
            eprintln!(
                "{name} round {round}: coverage {mw}x{mh}: shared loop {shared:.1} ms, row step {step:.1} ms (largest difference {worst:.1e}; the row step is only the same mapping without a warp)"
            );
        }
    }
}

#[test]
fn the_fast_logarithm_and_power_are_accurate() {
    use crate::skin::{fast_exp2, fast_log2};
    for i in 0..10_000 {
        let x = 1e-6f32 * 1.0017f32.powi(i * 2);
        assert!((fast_log2(x) - x.log2()).abs() < 2e-6, "{x}: {} vs {}", fast_log2(x), x.log2());
    }
    for i in -2000..2000 {
        let x = i as f32 / 100.0;
        let (a, b) = (fast_exp2(x), x.exp2());
        assert!((a - b).abs() <= 4e-6 * b, "{x}: {a} vs {b}");
    }
    assert_eq!(fast_exp2(0.0), 1.0);
    assert_eq!(fast_exp2(-200.0), 0.0);
    assert!(fast_exp2(500.0).is_finite() && fast_exp2(f32::NAN) == 1.0);
}

#[test]
fn reduce_shine_tones_down_hot_spots_and_leaves_the_rest() {
    // a shiny spot of 0.1 d, a stop brighter than the skin and paler, in a skin that ends at x = 0.75
    let (w, h, d) = (800, 800, 300.0);
    let (cx, cy, r) = (300.0, 400.0, 30.0);
    let before = Rgb32f::from_fn(w, h, |x, y| {
        let q = (((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)).sqrt() / r).min(3.0);
        let t = (-q * q / 2.0).exp() as f32;
        // (brighter, and towards white)
        SKIN.map(|c| c * (1.0 + t) + 0.25 * t)
    });
    let s = settings(SkinSmoothing { shine: 100.0, ..Default::default() }, d / w as f64, |x, _| x < 0.75);
    let mut after = before.clone();
    smooth(&mut after, &s);
    let lum = |p: [f32; 3]| 0.2627 * p[0] + 0.678 * p[1] + 0.0593 * p[2];
    let at = |img: &Rgb32f, x: usize, y: usize| img.data[y * w + x];
    let (hot0, hot1) = (lum(at(&before, 300, 400)), lum(at(&after, 300, 400)));
    let skin0 = lum(at(&before, 500, 400));
    assert!((hot1 / skin0).log2() < 0.6 * (hot0 / skin0).log2(), "the hot spot is toned down: {hot0} → {hot1} (skin {skin0})");
    // its colour comes back towards the skin's (redder than the washed-out spot)
    let rg = |p: [f32; 3]| (p[0] / p[1]).log2();
    assert!(rg(at(&after, 300, 400)) > rg(at(&before, 300, 400)) + 0.02);
    // the plain skin around it and everything outside the skin stay
    for (x, y) in [(550, 400), (500, 150)] {
        let (a, b) = (at(&before, x, y), at(&after, x, y));
        assert!((lum(a) / lum(b) - 1.0).abs() < 0.02, "skin at {x},{y}: {a:?} → {b:?}");
    }
    assert_eq!(at(&before, 700, 400), at(&after, 700, 400), "outside the skin");
    // off: nothing changes
    let mut same = before.clone();
    smooth(&mut same, &settings(SkinSmoothing::default(), d / w as f64, |x, _| x < 0.75));
    assert_eq!(same.data, before.data);
}

/// A 400 × 300 dark source with a bright dot of radius 14 at the source pixel `at`, and where the render of `s` (the
/// frame's own resampler, the whole photo) shows it: the frame, the output size and the dot's centre in output pixels.
pub(crate) fn dot_in_render(s: &DevelopSettings, at: (f64, f64)) -> (Frame, usize, usize, lcc_geom::Point) {
    let src = Rgb32f::from_fn(400, 300, |x, y| if (x as f64 + 0.5 - at.0).hypot(y as f64 + 0.5 - at.1) < 14.0 { [1.0; 3] } else { [0.1; 3] });
    let frame = Frame::new(400, 300, s, false);
    let (nw, nh) = frame.native_size();
    let (w, h) = (nw.round() as usize, nh.round() as usize);
    let out = frame.sample(&src, w, h);
    let (mut n, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64);
    for (i, p) in out.data.iter().enumerate() {
        // (the blank canvas past a warp is a light grey, 0.55: only the dot is brighter than 0.8)
        if p[0] > 0.8 {
            n += 1.0;
            sx += (i % w) as f64 + 0.5;
            sy += (i / w) as f64 + 0.5;
        }
    }
    assert!(n > 100.0, "the dot is in the render ({n} pixels)");
    (frame, w, h, lcc_geom::Point::new(sx / n, sy / n))
}

/// The edits the stored-grid tests run under: a stored skin or part grid is on the photo before the warp, so every one of
/// these moves where the photo's content is in the render, and the coverage has to move with it.
pub(crate) fn warped_edits() -> [(&'static str, fn(&mut DevelopSettings)); 5] {
    [
        ("flip v", |s| s.crop.flip_v = true),
        ("lens distortion", |s| s.optics.distortion = 100.0),
        ("keystone and turn", |s| {
            s.geometry.vertical = 45.0;
            s.geometry.rotate = 6.0;
        }),
        ("flip h, quarter turn, distortion", |s| {
            s.crop.flip_h = true;
            s.orientation = Orientation::Rotate90;
            s.optics.distortion = -60.0;
        }),
        ("quarter turn and keystone", |s| {
            s.orientation = Orientation::Rotate270;
            s.geometry.vertical = -40.0;
        }),
    ]
}

/// Smooth Skin's coverage and its faces follow the photo's content through the lens correction, the keystone, the
/// turns and the flips: the grid the models made is on the photo before the warp (their input is the photo with the
/// orientation only), so a skin found on a dot is still on the dot in the render. (They were read as coordinates of the
/// corrected picture: displaced by the warp, by percent of the long edge.)
#[test]
fn the_skin_and_the_faces_follow_the_photo_through_the_warp() {
    let at = (310.0, 70.0);
    for (name, edit) in warped_edits() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let (frame, w, h, dot) = dot_in_render(&s, at);
        // the dot on the oriented photo, where the stored grid and the face are
        let p = frame.source_to_photo(lcc_geom::Point::new(at.0 / 400.0, at.1 / 300.0));
        let (ow, oh) = (frame.ow, frame.oh);
        let mut set = settings(SkinSmoothing { amount: 100.0, ..Default::default() }, 0.1, |x, y| ((x - p.x) * ow).hypot((y - p.y) * oh) < 20.0);
        set.skin_analysis.as_mut().expect("the analysis").faces = vec![SkinFace { x: p.x, y: p.y, eyes: 0.1 }];
        set.orientation = s.orientation;
        set.optics = s.optics.clone();
        set.geometry = s.geometry.clone();
        set.crop = s.crop;
        set.skin_analysis.as_mut().expect("the analysis").orientation = s.orientation;
        let frame = Frame::new(400, 300, &set, false);
        let ppl = frame.px_per_long(w);
        let work = skin::plan(w, h, &set, &frame, ppl).expect("skin is found");
        let (mut n, mut cx, mut cy) = (0.0f64, 0.0f64, 0.0f64);
        for (i, c) in work.cover.data.iter().enumerate() {
            let (x, y) = ((i % work.cover.width + work.origin.0) as f64 + 0.5, (i / work.cover.width + work.origin.1) as f64 + 0.5);
            n += f64::from(*c);
            cx += f64::from(*c) * x;
            cy += f64::from(*c) * y;
        }
        let (cx, cy) = (cx / n, cy / n);
        assert!(
            (cx - dot.x).hypot(cy - dot.y) < 3.0,
            "{name}: the coverage is centred at ({cx:.1}, {cy:.1}), the dot is at ({:.1}, {:.1})",
            dot.x,
            dot.y
        );
        let face = work.faces.first().expect("one face");
        assert!(
            (face.x - dot.x).hypot(face.y - dot.y) < 3.0,
            "{name}: the face is at ({:.1}, {:.1}), the dot is at ({:.1}, {:.1})",
            face.x,
            face.y,
            dot.x,
            dot.y
        );
    }
}
