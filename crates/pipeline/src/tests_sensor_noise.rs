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
/// measured on the picture itself, as renders do today).
fn colour_nr(img: &Rgb32f, scale: f32, noise: Option<&JointNoise>) -> Rgb32f {
    let mut s = DevelopSettings::default();
    s.detail.nr_color = 25.0;
    let p = nrc_params(&s, scale).unwrap();
    let (detail, amount) = nrc_sliders(&s);
    let mut out = img.clone();
    nrc_joint::denoise(&mut out, &p, detail, amount, noise);
    out
}

// ---------- scenes (white-balanced camera RGB, sensor white at 1) ----------

/// Two flat halves: a dark muted green and a mid, warmer grey.
fn patches(w: usize, h: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, _| if x < w / 2 { [0.045, 0.07, 0.04] } else { [0.24, 0.21, 0.17] })
}

/// Foliage: a green background with soft luminance variation, strewn with small brown and yellow leaves (2 to 24 px
/// across at full size), each shaded, and dark gaps.
fn leaves(w: usize, h: usize, seed: u64) -> Rgb32f {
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
fn smooth(w: usize, h: usize, level: f32) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let blob = (-((u - 0.3).powi(2) + (v - 0.6).powi(2)) * 12.0).exp();
        [level * (0.6 + 0.8 * u), level * (1.0 - 0.3 * blob), level * (0.5 + 0.9 * v * (1.0 - u))]
    })
}

// ---------- measurements ----------

/// Per-pixel variance of Y, R−Y and B−Y of `noisy − clean` over a rectangle, and the clean picture's mean luminance there.
fn measured(noisy: &Rgb32f, clean: &Rgb32f, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> ([f64; 3], f64) {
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
fn chroma_band(img: &Rgb32f, fine: f32, coarse: f32) -> f64 {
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
fn block_chroma(img: &Rgb32f, block: usize) -> f64 {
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
/// 16-px blocks within 1 %. (The model measured on the picture itself is printed for comparison.)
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
        eprintln!(
            "scale {scale}: fine colour kept {:.1} % (model measured on the picture: {:.1} %), block colour {:+.2} %",
            100.0 * kept,
            100.0 * kept_today,
            100.0 * colour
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
