//! The noise of merges stored as linear camera RGB (`crate::sensor_noise::linear`): pictures with known noise, made the
//! way each merge makes them, must give that noise back; the model carried to a render must be the noise measured on the
//! render at every size; and what holds no noise (empty canvas, clipped areas) must not pull the level down.

use crate::sensor_noise::{LinearNoise, LinearSamples, Resample, Structure};
use crate::tests_sensor_noise::{block_chroma, chroma_band, colour_nr, leaves, measured, smooth};
use lcc_color::luminance_2020;
use lcc_raster::Rgb32f;
use lcc_raster::resample::{Filter, resize};

const MATRIX: [[f32; 3]; 3] = [[1.62, -0.52, -0.10], [-0.16, 1.38, -0.22], [0.03, -0.41, 1.38]];
const MULTIPLIERS: [f32; 3] = [2.05, 1.0, 1.48];

/// Sensor noise `(a, b)` at a camera's base ISO, at ISO 6400 and at 25600.
const LEVELS: [(f32, f32); 3] = [(1.7e-5, 1e-7), (1.7e-3, 1e-5), (7e-3, 5e-5)];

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

/// A grey ramp (white-balanced 0.03 to 0.45) as camera samples.
fn ramp(w: usize, h: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, _| {
        let g = 0.03 + 0.42 * x as f32 / w as f32;
        MULTIPLIERS.map(|m| g / m)
    })
}

/// `scene` (camera samples) as a pixel-shift merge: every colour measured at every pixel, green twice.
fn shifted(scene: &Rgb32f, (a, b): (f32, f32), seed: u64) -> Rgb32f {
    let mut rng = Rng(seed);
    let mut out = scene.clone();
    for p in &mut out.data {
        for (v, share) in p.iter_mut().zip([1.0, 0.5, 1.0]) {
            *v += rng.normal() * ((a * v.max(0.0) + b) * share).sqrt();
        }
    }
    out
}

/// `scene` as one frame of an HDR merge or a panorama: a noisy mosaic, demosaiced, then turned by about half a degree.
fn warped(scene: &Rgb32f, (a, b): (f32, f32), seed: u64) -> Rgb32f {
    let mut rng = Rng(seed);
    let mut n = lcc_raw::demosaic::mosaic_from_rgb(scene, &lcc_raw::Cfa::bayer("RGGB").unwrap());
    for v in &mut n.data {
        *v += rng.normal() * (a * v.max(0.0) + b).sqrt();
    }
    let frame = lcc_raw::demosaic(&n, lcc_raw::Method::Ahd);
    let (sin, cos) = 0.0093f32.sin_cos();
    let (cx, cy) = (frame.width as f32 / 2.0, frame.height as f32 / 2.0);
    Rgb32f::from_fn(frame.width, frame.height, |x, y| {
        let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        frame.sample_lanczos3(cx + cos * dx - sin * dy, cy + sin * dx + cos * dy)
    })
}

fn made(structure: Structure, scene: &Rgb32f, level: (f32, f32), seed: u64) -> Rgb32f {
    match structure {
        Structure::Independent => shifted(scene, level, seed),
        Structure::DemosaicedWarped => warped(scene, level, seed),
    }
}

const STRUCTURES: [Structure; 2] = [Structure::Independent, Structure::DemosaicedWarped];

/// The measurement of a picture, with the lowest value a sample can hold at `floor`.
fn measure_from(img: &Rgb32f, structure: Structure, floor: f32) -> Option<LinearNoise> {
    let sample = |x: usize, y: usize| img.get(x, y);
    LinearNoise::measure(&LinearSamples { width: img.width, height: img.height, multipliers: MULTIPLIERS, floor: [floor; 3], sample }, structure)
}

fn measure(img: &Rgb32f, structure: Structure) -> Option<LinearNoise> {
    measure_from(img, structure, -1.0)
}

/// The variance a model gives a grey of white-balanced value `g` in each colour, over the one it was made with.
fn over_true(n: &LinearNoise, (a, b): (f32, f32), g: f32) -> [f32; 3] {
    let green = if n.structure == Structure::Independent { 0.5 } else { 1.0 };
    std::array::from_fn(|c| {
        let x = g / MULTIPLIERS[c];
        (n.a[c] * x + n.b[c]) / ((a * x + b) * if c == 1 { green } else { 1.0 })
    })
}

/// At every tone, the darkest included: each brightness group's noise belongs to the signal of its quietest blocks, which are
/// its darker ones (put at the group's mean, a warped merge's darkest tone read 0.74 to 0.83).
#[test]
fn the_known_noise_of_a_smooth_picture_is_found() {
    let scene = ramp(1536, 1024);
    for structure in STRUCTURES {
        for level in LEVELS {
            let n = measure(&made(structure, &scene, level, 0x5eed_0001), structure).expect("a smooth picture has a measurable noise");
            for g in [0.06, 0.2, 0.4] {
                let r = over_true(&n, level, g);
                eprintln!("{structure:?} a {:.1e} at grey {g}: measured / true {r:.3?}", level.0);
                assert!(r.iter().all(|v| (0.85..1.2).contains(v)), "{structure:?} {level:?} at {g}: {r:?}");
            }
        }
    }
}

/// Fine texture everywhere (no flat block) raises the level; by how much decides whether fine colour survives.
#[test]
fn texture_raises_the_level_only_a_little() {
    let mut rng = Rng(77);
    let (w, h) = (1536, 1024);
    // patches of 5 px with a colour of their own, over a quarter of the picture smooth
    let patches: Vec<[f32; 3]> = (0..(w / 5 + 1) * (h / 5 + 1)).map(|_| std::array::from_fn(|_| 0.6 + 0.8 * rng.uniform())).collect();
    let base = ramp(w, h);
    let scene = Rgb32f::from_fn(w, h, |x, y| {
        let p = base.get(x, y);
        if y < h / 4 {
            return p;
        }
        let k = patches[(y / 5) * (w / 5 + 1) + x / 5];
        std::array::from_fn(|c| p[c] * k[c])
    });
    for structure in STRUCTURES {
        let level = LEVELS[0];
        let n = measure(&made(structure, &scene, level, 5), structure).unwrap();
        let r = over_true(&n, level, 0.2);
        eprintln!("{structure:?} textured: measured / true {r:.2?}");
        assert!(r.iter().all(|v| (0.6..2.0).contains(v)), "{structure:?}: {r:?}");
    }
}

fn yuv(p: [f32; 3]) -> [f32; 3] {
    let y = luminance_2020(p);
    [y, p[0] - y, p[2] - y]
}

fn binned(img: &Rgb32f, k: usize) -> Rgb32f {
    Rgb32f::from_fn(img.width / k, img.height / k, |bx, by| {
        let mut s = [0.0f32; 3];
        for y in by * k..(by + 1) * k {
            for x in bx * k..(bx + 1) * k {
                for (s, v) in s.iter_mut().zip(img.get(x, y)) {
                    *s += v;
                }
            }
        }
        s.map(|v| v / (k * k) as f32)
    })
}

/// Measured on the merge, carried to the render, compared with the noise the render really has: full size and down to an
/// eighth, through binning by even and odd blocks, a resize and the orientation.
#[test]
fn the_carried_level_is_the_renders_noise_at_every_size() {
    let level = LEVELS[1];
    let scene = Rgb32f::from_fn(1200, 960, |x, _| MULTIPLIERS.map(|m| if x < 600 { 0.08 } else { 0.3 } / m));
    for structure in STRUCTURES {
        let noise = measure(&made(structure, &ramp(1536, 1024), level, 11), structure).unwrap();
        let clean = made(structure, &scene, (0.0, 0.0), 1);
        let noisy: Vec<Rgb32f> = (0..3).map(|i| made(structure, &scene, level, 1000 + i)).collect();
        let blocks: &[usize] = if structure == Structure::Independent { &[1, 2, 3, 4] } else { &[1] };
        for &k in blocks {
            for scale in [1.0f32, 0.5, 0.25, 0.125] {
                if k > 2 && scale < 0.5 {
                    continue;
                }
                let render = |cam: &Rgb32f| {
                    let b = if k > 1 { binned(cam, k) } else { cam.clone() };
                    let from = (b.width, b.height);
                    let to = ((from.0 as f32 * scale).round() as usize, (from.1 as f32 * scale).round() as usize);
                    let img = b.map(|p| {
                        let q: [f32; 3] = std::array::from_fn(|c| p[c] * MULTIPLIERS[c]);
                        std::array::from_fn(|i| MATRIX[i][0] * q[0] + MATRIX[i][1] * q[1] + MATRIX[i][2] * q[2])
                    });
                    let mut steps = vec![];
                    let img = if to == from {
                        img
                    } else {
                        steps.push(Resample::Resize { from, to, filter: Filter::Lanczos3 });
                        resize(&img, to.0, to.1, Filter::Lanczos3)
                    };
                    (img, steps)
                };
                let (reference, steps) = render(&clean);
                let model = noise.joint_noise(k, MULTIPLIERS, MATRIX, &steps).unwrap();
                let (w, h) = (reference.width, reference.height);
                for (half, x0, x1) in [("dark", w / 10, w * 2 / 5), ("bright", w * 3 / 5, w * 9 / 10)] {
                    let (mut var, mut n, mut light) = ([0.0f64; 3], 0.0, 0.0);
                    for cam in &noisy {
                        let (img, _) = render(cam);
                        for y in h / 10..h * 9 / 10 {
                            for x in x0..x1 {
                                let (p, q) = (yuv(img.get(x, y)), yuv(reference.get(x, y)));
                                for c in 0..3 {
                                    var[c] += f64::from(p[c] - q[c]).powi(2);
                                }
                                light += f64::from(q[0]);
                                n += 1.0;
                            }
                        }
                    }
                    let r: [f64; 3] = std::array::from_fn(|c| f64::from(model.var(c, (light / n) as f32)) / (var[c] / n));
                    eprintln!("{structure:?} binned {k} at {scale}, {half}: model / measured Y {:.2}, R-Y {:.2}, B-Y {:.2}", r[0], r[1], r[2]);
                    assert!(r.iter().all(|v| (0.75..1.34).contains(v)), "{structure:?} binned {k} at {scale}, {half}: {r:?}");
                }
            }
        }
    }
}

/// A panorama's empty canvas (zeros) and a blown sky (constant at the top) hold no noise: with two thirds of the picture
/// taken up by them the level stays what the rest alone gives.
#[test]
fn empty_canvas_and_clipped_areas_are_left_out() {
    for structure in STRUCTURES {
        let level = LEVELS[1];
        let whole = made(structure, &ramp(1536, 1024), level, 21).map(|p| p.map(|v| v.max(0.0)));
        let holed = Rgb32f::from_fn(1536, 1024, |x, y| {
            // slanted edges, as a warped frame leaves them
            if y < 340 + x / 40 {
                [0.0; 3]
            } else if y > 690 - x / 40 {
                [0.95; 3]
            } else {
                whole.get(x, y)
            }
        });
        let n = measure_from(&holed, structure, 0.0).unwrap();
        for g in [0.1, 0.35] {
            let r = over_true(&n, level, g);
            eprintln!("{structure:?} with empty and clipped areas, grey {g}: measured / true {r:.3?}");
            assert!(r.iter().all(|v| (0.75..1.3).contains(v)), "{structure:?}: {r:?}");
        }
    }
}

#[test]
fn pictures_that_say_nothing_give_no_level() {
    for structure in STRUCTURES {
        for (name, img) in [
            ("no pixels", Rgb32f::new(0, 0)),
            ("too small", shifted(&ramp(60, 40), LEVELS[1], 3)),
            ("narrow", shifted(&ramp(5000, 13), LEVELS[1], 3)),
            ("empty", Rgb32f::new(800, 600)),
            ("constant", Rgb32f::from_fn(800, 600, |_, _| [0.2; 3])),
            ("clipped", shifted(&Rgb32f::from_fn(800, 600, |_, _| [0.97; 3]), LEVELS[0], 3)),
            ("not finite", Rgb32f::from_fn(800, 600, |x, _| [if x % 9 == 0 { f32::NAN } else { 0.2 }; 3])),
            ("one channel constant", shifted(&ramp(800, 600), LEVELS[1], 3).map(|p| [p[0], 0.2, p[2]])),
        ] {
            assert_eq!(measure_from(&img, structure, 0.0), None, "{name}, {structure:?}");
        }
    }
    let noisy = shifted(&ramp(800, 600), LEVELS[1], 3);
    for multipliers in [[0.0, 1.0, 1.0], [f32::NAN, 1.0, 1.0], [1.0, 1.0, f32::INFINITY]] {
        let sample = |x: usize, y: usize| noisy.get(x, y);
        let s = LinearSamples { width: 800, height: 600, multipliers, floor: [-1.0; 3], sample };
        assert_eq!(LinearNoise::measure(&s, Structure::Independent), None, "{multipliers:?}");
    }
    // a level that is not usable, a binning the structure does not have
    let good = measure(&noisy, Structure::Independent).unwrap();
    assert!(good.joint_noise(0, MULTIPLIERS, MATRIX, &[]).is_none());
    assert!(good.joint_noise(1000, MULTIPLIERS, MATRIX, &[]).is_none());
    assert!(LinearNoise { a: [f32::NAN; 3], ..good }.joint_noise(1, MULTIPLIERS, MATRIX, &[]).is_none());
    let warped = LinearNoise { structure: Structure::DemosaicedWarped, ..good };
    assert!(warped.joint_noise(1, MULTIPLIERS, MATRIX, &[]).is_some() && warped.joint_noise(2, MULTIPLIERS, MATRIX, &[]).is_none());
}

/// What the measurement rests on instead of a correction: whether and where the merges' own resampler sampled a frame does
/// not change what the operator reads. Computed from the resampler's weights, so another kernel there fails here.
#[test]
fn the_operator_reads_a_resampled_frame_as_one_that_was_not() {
    let whole = crate::sensor_noise::green_gain_at(MULTIPLIERS, None).unwrap();
    let mut worst = 0.0f64;
    for y in 0..=8 {
        for x in 0..=8 {
            let g = crate::sensor_noise::green_gain_at(MULTIPLIERS, Some((f64::from(x) / 8.0, f64::from(y) / 8.0))).unwrap();
            worst = worst.max((g / whole - 1.0).abs());
        }
    }
    eprintln!("largest change of the operator's reading at any position between the pixels: {:.1} %", 100.0 * worst);
    assert!(worst < 0.05, "{worst}");
}

/// An HDR's reference frame is not resampled, and a tripod bracket's others hardly are: their noise is read as rightly as a
/// turned frame's.
#[test]
fn a_frame_that_was_not_resampled_is_read_rightly_too() {
    let mut rng = Rng(0x0dd5);
    let (a, b) = LEVELS[1];
    let mut n = lcc_raw::demosaic::mosaic_from_rgb(&ramp(1536, 1024), &lcc_raw::Cfa::bayer("RGGB").unwrap());
    for v in &mut n.data {
        *v += rng.normal() * (a * v.max(0.0) + b).sqrt();
    }
    let frame = lcc_raw::demosaic(&n, lcc_raw::Method::Ahd);
    let half = Rgb32f::from_fn(1500, 1000, |x, y| frame.sample_lanczos3(x as f32 + 8.0, y as f32 + 8.0));
    for (name, img) in [("not resampled", &frame), ("at half-pixel positions", &half)] {
        let r = over_true(&measure(img, Structure::DemosaicedWarped).unwrap(), LEVELS[1], 0.2);
        eprintln!("{name}: measured / true {r:.3?}");
        assert!(r.iter().all(|v| (0.85..1.18).contains(v)), "{name}: {r:?}");
    }
}

/// A scene whose colour changes with its brightness (neutral in the dark, red in the light, as under a lamp at night): the
/// sensor's level is still found, the same in every colour, though red's noise is not a line in red's own signal there.
#[test]
fn a_scene_that_turns_red_where_it_is_bright_does_not_bend_the_level() {
    let (w, h) = (1536, 1024);
    let scene = Rgb32f::from_fn(w, h, |x, _| {
        let t = x as f32 / w as f32;
        let g = 0.004 * 50.0f32.powf(t);
        let red = 1.0 + 2.0 * t;
        [g * red / MULTIPLIERS[0], g / MULTIPLIERS[1], g / MULTIPLIERS[2]]
    });
    let level = (4e-4, 4e-8);
    let n = measure(&warped(&scene, level, 0x0c01), Structure::DemosaicedWarped).unwrap();
    for x in [0.005f32, 0.02, 0.08] {
        let r: [f32; 3] = std::array::from_fn(|c| (n.a[c] * x + n.b[c]) / (level.0 * x + level.1));
        eprintln!("sample {x}: measured / true {r:.2?}");
        assert!(r.iter().all(|v| (0.75..1.4).contains(v)), "{x}: {r:?}");
    }
}

/// A dark picture at high ISO, its negative samples stored as 0: most blocks of its darker half hold one, and the level is
/// the line the noise has, not a constant read from the few that do not.
#[test]
fn a_dark_noisy_picture_stored_from_zero_is_measured() {
    let (a, b) = (4e-3, 2e-6);
    let scene = Rgb32f::from_fn(1536, 1024, |x, _| MULTIPLIERS.map(|m| (0.003 + 0.06 * x as f32 / 1536.0) / m));
    for structure in STRUCTURES {
        let img = made(structure, &scene, (a, b), 0xdac4).map(|p| p.map(|v| v.max(0.0)));
        let touched = img.data.iter().filter(|p| p.contains(&0.0)).count() as f32 / img.data.len() as f32;
        let n = measure_from(&img, structure, 0.0).unwrap();
        for g in [0.015, 0.03, 0.06] {
            let r = over_true(&n, (a, b), g);
            eprintln!("{structure:?} dark, {:.0} % of the pixels at 0, grey {g}: measured / true {r:.2?}", 100.0 * touched);
            assert!(r.iter().all(|v| (0.7..1.25).contains(v)), "{structure:?} {g}: {r:?}");
        }
    }
}

/// The render reads a merge's noise from V16 on, carried to its own size and under its white balance, and has another key
/// for it; up to V15 a source that has it renders exactly as one without, so a decode made for V16 serves any edit.
#[test]
fn only_v16_reads_a_merges_noise() {
    use crate::sensor_noise::LinearSourceNoise;
    use lcc_develop::{DevelopSettings, Process};
    let cam = shifted(&ramp(320, 240), LEVELS[1], 3);
    let noise = measure(&shifted(&ramp(1536, 1024), LEVELS[1], 4), Structure::Independent).unwrap();
    let source = LinearSourceNoise { noise, binned: 1, multipliers: MULTIPLIERS, matrix: MATRIX, steps: vec![] };
    let img = cam.map(|p| {
        let q: [f32; 3] = std::array::from_fn(|c| p[c] * MULTIPLIERS[c]);
        std::array::from_fn(|i| MATRIX[i][0] * q[0] + MATRIX[i][1] * q[1] + MATRIX[i][2] * q[2])
    });
    let bare = crate::SourceInfo { raw: true, as_shot_temp: 5000.0, ..Default::default() };
    let info = crate::SourceInfo { linear_noise: Some(std::sync::Arc::new(source.clone())), ..bare.clone() };
    for p in Process::ALL {
        let mut s = DevelopSettings::for_raw(5000.0, 0.0);
        s.process = p.version();
        let mut warm = s.clone();
        warm.wb.mode = lcc_develop::WbMode::Custom;
        warm.wb.temp = 6500.0;
        for (w, h) in [(320, 240), (80, 60)] {
            let req = crate::RenderRequest::fit(w, h);
            let same = crate::render(&img, &info, &s, &req).image.data == crate::render(&img, &bare, &s, &req).image.data;
            let (with, without) = (crate::plan(&img, &info, &s, &req), crate::plan(&img, &bare, &s, &req));
            if p < Process::V16 {
                assert!(same && with.noise_key == without.noise_key, "{p:?} at {w} × {h}");
                assert!(!crate::carries_sensor_noise(&info, &s));
                continue;
            }
            assert!(!same && with.noise_key != without.noise_key, "{p:?} at {w} × {h}");
            for settings in [&s, &warm] {
                let plan = crate::plan(&img, &info, settings, &req);
                let steps = plan.whole_frame.noise_steps(img.width, img.height, plan.full_size.0, plan.full_size.1);
                let want = source.joint_noise(&steps, crate::local::wb_matrix_for(&info, settings)).unwrap();
                let got = crate::colour_noise(&img, &info, &plan).unwrap();
                assert_eq!((got.model.alpha, got.model.beta, got.ymax), (want.model.alpha, want.model.beta, want.ymax), "{w} × {h}");
            }
            // straightened: through process V15's resample, which leaves more of the noise than a bilinear sample
            let mut turned = s.clone();
            turned.crop.geometry.angle = 1.3;
            let plan = crate::plan(&img, &info, &turned, &req);
            let steps = plan.whole_frame.noise_steps(img.width, img.height, plan.full_size.0, plan.full_size.1);
            assert!(steps.contains(&Resample::CatmullRom), "{steps:?}");
            let got = crate::colour_noise(&img, &info, &plan).unwrap().model;
            let level = |last: Resample| {
                let steps: Vec<Resample> = steps.iter().map(|s| if *s == Resample::CatmullRom { last } else { *s }).collect();
                source.joint_noise(&steps, crate::local::wb_matrix_for(&info, &turned)).unwrap().model
            };
            assert_eq!((got.alpha, got.beta), (level(Resample::CatmullRom).alpha, level(Resample::CatmullRom).beta));
            assert!(got.alpha[0] > 1.1 * level(Resample::Bilinear).alpha[0]);
        }
    }
}

/// `cam` developed at `scale`: the colour model, then the resize; with the steps a model is carried through.
fn developed(cam: &Rgb32f, scale: f32) -> (Rgb32f, Vec<Resample>) {
    let img = cam.map(|p| {
        let q: [f32; 3] = std::array::from_fn(|c| p[c] * MULTIPLIERS[c]);
        std::array::from_fn(|i| MATRIX[i][0] * q[0] + MATRIX[i][1] * q[1] + MATRIX[i][2] * q[2])
    });
    let from = (img.width, img.height);
    let to = ((from.0 as f32 * scale).round() as usize, (from.1 as f32 * scale).round() as usize);
    if to == from {
        return (img, vec![]);
    }
    (resize(&img, to.0, to.1, Filter::Lanczos3), vec![Resample::Resize { from, to, filter: Filter::Lanczos3 }])
}

/// A low-ISO merge of foliage keeps its fine colour at every render size: the level is measured on the textured merge
/// itself, and with it the colour NR leaves at least 90 % of the chroma between 0.8 and 3 px (of the render) that the
/// noiseless merge has, and the colour of 16-px blocks within 1 %. (The model measured on the render, which merges had
/// up to process V15, is printed for comparison.)
#[test]
fn a_low_iso_merge_of_foliage_keeps_its_fine_colour_at_every_size() {
    let scene = leaves(1024, 768, 0x2545_f491_4f6c_dd1d).map(|p| std::array::from_fn(|c| p[c] / MULTIPLIERS[c]));
    for structure in STRUCTURES {
        let merge = made(structure, &scene, LEVELS[0], 7);
        let noise = measure(&merge, structure).unwrap();
        let clean = made(structure, &scene, (0.0, 0.0), 1);
        for scale in [1.0f32, 0.5, 0.25, 0.125] {
            let (clean, _) = developed(&clean, scale);
            let (noisy, steps) = developed(&merge, scale);
            let model = noise.joint_noise(1, MULTIPLIERS, MATRIX, &steps).unwrap();
            let (carried, on_the_render) = (colour_nr(&noisy, scale, Some(&model)), colour_nr(&noisy, scale, None));
            let kept = |img: &Rgb32f| chroma_band(img, 0.8, 3.0) / chroma_band(&clean, 0.8, 3.0);
            let block = (16.0 * scale).round().max(4.0) as usize;
            let colour = |img: &Rgb32f| block_chroma(img, block) / block_chroma(&clean, block) - 1.0;
            eprintln!(
                "{structure:?} at {scale}: fine colour kept {:.1} % (model measured on the render: {:.1} %), block colour {:+.2} % ({:+.2} %)",
                100.0 * kept(&carried),
                100.0 * kept(&on_the_render),
                100.0 * colour(&carried),
                100.0 * colour(&on_the_render)
            );
            assert!(kept(&carried) >= 0.9, "{structure:?} at {scale}: only {} of the fine colour is kept", kept(&carried));
            assert!(colour(&carried).abs() < 0.01, "{structure:?} at {scale}: the block colour moves by {}", colour(&carried));
        }
    }
}

/// A high-ISO merge loses its chroma noise about as it did with the model measured on the render, on a smooth scene where
/// that measurement has nothing to mistake for noise.
#[test]
fn a_high_iso_merge_is_cleaned_as_before() {
    let scene = smooth(1024, 768, 0.1).map(|p| std::array::from_fn(|c| p[c] / MULTIPLIERS[c]));
    for structure in STRUCTURES {
        for (name, level) in [("high ISO", LEVELS[1]), ("very high ISO", LEVELS[2])] {
            let merge = made(structure, &scene, level, 5);
            let noise = measure(&merge, structure).unwrap();
            let clean = made(structure, &scene, (0.0, 0.0), 1);
            for scale in [1.0f32, 0.5, 0.25] {
                let (clean, _) = developed(&clean, scale);
                let (noisy, steps) = developed(&merge, scale);
                let model = noise.joint_noise(1, MULTIPLIERS, MATRIX, &steps).unwrap();
                let left = |img: &Rgb32f| {
                    let (v, _) = measured(img, &clean, (8, 8, clean.width - 8, clean.height - 8));
                    (v[1] + v[2]).sqrt()
                };
                let (before, carried, on_the_render) =
                    (left(&noisy), left(&colour_nr(&noisy, scale, Some(&model))), left(&colour_nr(&noisy, scale, None)));
                eprintln!(
                    "{structure:?}, {name} at {scale}: chroma noise removed {:.0} % (model measured on the render: {:.0} %)",
                    100.0 * (1.0 - carried / before),
                    100.0 * (1.0 - on_the_render / before)
                );
                assert!(carried <= 0.6 * before, "{structure:?}, {name} at {scale}: {carried} left of {before}");
                assert!(carried <= 1.4 * on_the_render, "{structure:?}, {name} at {scale}: {carried} left, {on_the_render} before");
            }
        }
    }
}
