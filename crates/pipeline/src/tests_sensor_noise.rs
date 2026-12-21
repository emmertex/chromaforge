//! The colour NR's noise model from the raw mosaic (`crate::sensor_noise`): synthetic Bayer mosaics with
//! Poissonian-Gaussian noise go through the real demosaic (or binning), a camera colour model, the resampler and the
//! joint colour NR; the model's variances must be the ones measured on the result, and the filter run with it must keep
//! fine colour texture at every render size, remove high-ISO noise as the measured model does, keep the mean, and not
//! push pixels out of gamut.

use crate::local::{nrc_params, nrc_sliders};
use crate::nrc_joint::{self, JointNoise};
use crate::sensor_noise::{Chain, Develop, Resample, SensorNoise, joint_noise};
use lcc_color::luminance_2020;
use lcc_develop::DevelopSettings;
use lcc_raster::Rgb32f;
use lcc_raster::blur::gaussian;
use lcc_raster::resample::{Filter, resize};

/// White-balanced camera RGB → linear Rec. 2020 of a typical camera (with its gain), and as-shot multipliers.
const MATRIX: [[f32; 3]; 3] = [[1.62, -0.52, -0.10], [-0.16, 1.38, -0.22], [0.03, -0.41, 1.38]];
const MULTIPLIERS: [f32; 3] = [2.05, 1.0, 1.48];
/// The bilinear sample's offset (px) after a resize: a frame's mapping that is not a whole-pixel copy.
const SHIFT: (f32, f32) = (0.37, 0.61);

/// Sensor noise at a camera's base ISO, a high ISO and a very high one (normalised mosaic units; the sizes measured on
/// a 45 MP sensor at ISO 64, 6400 and 25600).
fn low_iso() -> SensorNoise {
    SensorNoise::new(1.7e-5, 1e-7).unwrap()
}
fn high_iso() -> SensorNoise {
    SensorNoise::new(1.7e-3, 1e-5).unwrap()
}
fn very_high_iso() -> SensorNoise {
    SensorNoise::new(7e-3, 5e-5).unwrap()
}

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

/// The mosaic a scene (white-balanced camera RGB) is recorded as, with the sensor's noise when given.
fn mosaic(scene: &Rgb32f, noise: Option<(SensorNoise, u64)>) -> lcc_raw::Normalized {
    let raw = scene.map(|p| std::array::from_fn(|c| p[c] / MULTIPLIERS[c]));
    let mut n = lcc_raw::demosaic::mosaic_from_rgb(&raw, &lcc_raw::Cfa::bayer("RGGB").unwrap());
    if let Some((s, seed)) = noise {
        let mut rng = Rng(seed);
        for v in &mut n.data {
            *v += rng.normal() * (s.a() * v.max(0.0) + s.b()).sqrt();
        }
    }
    n
}

/// `k × k` block means of each colour's samples of an RGGB mosaic (what a plain Bayer raw's binning gives).
fn binned(n: &lcc_raw::Normalized, k: usize) -> Rgb32f {
    let cfa = n.cfa.clone().unwrap();
    Rgb32f::from_fn(n.width / k, n.height / k, |bx, by| {
        let (mut s, mut c) = ([0.0f32; 3], [0.0f32; 3]);
        for y in by * k..(by + 1) * k {
            for x in bx * k..(bx + 1) * k {
                let col = cfa.color_at(x, y) as usize;
                s[col] += n.data[y * n.width + x];
                c[col] += 1.0;
            }
        }
        std::array::from_fn(|i| s[i] / c[i])
    })
}

/// How a render maps its resized source to the output.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mapping {
    /// The resized source is the output.
    Copy,
    /// A bilinear sample at the same fractional offset ([`SHIFT`]) everywhere.
    Shift,
    /// A bilinear sample at a phase that varies over the picture (a scale of 1.03 on top of the resize).
    Varying,
    /// [`Mapping::Shift`] with a Catmull-Rom sample (process V15: [`lcc_raster::Rgb32f::sample_catmull_rom_clamped`]).
    ShiftCubic,
    /// [`Mapping::Varying`] with a Catmull-Rom sample.
    VaryingCubic,
}

/// A scene through the development, the colour model and (below scale 1) a Lanczos resize and `mapping`: the picture
/// the colour NR sees, and the chain that describes it.
fn render(scene: &Rgb32f, noise: Option<(SensorNoise, u64)>, develop: Develop, scale: f32, mapping: Mapping) -> (Rgb32f, Vec<Resample>) {
    let n = mosaic(scene, noise);
    let cam = match develop {
        Develop::Demosaic(m) => lcc_raw::demosaic(&n, m),
        Develop::Binned(k) => binned(&n, k),
    };
    let img = cam.map(|p| {
        let c = [p[0] * MULTIPLIERS[0], p[1] * MULTIPLIERS[1], p[2] * MULTIPLIERS[2]];
        std::array::from_fn(|i| MATRIX[i][0] * c[0] + MATRIX[i][1] * c[1] + MATRIX[i][2] * c[2])
    });
    if scale >= 1.0 {
        return (img, Vec::new());
    }
    let (w, h) = (((img.width as f32) * scale).round() as usize, ((img.height as f32) * scale).round() as usize);
    let small = resize(&img, w, h, Filter::Lanczos3);
    let mut steps = vec![Resample::Resize { from: (img.width, img.height), to: (w, h), filter: Filter::Lanczos3 }];
    match mapping {
        Mapping::Copy => (small, steps),
        Mapping::Shift => {
            steps.push(Resample::Shift { x: SHIFT.0, y: SHIFT.1 });
            (Rgb32f::from_fn(w, h, |x, y| small.sample_bilinear(x as f32 + 0.5 + SHIFT.0, y as f32 + 0.5 + SHIFT.1)), steps)
        }
        Mapping::Varying => {
            steps.push(Resample::Bilinear);
            let k = 1.03f32;
            let (w2, h2) = ((w as f32 / k) as usize, (h as f32 / k) as usize);
            (Rgb32f::from_fn(w2, h2, |x, y| small.sample_bilinear((x as f32 + 0.5) * k, (y as f32 + 0.5) * k)), steps)
        }
        Mapping::ShiftCubic => {
            steps.push(Resample::ShiftCatmullRom { x: SHIFT.0, y: SHIFT.1 });
            (Rgb32f::from_fn(w, h, |x, y| small.sample_catmull_rom_clamped(x as f32 + 0.5 + SHIFT.0, y as f32 + 0.5 + SHIFT.1)), steps)
        }
        Mapping::VaryingCubic => {
            steps.push(Resample::CatmullRom);
            let k = 1.03f32;
            let (w2, h2) = ((w as f32 / k) as usize, (h as f32 / k) as usize);
            (Rgb32f::from_fn(w2, h2, |x, y| small.sample_catmull_rom_clamped((x as f32 + 0.5) * k, (y as f32 + 0.5) * k)), steps)
        }
    }
}

fn chain(develop: Develop, steps: &[Resample]) -> Chain<'_> {
    Chain { develop, multipliers: MULTIPLIERS, matrix: MATRIX, resample: steps }
}

fn yuv(p: [f32; 3]) -> [f32; 3] {
    let y = luminance_2020(p);
    [y, p[0] - y, p[2] - y]
}

/// The joint colour NR at the default Color 25 for a render at `scale` of the original, with `noise` (`None`: the model
/// measured on the picture itself, as renders do today). The carried model renders as process V14 does (the speck brake
/// with its ceiling), the measured one as V13.
pub(crate) fn colour_nr(img: &Rgb32f, scale: f32, noise: Option<&JointNoise>) -> Rgb32f {
    let mut s = DevelopSettings::default();
    s.detail.nr_color = 25.0;
    let p = nrc_params(&s, scale).unwrap();
    let (detail, amount) = nrc_sliders(&s);
    let mut out = img.clone();
    let process = if noise.is_some() { lcc_develop::Process::V14 } else { lcc_develop::Process::V13 };
    nrc_joint::denoise(&mut out, &p, detail, amount, noise, process);
    out
}

// ---------- scenes (white-balanced camera RGB, sensor white at 1) ----------

/// Two flat halves: a dark muted green and a mid, warmer grey.
fn patches(w: usize, h: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, _| if x < w / 2 { [0.045, 0.07, 0.04] } else { [0.24, 0.21, 0.17] })
}

/// Foliage: a green background with soft luminance variation, strewn with small brown and yellow leaves (2 to 24 px
/// across at full size), each shaded, and dark gaps.
pub(crate) fn leaves(w: usize, h: usize, seed: u64) -> Rgb32f {
    let mut rng = Rng(seed);
    let mut img = Rgb32f::from_fn(w, h, |x, y| {
        let (xf, yf) = (x as f32, y as f32);
        let v = 1.0 + 0.35 * (xf / 37.0).sin() * (yf / 29.0).cos() + 0.25 * ((xf + 2.0 * yf) / 11.0).sin();
        [0.035 * v, 0.085 * v, 0.03 * v]
    });
    for _ in 0..(w * h / 90) {
        let (cx, cy) = (rng.uniform() * w as f32, rng.uniform() * h as f32);
        let r = 1.0 + 11.0 * rng.uniform().powi(2);
        let (ax, ay) = (r * (0.6 + 0.8 * rng.uniform()), r * (0.6 + 0.8 * rng.uniform()));
        let shade = 0.5 + 1.0 * rng.uniform();
        let colour = match (rng.uniform() * 4.0) as usize {
            0 => [0.11, 0.06, 0.025],   // brown
            1 => [0.16, 0.14, 0.03],    // yellow
            2 => [0.008, 0.012, 0.008], // gap
            _ => [0.05, 0.12, 0.035],   // a lit green leaf
        };
        let (x0, x1) = ((cx - ax).max(0.0) as usize, ((cx + ax) as usize + 1).min(w));
        let (y0, y1) = ((cy - ay).max(0.0) as usize, ((cy + ay) as usize + 1).min(h));
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = ((x as f32 + 0.5 - cx) / ax, (y as f32 + 0.5 - cy) / ay);
                if dx * dx + dy * dy <= 1.0 {
                    img.data[y * w + x] = colour.map(|c| c * shade * (1.0 - 0.3 * dy));
                }
            }
        }
    }
    img
}

/// Smooth, colourful mid-tones (gradients and a few wide soft blobs): little to mistake for noise.
pub(crate) fn smooth(w: usize, h: usize, level: f32) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let blob = (-((u - 0.3).powi(2) + (v - 0.6).powi(2)) * 12.0).exp();
        [level * (0.6 + 0.8 * u), level * (1.0 - 0.3 * blob), level * (0.5 + 0.9 * v * (1.0 - u))]
    })
}

// ---------- measurements ----------

/// Per-pixel variance of Y, R−Y and B−Y of `noisy − clean` over a rectangle, and the clean picture's mean luminance there.
pub(crate) fn measured(noisy: &Rgb32f, clean: &Rgb32f, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> ([f64; 3], f64) {
    let (mut s, mut ss, mut ly, mut n) = ([0.0f64; 3], [0.0f64; 3], 0.0f64, 0.0f64);
    for y in y0..y1 {
        for x in x0..x1 {
            let (a, b) = (yuv(noisy.get(x, y)), yuv(clean.get(x, y)));
            for c in 0..3 {
                let d = f64::from(a[c] - b[c]);
                s[c] += d;
                ss[c] += d * d;
            }
            ly += f64::from(b[0]);
            n += 1.0;
        }
    }
    (std::array::from_fn(|c| ss[c] / n - (s[c] / n).powi(2)), ly / n)
}

/// The RMS of the band-pass (Gaussian of `fine` minus Gaussian of `coarse` px) of R−Y and B−Y, inside a border.
pub(crate) fn chroma_band(img: &Rgb32f, fine: f32, coarse: f32) -> f64 {
    let uv = img.map(|p| {
        let q = yuv(p);
        [q[1], q[2], 0.0]
    });
    let (a, b) = (gaussian(&uv, fine), gaussian(&uv, coarse));
    let m = (coarse * 3.0).ceil() as usize + 2;
    let (mut s, mut n) = (0.0f64, 0.0f64);
    for y in m..img.height.saturating_sub(m) {
        for x in m..img.width.saturating_sub(m) {
            let (p, q) = (a.get(x, y), b.get(x, y));
            s += f64::from((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2));
            n += 1.0;
        }
    }
    (s / n.max(1.0)).sqrt()
}

/// The mean chroma magnitude of the linear-light means of `block × block` blocks (what the picture's colour looks like
/// from a little distance: neither noise nor fine detail moves it).
pub(crate) fn block_chroma(img: &Rgb32f, block: usize) -> f64 {
    let (mut s, mut n) = (0.0f64, 0.0f64);
    for by in 0..img.height / block {
        for bx in 0..img.width / block {
            let mut m = [0.0f64; 3];
            for y in by * block..(by + 1) * block {
                for x in bx * block..(bx + 1) * block {
                    let q = yuv(img.get(x, y));
                    for c in 0..3 {
                        m[c] += f64::from(q[c]);
                    }
                }
            }
            s += m[1].hypot(m[2]) / (block * block) as f64;
            n += 1.0;
        }
    }
    s / n.max(1.0)
}

/// The sums of R−Y and B−Y over the picture.
fn chroma_sums(img: &Rgb32f) -> (f64, f64, f64) {
    img.data.iter().fold((0.0, 0.0, 0.0), |(u, v, m), p| {
        let q = yuv(*p);
        (u + f64::from(q[1]), v + f64::from(q[2]), m + f64::from(q[1].abs() + q[2].abs()))
    })
}

/// The share of pixels with a channel below 0 (a colour no output can show: the gamut map has to take its colour).
fn negative_share(img: &Rgb32f) -> f64 {
    img.data.iter().filter(|p| p.iter().any(|v| *v < 0.0)).count() as f64 / img.data.len().max(1) as f64
}

// ---------- tests ----------

/// The bilinear demosaic's response is known exactly: each missing colour (and green at a green site) is the mean of the
/// same-colour samples of the 3 × 3 window, a sample of its own colour is kept, so unit noise on a colour's sites leaves
/// red and blue a variance of (1 + 2 · ½ + ¼) / 4 = 0.5625 averaged over the pixels, green (1 + ¼) / 2 = 0.625. The
/// measurement must find that.
#[test]
fn the_demosaic_measurement_finds_the_bilinear_demosaics_known_response() {
    let v = crate::sensor_noise::demosaic_own_variance(lcc_raw::Method::Bilinear).unwrap();
    for (got, want) in v.iter().zip([0.5625, 0.625, 0.5625]) {
        assert!((got / want - 1.0).abs() < 0.03, "bilinear response {v:?}, expected 0.5625 / 0.625 / 0.5625");
    }
}

/// For each flat half of `scene` and each of Y, R−Y, B−Y at each (development, scale, mapping): the measured variance of a
/// noisy render against a clean one, divided by the carried model's.
fn transfer_ratios(scene: &Rgb32f, noise: SensorNoise, cases: &[(Develop, f32, Mapping)]) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    for &(develop, scale, mapping) in cases {
        // more noise realisations for the smaller pictures, so each variance rests on enough pixels
        let runs = ((1.0 / (scale * scale)) / 8.0).ceil().max(1.0) as u64;
        let (clean, steps) = render(scene, None, develop, scale, mapping);
        let model = joint_noise(noise, &chain(develop, &steps)).unwrap();
        let (w, h, m) = (clean.width, clean.height, 8);
        // where the halves meet in this render (a mapping may move it from the middle)
        let row = h / 2;
        let edge = (1..w).max_by(|&a, &b| {
            let step = |x: usize| (luminance_2020(clean.get(x, row)) - luminance_2020(clean.get(x - 1, row))).abs();
            step(a).total_cmp(&step(b))
        });
        let edge = edge.unwrap_or(w / 2);
        for (half, rect) in [("left", (m, m, edge - m, h - m)), ("right", (edge + m, m, w - m, h - m))] {
            let (mut var, mut y) = ([0.0f64; 3], 0.0);
            for run in 0..runs {
                let (noisy, _) = render(scene, Some((noise, 0x51_7c_c1_b7_27_22_0a_95 + run)), develop, scale, mapping);
                let (v, ly) = measured(&noisy, &clean, rect);
                for c in 0..3 {
                    var[c] += v[c] / runs as f64;
                }
                y = ly;
            }
            for (c, label) in ["Y", "R-Y", "B-Y"].iter().enumerate() {
                let ratio = var[c] / f64::from(model.var(c, y as f32));
                out.push((format!("{develop:?} at {scale} ({mapping:?}), {half} half, {label}"), ratio));
            }
        }
    }
    out
}

fn transfer_cases() -> Vec<(Develop, f32, Mapping)> {
    let mut cases = Vec::new();
    for develop in [Develop::Demosaic(lcc_raw::Method::Ahd), Develop::Demosaic(lcc_raw::Method::Bilinear), Develop::Binned(2)] {
        cases.push((develop, 1.0, Mapping::Copy));
        // (a binned source is made close to its output's size: not shrunk by 8 again)
        let scales: &[f32] = if matches!(develop, Develop::Binned(_)) { &[0.5, 0.25] } else { &[0.5, 0.25, 0.125] };
        for &scale in scales {
            cases.push((develop, scale, Mapping::Shift));
            cases.push((develop, scale, Mapping::Varying));
        }
    }
    cases
}

/// The model's variances of Y, R−Y and B−Y are the ones measured on the picture: a noisy and a clean render of two
/// flat grey patches (a dark and a mid one), for the demosaics renders use and 2 × 2 binning, at the full size and down
/// to an eighth (a binned source to a quarter of its own size; a Lanczos resize, then a bilinear sample at one
/// fractional offset or at a phase varying over the picture), within 10 % at every patch, channel and size.
#[test]
fn the_carried_model_is_the_noise_measured_on_the_render_at_every_size() {
    let scene = Rgb32f::from_fn(768, 512, |x, _| if x < 384 { [0.05; 3] } else { [0.25; 3] });
    let ratios = transfer_ratios(&scene, high_iso(), &transfer_cases());
    let worst = ratios.iter().map(|r| (r.1 - 1.0).abs()).fold(0.0, f64::max);
    for (case, ratio) in &ratios {
        eprintln!("{case}: measured / model {ratio:.3}");
    }
    eprintln!("largest deviation of the model from the measured noise: {:.1} %", 100.0 * worst);
    let misses: Vec<_> = ratios.iter().filter(|r| (r.1 - 1.0).abs() >= 0.10).collect();
    assert!(misses.is_empty(), "the model is 10 % or more off: {misses:#?}");
}

/// The model takes a pixel's noise to be that of a grey of its luminance; a coloured pixel's camera samples, and so their
/// noise, differ from that grey's. How far, on a dark muted green and a warm mid-grey (most foliage and skin lie between
/// them): within a factor of 1.6 either way (the noise of a saturated colour is not the model's to know; it errs on the
/// side of more smoothing where a colour channel is darker than the grey's, less where it is brighter).
#[test]
fn the_carried_model_on_coloured_patches_is_within_the_neutral_approximation() {
    let ratios = transfer_ratios(&patches(768, 512), high_iso(), &transfer_cases());
    let (lo, hi) = ratios.iter().fold((f64::MAX, 0.0f64), |(lo, hi), r| (lo.min(r.1), hi.max(r.1)));
    for (case, ratio) in &ratios {
        eprintln!("{case}: measured / model {ratio:.3}");
    }
    eprintln!("coloured patches: measured / model from {lo:.3} to {hi:.3}");
    assert!(lo > 1.0 / 1.6 && hi < 1.6, "{lo} .. {hi}");
}

/// A low-ISO photo of foliage keeps its fine colour at every render size: with the carried model the colour NR leaves
/// at least 90 % of the chroma between 0.8 and 3 px (of the render) that the noiseless render has, and the colour of
/// 16-px blocks within 1 %. (The model measured on the picture itself is printed for comparison, in brackets for the
/// blocks.)
#[test]
fn a_textured_low_iso_scene_keeps_its_colour_detail_at_every_size() {
    let scene = leaves(1024, 768, 0x2545_f491_4f6c_dd1d);
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    for scale in [1.0f32, 0.5, 0.25, 0.125] {
        let (clean, _) = render(&scene, None, develop, scale, Mapping::Shift);
        let (noisy, steps) = render(&scene, Some((low_iso(), 7)), develop, scale, Mapping::Shift);
        let model = joint_noise(low_iso(), &chain(develop, &steps)).unwrap();
        let carried = colour_nr(&noisy, scale, Some(&model));
        let measured_today = colour_nr(&noisy, scale, None);
        let base = chroma_band(&clean, 0.8, 3.0);
        let (kept, kept_today) = (chroma_band(&carried, 0.8, 3.0) / base, chroma_band(&measured_today, 0.8, 3.0) / base);
        let block = (16.0 * scale).round().max(4.0) as usize;
        let colour = block_chroma(&carried, block) / block_chroma(&clean, block) - 1.0;
        let colour_today = block_chroma(&measured_today, block) / block_chroma(&clean, block) - 1.0;
        eprintln!(
            "scale {scale}: fine colour kept {:.1} % (model measured on the picture: {:.1} %), block colour {:+.2} % ({:+.2} %)",
            100.0 * kept,
            100.0 * kept_today,
            100.0 * colour,
            100.0 * colour_today
        );
        assert!(kept >= 0.9, "at {scale} the carried model keeps only {kept} of the fine colour");
        assert!(colour.abs() < 0.01, "at {scale} the block colour moves by {colour}");
    }
}

/// The colour NR with the carried model keeps the mean: the sums of R−Y and B−Y over the picture stay within 0.5 % of
/// the chroma's total, on foliage at low ISO and on a smooth scene at a very high ISO. (The filter exchanges colour
/// between pixels and makes or loses none; the speck brake before it replaces a speck's colour by its surroundings',
/// which is not an exchange, and moves the sums a little where small leaves look like specks.)
#[test]
fn the_colour_nr_with_the_carried_model_keeps_the_mean() {
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    for (name, scene, noise) in
        [("foliage, low ISO", leaves(768, 512, 3), low_iso()), ("smooth, very high ISO", smooth(768, 512, 0.12), very_high_iso())]
    {
        for scale in [1.0f32, 0.25] {
            let (noisy, steps) = render(&scene, Some((noise, 11)), develop, scale, Mapping::Shift);
            let model = joint_noise(noise, &chain(develop, &steps)).unwrap();
            let out = colour_nr(&noisy, scale, Some(&model));
            let ((u0, v0, m0), (u1, v1, _)) = (chroma_sums(&noisy), chroma_sums(&out));
            let moved = ((u1 - u0).abs() + (v1 - v0).abs()) / m0;
            eprintln!("{name} at {scale}: the chroma sums move by {:.4} % of the chroma's total", 100.0 * moved);
            assert!(moved < 5e-3, "{name} at {scale}: {moved}");
        }
    }
}

/// At high ISO the carried model removes the noise about as the model measured on the picture does, on a smooth scene
/// where that measurement has nothing to mistake for noise: what is left of the chroma noise is well below the
/// unfiltered render's (at most 60 % of its standard deviation) and at most 1.4 times the measured model's (standard
/// deviation). They differ at the full size of a very high-ISO render: the carried model is the noise measured on the
/// render within a few per cent, the measured one a flatter line (higher in the shadows, lower in the highlights), and
/// with it the filter leaves about a third less noise there; at half size and below, and at high ISO, they are alike.
#[test]
fn at_high_iso_the_carried_model_removes_the_noise_the_measured_one_does() {
    let scene = smooth(768, 512, 0.1);
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    for (label, noise) in [("high ISO", high_iso()), ("very high ISO", very_high_iso())] {
        for scale in [1.0f32, 0.5, 0.25] {
            let (clean, _) = render(&scene, None, develop, scale, Mapping::Shift);
            let (noisy, steps) = render(&scene, Some((noise, 5)), develop, scale, Mapping::Shift);
            let model = joint_noise(noise, &chain(develop, &steps)).unwrap();
            let carried = colour_nr(&noisy, scale, Some(&model));
            let today = colour_nr(&noisy, scale, None);
            let rect = (8, 8, clean.width - 8, clean.height - 8);
            let left = |img: &Rgb32f| {
                let (v, _) = measured(img, &clean, rect);
                (v[1] + v[2]).sqrt()
            };
            let (n0, n1, n2) = (left(&noisy), left(&carried), left(&today));
            eprintln!(
                "{label} at {scale}: chroma noise unfiltered {n0:.2e}, carried model {n1:.2e} ({:.0} % removed), measured model {n2:.2e} ({:.0} % removed)",
                100.0 * (1.0 - n1 / n0),
                100.0 * (1.0 - n2 / n0)
            );
            assert!(n1 <= 0.6 * n0, "{label} at {scale}: carried {n1} against unfiltered {n0}");
            assert!(n1 / n2 <= 1.4, "{label} at {scale}: carried {n1}, measured {n2}");
        }
    }
}

/// The colour NR with the carried model makes no colour that no output can show: on a dark, very high-ISO render whose
/// noise is kept with its sign (negative channels, as white balance leaves them from process V13), and on low-ISO
/// foliage at every size, it leaves no more pixels with a negative channel than the unfiltered render has.
#[test]
fn the_carried_model_pushes_no_pixels_out_of_gamut() {
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    let dark = smooth(512, 384, 0.012);
    for scale in [1.0f32, 0.5, 0.25] {
        let (noisy, steps) = render(&dark, Some((very_high_iso(), 13)), develop, scale, Mapping::Shift);
        let before = negative_share(&noisy);
        assert!(before > 0.01, "the dark render must carry its noise's negative values ({before})");
        let model = joint_noise(very_high_iso(), &chain(develop, &steps)).unwrap();
        let after = negative_share(&colour_nr(&noisy, scale, Some(&model)));
        eprintln!("dark, very high ISO at {scale}: pixels with a negative channel {:.2} % → {:.2} %", 100.0 * before, 100.0 * after);
        assert!(after <= before, "at {scale}: {after} after against {before} before");
    }
    let foliage = leaves(768, 512, 17);
    for scale in [1.0f32, 0.5, 0.25, 0.125] {
        let (noisy, steps) = render(&foliage, Some((low_iso(), 19)), develop, scale, Mapping::Shift);
        let before = negative_share(&noisy);
        let model = joint_noise(low_iso(), &chain(develop, &steps)).unwrap();
        let after = negative_share(&colour_nr(&noisy, scale, Some(&model)));
        let today = negative_share(&colour_nr(&noisy, scale, None));
        eprintln!(
            "foliage, low ISO at {scale}: negative channel {:.2} % → {:.2} % (measured model: {:.2} %)",
            100.0 * before,
            100.0 * after,
            100.0 * today
        );
        assert!(after <= before + 0.002, "at {scale}: {after} after against {before} before");
    }
}

/// A small render looks like the full-size render scaled down: at a quarter, on foliage at a mid ISO, the colour NR of
/// the small render with its carried model differs from the full render's colour NR scaled down (in linear chroma) at
/// most a quarter as much as the same pair with the model measured on the picture does. (What is left of the difference
/// is about half the speck brake, which at a small size takes small leaves of their surroundings' luminance for colour
/// specks, and half the filter's reach at that size.)
#[test]
fn a_small_render_is_the_full_render_scaled_down() {
    let scene = leaves(1024, 768, 23);
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    let noise = SensorNoise::new(2e-4, 1e-6).unwrap();
    let (full, full_steps) = render(&scene, Some((noise, 29)), develop, 1.0, Mapping::Copy);
    let full_nr = colour_nr(&full, 1.0, Some(&joint_noise(noise, &chain(develop, &full_steps)).unwrap()));
    let (small, steps) = render(&scene, Some((noise, 29)), develop, 0.25, Mapping::Copy);
    let small_nr = colour_nr(&small, 0.25, Some(&joint_noise(noise, &chain(develop, &steps)).unwrap()));
    let (full_today, small_today) = (colour_nr(&full, 1.0, None), colour_nr(&small, 0.25, None));
    // the RMS difference of the linear chroma (R−Y, B−Y) of `a` and the full render `b` scaled down, as a share of the
    // mean luminance
    let rms = |a: &Rgb32f, b: &Rgb32f| {
        let reference = resize(b, a.width, a.height, Filter::Lanczos3);
        let mean_y = reference.data.iter().map(|p| f64::from(luminance_2020(*p))).sum::<f64>() / reference.data.len() as f64;
        let s: f64 = a
            .data
            .iter()
            .zip(&reference.data)
            .map(|(p, q)| {
                let (c, d) = (yuv(*p), yuv(*q));
                f64::from((c[1] - d[1]).powi(2) + (c[2] - d[2]).powi(2))
            })
            .sum();
        (s / a.data.len() as f64).sqrt() / mean_y
    };
    let (carried, today) = (rms(&small_nr, &full_nr), rms(&small_today, &full_today));
    eprintln!("small render against the full one scaled down: carried model {carried:.5}, measured model {today:.5}");
    assert!(carried <= 0.25 * today, "{carried} against {today}");
}

/// Hostile and impossible inputs give no model (the caller then measures as before), never a panic or a non-finite one.
#[test]
fn hostile_inputs_give_no_model() {
    for (a, b) in [(f32::NAN, 0.0), (0.0, f32::INFINITY), (-1e-5, 1e-6), (0.0, 0.0), (1.5, 0.0), (1e-5, -0.1)] {
        assert!(SensorNoise::new(a, b).is_none(), "({a}, {b})");
    }
    let n = high_iso();
    let ahd = Develop::Demosaic(lcc_raw::Method::Ahd);
    let some = |c: Chain<'_>| joint_noise(n, &c);
    for k in [0, 1, 3, 1000] {
        assert!(some(chain(Develop::Binned(k), &[])).is_none(), "binned by {k}");
    }
    let tiny = [Resample::Resize { from: (100, 100), to: (3, 3), filter: Filter::Lanczos3 }];
    let empty = [Resample::Resize { from: (100, 100), to: (0, 0), filter: Filter::Box }];
    let huge = [Resample::Resize { from: (usize::MAX, 10), to: (10, 10), filter: Filter::Box }];
    for steps in [&tiny[..], &empty[..], &huge[..]] {
        assert!(some(chain(ahd, steps)).is_none(), "{steps:?}");
    }
    let bad = |matrix: [[f32; 3]; 3], multipliers: [f32; 3]| joint_noise(n, &Chain { develop: ahd, multipliers, matrix, resample: &[] });
    assert!(bad([[f32::NAN; 3]; 3], MULTIPLIERS).is_none());
    assert!(bad([[0.0; 3]; 3], MULTIPLIERS).is_none(), "a model that makes white black");
    assert!(bad(MATRIX, [0.0, 1.0, 1.0]).is_none());
    assert!(bad(MATRIX, [f32::INFINITY, 1.0, 1.0]).is_none());
    let ok = joint_noise(n, &chain(ahd, &[])).unwrap();
    assert!(ok.model.alpha.iter().chain(ok.model.beta.iter()).chain(ok.ymax.iter()).all(|v| v.is_finite() && *v > 0.0), "{ok:?}");
}

/// BENCH (opt-in with `<PREFIX>_PROBES=1`, prints): the cost of a model, the first time (with the demosaic's measurement)
/// and then (cached measurement: the resamplings and the colour model only).
#[test]
fn bench_carried_model() {
    if !lcc_testkit::probe("bench_carried_model") {
        return;
    }
    let steps = [Resample::Resize { from: (8256, 5504), to: (2048, 1365), filter: Filter::Lanczos3 }, Resample::Bilinear];
    for method in [lcc_raw::Method::Ahd, lcc_raw::Method::Bilinear] {
        let t = std::time::Instant::now();
        let _ = joint_noise(high_iso(), &chain(Develop::Demosaic(method), &steps));
        let first = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..10 {
            let _ = joint_noise(high_iso(), &chain(Develop::Demosaic(method), &steps));
        }
        eprintln!("{method:?}: first model {:.1} ms, then {:.2} ms each", first.as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e2);
    }
}

// ---------- process V14: the render ----------

/// A photo of `scene` (white-balanced camera RGB) with sensor noise `noise`, as a raw's full-size decode hands it to the
/// pipeline (AHD and the colour model), with the facts that carry its noise.
fn decoded(scene: &Rgb32f, noise: SensorNoise, seed: u64) -> (Rgb32f, crate::SourceInfo) {
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    let (img, _) = render(scene, Some((noise, seed)), develop, 1.0, Mapping::Copy);
    let source =
        crate::sensor_noise::SourceNoise { a: noise.a(), b: noise.b(), develop, multipliers: MULTIPLIERS, matrix: MATRIX, steps: Vec::new() };
    let info = crate::SourceInfo {
        raw: true,
        as_shot_temp: 5000.0,
        as_shot_tint: 0.0,
        sensor_noise: Some(std::sync::Arc::new(source)),
        ..Default::default()
    };
    (img, info)
}

/// A raw's import defaults under `process`, sharpening off when `sharp` is false (it would add its own detail).
fn raw_edit(process: lcc_develop::Process, sharp: bool) -> DevelopSettings {
    let mut s = DevelopSettings::for_raw(5000.0, 0.0);
    s.process = process.version();
    if !sharp {
        s.detail.sharpen_amount = 0.0;
    }
    s
}

/// An 8-bit render's pixels as linear light (its own primaries).
fn linear(img: &lcc_raster::Rgba8) -> Rgb32f {
    Rgb32f::from_fn(img.width, img.height, |x, y| {
        let p = img.data[y * img.width + x];
        std::array::from_fn(|c| lcc_color::transfer::decode_srgb8(p[c]))
    })
}

/// A noise model as its numbers (to compare two exactly).
fn numbers(n: &JointNoise) -> String {
    format!("{:?} {:?} {:?} {:?}", n.model.alpha, n.model.beta, n.ymax, n.tolerance)
}

/// Every process up to V13 renders a raw whose decode carries its sensor noise exactly as one without it: the colour
/// NR, its speck brake, the cache keys' outcome and every other stage are untouched. V14 renders it differently.
#[test]
fn v13_and_earlier_render_as_before_with_the_sensor_noise_on_record() {
    use lcc_develop::Process;
    let (img, info) = decoded(&leaves(192, 128, 5), high_iso(), 3);
    let bare = crate::SourceInfo { sensor_noise: None, ..info.clone() };
    for p in Process::ALL {
        let s = raw_edit(p, true);
        for (w, h) in [(192, 128), (64, 43)] {
            let req = crate::RenderRequest::fit(w, h);
            let (with, without) = (crate::render(&img, &info, &s, &req).image.data, crate::render(&img, &bare, &s, &req).image.data);
            if p < Process::V14 {
                assert!(with == without, "{p:?} at {w} × {h}: the sensor noise on record changed the render");
            } else {
                assert!(with != without, "{p:?} at {w} × {h}: the sensor noise is not used");
            }
        }
        for amount in [0.0, 0.25, 0.6, 1.0] {
            let (a, b) = (nrc_joint::speck_brake_for(amount, p), nrc_joint::speck_brake(amount));
            assert_eq!((a.threshold.to_bits(), a.share.to_bits()), (b.threshold.to_bits(), b.share.to_bits()));
            assert_eq!(a.ceiling.is_finite(), p >= Process::V14, "{p:?}: the ceiling is V14's");
        }
    }
}

/// Under V14 the colour NR's model is the source's sensor noise carried through the frame's own stages to the whole
/// output frame, at every size and under the render's white balance; V13 measures it on the render.
#[test]
fn the_v14_render_filters_the_carried_noise_under_its_white_balance() {
    use lcc_develop::Process;
    let (img, info) = decoded(&leaves(256, 192, 7), high_iso(), 9);
    let source = info.sensor_noise.clone().unwrap();
    let s = raw_edit(Process::V14, true);
    let mut warm = s.clone();
    warm.wb.mode = lcc_develop::WbMode::Custom;
    warm.wb.temp = 6500.0;
    for (w, h) in [(256, 192), (128, 96), (61, 46)] {
        let req = crate::RenderRequest::fit(w, h);
        let p = crate::plan(&img, &info, &s, &req);
        let got = crate::colour_noise(&img, &info, &p).expect("V14 has a model at every size");
        let steps = p.whole_frame.noise_steps(img.width, img.height, p.full_size.0, p.full_size.1);
        assert_eq!(numbers(&got), numbers(&source.joint_noise(&steps, None).unwrap()), "{w} × {h}");
        let v13 = raw_edit(Process::V13, true);
        let old = crate::plan(&img, &info, &v13, &req);
        assert!(crate::colour_noise(&img, &info, &old).is_none_or(|n| numbers(&n) != numbers(&got)), "V13 measures its own");
        // another white balance: the model under it, and another key (the cached model is not reused)
        let pw = crate::plan(&img, &info, &warm, &req);
        let wb = crate::local::wb_matrix_for(&info, &warm);
        assert!(wb.is_some());
        let under = crate::colour_noise(&img, &info, &pw).unwrap();
        assert_eq!(numbers(&under), numbers(&source.joint_noise(&steps, wb).unwrap()));
        assert_ne!(numbers(&under), numbers(&got));
        assert_ne!(pw.noise_key, p.noise_key);
    }
    // a mix with the AI-denoised picture or the camera's local tone map keep the measured model
    let mut mixed = s.clone();
    mixed.enhance.denoise = 50.0;
    assert!(!crate::carries_sensor_noise(&info, &mixed) || mixed.denoise_amount() == 0.0);
    assert!(crate::carries_sensor_noise(&info, &s));
}

/// The export path in small: a V14 render at a quarter of the photo's size is the full-size render scaled down, in its
/// colour, far closer than V13's (whose noise model is measured at each size), and keeps the small leaves' colour.
#[test]
fn a_small_v14_render_is_the_full_render_scaled_down() {
    use lcc_develop::Process;
    let (img, info) = decoded(&leaves(768, 512, 41), SensorNoise::new(2e-4, 1e-6).unwrap(), 43);
    // the chroma (R−Y, B−Y of linear light) RMS difference of a small render and the full one scaled down to it, as a
    // share of the mean luminance
    let gap = |s: &DevelopSettings| {
        let full = linear(&crate::render(&img, &info, s, &crate::RenderRequest::fit(768, 512)).image);
        let small = linear(&crate::render(&img, &info, s, &crate::RenderRequest::fit(192, 128)).image);
        let reference = resize(&full, small.width, small.height, Filter::Lanczos3);
        let mean_y = reference.data.iter().map(|p| f64::from(luminance_2020(*p))).sum::<f64>() / reference.data.len() as f64;
        let d: f64 = small
            .data
            .iter()
            .zip(&reference.data)
            .map(|(p, q)| {
                let (c, e) = (yuv(*p), yuv(*q));
                f64::from((c[1] - e[1]).powi(2) + (c[2] - e[2]).powi(2))
            })
            .sum();
        ((d / small.data.len() as f64).sqrt() / mean_y, chroma_band(&small, 0.6, 2.0))
    };
    let (v14, v14_band) = gap(&raw_edit(Process::V14, false));
    let (v13, v13_band) = gap(&raw_edit(Process::V13, false));
    let mut off = raw_edit(Process::V14, false);
    off.detail.nr_color = 0.0;
    let (_, off_band) = gap(&off);
    eprintln!(
        "small render vs full scaled down: V14 {v14:.5}, V13 {v13:.5}; fine colour kept at 1/4: V14 {:.1} %, V13 {:.1} %",
        100.0 * v14_band / off_band,
        100.0 * v13_band / off_band
    );
    assert!(v14 <= 0.5 * v13, "V14 {v14} against V13 {v13}");
    assert!(v14_band >= 0.9 * off_band, "V14 keeps the small leaves' colour: {v14_band} of {off_band}");
}

/// Real colour specks of a high-ISO photo (single sites far brighter than the noise around them, spread by the demosaic)
/// are taken out under V14 as under V13: the speck brake's ceiling lies far beyond what such a speck stands out by. A
/// small leaf at base ISO, which stands out by far more, is left alone by V14 and not by the brake without a ceiling.
#[test]
fn real_colour_specks_at_high_iso_are_still_removed() {
    use lcc_develop::Process;
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    let (w, h) = (192usize, 144usize);
    let scene = smooth(w, h, 0.12);
    let noise = high_iso();
    let carried = joint_noise(noise, &chain(develop, &[])).unwrap();
    let plain = mosaic(&scene, Some((noise, 61)));
    let mut specked = plain.clone();
    let mut spots = Vec::new();
    for (i, (y, x)) in (12..h - 12).step_by(16).flat_map(|y| (12..w - 12).step_by(16).map(move |x| (y, x))).enumerate() {
        // a red, then a blue site (RGGB), `k` of its noise's standard deviations above it
        let (sx, sy) = if i % 2 == 0 { (x & !1, y & !1) } else { (x | 1, y | 1) };
        let k = [6.0f32, 10.0, 16.0][i % 3];
        let v = &mut specked.data[sy * w + sx];
        *v += k * (noise.a() * v.max(0.0) + noise.b()).sqrt();
        spots.push((sx, sy));
    }
    let develop_colour = |n: &lcc_raw::Normalized| {
        lcc_raw::demosaic(n, lcc_raw::Method::Ahd).map(|p| {
            let c = [p[0] * MULTIPLIERS[0], p[1] * MULTIPLIERS[1], p[2] * MULTIPLIERS[2]];
            std::array::from_fn(|i| MATRIX[i][0] * c[0] + MATRIX[i][1] * c[1] + MATRIX[i][2] * c[2])
        })
    };
    let (img, clean) = (develop_colour(&specked), develop_colour(&plain));
    // the chroma a speck adds around its site (3 × 3), against the same noise without it
    let left = |out: &Rgb32f, reference: &Rgb32f| -> f64 {
        spots
            .iter()
            .map(|&(sx, sy)| {
                let mut d = 0.0f64;
                for y in sy - 1..=sy + 1 {
                    for x in sx - 1..=sx + 1 {
                        let (p, q) = (yuv(out.get(x, y)), yuv(reference.get(x, y)));
                        d += f64::from((p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2));
                    }
                }
                d.sqrt()
            })
            .sum()
    };
    for colour in [25.0, 100.0] {
        let mut s = DevelopSettings::default();
        s.detail.nr_color = colour;
        let p = nrc_params(&s, 1.0).unwrap();
        let (detail, amount) = nrc_sliders(&s);
        let run = |input: &Rgb32f, process: Process| {
            let mut out = input.clone();
            nrc_joint::denoise(&mut out, &p, detail, amount, Some(&carried), process);
            out
        };
        let before = left(&img, &clean);
        let (v13, v14) = (left(&run(&img, Process::V13), &run(&clean, Process::V13)), left(&run(&img, Process::V14), &run(&clean, Process::V14)));
        eprintln!("Color {colour}: speck chroma {before:.4} → V13 {v13:.4}, V14 {v14:.4}");
        assert!(v14 <= 1.02 * v13 + 1e-6, "Color {colour}: V14 leaves {v14} of the specks, V13 {v13}");
        assert!(v14 <= 0.5 * before, "Color {colour}: the specks are taken out ({before} → {v14})");
    }
    // a base-ISO photo of small leaves: the ceiling keeps their colour where the brake alone took it
    let leafy = leaves(256, 192, 67);
    let (img, _) = render(&leafy, Some((low_iso(), 71)), develop, 1.0, Mapping::Copy);
    let model = joint_noise(low_iso(), &chain(develop, &[])).unwrap();
    let mut s = DevelopSettings::default();
    s.detail.nr_color = 25.0;
    let p = nrc_params(&s, 1.0).unwrap();
    let (detail, amount) = nrc_sliders(&s);
    let band = |process: Process| {
        let mut out = img.clone();
        nrc_joint::denoise(&mut out, &p, detail, amount, Some(&model), process);
        chroma_band(&out, 0.6, 2.0)
    };
    let (input, v13, v14) = (chroma_band(&img, 0.6, 2.0), band(Process::V13), band(Process::V14));
    eprintln!("small leaves at base ISO, fine colour: {input:.5} → brake without ceiling {v13:.5}, V14 {v14:.5}");
    assert!(v14 >= v13, "the ceiling keeps more of the leaves' colour ({v14} against {v13})");
    assert!(v14 >= 0.97 * input, "V14 keeps the leaves' colour ({v14} of {input})");
}

/// The dark, very noisy shadows of a high-ISO photo, through the whole render: V14's noise model moves their colour no
/// further from neutral than V13's, and clips no more channels at black.
#[test]
fn v14_dark_high_iso_shadows_stay_neutral_and_clip_no_more() {
    use lcc_develop::Process;
    let (img, info) = decoded(&smooth(256, 192, 0.004), very_high_iso(), 79);
    let look = |p: Process| {
        let out = crate::render(&img, &info, &raw_edit(p, true), &crate::RenderRequest::fit(256, 192)).image;
        let n = out.data.len() as f64;
        let mean: [f64; 3] = std::array::from_fn(|c| out.data.iter().map(|q| f64::from(q[c])).sum::<f64>() / n);
        let black = out.data.iter().map(|q| q[..3].iter().filter(|v| **v == 0).count()).sum::<usize>() as f64 / (3.0 * n);
        (mean, black)
    };
    let ((m14, b14), (m13, b13)) = (look(Process::V14), look(Process::V13));
    eprintln!("dark high-ISO shadows: V14 mean {m14:.2?}, {:.2} % at black; V13 {m13:.2?}, {:.2} %", 100.0 * b14, 100.0 * b13);
    let cast = |m: [f64; 3]| (m[0] - m[1]).abs().max((m[2] - m[1]).abs());
    assert!(cast(m14) <= cast(m13) + 1.0, "V14 cast {} levels, V13 {}", cast(m14), cast(m13));
    assert!(b14 <= b13 + 0.01, "V14 clips {b14} of the channels at black, V13 {b13}");
}

/// The user's white balance is a matrix after the decode (whose multipliers, and so the demosaic's response, are the
/// as-shot ones): the V14 model must follow it. Flat greys through the real AHD and colour model, then the render's
/// white balance at as-shot, a strong warm and a strong cool setting: each channel's measured noise variance matches
/// the carried model's within 10 %, with read noise alone and with shot noise (a grey stays on the neutral axis the
/// model reads its signal along); and the shift moves the chroma channels' noise as the model says.
#[test]
fn the_v14_model_follows_the_users_white_balance() {
    let develop = Develop::Demosaic(lcc_raw::Method::Ahd);
    let grey = Rgb32f::from_fn(256, 256, |_, _| [0.18; 3]);
    let rect = (24, 24, 232, 232);
    let base = |temp: f64| {
        let mut s = DevelopSettings::for_raw(5000.0, 0.0);
        s.process = lcc_develop::Process::V14.version();
        if temp != 5000.0 {
            s.wb.mode = lcc_develop::WbMode::Custom;
            s.wb.temp = temp;
        }
        s
    };
    for (name, noise, tolerance) in [("read noise", SensorNoise::new(1e-9, 4e-5).unwrap(), 0.1), ("shot noise", high_iso(), 0.1)] {
        let (img, info) = decoded(&grey, noise, 83);
        let (clean, _) = render(&grey, None, develop, 1.0, Mapping::Copy);
        let source = info.sensor_noise.clone().unwrap();
        let mut chroma_at = Vec::new();
        for temp in [5000.0, 2800.0, 10000.0] {
            let s = base(temp);
            let wb = crate::local::wb_matrix_for(&info, &s);
            assert_eq!(wb.is_some(), temp != 5000.0);
            let (mut a, mut b) = (img.clone(), clean.clone());
            crate::local::white_balance(&mut a, &info, &s);
            crate::local::white_balance(&mut b, &info, &s);
            let (var, y) = measured(&a, &b, rect);
            let model = source.joint_noise(&[], wb).unwrap();
            let want: [f64; 3] = std::array::from_fn(|c| f64::from(model.model.alpha[c]) * y + f64::from(model.model.beta[c]));
            let ratio: [f64; 3] = std::array::from_fn(|c| var[c] / want[c]);
            eprintln!("{name}, {temp} K: measured / model Y {:.3}, R−Y {:.3}, B−Y {:.3}", ratio[0], ratio[1], ratio[2]);
            for r in ratio {
                assert!((1.0 / (1.0 + tolerance)..=1.0 + tolerance).contains(&r), "{name} at {temp} K: {ratio:?}");
            }
            chroma_at.push((var, want));
        }
        // the strong settings change the chroma channels' noise, measured and modelled alike
        let (shot, shot_model) = chroma_at[0];
        for (var, want) in &chroma_at[1..] {
            let moved = (1..3).map(|c| (var[c] / shot[c] - 1.0).abs()).fold(0.0, f64::max);
            assert!(moved > 0.15, "{name}: a strong white balance moves the chroma noise ({moved})");
            for c in 1..3 {
                let (m, p) = (var[c] / shot[c], want[c] / shot_model[c]);
                assert!((m / p - 1.0).abs() < tolerance, "{name}: channel {c} moved {m:.3}, the model says {p:.3}");
            }
        }
    }
}

fn transfer_cases_cubic() -> Vec<(Develop, f32, Mapping)> {
    let mut cases = Vec::new();
    for develop in [Develop::Demosaic(lcc_raw::Method::Ahd), Develop::Binned(2)] {
        let scales: &[f32] = if matches!(develop, Develop::Binned(_)) { &[0.5, 0.25] } else { &[0.5, 0.25, 0.125] };
        for &scale in scales {
            cases.push((develop, scale, Mapping::ShiftCubic));
            cases.push((develop, scale, Mapping::VaryingCubic));
        }
    }
    cases
}

/// Process V15: the model's variances are the ones measured through the real clamped Catmull-Rom sampler (a Monte-Carlo
/// of noisy and clean renders, as for the bilinear one above), within 10 % at every patch, channel and size. The clamp is
/// not in the model; on noise it hardly acts.
#[test]
fn the_carried_model_is_the_noise_measured_through_the_catmull_rom_sample() {
    let scene = Rgb32f::from_fn(768, 512, |x, _| if x < 384 { [0.05; 3] } else { [0.25; 3] });
    let ratios = transfer_ratios(&scene, high_iso(), &transfer_cases_cubic());
    let worst = ratios.iter().map(|r| (r.1 - 1.0).abs()).fold(0.0, f64::max);
    for (case, ratio) in &ratios {
        eprintln!("{case}: measured / model {ratio:.3}");
    }
    eprintln!("largest deviation of the model from the measured noise: {:.1} %", 100.0 * worst);
    let misses: Vec<_> = ratios.iter().filter(|r| (r.1 - 1.0).abs() >= 0.10).collect();
    assert!(misses.is_empty(), "the model is 10 % or more off: {misses:#?}");
}

/// The variance a resample leaves of white noise, from the weights alone: per axis the mean over the phases of the sum of
/// the squared weights, and the two axes multiply. 2 × 2 binning makes the noise white (each output reads its own
/// samples), so the model's variance with the resample over its variance without it is that gain.
#[test]
fn the_model_takes_the_analytic_noise_gain_of_each_sample() {
    let noise = high_iso();
    let var_ratio = |steps: &[Resample]| {
        let with = joint_noise(noise, &chain(Develop::Binned(2), steps)).unwrap();
        let without = joint_noise(noise, &chain(Develop::Binned(2), &[])).unwrap();
        for c in 0..3 {
            let r = f64::from(with.var(c, 0.2)) / f64::from(without.var(c, 0.2));
            let first = f64::from(with.var(0, 0.2)) / f64::from(without.var(0, 0.2));
            assert!((r - first).abs() < 1e-3 * first, "every channel gains alike: {r} and {first}");
        }
        f64::from(with.var(0, 0.2)) / f64::from(without.var(0, 0.2))
    };
    let mean_squares = |taps: &dyn Fn(f64) -> Vec<f64>| {
        (0..20_000).map(|i| taps((i as f64 + 0.5) / 20_000.0).iter().map(|w| w * w).sum::<f64>()).sum::<f64>() / 20_000.0
    };
    let bilinear = mean_squares(&|t| vec![1.0 - t, t]);
    let catmull = mean_squares(&|t| lcc_raster::sample::catmull_rom_taps(t as f32).iter().map(|&w| f64::from(w)).collect());
    assert!((bilinear - 2.0 / 3.0).abs() < 1e-6);
    // (the model spreads 16 phases; the weights' mean over a continuum is what a lens warp gives)
    for (name, steps, want) in [
        ("bilinear, varying phase", vec![Resample::Bilinear], bilinear * bilinear),
        ("Catmull-Rom, varying phase", vec![Resample::CatmullRom], catmull * catmull),
    ] {
        let got = var_ratio(&steps);
        eprintln!("{name}: model variance gain {got:.4}, analytic {want:.4}");
        assert!((got - want).abs() < 0.004, "{name}: {got} against {want}");
    }
    // at one phase everywhere: the sum of the squared weights at it, squared (0.5 for bilinear at half a pixel, 0.641 for
    // Catmull-Rom); on a whole pixel nothing changes
    let half = |taps: [f64; 4]| taps.iter().map(|w| w * w).sum::<f64>();
    let want_half = half([-0.0625, 0.5625, 0.5625, -0.0625]);
    let got = var_ratio(&[Resample::ShiftCatmullRom { x: 0.5, y: 0.5 }]);
    assert!((got - want_half * want_half).abs() < 1e-4, "{got} against {}", want_half * want_half);
    assert!((var_ratio(&[Resample::Shift { x: 0.5, y: 0.5 }]) - 0.25).abs() < 1e-4);
    assert!((var_ratio(&[Resample::ShiftCatmullRom { x: 0.0, y: 0.0 }]) - 1.0).abs() < 1e-4);
    assert!((var_ratio(&[Resample::ShiftCatmullRom { x: 1.0, y: -3.0 }]) - 1.0).abs() < 1e-4, "whole pixels move nothing");
    // and the sharper sample leaves more noise than the bilinear one
    assert!(var_ratio(&[Resample::CatmullRom]) > 1.4 * var_ratio(&[Resample::Bilinear]));
}

/// A frame names its resample for the model by its process: bilinear steps up to V14, Catmull-Rom steps from V15, and
/// nothing where the mapping copies the pixels.
#[test]
fn a_frame_carries_the_noise_of_its_own_filter() {
    use crate::geometry::Frame;
    use lcc_develop::Process;
    let steps = |p: Process, edit: &dyn Fn(&mut DevelopSettings), (w, h): (usize, usize)| {
        let mut s = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
        edit(&mut s);
        Frame::new(300, 200, &s, true).noise_steps(300, 200, w, h)
    };
    let straighten = |s: &mut DevelopSettings| s.crop.geometry.angle = 1.3;
    let shifted = |s: &mut DevelopSettings| s.crop.geometry.rect = lcc_geom::Rect { x0: 0.0, y0: 0.0, x1: 299.0 / 300.0, y1: 1.0 };
    let fractional = |s: &mut DevelopSettings| s.crop.geometry.rect = lcc_geom::Rect { x0: 0.5 / 300.0, y0: 0.5 / 200.0, x1: 1.0, y1: 1.0 };
    assert_eq!(steps(Process::V14, &|_| {}, (300, 200)), vec![]);
    assert_eq!(steps(Process::V15, &|_| {}, (300, 200)), vec![]);
    assert_eq!(steps(Process::V14, &straighten, (280, 190)), vec![Resample::Bilinear]);
    assert_eq!(steps(Process::V15, &straighten, (280, 190)), vec![Resample::CatmullRom]);
    let _ = shifted;
    for (p, cubic) in [(Process::V14, false), (Process::V15, true)] {
        let s = steps(p, &fractional, (299, 199));
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(matches!(s[0], Resample::CatmullRom | Resample::ShiftCatmullRom { .. }), cubic, "{p:?}: {s:?}");
        assert_eq!(matches!(s[0], Resample::Bilinear | Resample::Shift { .. }), !cubic, "{p:?}: {s:?}");
    }
    // a smaller render: the area prefilter, then a copy, whatever the process
    assert_eq!(steps(Process::V14, &|_| {}, (150, 100)), steps(Process::V15, &|_| {}, (150, 100)));
}
