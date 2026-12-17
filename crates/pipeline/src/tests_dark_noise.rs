//! High-ISO shadows stay neutral (fork issue #1718): from process V13 the white balance keeps negative channel values,
//! so zero-mean sensor noise keeps a zero mean instead of being turned into a positive bias, largest in the noisiest
//! channels (red and blue: a magenta cast). V1–V12 keep their floor at zero. And since the stages after the white balance
//! now see negative values, every develop control renders a noisy dark frame without a not-a-number or an infinity.

use lcc_develop::controls::{self, CONTROLS};
use lcc_develop::{DevelopSettings, Process};
use lcc_raster::Rgb32f;

use crate::tests_dead_controls::{contexts, farthest};
use crate::{DeepSamples, OutputDepth, RenderRequest, SourceInfo, local, render};

/// A standard normal sample for pixel `(x, y)`, channel `c` (Box–Muller of two hashed uniforms): the same every run.
fn gauss(x: usize, y: usize, c: usize) -> f32 {
    let u = |k: u64| {
        let mut n = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
            ^ (c as u64 * 2 + k).wrapping_mul(0x1656_67B1_9E37_79F9);
        n ^= n >> 33;
        n = n.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        n ^= n >> 33;
        n = n.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        n ^= n >> 33;
        ((n >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    ((-2.0 * u(0).ln()).sqrt() * (std::f64::consts::TAU * u(1)).cos()) as f32
}

/// A flat frame of `level` with zero-mean Gaussian noise of `sigma` per channel, as a dark frame at a high ISO is after
/// the colour model (red and blue noisier than green).
fn noisy(w: usize, h: usize, level: [f32; 3], sigma: [f32; 3]) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| std::array::from_fn(|c| level[c] + sigma[c] * gauss(x, y, c)))
}

const SIGMA: [f32; 3] = [0.02, 0.008, 0.025];

fn mean(img: &Rgb32f) -> [f64; 3] {
    let n = img.data.len().max(1) as f64;
    std::array::from_fn(|c| img.data.iter().map(|p| p[c] as f64).sum::<f64>() / n)
}

fn on(process: Process) -> DevelopSettings {
    DevelopSettings { process: process.version(), ..DevelopSettings::default() }
}

#[test]
fn white_balance_keeps_zero_mean_noise_zero_mean_from_v13() {
    let (w, h) = (256, 256);
    // four standard errors of the mean: well outside sampling error, far inside the floor's bias (σ/√(2π) ≈ 0.4σ)
    let tol: [f64; 3] = SIGMA.map(|s| 4.0 * s as f64 / ((w * h) as f64).sqrt());
    let mut warm = on(Process::V13);
    warm.wb.mode = lcc_develop::WbMode::Custom;
    warm.wb.temp = 9000.0;
    for (name, s) in [("as shot", on(Process::V13)), ("warmed", warm)] {
        let mut img = noisy(w, h, [0.0; 3], SIGMA);
        local::white_balance(&mut img, &SourceInfo::default(), &s);
        let m = mean(&img);
        // (a custom white balance mixes the channels: a zero mean stays zero, with the mixed noise's error)
        let k = if name == "warmed" { 3.0 } else { 1.0 };
        assert!((0..3).all(|c| m[c].abs() < k * tol[c]), "{name}: the noise's mean moved: {m:?} (tolerance {tol:?})");
        let negative = img.data.iter().flatten().filter(|v| **v < 0.0).count() as f64 / (w * h * 3) as f64;
        assert!((0.4..0.6).contains(&negative), "{name}: about half the samples stay negative, not {negative}");
    }
    // the frozen processes keep their floor: every sample non-negative, the mean pushed up by about 0.4σ per channel
    let mut img = noisy(w, h, [0.0; 3], SIGMA);
    local::white_balance(&mut img, &SourceInfo::default(), &on(Process::V12));
    let m = mean(&img);
    assert!(img.data.iter().flatten().all(|v| *v >= 0.0));
    assert!((0..3).all(|c| m[c] > 0.3 * SIGMA[c] as f64), "V12 keeps its floor: {m:?}");
}

#[test]
fn white_balance_turns_a_not_a_number_into_zero_under_every_process() {
    for p in Process::ALL {
        let mut img = Rgb32f::filled(2, 1, [f32::NAN, -0.5, 0.25]);
        local::white_balance(&mut img, &SourceInfo::default(), &on(p));
        let c = img.get(0, 0);
        assert_eq!(c[0], 0.0, "{p:?}");
        assert_eq!(c[1], if local::wb_floors(p) { 0.0 } else { -0.5 }, "{p:?}");
        assert_eq!(c[2], 0.25, "{p:?}");
    }
}

/// The mean 8-bit R − G and B − G of a render of a dark frame (a level just above black, under heavy noise) with a raw's
/// import defaults (Color Noise Reduction 25).
fn cast(process: Process) -> [f64; 2] {
    let src = noisy(192, 128, [0.003; 3], SIGMA);
    let s = DevelopSettings { process: process.version(), ..DevelopSettings::for_raw(5000.0, 0.0) };
    let out = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(192, 128)).image;
    let n = out.data.len().max(1) as f64;
    let m: [f64; 3] = std::array::from_fn(|c| out.data.iter().map(|p| p[c] as f64).sum::<f64>() / n);
    [m[0] - m[1], m[2] - m[1]]
}

#[test]
fn a_noisy_dark_frame_renders_without_a_magenta_cast_from_v13() {
    let old = cast(Process::V12);
    let new = cast(Process::V13);
    // V12: the floor lifts red and blue over green (magenta, about 13 levels here); V13 leaves the frame neutral to
    // within a level (the colour noise reduction averages the noise before the output's own clamp at black)
    assert!(old[0] > 5.0 && old[1] > 5.0, "the floor's magenta cast (V12): R−G, B−G = {old:?}");
    assert!(new.iter().all(|d| d.abs() < 1.0), "V13 is neutral: R−G, B−G = {new:?} (V12: {old:?})");
}

fn finite(s: &DevelopSettings, info: &SourceInfo, src: &Rgb32f) -> bool {
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(96, 64) };
    match render(src, info, s, &req).deep.map(|d| d.samples) {
        Some(DeepSamples::F32(v)) => v.iter().all(|x| x.is_finite()),
        Some(DeepSamples::U16(_)) | None => true,
    }
}

#[test]
fn every_control_renders_a_noisy_dark_frame_with_negative_values_finite() {
    // the lively scene of the dead-controls test, darkened and under zero-mean noise: shadows full of negative values
    let base = crate::tests_dead_controls::scene();
    let src = Rgb32f::from_fn(base.width, base.height, |x, y| std::array::from_fn(|c| 0.05 * base.get(x, y)[c] + SIGMA[c] * gauss(x, y, c)));
    assert!(src.data.iter().flatten().any(|v| *v < 0.0));
    let mut broken = Vec::new();
    for context in contexts() {
        let mut s = context.s.clone();
        s.process = Process::V13.version();
        if !finite(&s, &context.info, &src) {
            broken.push(format!("{} (no control moved)", context.name));
        }
        for spec in CONTROLS {
            let mut moved = s.clone();
            if !controls::set(&mut moved, spec.id, farthest(spec, &s)) || moved == s {
                continue;
            }
            if !finite(&moved, &context.info, &src) {
                broken.push(format!("{} in `{}`", spec.id, context.name));
            }
        }
    }
    assert!(broken.is_empty(), "not-a-number or infinite output on a noisy dark frame: {broken:?}");
}
