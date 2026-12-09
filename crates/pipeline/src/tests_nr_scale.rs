//! Noise reduction is resolution independent (issue #960): a preview looks like the full-size
//! render scaled down, whatever the preview's size and whichever source level it is drawn from.

use crate::local::{denoise, log_lum, nr_params};
use crate::{RenderRequest, SourceInfo, plan, render};
use lcc_develop::{DevelopSettings, Process};
use lcc_raster::resample::{Filter, resize};
use lcc_raster::{Rgb32f, Rgba8};

const W: usize = 1536;
const H: usize = 1024;

/// Deterministic standard normal samples (xorshift + Box-Muller).
struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn normal(&mut self) -> f32 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }
}

/// A `W × H` linear scene: a gradient, an edge and texture from 3 to 750 px wavelength, with white
/// luminance noise of `noise` stops and colour noise.
fn noisy_scene(noise: f32) -> Rgb32f {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let n: Vec<[f32; 4]> = (0..W * H).map(|_| [rng.normal(), rng.normal(), rng.normal(), rng.normal()]).collect();
    Rgb32f::from_fn(W, H, |x, y| {
        let r = n[y * W + x];
        let (xf, yf) = (x as f32, y as f32);
        let tex = 0.25 * (xf / 120.0).sin() * (yf / 90.0).cos()
            + 0.12 * ((xf + yf) / 16.0).sin()
            + 0.08 * (xf / 6.0).sin() * (yf / 7.0).sin()
            + 0.05 * ((xf - 2.0 * yf) / 3.0).sin();
        let edge = if x > 900 { 1.2 } else { 0.0 };
        let y0 = 0.18 * (-1.5 + 1.5 * yf / H as f32 + tex + edge + noise * r[0]).exp2();
        let c = |v: f32| y0 * (1.0 + 0.3 * noise * v).max(0.05);
        [c(r[1]), c(r[2]), c(r[3])]
    })
}

fn scaled(img: &Rgb32f, s: f32) -> Rgb32f {
    resize(img, (W as f32 * s).round() as usize, (H as f32 * s).round() as usize, Filter::Mitchell)
}

/// RMS difference of log2 luminance (stops).
fn rms_log(a: &Rgb32f, b: &Rgb32f) -> f32 {
    let n = a.data.len() as f32;
    (a.data.iter().zip(&b.data).map(|(p, q)| (log_lum(*p) - log_lum(*q)).powi(2)).sum::<f32>() / n).sqrt()
}

/// RMS difference of chromaticity (r and b over r + g + b).
fn rms_chroma(a: &Rgb32f, b: &Rgb32f) -> f32 {
    let ch = |p: [f32; 3]| {
        let s = (p[0] + p[1] + p[2]).max(1e-6);
        [p[0] / s, p[2] / s]
    };
    let d = |p: [f32; 3], q: [f32; 3]| (ch(p)[0] - ch(q)[0]).powi(2) + (ch(p)[1] - ch(q)[1]).powi(2);
    (a.data.iter().zip(&b.data).map(|(p, q)| d(*p, *q)).sum::<f32>() / a.data.len() as f32).sqrt()
}

/// For each preview scale `k`: (k, how far the preview is from the full-size render scaled down,
/// how far it would be with noise reduction left off).
fn preview_error(s: &DevelopSettings, scales: &[f32], metric: fn(&Rgb32f, &Rgb32f) -> f32) -> Vec<(f32, f32, f32)> {
    let src = noisy_scene(0.15);
    let mut full = src.clone();
    denoise(&mut full, s, 1.0);
    scales
        .iter()
        .map(|&k| {
            let reference = scaled(&full, k);
            let plain = scaled(&src, k);
            let mut preview = plain.clone();
            denoise(&mut preview, s, k);
            (k, metric(&preview, &reference), metric(&plain, &reference))
        })
        .collect()
}

const SCALES: [f32; 6] = [0.5, 0.33, 0.25, 0.167, 0.1, 0.05];

#[test]
fn luminance_nr_preview_matches_full_size_scaled_down() {
    let mut s = DevelopSettings::default();
    s.detail.nr_luminance = 50.0;
    s.detail.nr_detail = 50.0;
    s.detail.nr_color = 0.0;
    for (k, err, off) in preview_error(&s, &SCALES, rms_log) {
        let ratio = err / off;
        eprintln!("luminance NR, preview at {k}: {err:.4} stops from the full-size render scaled down ({ratio:.2} of NR off)");
        // Before #960 the radius stopped shrinking at 0.4×: 2.3× (at 0.167) to 6× (at 0.05) further
        // off than no noise reduction at all, and 0.53 / 0.70 of it at 0.5 / 0.33.
        assert!(ratio <= 1.0, "preview at {k} is further off than no noise reduction: {err} vs {off}");
        assert!(err <= 0.01, "preview at {k} is {err} stops off");
        if k >= 0.33 {
            assert!(ratio <= 0.4, "preview at {k}: {ratio}");
        }
    }
}

#[test]
fn colour_nr_preview_matches_full_size_scaled_down() {
    // the blurred chromaticity of process V1 to V7 (V8: `joint_colour_nr_preview_matches_full_size_scaled_down`)
    let mut s = DevelopSettings { process: Process::V7.version(), ..Default::default() };
    s.detail.nr_luminance = 0.0;
    s.detail.nr_color = 50.0;
    s.detail.nr_color_detail = 50.0;
    s.detail.nr_color_smoothness = 50.0;
    for (k, err, off) in preview_error(&s, &SCALES, rms_chroma) {
        let ratio = err / off;
        eprintln!("colour NR, preview at {k}: {err:.6} from the full-size render scaled down ({ratio:.2} of NR off)");
        // before #960: 0.00020 (0.31 of NR off) at 0.167, 0.00022 (0.75) at 0.1. The speckle
        // pull-in of #679 decides per pixel on a 3 × 3 median, which a resampled preview sees a
        // little differently, so the bound rose from 1.2e-4 (still 0.02 of NR off at worst).
        assert!(err <= 1.6e-4, "preview at {k} is {err} off");
        if k >= 0.1 {
            assert!(ratio <= 0.4, "preview at {k}: {ratio}");
        }
    }
}

/// The joint colour NR of process V8 takes its reach in the original's pixels too: a preview's
/// colour is close to the full-size render's scaled down.
#[test]
fn joint_colour_nr_preview_matches_full_size_scaled_down() {
    let mut s = DevelopSettings { process: Process::V8.version(), ..Default::default() };
    s.detail.nr_luminance = 0.0;
    s.detail.nr_color = 50.0;
    s.detail.nr_color_detail = 50.0;
    s.detail.nr_color_smoothness = 50.0;
    for (k, err, off) in preview_error(&s, &SCALES, rms_chroma) {
        let ratio = err / off;
        eprintln!("joint colour NR, preview at {k}: {err:.6} from the full-size render scaled down ({ratio:.2} of NR off)");
        // (measured: at most 1.1e-4, at 0.5; the blurred chromaticity's bound above)
        assert!(err <= 1.6e-4, "preview at {k} is {err} off");
        if k >= 0.1 {
            assert!(ratio <= 0.4, "preview at {k}: {ratio}");
        }
    }
}

#[test]
fn tiny_previews_skip_noise_reduction_and_hostile_scales_are_safe() {
    let mut s = DevelopSettings::default();
    s.detail.nr_luminance = 100.0;
    s.detail.nr_color = 100.0;
    // a 128-px thumbnail of a 6000-px photo: the luminance radius is a few hundredths of a pixel,
    // the colour radius (wider) a quarter of one, so that fades to a tenth
    let (l, c) = nr_params(&s, 128.0 / 6000.0);
    assert_eq!(l, None);
    let (c, full) = (c.unwrap(), nr_params(&s, 1.0).1.unwrap());
    assert!(c.t < full.t * 0.1 && c.t > 0.0, "{c:?}");
    assert_eq!(nr_params(&s, 0.0), (None, None));
    for k in [f32::NAN, f32::INFINITY, -1.0, 7.0] {
        let (l, c) = nr_params(&s, k);
        let vals = [l.map(|l| [l.sigma, l.eps, l.k]), c.map(|c| [c.sigma, c.t, 1.0])];
        for v in vals.into_iter().flatten().flatten() {
            assert!(v.is_finite() && v >= 0.0, "{k}: {v}");
        }
    }
}

fn mean_abs_diff(a: &Rgba8, b: &Rgba8) -> f32 {
    let px = |p: &[u8; 4], q: &[u8; 4]| (0..3).map(|i| (f32::from(p[i]) - f32::from(q[i])).abs()).sum::<f32>() / 3.0;
    a.data.iter().zip(&b.data).map(|(p, q)| px(p, q)).sum::<f32>() / a.data.len() as f32
}

#[test]
fn preview_from_a_smaller_source_level_matches_one_from_the_original() {
    // The app draws a grid cell from the 512-px thumbnail level and the loupe from the 2560-px
    // preview level. Told the original's size, a render from the smaller copy denoises like one from
    // the original at the same output size; before #960 its radii were in the copy's pixels.
    let mut s = DevelopSettings::default();
    s.detail.nr_luminance = 60.0;
    s.detail.nr_color = 40.0;
    let original = noisy_scene(0.15);
    let thumb_level = scaled(&original, 512.0 / W as f32);
    let req = RenderRequest::fit(256, 256);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let told = SourceInfo { native_long: Some(W), ..raw.clone() };
    assert!((plan(&thumb_level, &told, &s, &req).detail_scale - 256.0 / W as f32).abs() < 1e-4);
    assert!((plan(&original, &raw, &s, &req).detail_scale - 256.0 / W as f32).abs() < 1e-4);
    assert!((plan(&thumb_level, &raw, &s, &req).detail_scale - 0.5).abs() < 1e-4, "original unknown: the source's pixels");

    let mut plain = s.clone();
    plain.detail.nr_luminance = 0.0;
    plain.detail.nr_color = 0.0;
    let from_original = render(&original, &raw, &s, &req).image;
    let told_diff = mean_abs_diff(&render(&thumb_level, &told, &s, &req).image, &from_original);
    let untold_diff = mean_abs_diff(&render(&thumb_level, &raw, &s, &req).image, &from_original);
    // (the two sources differ a little anyway: the thumbnail level is resampled twice)
    let resampling = mean_abs_diff(&render(&thumb_level, &told, &plain, &req).image, &render(&original, &raw, &plain, &req).image);
    eprintln!("mean |Δ| (8-bit) from the original's render: told {told_diff:.3}, not told {untold_diff:.3}, NR off {resampling:.3}");
    assert!(told_diff <= resampling + 0.1, "{told_diff} vs {resampling}");
    assert!(untold_diff > told_diff + 0.3, "the copy's own pixels change the result: {untold_diff} vs {told_diff}");
}

#[test]
fn crop_does_not_change_the_noise_reduction_scale() {
    // a 1:1 render of a crop is at the original's pixels, like a 1:1 render of the whole photo
    let s = DevelopSettings::default();
    let src = Rgb32f::filled(400, 200, [0.2; 3]);
    let info = SourceInfo::default();
    assert!((plan(&src, &info, &s, &RenderRequest::fit(400, 200)).detail_scale - 1.0).abs() < 1e-6);
    let mut cropped = s.clone();
    cropped.crop.geometry.rect = lcc_geom::Rect::new(0.25, 0.25, 0.75, 0.75);
    let p = plan(&src, &info, &cropped, &RenderRequest::fit(200, 100));
    assert_eq!((p.w, p.h), (200, 100));
    assert!((p.detail_scale - 1.0).abs() < 1e-6, "{}", p.detail_scale);
}

/// Colour noise in near-black shadows (luminance around zero) must not spread coloured specks into
/// a neutral area next to it: per-pixel rgb / Y explodes there.
#[test]
fn colour_nr_keeps_neutral_pixels_next_to_noisy_black_neutral() {
    let mut rng = Rng(0x1234_5678);
    let (w, h) = (96, 64);
    for half_res in [false, true] {
        let mut img = Rgb32f::from_fn(w, h, |_, _| [0.0; 3]);
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { [0, 1, 2].map(|_| 0.0005 + 0.002 * rng.normal()) } else { [0.3; 3] };
                img.set(x, y, v);
            }
        }
        // (the blurred chromaticity of V1 to V7, whose drafts may blur at half resolution)
        let mut s = DevelopSettings { process: Process::V7.version(), ..Default::default() };
        s.detail.nr_color = 100.0;
        s.detail.nr_luminance = 0.0;
        crate::local::denoise_with(&mut img, &s, 1.0, half_res, None);
        for y in 0..h {
            for x in w / 2..w {
                let p = img.get(x, y);
                let (lo, hi) = (p.iter().copied().fold(f32::MAX, f32::min), p.iter().copied().fold(f32::MIN, f32::max));
                assert!(p.iter().all(|v| v.is_finite()), "{p:?}");
                assert!(hi - lo < 0.05, "coloured speck at {x},{y} (half_res {half_res}): {p:?}");
            }
        }
    }
}

/// The chromaticity excess of `p` over neutral grey at the same luminance (how far from grey its
/// colour is, in rgb / Y units).
fn chroma_excess(p: [f32; 3]) -> f32 {
    let y = (p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722).max(1e-6);
    let c = p.map(|v| v / y);
    (c[0] - 1.0).abs().max((c[1] - 1.0).abs()).max((c[2] - 1.0).abs())
}

/// Coloured single-pixel speckle on a neutral field — the green and magenta dots of a high-ISO raw
/// (issue #679) — must be pulled in far harder than the base colour-NR mix would, while untouched
/// pixels keep their colour (the speckle test must not become a global colour softening).
#[test]
fn colour_nr_pulls_in_chroma_speckle() {
    let (w, h) = (96, 64);
    // speckles on a sparse grid, no two within the 3 × 3 window or the blur radius of each other
    let speck = |x: usize, y: usize| x % 16 == 7 && y % 16 == 11;
    let near_speck = |x: usize, y: usize| {
        (-1..=1isize).any(|dy| {
            (-1..=1isize).any(|dx| {
                let (qx, qy) = (x as isize + dx, y as isize + dy);
                qx >= 0 && qy >= 0 && (qx as usize) < w && (qy as usize) < h && speck(qx as usize, qy as usize)
            })
        })
    };
    let mut img = Rgb32f::from_fn(w, h, |x, y| if speck(x, y) { [0.10, 0.34, 0.10] } else { [0.18; 3] });
    // (the speckle median of V1 to V7; the joint colour NR of V8 has a speck brake of its own)
    let mut s = DevelopSettings { process: Process::V7.version(), ..Default::default() };
    s.detail.nr_color = 25.0; // the raw default
    s.detail.nr_luminance = 0.0;
    crate::local::denoise_with(&mut img, &s, 1.0, false, None);
    let mut speck_worst = 0.0f32;
    let mut plain_worst = 0.0f32;
    for y in 0..h {
        for x in 0..w {
            let e = chroma_excess(img.get(x, y));
            if speck(x, y) {
                speck_worst = speck_worst.max(e);
            } else if x % 8 == 0 && y % 8 == 0 && !near_speck(x, y) {
                plain_worst = plain_worst.max(e);
            }
        }
    }
    eprintln!("colour NR speckle: worst speck chroma {speck_worst:.3}, worst kept-pixel chroma {plain_worst:.3}");
    // the base mix alone would leave most of a speck's chromaticity excess in place
    assert!(speck_worst < 0.05, "speckle survives colour NR: {speck_worst}");
    assert!(plain_worst < 0.02, "flat pixels were coloured by the NR: {plain_worst}");
}

/// A straight hue edge must survive the speckle pull-in: the median follows the pixel's own side of
/// the edge, so the transition stays where the base blur mix puts it instead of the two sides
/// collapsing into each other.
#[test]
fn colour_nr_speckle_pull_keeps_a_hue_edge() {
    let (w, h) = (96, 64);
    let mut img = Rgb32f::from_fn(w, h, |x, _| if x < w / 2 { [0.30, 0.09, 0.09] } else { [0.18; 3] });
    let mut s = DevelopSettings { process: Process::V7.version(), ..Default::default() };
    s.detail.nr_color = 25.0;
    s.detail.nr_luminance = 0.0;
    crate::local::denoise_with(&mut img, &s, 1.0, false, None);
    let red_excess = |x: usize, y: usize| {
        let p = img.get(x, y);
        let yl = (p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722).max(1e-6);
        p[0] / yl - 1.0
    };
    let near = (red_excess(w / 2 - 2, h / 2) - red_excess(w / 2 + 2, h / 2)).abs();
    let far = (red_excess(w / 2 - 8, h / 2) - red_excess(w / 2 + 8, h / 2)).abs();
    eprintln!("colour NR hue edge: step near {near:.3}, far {far:.3}");
    assert!(near > 0.5 * far, "the hue edge bleeds: near {near} vs far {far}");
}

/// Noise Reduction's Contrast (process V11, gap 44): at 0 the render is the one V10 makes; raised, an edge keeps more
/// of its contrast while flat noise is still smoothed; under V1–V10 the slider changes nothing.
#[test]
fn contrast_keeps_edges_from_v11_and_changes_nothing_before() {
    let src = noisy_scene(0.08);
    let run = |process: Process, contrast: f64| {
        let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
        s.detail.nr_luminance = 80.0;
        s.detail.nr_detail = 20.0;
        s.detail.nr_contrast = contrast;
        let mut img = src.clone();
        denoise(&mut img, &s, 1.0);
        img
    };
    let (v10, v10_contrast) = (run(Process::V10, 0.0), run(Process::V10, 100.0));
    assert_eq!(v10.data, v10_contrast.data, "before V11 the slider reads nothing");
    let (off, on) = (run(Process::V11, 0.0), run(Process::V11, 100.0));
    assert_eq!(off.data, v10.data, "Contrast 0 is the V10 render");
    // the step at x = 900: its height in stops, from columns a few pixels either side
    let step = |img: &Rgb32f| {
        let col = |x: usize| (200..800).map(|y| log_lum(img.data[y * W + x])).sum::<f32>() / 600.0;
        col(902) - col(897)
    };
    let (original, smoothed, kept) = (step(&src), step(&off), step(&on));
    assert!(kept > smoothed && (original - kept).abs() < (original - smoothed).abs(), "edge {original} → {smoothed} off, {kept} on");
    // flat noise: still well below the noisy source's
    let flat = |img: &Rgb32f| {
        let v: Vec<f32> = (300..340).flat_map(|y| (300..340).map(move |x| (x, y))).map(|(x, y)| log_lum(img.data[y * W + x])).collect();
        let m = v.iter().sum::<f32>() / v.len() as f32;
        (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
    };
    assert!(flat(&on) < 0.8 * flat(&src), "noise still reduced: {} vs {}", flat(&on), flat(&src));
    assert!(flat(&on) >= flat(&off) * 0.99, "Contrast never smooths more than without it");
}

#[test]
fn contrast_keep_is_whole_below_the_knee_and_none_past_twice_it() {
    use crate::local::{nr_contrast_keep, nr_contrast_knee};
    let k = nr_contrast_knee(1.0);
    assert_eq!(nr_contrast_keep(0.5 * k, k), 1.0);
    assert_eq!(nr_contrast_keep(-2.5 * k, k), 0.0);
    assert!((0.0..1.0).contains(&nr_contrast_keep(1.5 * k, k)));
    assert_eq!(nr_contrast_knee(0.0), 0.0);
    assert_eq!(nr_contrast_keep(100.0, 0.0), 1.0, "no knee: everything applies");
    assert!(nr_contrast_knee(0.25) > nr_contrast_knee(1.0), "less Contrast holds back only larger changes");
    assert_eq!(nr_contrast_knee(f32::NAN), 0.0);
}
