use super::*;
use crate::{BlackLevel, ColorData, Metadata, OpcodeLists, Orientation, RawFormat};

pub(crate) const BLACK: f32 = 512.0;
const WHITE: f32 = 16383.0;

/// Deterministic, roughly normal noise (sum of 4 uniforms).
struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f32 {
        let mut s = 0.0;
        for _ in 0..4 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s += ((self.0 >> 40) as f32 / (1u64 << 24) as f32) - 0.5;
        }
        s * 1.732
    }
}

/// A `w × h` mosaic of `scene` (linear RGB, 0..1) through `cfa`, with noise `sigma` (normalised).
pub(crate) fn mosaic(w: usize, h: usize, cfa: Option<Cfa>, cpp: usize, sigma: f32, scene: impl Fn(f32, f32) -> [f32; 3]) -> RawImage {
    let mut n = Noise(7);
    let range = WHITE - BLACK;
    let mut data = Vec::with_capacity(w * h * cpp);
    for y in 0..h {
        for x in 0..w {
            let rgb = scene(x as f32 + 0.5, y as f32 + 0.5);
            for s in 0..cpp {
                let c = match (&cfa, cpp) {
                    (Some(c), _) => c.color_at(x, y) as usize,
                    (None, 3) => s,
                    _ => 1,
                };
                let v = (rgb[c] + sigma * n.next()).clamp(0.0, 1.0);
                data.push((BLACK + v * range).round() as u16);
            }
        }
    }
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp,
        data: RawData::U16(data),
        cfa,
        bits: 14,
        black: BlackLevel::uniform(BLACK),
        white: vec![WHITE],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::default(),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata: Metadata::default(),
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    }
}

fn set(raw: &mut RawImage, x: usize, y: usize, s: usize, v: f32) {
    let i = (y * raw.width + x) * raw.cpp + s;
    if let RawData::U16(d) = &mut raw.data {
        d[i] = (BLACK + v.clamp(0.0, 1.0) * (WHITE - BLACK)).round() as u16;
    }
}

fn get(raw: &RawImage, x: usize, y: usize, s: usize) -> f32 {
    (raw.data.get((y * raw.width + x) * raw.cpp + s) - BLACK) / (WHITE - BLACK)
}

/// A smooth sky-like gradient.
pub(crate) fn sky(x: f32, y: f32) -> [f32; 3] {
    let t = y / 200.0;
    [0.10 + 0.05 * t, 0.18 + 0.06 * t + 0.0002 * x, 0.30 + 0.04 * t]
}

/// [`super::grow`] with the noise measured on the photo itself, as the `detect` of the same photo has it.
fn grow(raw: &RawImage, seeds: &[Fix]) -> Grown {
    let noise = View::new(raw).map(|v| v.noise()).unwrap_or_default();
    super::grow(raw, seeds, &Detection { noise, ..Default::default() })
}

fn has(d: &Detection, x: usize, y: usize) -> Option<DefectKind> {
    d.defects.iter().find(|q| q.x as usize == x && q.y as usize == y).map(|q| q.kind)
}

#[test]
fn bayer_hot_dead_and_stuck_pixels_are_found_and_corrected() {
    let truth = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.004, sky);
    let mut raw = truth.clone();
    {
        let v = get(&raw, 40, 30, 0) + 0.25;
        set(&mut raw, 40, 30, 0, v);
    } // hot red
    {
        let v = get(&raw, 81, 50, 0) + 0.12;
        set(&mut raw, 81, 50, 0, v);
    } // mild hot green
    set(&mut raw, 101, 71, 0, 0.0); // dead blue
    set(&mut raw, 60, 91, 0, 1.0); // stuck green
    let d = detect(&raw, &Thresholds::CORRECT);
    assert_eq!(has(&d, 40, 30), Some(DefectKind::Hot), "{d:?}");
    assert_eq!(has(&d, 81, 50), Some(DefectKind::Hot), "{d:?}");
    assert_eq!(has(&d, 101, 71), Some(DefectKind::Dead), "{d:?}");
    assert_eq!(has(&d, 60, 91), Some(DefectKind::Stuck), "{d:?}");
    assert_eq!(d.defects.len(), 4, "no false positives on a smooth noisy sky: {d:?}");
    // one loose pass refined gives what the strict pass gives
    let loose = detect(&raw, &Thresholds::LEARN);
    assert!(loose.defects.len() >= 4);
    assert_eq!(refine(&raw, &loose, &Thresholds::CORRECT), d.defects);
    let fixes: Vec<Fix> = d.defects.iter().map(Fix::from).collect();
    assert_eq!(correct(&mut raw, &fixes), 4);
    for (x, y) in [(40, 30), (81, 50), (101, 71), (60, 91)] {
        assert!((get(&raw, x, y, 0) - get(&truth, x, y, 0)).abs() < 0.02, "({x}, {y}) restored");
    }
    assert!(detect(&raw, &Thresholds::CORRECT).defects.is_empty());
}

/// A star field (point sources through optics with a low-pass filter: Gaussian blur of 0.5–0.8 px) and a portrait
/// catchlight: nothing is a defect, at the learning threshold either.
#[test]
fn stars_and_catchlights_are_not_defects() {
    let stars: Vec<(f32, f32, f32, f32)> = (0..60)
        .map(|i| {
            let f = i as f32;
            let x = 8.0 + (f * 37.3) % 180.0;
            let y = 8.0 + (f * 23.7) % 130.0;
            // brightness 0.05..1.5 (bright ones clip), sharpness 0.5..0.8 px, centred anywhere in a pixel
            (x + (f * 0.37) % 1.0, y + (f * 0.61) % 1.0, 0.05 + (f * 0.173) % 1.45, 0.5 + (f * 0.071) % 0.3)
        })
        .collect();
    let night = |x: f32, y: f32| {
        let mut v = 0.01f32;
        for &(sx, sy, a, s) in &stars {
            v += a * (-((x - sx).powi(2) + (y - sy).powi(2)) / (2.0 * s * s)).exp();
        }
        [v * 0.9, v, v * 1.1]
    };
    let raw = mosaic(200, 150, Cfa::bayer("RGGB"), 1, 0.002, night);
    let d = detect(&raw, &Thresholds::CORRECT);
    assert!(d.defects.is_empty(), "stars corrected: {:?}", d.defects);
    // the learning threshold may note the very sharpest faint ones (a body map confirms a pixel only when it is
    // there in photos of different scenes); a little softer, none
    let soft = |x: f32, y: f32| {
        let mut v = 0.01f32;
        for &(sx, sy, a, s) in &stars {
            v += a * (-((x - sx).powi(2) + (y - sy).powi(2)) / (2.0 * (s + 0.1).powi(2))).exp();
        }
        [v * 0.9, v, v * 1.1]
    };
    let d = detect(&mosaic(200, 150, Cfa::bayer("RGGB"), 1, 0.002, soft), &Thresholds::LEARN);
    assert!(d.defects.is_empty(), "stars learnt: {:?}", d.defects);
    // a catchlight: a small bright disc (radius 1.5 px) on a dark iris
    let eye = |x: f32, y: f32| {
        let d = ((x - 50.3).powi(2) + (y - 40.6).powi(2)).sqrt();
        let v = if d < 1.5 {
            0.95
        } else if d < 2.3 {
            0.95 * (2.3 - d) / 0.8
        } else if d < 12.0 {
            0.03
        } else {
            0.25
        };
        [v, v * 0.95, v * 0.9]
    };
    let raw = mosaic(100, 80, Cfa::bayer("GRBG"), 1, 0.003, eye);
    assert!(detect(&raw, &Thresholds::LEARN).defects.is_empty());
    // small hard-edged highlights two to four pixels across, with a brighter core pixel (jewellery, a glint on a
    // button): their samples all stand out from the background
    let blobs = |x: f32, y: f32| {
        let mut v = 0.2f32;
        for (bx, by, rx, ry) in [(30.2f32, 30.7f32, 1.6f32, 1.1f32), (70.5, 50.5, 2.0, 1.5), (50.9, 20.1, 1.2, 1.2)] {
            let d = ((x - bx) / rx).powi(2) + ((y - by) / ry).powi(2);
            if d < 1.0 {
                v += 0.25 + 0.35 * (1.0 - d);
            }
        }
        [v, v * 0.95, v * 0.9]
    };
    let d = detect(&mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, blobs), &Thresholds::LEARN);
    assert!(d.defects.is_empty(), "{d:?}");
}

/// Sun glints on sand or water: a field of single-pixel sparkles of every colour. None is a defect, while a hot pixel
/// away from them still is.
#[test]
fn glint_fields_are_not_defects() {
    let mut raw = mosaic(200, 150, Cfa::bayer("RGGB"), 1, 0.003, |_, _| [0.35, 0.3, 0.25]);
    let mut n = Noise(99);
    for k in 0..60 {
        let x = 30 + ((n.next().abs() * 40.0) as usize + k * 3) % 50;
        let y = 30 + ((n.next().abs() * 40.0) as usize + k * 7) % 40;
        set(&mut raw, x, y, 0, 0.6 + 0.1 * n.next().abs());
    }
    set(&mut raw, 170, 130, 0, 0.9);
    let d = detect(&raw, &Thresholds::CORRECT);
    assert_eq!(d.defects.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>(), vec![(170, 130)], "{d:?}");
}

#[test]
fn fine_texture_gives_no_false_positives() {
    // fabric-like texture at one to three pixel scales
    let cloth = |x: f32, y: f32| {
        let v = 0.3 + 0.12 * (x * 2.1).sin() * (y * 1.7).cos() + 0.06 * ((x + y) * 3.1).sin();
        [v, v * 0.9, v * 0.8]
    };
    let raw = mosaic(200, 150, Cfa::bayer("RGGB"), 1, 0.006, cloth);
    assert!(detect(&raw, &Thresholds::CORRECT).defects.is_empty());
    assert!(detect(&raw, &Thresholds::LEARN).defects.len() <= 2);
}

#[test]
fn pairs_of_adjacent_defects_are_both_found() {
    let mut raw = mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, sky);
    set(&mut raw, 30, 30, 0, 0.9);
    set(&mut raw, 31, 30, 0, 0.85);
    let d = detect(&raw, &Thresholds::CORRECT);
    assert!(has(&d, 30, 30).is_some() && has(&d, 31, 30).is_some(), "{d:?}");
    let fixes: Vec<Fix> = d.defects.iter().map(Fix::from).collect();
    correct(&mut raw, &fixes);
    assert!(get(&raw, 30, 30, 0) < 0.3 && get(&raw, 31, 30, 0) < 0.3);
}

#[test]
fn thresholds_follow_the_noise() {
    // ISO 12800-like noise: a +0.06 sample is ordinary there, and nothing is corrected
    let mut raw = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.02, sky);
    {
        let v = get(&raw, 50, 50, 0) + 0.06;
        set(&mut raw, 50, 50, 0, v);
    }
    let d = detect(&raw, &Thresholds::CORRECT);
    assert!(d.defects.is_empty(), "{d:?}");
    assert!(d.noise[1] > 0.012 && d.noise[1] < 0.03, "{:?}", d.noise);
    // a hot pixel well above that noise is still found
    set(&mut raw, 50, 50, 0, 0.9);
    assert!(has(&detect(&raw, &Thresholds::CORRECT), 50, 50).is_some());
}

#[test]
fn xtrans_defects_are_found_and_stars_are_not() {
    let truth = mosaic(144, 120, Some(Cfa::xtrans()), 1, 0.004, sky);
    let mut raw = truth.clone();
    // one of each colour
    let cfa = Cfa::xtrans();
    let spot = |c: u8, from: usize| (from..from + 6).flat_map(|y| (20..26).map(move |x| (x, y))).find(|&(x, y)| cfa.color_at(x, y) == c);
    let picks: Vec<(usize, usize)> = [(0u8, 20usize), (1, 50), (2, 80)].iter().filter_map(|&(c, y)| spot(c, y)).collect();
    assert_eq!(picks.len(), 3);
    for &(x, y) in &picks {
        set(&mut raw, x, y, 0, 0.8);
    }
    let d = detect(&raw, &Thresholds::CORRECT);
    for &(x, y) in &picks {
        assert_eq!(has(&d, x, y), Some(DefectKind::Hot), "({x}, {y}) {d:?}");
    }
    assert_eq!(d.defects.len(), 3, "{d:?}");
    let fixes: Vec<Fix> = d.defects.iter().map(Fix::from).collect();
    assert_eq!(correct(&mut raw, &fixes), 3);
    for &(x, y) in &picks {
        assert!((get(&raw, x, y, 0) - get(&truth, x, y, 0)).abs() < 0.03);
    }
    let star = |x: f32, y: f32| {
        let v = 0.01 + 0.8 * (-((x - 70.4).powi(2) + (y - 60.7).powi(2)) / (2.0 * 0.6f32 * 0.6)).exp();
        [v, v, v]
    };
    assert!(detect(&mosaic(144, 120, Some(Cfa::xtrans()), 1, 0.002, star), &Thresholds::LEARN).defects.is_empty());
}

#[test]
fn linear_and_monochrome_data_work_too() {
    // three samples a pixel (a linear DNG): a stuck channel
    let mut lin = mosaic(80, 60, None, 3, 0.003, sky);
    set(&mut lin, 20, 20, 2, 1.0);
    let d = detect(&lin, &Thresholds::CORRECT);
    assert_eq!(d.defects.len(), 1, "{d:?}");
    assert_eq!((d.defects[0].x, d.defects[0].y, d.defects[0].s, d.defects[0].kind), (20, 20, 2, DefectKind::Stuck));
    let fixes: Vec<Fix> = d.defects.iter().map(Fix::from).collect();
    assert_eq!(correct(&mut lin, &fixes), 1);
    assert!(get(&lin, 20, 20, 2) < 0.4);
    // a white dot in all three channels of one pixel is neither a stuck channel nor a hot sample: each channel's neighbours
    // include the same pixel's other (lit) channels, so it reads as light and is left alone
    let mut lin = mosaic(80, 60, None, 3, 0.003, sky);
    for s in 0..3 {
        set(&mut lin, 30, 30, s, 0.9);
    }
    assert!(detect(&lin, &Thresholds::CORRECT).defects.is_empty(), "other channels lit: treated as light");
    // monochrome
    let mut mono = mosaic(80, 60, None, 1, 0.003, sky);
    set(&mut mono, 40, 30, 0, 0.9);
    let d = detect(&mono, &Thresholds::CORRECT);
    assert_eq!(d.defects.len(), 1, "{d:?}");
    // a demosaiced linear DNG with the default settings decodes as before when nothing is wrong
    let clean = mosaic(80, 60, None, 3, 0.003, sky);
    assert!(detect(&clean, &Thresholds::CORRECT).defects.is_empty());
}

#[test]
fn hostile_inputs_never_panic() {
    // tiny, empty-ish, active area at the edge, a wrong data length, NaN floats
    let mut r = mosaic(6, 6, Cfa::bayer("RGGB"), 1, 0.0, sky);
    assert!(detect(&r, &Thresholds::CORRECT).defects.is_empty());
    assert_eq!(correct(&mut r, &[Fix { x: 3, y: 3, s: 0 }, Fix { x: 99, y: 99, s: 4 }]), 0);
    let mut r = mosaic(40, 40, Cfa::bayer("RGGB"), 1, 0.0, sky);
    r.data = RawData::U16(vec![0; 10]);
    assert!(detect(&r, &Thresholds::CORRECT).defects.is_empty());
    assert_eq!(correct(&mut r, &[Fix { x: 20, y: 20, s: 0 }]), 0);
    let mut r = mosaic(40, 40, None, 1, 0.0, sky);
    r.data = RawData::F32(vec![f32::NAN; 1600]);
    // (non-finite samples read as 0: a field of nothing has no defect, and a fix in it is rewritten with a finite value)
    assert!(detect(&r, &Thresholds::LEARN).defects.is_empty());
    assert_eq!(correct(&mut r, &[Fix { x: 20, y: 20, s: 0 }]), 1);
    assert!(r.data.get(20 * 40 + 20).is_finite());
    assert_eq!(sample_fingerprint(&r), sample_fingerprint(&r.clone()));
}

/// A candidate right inside the margin of an active area that touches the frame's edge: the checks around it read
/// further out than the margin (the isolation guard's ring is 4 pixels wide), and must skip what is outside the frame
/// or the area instead of forming an index past it.
#[test]
fn candidates_at_the_edge_of_the_frame_never_panic() {
    let layouts: [(Option<Cfa>, usize); 5] = [(Cfa::bayer("RGGB"), 1), (Cfa::bayer("GBRG"), 1), (Some(Cfa::xtrans()), 1), (None, 3), (None, 1)];
    for (cfa, cpp) in layouts {
        for inset in [0usize, 1, 2] {
            let (w, h) = (48 + 2 * inset, 36 + 2 * inset);
            let mut raw = mosaic(w, h, cfa.clone(), cpp, 0.002, sky);
            raw.active_area = Rect::new(inset, inset, w - 2 * inset, h - 2 * inset);
            let (lo, hix, hiy) = (inset + MARGIN, w - inset - MARGIN - 1, h - inset - MARGIN - 1);
            let corners = [(lo, lo), (hix, lo), (lo, hiy), (hix, hiy), (lo, h / 2), (w / 2, lo)];
            for &(x, y) in &corners {
                set(&mut raw, x, y, 0, 1.0);
            }
            let found = detect(&raw, &Thresholds::LEARN);
            let _ = detect(&raw, &Thresholds::CORRECT);
            // (whatever the guards decide about a candidate at the margin, refine only narrows the found list)
            assert!(refine(&raw, &found, &Thresholds::CORRECT).len() <= found.defects.len());
            let seeds: Vec<Fix> = corners.iter().map(|&(x, y)| Fix { x: x as u32, y: y as u32, s: 0 }).collect();
            let _ = grow(&raw, &seeds);
            // the seeds sit exactly on the margin (the innermost positions the correction reaches) and are all
            // rewritten; the three positions outside it are not
            let edge = [Fix { x: 0, y: 0, s: 0 }, Fix { x: u32::MAX, y: u32::MAX, s: 0 }, Fix { x: w as u32, y: 0, s: 0 }];
            assert_eq!(correct(&mut raw, &[seeds.as_slice(), &edge].concat()), seeds.len(), "inset {inset}");
            for &(x, y) in &corners {
                assert!(get(&raw, x, y, 0) < 0.6, "({x}, {y}) inset {inset}: {}", get(&raw, x, y, 0));
            }
        }
    }
    // the smallest area the checks take: one pixel past twice the margin each way
    let mut raw = mosaic(2 * MARGIN + 2, 2 * MARGIN + 2, Cfa::bayer("RGGB"), 1, 0.0, sky);
    set(&mut raw, MARGIN, MARGIN, 0, 1.0);
    assert!(detect(&raw, &Thresholds::LEARN).defects.len() <= 1);
}

#[test]
fn dark_frames_list_hot_pixels_and_noise() {
    let mut raw = mosaic(200, 150, Cfa::bayer("RGGB"), 1, 0.0015, |_, _| [0.006, 0.006, 0.006]);
    let hot = [(10usize, 10usize, 0.03f32), (77, 41, 0.3), (150, 120, 1.0)];
    for &(x, y, v) in &hot {
        set(&mut raw, x, y, 0, v);
    }
    let df = crate::darkframe::analyze(&raw).unwrap();
    assert_eq!(df.hot.len(), 3, "{:?}", df.hot);
    assert_eq!(df.hot[0].kind, DefectKind::Stuck);
    assert!((df.noise[1] - 0.0015).abs() < 0.0006, "{:?}", df.noise);
    assert!((df.offset[1] - 0.006).abs() < 0.0006);
    // the record round-trips as JSON
    let j = serde_json::to_string(&df).unwrap();
    assert_eq!(serde_json::from_str::<crate::darkframe::DarkFrame>(&j).unwrap(), df);
    // a lit photo is refused
    assert!(crate::darkframe::analyze(&mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, sky)).is_err());
}

/// A cluster of three hot photosites (an older sensor): each fails the isolation guard alone, but grown from the one
/// a camera body's map knows, all three are corrected.
#[test]
fn clusters_grow_from_a_known_pixel() {
    let mut raw = mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, sky);
    for (x, y) in [(40usize, 30usize), (41, 30), (40, 31)] {
        set(&mut raw, x, y, 0, 0.8);
    }
    let d = detect(&raw, &Thresholds::CORRECT);
    assert!(d.defects.is_empty(), "a cluster is not a single-photo defect: {d:?}");
    let seed = [Fix { x: 40, y: 30, s: 0 }];
    let more = grow(&raw, &seed).fixes;
    assert_eq!(more.len(), 2, "{more:?}");
    let all: Vec<Fix> = seed.iter().copied().chain(more).collect();
    correct(&mut raw, &all);
    for (x, y) in [(40usize, 30usize), (41, 30), (40, 31)] {
        assert!(get(&raw, x, y, 0) < 0.4, "({x}, {y}) {}", get(&raw, x, y, 0));
    }
    // around a seed with nothing wrong next to it, nothing grows
    assert!(grow(&mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, sky), &seed).fixes.is_empty());
}

/// The per-sample loop `detect` used for every layout before its fast loop: the oracle for it.
fn detect_plain(raw: &RawImage, t: &Thresholds) -> Detection {
    let Some(view) = View::new(raw) else { return Detection::default() };
    let noise = view.noise();
    let a = view.area;
    let (y0, y1) = (a.y + MARGIN, a.y + a.height - MARGIN);
    let (x0, x1) = (a.x + MARGIN, a.x + a.width - MARGIN);
    let black = raw.black.mean();
    let slack = black_slack(&raw.black, a, view.mean_range());
    let floor_raw: Vec<f32> = view.scale.iter().map(|s| t.floor / s).collect();
    let mut found: Vec<Defect> = Vec::new();
    let mut buf = Vec::with_capacity(8);
    for y in y0..y1 {
        for x in x0..x1 {
            let near = view.offsets(x, y);
            for s in 0..view.cpp {
                let v = view.raw_at(x, y, s);
                let (mut mx, mut mn) = (f32::MIN, f32::MAX);
                for &(dx, dy) in near.iter().take(MIN_NEIGHBOURS) {
                    let Some((nx, ny)) = view.step(x, y, dx, dy) else { continue };
                    let n = view.raw_at(nx, ny, s);
                    mx = mx.max(n);
                    mn = mn.min(n);
                }
                let fr = floor_raw.get(s).copied().unwrap_or(0.0);
                if quick_test(v, mx, mn, fr, black, &slack)
                    && let Some(d) = view.judge(x, y, s, t, &noise, &mut buf)
                {
                    found.push(d);
                }
            }
        }
    }
    if found.len() > t.max {
        return Detection { defects: Vec::new(), noise, overflow: true };
    }
    Detection { defects: found, noise, overflow: false }
}

/// Every sample of the inner area judged, with no quick test and no pre-filter: what `detect` is allowed to find. The oracle
/// for the claim that the stored-count tests of the fast and plain loops drop nothing `judge` takes.
fn detect_exhaustive(raw: &RawImage, t: &Thresholds) -> Detection {
    let Some(view) = View::new(raw) else { return Detection::default() };
    let noise = view.noise();
    let inner = view.inner_area();
    let mut found: Vec<Defect> = Vec::new();
    let mut buf = Vec::with_capacity(8);
    for y in inner.y..inner.y + inner.height {
        for x in inner.x..inner.x + inner.width {
            for s in 0..view.cpp {
                if let Some(d) = view.judge(x, y, s, t, &noise, &mut buf) {
                    found.push(d);
                }
            }
        }
    }
    if found.len() > t.max {
        return Detection { defects: Vec::new(), noise, overflow: true };
    }
    Detection { defects: found, noise, overflow: false }
}

/// Defects of every kind and size on a loose grid over `raw` (far enough apart for the context guard to leave them alone),
/// at sizes either side of the floor and of the learning and correcting thresholds; some come as a side-by-side pair. Deterministic.
fn sprinkle(raw: &mut RawImage, seed: u64) {
    let mut n = Noise(seed);
    let mut r = move || ((n.next() * 1e4).abs() as usize) ^ ((n.next() * 1e6).abs() as usize);
    let (w, h) = (raw.width, raw.height);
    for gy in (8..h.saturating_sub(8)).step_by(17) {
        for gx in (8..w.saturating_sub(8)).step_by(17) {
            let (x, y) = (gx + r() % 5, gy + r() % 5);
            if x + 1 >= w || y >= h {
                continue;
            }
            let here = get(raw, x, y, 0);
            // (the sizes within a few noise sigmas of the floor are the ones that decide on the margin of each test)
            let near_floor = here + 0.004 + 0.016 * (r() % 1000) as f32 / 1000.0;
            let v = match r() % 8 {
                0..=3 => near_floor,
                4 => here + 0.1,
                5 => 1.0,
                6 => 0.0,
                _ => here * 0.05,
            };
            set(raw, x, y, 0, v);
            if r() % 6 == 0 {
                set(raw, x + 1, y, 0, v);
            }
        }
    }
}

#[test]
fn the_fast_detect_loop_matches_the_per_sample_loop() {
    let layouts = [Cfa::bayer("RGGB"), Cfa::bayer("BGGR"), Cfa::bayer("GRBG"), Some(Cfa::xtrans())];
    let scenes: [(&str, fn(f32, f32) -> [f32; 3], f32); 4] = [
        ("sky", sky, 0.004),
        ("dark", |_, _| [0.01, 0.012, 0.015], 0.002),
        ("bright", |x, _| [0.6 + 0.0004 * x, 0.7, 0.55], 0.006),
        ("black", |_, _| [0.0, 0.0, 0.0], 0.0),
    ];
    // black levels: uniform; a 2 × 2 pattern whose phases differ by hundreds of counts; with row and column deltas
    let blacks = [
        BlackLevel::uniform(BLACK),
        BlackLevel {
            repeat_rows: 2,
            repeat_cols: 2,
            values: vec![BLACK - 300.0, BLACK + 120.0, BLACK + 200.0, BLACK - 90.0],
            delta_h: vec![],
            delta_v: vec![],
        },
        BlackLevel {
            repeat_rows: 1,
            repeat_cols: 1,
            values: vec![BLACK],
            delta_h: (0..80).map(|i| (i % 7) as f32 * 20.0 - 60.0).collect(),
            delta_v: (0..70).map(|i| (i % 5) as f32 * 30.0 - 60.0).collect(),
        },
    ];
    let mut compared = 0;
    for (li, cfa) in layouts.into_iter().flatten().enumerate() {
        for (name, scene, sigma) in scenes {
            for (bi, black) in blacks.iter().enumerate() {
                for (area_i, area) in [Rect::new(0, 0, 80, 70), Rect::new(7, 5, 61, 53)].into_iter().enumerate() {
                    let mut raw = mosaic(80, 70, Some(cfa.clone()), 1, sigma, scene);
                    raw.active_area = area;
                    raw.black = black.clone();
                    for round in 0..4u64 {
                        sprinkle(&mut raw, 11 + li as u64 * 7 + bi as u64 + round * 101);
                        for (tn, t) in [("LEARN", &Thresholds::LEARN), ("CORRECT", &Thresholds::CORRECT)] {
                            let want = detect_plain(&raw, t);
                            let got = detect(&raw, t);
                            assert_eq!(got, want, "layout {li}, scene {name}, black {bi}, area {area_i}, round {round}, {tn}");
                            compared += want.defects.len();
                        }
                    }
                }
            }
        }
    }
    // the comparison only means something if defects were found
    assert!(compared > 300, "only {compared} defects compared");
}

#[test]
fn detect_on_other_layouts_still_matches_the_per_sample_loop() {
    // float data and three samples a photosite take the general loop. A 9-wide Bayer mosaic still takes the fast loop (every
    // phase has a start inside the 3-wide window and the row reads stay in the buffer), so it checks the fast loop on a
    // minimal window; a 10-wide X-Trans mosaic leaves some phases with no photosite in the 4-wide window, which the loop
    // hands to the general closure (an empty range: the `_` arm).
    let mut f32_raw = mosaic(70, 60, Cfa::bayer("RGGB"), 1, 0.004, sky);
    f32_raw.data = match &f32_raw.data {
        RawData::U16(d) => RawData::F32(d.iter().map(|&v| f32::from(v)).collect()),
        other => other.clone(),
    };
    sprinkle(&mut f32_raw, 3);
    let mut rgb = mosaic(70, 60, None, 3, 0.004, sky);
    sprinkle(&mut rgb, 5);
    let mut narrow = mosaic(9, 60, Cfa::bayer("RGGB"), 1, 0.004, sky);
    sprinkle(&mut narrow, 9);
    let mut narrow_xtrans = mosaic(10, 60, Some(Cfa::xtrans()), 1, 0.004, sky);
    sprinkle(&mut narrow_xtrans, 11);
    for (name, raw) in [("f32", &f32_raw), ("three samples", &rgb), ("narrow", &narrow), ("narrow X-Trans", &narrow_xtrans)] {
        for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
            assert_eq!(detect(raw, t), detect_plain(raw, t), "{name}");
        }
    }
}

/// Black levels that differ across positions by about as much as the detection floor: where the stored-count tests of the
/// fast loop need their slack. Many small random photos, judged both ways.
#[test]
fn the_fast_detect_loop_matches_when_the_black_level_varies_with_position() {
    let mut n = Noise(99);
    let mut rnd = move |amp: f32| n.next() * amp;
    let mut compared = 0;
    for round in 0..400u64 {
        let cfa = if round % 5 == 4 { Cfa::xtrans() } else { Cfa::bayer(["RGGB", "BGGR", "GRBG", "GBRG"][(round % 4) as usize]).expect("bayer") };
        let level = 0.01 + 0.002 * (round % 40) as f32;
        let mut raw = mosaic(56, 56, Some(cfa), 1, 0.0015, |_, _| [level, level * 1.1, level * 0.9]);
        raw.black = BlackLevel {
            repeat_rows: 2,
            repeat_cols: 2,
            values: (0..4).map(|_| BLACK + rnd(60.0)).collect(),
            delta_h: (0..56).map(|_| rnd(60.0)).collect(),
            delta_v: (0..56).map(|_| rnd(60.0)).collect(),
        };
        sprinkle(&mut raw, round * 13 + 1);
        for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
            let want = detect_plain(&raw, t);
            assert_eq!(detect(&raw, t), want, "round {round}");
            // (and no test narrows what `judge` takes: every sample judged, no quick test, no pre-filter)
            assert_eq!(want, detect_exhaustive(&raw, t), "round {round}: the quick test dropped a defect judge takes");
            compared += want.defects.len();
        }
    }
    assert!(compared > 300, "only {compared} defects compared");
}

/// Rewrites `raw`'s samples so that each sits `black.at(..)` above what `mosaic` put at the uniform black level.
fn with_position_black(raw: &mut RawImage, black: BlackLevel) {
    let (w, cpp) = (raw.width, raw.cpp);
    if let RawData::U16(d) = &mut raw.data {
        for (i, v) in d.iter_mut().enumerate() {
            let (x, y) = ((i / cpp) % w, (i / cpp) / w);
            *v = (f32::from(*v) - BLACK + black.at(x, y, i % cpp, cpp)).round().clamp(0.0, 65535.0) as u16;
        }
    }
    raw.black = black;
}

/// A hot sample whose brightest same-colour neighbour is a diagonal one that sits on a higher black level (stored counts
/// higher, normalised value the same): the tighter stored-count test must keep it within the slack the black spread gives.
fn diagonal_black_scene(delta_h: Vec<f32>, delta_v: Vec<f32>, x: usize, y: usize, e: f32) -> RawImage {
    let mut raw = mosaic(80, 70, Cfa::bayer("RGGB"), 1, 0.0, |_, _| [0.002, 0.002, 0.002]);
    let black = BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![BLACK], delta_h, delta_v };
    with_position_black(&mut raw, black);
    // the candidate: e counts above its flat surroundings, on its own black
    let i = y * raw.width + x;
    if let RawData::U16(d) = &mut raw.data {
        d[i] += e as u16;
    }
    raw
}

#[test]
fn spread_slack_keeps_a_defect_whose_brightest_neighbour_is_on_a_higher_black() {
    // column x-2 and row y-2 are 100 counts higher: the diagonal (-2,-2) is 200 above its value, the orthogonal ones 100
    let (x, y) = (40usize, 30usize);
    let mut dh = vec![0.0f32; 80];
    let mut dv = vec![0.0f32; 70];
    dh[x - 2] = 100.0;
    dv[y - 2] = 100.0;
    let raw = diagonal_black_scene(dh, dv, x, y, 280.0);
    let t = Thresholds::LEARN;
    let want = detect_plain(&raw, &t);
    assert!(has(&want, x, y).is_some(), "the oracle must see the defect: {want:?}");
    assert_eq!(detect(&raw, &t), want);
}

/// F01: BlackLevel::at adds 0 past the end of delta_h / delta_v, but the black slack only looks at the stored entries.
#[test]
fn a_black_delta_shorter_than_the_image_is_not_a_slack_of_zero() {
    let (x, y) = (40usize, 30usize);
    // equal entries (a spread of 0 over what is stored), ending just before the candidate's own column / row
    let dh = vec![100.0f32; x - 1];
    let dv = vec![100.0f32; y - 1];
    let raw = diagonal_black_scene(dh, dv, x, y, 280.0);
    let t = Thresholds::LEARN;
    let want = detect_plain(&raw, &t);
    assert!(has(&want, x, y).is_some(), "the oracle must see the defect: {want:?}");
    assert_eq!(detect(&raw, &t), want);
}

/// A flat `level` counts above black everywhere (RGGB, no noise), on the position-dependent `black`, with the sample at
/// `(x, y)` replaced by `cand` counts above its own black.
fn black_scene(black: BlackLevel, level: u16, x: usize, y: usize, cand: u16) -> RawImage {
    let mut raw = mosaic(80, 70, Cfa::bayer("RGGB"), 1, 0.0, |_, _| [f32::from(level) / (WHITE - BLACK); 3]);
    with_position_black(&mut raw, black);
    let own = raw.black.at(x, y, 0, 1);
    let i = y * raw.width + x;
    if let RawData::U16(d) = &mut raw.data {
        d[i] = (own + f32::from(cand)).round().clamp(0.0, 65535.0) as u16;
    }
    raw
}

fn delta_black(dh: Vec<f32>, dv: Vec<f32>) -> BlackLevel {
    BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![BLACK], delta_h: dh, delta_v: dv }
}

/// `detect` (with the tighter pre-filter) and `detect_plain` (without it) agree on a scene, and the scene does hold `want`.
#[track_caller]
fn assert_prefilter_is_transparent(raw: &RawImage, t: &Thresholds, at: (usize, usize), want: Option<DefectKind>) {
    let plain = detect_plain(raw, t);
    assert_eq!(has(&plain, at.0, at.1), want, "the oracle must see what the scene holds: {plain:?}");
    assert_eq!(detect(raw, t), plain);
}

/// The first whole count of excess `judge` accepts over a flat dark field: `excess > floor` in normalised values, and the
/// noise term (1e-5 on a noiseless field) and `ratio * median` (0 at black) are far below the floor.
fn first_hot_count(floor: f32) -> u16 {
    (floor * (WHITE - BLACK)).floor() as u16 + 1
}

/// T03/T18: a hot sample exactly at, one count below and one count above the floor, on a flat dark field. `judge` takes
/// `excess > floor`; the pre-filter's `0.999 * floor` margin must keep everything `judge` takes, at either threshold set.
#[test]
fn a_hot_sample_at_the_floor_boundary_is_judged_as_the_unfiltered_loop_judges_it() {
    for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
        let first = first_hot_count(t.floor);
        for e in first - 2..=first + 2 {
            let mut raw = mosaic(40, 40, Cfa::bayer("RGGB"), 1, 0.0, |_, _| [0.0; 3]);
            let i = 20 * raw.width + 20;
            if let RawData::U16(d) = &mut raw.data {
                d[i] += e;
            }
            let want = (e >= first).then_some(DefectKind::Hot);
            assert_prefilter_is_transparent(&raw, t, (20, 20), want);
        }
    }
}

/// T04: a dead sample whose neighbours' median is just above `dead_min`, at depths from a deep dip to the shallowest
/// `judge` takes (`v < dead_ratio * median`) and past it: `lo - v` stays above `0.5 * dead_min` only because the median is
/// above it, so a bound of `0.9 * dead_min` or `dead_min` would drop the shallower dips `judge` takes.
#[test]
fn a_dead_sample_beside_neighbours_just_above_the_dead_minimum_is_judged_as_the_unfiltered_loop_judges_it() {
    let t = &Thresholds::LEARN;
    let level = (t.dead_min * (WHITE - BLACK)).ceil() as u16 + 6; // the neighbours' median, a few counts above dead_min
    let shallowest = (t.dead_ratio * f32::from(level)).ceil() as u16; // v < dead_ratio * median: counts of dip height at which it stops
    let mut found = 0;
    for dip in [0, 40, 100, 160, shallowest - 3, shallowest - 1, shallowest, shallowest + 1, shallowest + 40] {
        let raw = black_scene(BlackLevel::uniform(BLACK), level, 40, 30, dip);
        let plain = detect_plain(&raw, t);
        assert_eq!(detect(&raw, t), plain, "dip {dip}");
        found += usize::from(has(&plain, 40, 30) == Some(DefectKind::Dead));
    }
    // (the sweep must contain dips `judge` takes, or it compares nothing)
    assert!(found >= 5, "only {found} dead samples seen");
}

/// T04, the `- spread` term of the dead bound: the darkest neighbour sits on a lower black (stored counts lower, the
/// normalised value the same), which shrinks `lo - v` in stored counts by up to the spread.
#[test]
fn a_dead_sample_whose_darkest_neighbour_is_on_a_lower_black_is_kept() {
    let (x, y) = (40usize, 30usize);
    let mut dh = vec![0.0f32; 80];
    let mut dv = vec![0.0f32; 70];
    dh[x - 2] = -150.0;
    dv[y - 2] = -150.0;
    // (900 counts above black: each site is read against its own range, and a neighbour on a lower black has a larger one, so
    // the 800 counts that were just over `dead_min` of the mean range are just under it there)
    let raw = black_scene(delta_black(dh, dv), 900, x, y, 160);
    assert_prefilter_is_transparent(&raw, &Thresholds::LEARN, (x, y), Some(DefectKind::Dead));
}

/// T07: a `BlackLevel` with a non-finite entry, a `values` table shorter than its repeat pattern or empty, and a white level
/// at or under the black one (scale falls back to 1): the pre-filter must let through everything `detect_plain` takes.
#[test]
fn odd_black_and_white_levels_do_not_make_the_prefilter_drop_defects() {
    let nan_cols = {
        let mut dh = vec![0.0f32; 80];
        dh[10] = f32::NAN;
        dh
    };
    let inf_rows = {
        let mut dv = vec![0.0f32; 70];
        dv[12] = f32::INFINITY;
        dv
    };
    let blacks = [
        (
            "nan in values",
            BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![BLACK, f32::NAN, BLACK, BLACK], delta_h: vec![], delta_v: vec![] },
        ),
        ("nan in delta_h", delta_black(nan_cols, vec![])),
        ("inf in delta_v", delta_black(vec![], inf_rows)),
        (
            "values shorter than the repeat",
            BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![BLACK, BLACK + 80.0], delta_h: vec![], delta_v: vec![] },
        ),
        ("empty values", BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![], delta_h: vec![30.0; 20], delta_v: vec![] }),
    ];
    for (name, black) in blacks {
        let mut raw = mosaic(80, 70, Cfa::bayer("RGGB"), 1, 0.002, sky);
        raw.black = black;
        for round in 0..3 {
            sprinkle(&mut raw, 41 + round);
            for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
                assert_eq!(detect(&raw, t), detect_plain(&raw, t), "{name}, round {round}");
            }
        }
    }
    for white in [BLACK, BLACK - 100.0, 0.0] {
        let mut raw = mosaic(80, 70, Cfa::bayer("RGGB"), 1, 0.002, sky);
        raw.white = vec![white];
        sprinkle(&mut raw, 77);
        for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
            assert_eq!(detect(&raw, t), detect_plain(&raw, t), "white {white}");
        }
    }
}

/// F01/T07: the black slack's spread over exactly the entries `BlackLevel::at` can read for an area, a missing one counting as 0.
#[test]
fn black_slack_spread_covers_what_the_black_level_can_read_in_the_area() {
    let area = Rect::new(0, 0, 10, 8);
    let spread = |b: &BlackLevel| black_slack(b, area, RANGE).spread;
    let with = |values: Vec<f32>, dh: Vec<f32>, dv: Vec<f32>| BlackLevel { repeat_rows: 2, repeat_cols: 2, values, delta_h: dh, delta_v: dv };
    // nothing varies
    assert_eq!(spread(&BlackLevel::uniform(BLACK)), 0.0);
    assert_eq!(spread(&with(vec![], vec![], vec![])), 0.0);
    // the repeat pattern, the column and the row deltas add
    assert_eq!(spread(&with(vec![10.0, 25.0, 12.0, 20.0], vec![], vec![])), 15.0);
    assert_eq!(spread(&with(vec![], vec![0.0, 5.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], vec![])), 5.0);
    assert_eq!(spread(&with(vec![10.0, 25.0], vec![-4.0; 10], vec![1.0, 3.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0])), 15.0 + 0.0 + 2.0);
    // a table shorter than the area: the positions past its end read 0, so a table of equal non-zero entries is a spread
    assert_eq!(spread(&with(vec![10.0], vec![100.0; 9], vec![])), 100.0);
    assert_eq!(spread(&with(vec![10.0], vec![], vec![-30.0; 7])), 30.0);
    assert_eq!(spread(&with(vec![10.0], vec![-7.0; 3], vec![])), 7.0);
    // ... and one of exactly the area's length does not
    assert_eq!(spread(&with(vec![10.0], vec![100.0; 10], vec![100.0; 8])), 0.0);
    // entries past the area are never read
    let mut long = vec![0.0f32; 10];
    long.extend([1000.0, -1000.0]);
    assert_eq!(spread(&with(vec![10.0], long.clone(), long)), 0.0);
    // a non-finite entry anywhere (read or not) is an infinite spread: min/max would otherwise swallow it
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut long = vec![0.0f32; 12];
        long[11] = bad;
        assert_eq!(spread(&with(vec![10.0, bad], vec![], vec![])), f32::INFINITY, "{bad} in values");
        assert_eq!(spread(&with(vec![10.0], vec![0.0, bad], vec![])), f32::INFINITY, "{bad} in delta_h");
        assert_eq!(spread(&with(vec![10.0], vec![], vec![bad])), f32::INFINITY, "{bad} in delta_v");
        assert_eq!(spread(&with(vec![10.0], long, vec![])), f32::INFINITY, "{bad} past the area");
    }
    // finite entries whose spread overflows
    assert_eq!(spread(&with(vec![f32::MAX, -f32::MAX], vec![], vec![])), f32::INFINITY);
}

// ---- F07 / F27: the boundaries of the custom logic, one by one -------------------------------------------------------------

/// `white − black` of the exact-arithmetic scenes below: a power of two, so `scale = 2⁻¹⁴` and a count converts to a
/// normalised value without rounding, and a threshold such as `ratio × median` is hit exactly (one count either side).
pub(crate) const RANGE: f32 = 16384.0;

/// A noiseless `w × h` field `level` counts above black, white at `BLACK + RANGE`.
pub(crate) fn flat(w: usize, h: usize, cfa: Option<Cfa>, level: u16) -> RawImage {
    let mut raw = mosaic(w, h, cfa, 1, 0.0, |_, _| [0.0; 3]);
    raw.white = vec![BLACK + RANGE];
    if let RawData::U16(d) = &mut raw.data {
        d.fill(BLACK as u16 + level);
    }
    raw
}

/// Sets sample `(x, y)` to `counts` above black.
pub(crate) fn put(raw: &mut RawImage, x: usize, y: usize, counts: u16) {
    let i = y * raw.width + x;
    if let RawData::U16(d) = &mut raw.data {
        d[i] = BLACK as u16 + counts;
    }
}

fn counts_at(raw: &RawImage, x: usize, y: usize) -> f32 {
    raw.data.get(y * raw.width + x) - BLACK
}

/// What `detect` says about `(24, 20)` of a flat field with that sample set to `counts`, and that the plain loop and the
/// every-sample oracle say the same.
#[track_caller]
fn kind_of_candidate(level: u16, counts: u16, t: &Thresholds) -> Option<DefectKind> {
    let mut raw = flat(48, 40, Cfa::bayer("RGGB"), level);
    put(&mut raw, 24, 20, counts);
    let d = detect(&raw, t);
    assert_eq!(d, detect_plain(&raw, t));
    assert_eq!(d, detect_exhaustive(&raw, t));
    assert!(d.defects.len() <= 1, "{d:?}");
    has(&d, 24, 20)
}

/// Mutant 6 (View::new `<=` → `<`): the smallest area is 8 × 8, in the frame or as an area inside a larger one.
#[test]
fn the_smallest_area_the_checks_take_is_eight_by_eight() {
    let bayer = || Cfa::bayer("RGGB");
    let size = |w: usize, h: usize| flat(w, h, bayer(), 100);
    assert!(View::new(&size(7, 7)).is_none(), "7 x 7 has no inner pixel");
    assert!(View::new(&size(8, 8)).is_some());
    assert!(View::new(&size(7, 40)).is_none());
    assert!(View::new(&size(40, 7)).is_none());
    assert!(View::new(&size(8, 40)).is_some());
    assert!(View::new(&size(40, 8)).is_some());
    let mut inside = size(30, 30);
    inside.active_area = Rect::new(5, 6, 7, 7);
    assert!(View::new(&inside).is_none());
    inside.active_area = Rect::new(5, 6, 8, 8);
    assert!(View::new(&inside).is_some());
    // the same for what is built on it: a 7 x 7 mosaic yields the empty detection, an 8 x 8 one reports its noise (floor)
    let mut small = size(7, 7);
    put(&mut small, 3, 3, 12000);
    assert_eq!(detect(&small, &Thresholds::LEARN), Detection::default());
    assert!(grow(&small, &[Fix { x: 3, y: 3, s: 0 }]).fixes.is_empty());
    assert_eq!(correct(&mut small, &[Fix { x: 3, y: 3, s: 0 }]), 0);
    assert_eq!(counts_at(&small, 3, 3), 12000.0, "a mosaic too small to judge is left alone");
    // 8 x 8: the inner area is 2 x 2, and a hot sample in it is found
    let mut eight = size(8, 8);
    put(&mut eight, 3, 3, 12000);
    let d = detect(&eight, &Thresholds::LEARN);
    assert!(d.noise.iter().all(|n| *n > 0.0));
    assert_eq!(has(&d, 3, 3), Some(DefectKind::Hot), "{d:?}");
    assert_eq!(correct(&mut eight, &[Fix { x: 3, y: 3, s: 0 }]), 1);
    assert_eq!(counts_at(&eight, 3, 3), 100.0);
}

/// Mutant 7 (View::inner `>= MARGIN` → `>`), and the upper edge: `inner` is exactly the area inset by MARGIN on every side,
/// whatever the area's origin, and `inner_area` says the same.
#[test]
fn inner_is_the_area_inset_by_the_margin_on_every_side() {
    let mut raw = flat(40, 36, Cfa::bayer("RGGB"), 100);
    raw.active_area = Rect::new(5, 4, 30, 26);
    let view = View::new(&raw).expect("view");
    let inner = view.inner_area();
    assert_eq!(inner, Rect::new(5 + MARGIN, 4 + MARGIN, 30 - 2 * MARGIN, 26 - 2 * MARGIN));
    for y in 0..40 {
        for x in 0..44 {
            let within = x >= inner.x && x < inner.x + inner.width && y >= inner.y && y < inner.y + inner.height;
            assert_eq!(view.inner(x, y), within, "({x}, {y})");
        }
    }
    let mid = 4 + 13;
    assert!(!view.inner(5 + MARGIN - 1, mid) && view.inner(5 + MARGIN, mid));
    assert!(view.inner(5 + 30 - MARGIN - 1, mid) && !view.inner(5 + 30 - MARGIN, mid));
    let col = 5 + 15;
    assert!(!view.inner(col, 4 + MARGIN - 1) && view.inner(col, 4 + MARGIN));
    assert!(view.inner(col, 4 + 26 - MARGIN - 1) && !view.inner(col, 4 + 26 - MARGIN));
    assert!(!view.inner(0, 0) && !view.inner(usize::MAX, usize::MAX));
}

/// The correction reaches exactly the inner area: a fix on its first and last row and column is rewritten, the position
/// one pixel outside is not (an area with an origin, so a wrong anchor shows).
#[test]
fn correct_rewrites_the_innermost_positions_and_leaves_the_margin() {
    let (ax, ay, aw, ah) = (7usize, 5usize, 44usize, 38usize);
    let mut raw = flat(64, 52, Cfa::bayer("RGGB"), 1000);
    raw.active_area = Rect::new(ax, ay, aw, ah);
    let (x0, x1, y0, y1) = (ax + MARGIN, ax + aw - MARGIN - 1, ay + MARGIN, ay + ah - MARGIN - 1);
    // (a position on each edge of the inner area, and the sample one pixel out of it: left, right, up, down)
    let inside = [(x0, 20), (x1, 20), (24, y0), (24, y1)];
    let outside = [(x0 - 1, 20), (x1 + 1, 20), (24, y0 - 1), (24, y1 + 1)];
    for &(x, y) in inside.iter().chain(&outside) {
        put(&mut raw, x, y, 9000);
    }
    let fixes: Vec<Fix> = inside.iter().chain(&outside).map(|&(x, y)| Fix { x: x as u32, y: y as u32, s: 0 }).collect();
    assert_eq!(correct(&mut raw, &fixes), inside.len());
    for &(x, y) in &inside {
        assert_eq!(counts_at(&raw, x, y), 1000.0, "({x}, {y}) is reached");
    }
    for &(x, y) in &outside {
        assert_eq!(counts_at(&raw, x, y), 9000.0, "({x}, {y}) is in the margin");
    }
}

/// Mutant 8 (the `ratio × median` term dropped from `need`): a hot sample whose excess is above the floor and the noise but
/// not above `ratio` of its neighbours' median is not a defect. `ratio = 0.25`, median 0.5, so the line is exactly 2048
/// counts, and the comparison is strict.
#[test]
fn the_ratio_of_the_median_is_the_binding_term_on_a_bright_field() {
    let t = Thresholds::LEARN;
    assert_eq!(t.ratio, 0.25, "the counts below assume it");
    let level = 8192;
    for e in [100u16, 1200, 2000, 2047, 2048] {
        assert_eq!(kind_of_candidate(level, level + e, &t), None, "{e} counts over the median: not above ratio × median");
    }
    for e in [2049u16, 2100, 4000, 7000] {
        assert_eq!(kind_of_candidate(level, level + e, &t), Some(DefectKind::Hot), "{e} counts over the median");
    }
    // the same excess on a dark field (median 0.0625: ratio × median = 256 counts, over the floor of 131 counts)
    assert_eq!(kind_of_candidate(1024, 1024 + 400, &t), Some(DefectKind::Hot));
    assert_eq!(kind_of_candidate(1024, 1024 + 200, &t), None);
}

/// Mutant 9 (CLIP 0.97 → 0.5, `hi < 0.6` → `hi < 0.95`): what makes a sample *stuck* rather than hot, at the clip level and
/// at the neighbours' limit.
#[test]
fn stuck_is_a_clipped_sample_whose_neighbours_are_well_below() {
    let t = Thresholds::LEARN;
    // 0.97 × 16384 = 15892.48: 15892 is under the clip level, 15893 at it
    assert_eq!(kind_of_candidate(1000, 15892, &t), Some(DefectKind::Hot));
    assert_eq!(kind_of_candidate(1000, 15893, &t), Some(DefectKind::Stuck));
    assert_eq!(kind_of_candidate(1000, 16384, &t), Some(DefectKind::Stuck));
    // and a sample at 0.5 is hot even among very dark neighbours
    assert_eq!(kind_of_candidate(100, 8192, &t), Some(DefectKind::Hot));
    // 0.6 × 16384 = 9830.4: neighbours at 9830 leave a clipped sample stuck, at 9831 it is a hot one
    assert_eq!(kind_of_candidate(9830, 16384, &t), Some(DefectKind::Stuck));
    assert_eq!(kind_of_candidate(9831, 16384, &t), Some(DefectKind::Hot));
}

/// The dead test: `v < dead_ratio × median` and `lo − v > max(k σ, 0.5 × median)`, both strict, one then the other binding.
#[test]
fn a_dead_sample_needs_both_the_ratio_and_half_the_median() {
    let level = 8192u16; // median 0.5
    // dead_ratio 0.25: v < 0.125 = 2048 counts binds (lo − v > 0.25 holds for any v under 4096)
    let strict_ratio = Thresholds { dead_ratio: 0.25, ..Thresholds::LEARN };
    for (v, want) in [(0u16, true), (2000, true), (2047, true), (2048, false), (2049, false), (3000, false)] {
        assert_eq!(kind_of_candidate(level, v, &strict_ratio) == Some(DefectKind::Dead), want, "dead_ratio 0.25: sample at {v} counts");
    }
    // dead_ratio 0.75 lets any v under 6144 pass it, so `lo − v > 0.5 × median` (v < 4096 counts) binds
    let loose_ratio = Thresholds { dead_ratio: 0.75, ..Thresholds::LEARN };
    for (v, want) in
        [(0u16, true), (3000, true), (4000, true), (4095, true), (4096, false), (4097, false), (4500, false), (5000, false), (6000, false)]
    {
        assert_eq!(kind_of_candidate(level, v, &loose_ratio) == Some(DefectKind::Dead), want, "dead_ratio 0.75: sample at {v} counts");
    }
    // the median has to be lit: at 0.05 × 16384 = 819.2 counts and below no sample is dead
    assert_eq!(kind_of_candidate(819, 0, &Thresholds::LEARN), None);
    assert_eq!(kind_of_candidate(820, 0, &Thresholds::LEARN), Some(DefectKind::Dead));
}

/// A field with a planted noise sigma per colour, so the measurement of each colour can be told from a substitute.
fn coloured_noise(w: usize, h: usize, cfa: &Cfa, sigmas: [f32; 3], level: f32) -> RawImage {
    let mut raw = mosaic(w, h, Some(cfa.clone()), 1, 0.0, |_, _| [0.0; 3]);
    let mut n = Noise(3);
    if let RawData::U16(d) = &mut raw.data {
        for y in 0..h {
            for x in 0..w {
                let c = cfa.color_at(x, y) as usize;
                let v = (level + sigmas[c] * n.next()).clamp(0.0, 1.0);
                d[y * w + x] = (BLACK + v * (WHITE - BLACK)).round() as u16;
            }
        }
    }
    raw
}

/// Mutant 10 (`/ SQRT_2` dropped from the sigma) and F13 (a row stride sharing a factor with the pattern leaves a colour
/// unmeasured): the noise of each colour of a field with three different planted sigmas is found within 25 %, at heights
/// whose row stride (`height / 120`) is even (2, 4, 30, 38, 50: the old code saw one row parity only) and odd.
#[test]
fn every_colour_is_measured_whatever_the_image_height() {
    let planted = [0.004f32, 0.012, 0.03];
    let mut checked = 0;
    for name in ["RGGB", "BGGR", "GRBG", "GBRG"] {
        let cfa = Cfa::bayer(name).expect("layout");
        for h in [240usize, 359, 360, 480, 3712, 4608, 6000] {
            let raw = coloured_noise(40, h, &cfa, planted, 0.3);
            let noise = View::new(&raw).expect("view").noise();
            for c in 0..3 {
                let ratio = noise[c] / planted[c];
                assert!(
                    (0.8..1.25).contains(&ratio),
                    "{name}, height {h} (row stride {}): colour {c} measured {} for a planted {}",
                    h / 120,
                    noise[c],
                    planted[c]
                );
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 28);
}

/// F13 on X-Trans (period 6): a row stride of 6 (height 720) visits one row phase only; the strides coprime to 6 see all.
#[test]
fn every_colour_of_an_xtrans_field_is_measured_whatever_the_image_height() {
    let planted = [0.004f32, 0.012, 0.03];
    let cfa = Cfa::xtrans();
    for h in [360usize, 480, 720, 1440, 2160] {
        let raw = coloured_noise(72, h, &cfa, planted, 0.3);
        let noise = View::new(&raw).expect("view").noise();
        for c in 0..3 {
            let ratio = noise[c] / planted[c];
            assert!((0.75..1.3).contains(&ratio), "X-Trans height {h}: colour {c} measured {} for a planted {}", noise[c], planted[c]);
        }
    }
}

/// A colour that is noisier alone (a red-only noise level) is found as such: the other two do not inherit it, and it does not
/// inherit theirs.
#[test]
fn a_red_only_noise_level_is_found_in_red_only() {
    let cfa = Cfa::bayer("RGGB").expect("RGGB");
    for h in [240usize, 480, 3712] {
        let raw = coloured_noise(40, h, &cfa, [0.03, 0.004, 0.004], 0.3);
        let noise = View::new(&raw).expect("view").noise();
        assert!(noise[0] > 0.02 && noise[0] < 0.04, "height {h}: red {}", noise[0]);
        assert!(noise[1] < 0.006 && noise[2] < 0.006, "height {h}: {noise:?}");
    }
}

/// The stride search: coprime to the period, never below the request, and the request itself for a period of 1.
#[test]
fn coprime_strides_share_no_factor_with_the_period() {
    assert_eq!(coprime_stride(1, 1), 1);
    assert_eq!(coprime_stride(0, 1), 1);
    assert_eq!(coprime_stride(5, 1), 5);
    assert_eq!(coprime_stride(2, 2), 3);
    assert_eq!(coprime_stride(3, 2), 3);
    assert_eq!(coprime_stride(4, 2), 5);
    assert_eq!(coprime_stride(2, 6), 5);
    assert_eq!(coprime_stride(3, 6), 5);
    assert_eq!(coprime_stride(6, 6), 7);
    assert_eq!(coprime_stride(30, 6), 31);
    assert_eq!(coprime_stride(38, 2), 39);
    assert_eq!(coprime_stride(7, 0), 7, "a degenerate period behaves as 1");
}

/// Detection.overflow and `max` at max − 1 / max / max + 1 (F27): exactly `max` defects are kept; one more empties the list.
#[test]
fn overflow_is_strictly_more_than_max() {
    let mut raw = mosaic(200, 150, Cfa::bayer("RGGB"), 1, 0.002, sky);
    let spots = [(30usize, 30usize), (80, 40), (130, 35), (40, 90), (100, 100), (150, 90), (60, 60), (170, 120)];
    for &(x, y) in &spots {
        let v = get(&raw, x, y, 0) + 0.3;
        set(&mut raw, x, y, 0, v);
    }
    let base = detect(&raw, &Thresholds::CORRECT);
    let n = base.defects.len();
    assert_eq!(n, spots.len(), "{base:?}");
    assert!(!base.overflow);
    let with_max = |max: usize| Thresholds { max, ..Thresholds::CORRECT };
    let at = detect(&raw, &with_max(n));
    assert!(!at.overflow);
    assert_eq!(at.defects, base.defects, "exactly max defects are kept");
    assert!(!detect(&raw, &with_max(n + 1)).overflow);
    let over = detect(&raw, &with_max(n - 1));
    assert!(over.overflow, "one more than max");
    assert!(over.defects.is_empty());
    assert_eq!(over.noise, base.noise, "the noise is still reported");
    assert!(detect(&raw, &with_max(0)).overflow);
    // refine applies the same bound to what it keeps (an empty list, no flag)
    let loose = detect(&raw, &Thresholds::LEARN);
    assert!(loose.defects.len() >= n);
    assert_eq!(refine(&raw, &loose, &with_max(n)), base.defects);
    assert!(refine(&raw, &loose, &with_max(n - 1)).is_empty());
    assert_eq!(refine(&raw, &loose, &with_max(n + 1)), base.defects);
    // the named profiles keep their documented limits
    assert_eq!((Thresholds::CORRECT.max, Thresholds::LEARN.max), (20_000, 50_000));
}

/// Mutant 11 (grow `0..2` → `0..1`): a cluster follows two steps out from a seed and no further.
#[test]
fn grow_follows_two_steps_out_and_no_further() {
    let mut raw = mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, sky);
    for x in 40..44 {
        set(&mut raw, x, 30, 0, 0.8);
    }
    let seed = [Fix { x: 40, y: 30, s: 0 }];
    let grown = grow(&raw, &seed);
    assert_eq!(grown.fixes, vec![Fix { x: 41, y: 30, s: 0 }, Fix { x: 42, y: 30, s: 0 }], "{grown:?}");
    assert!(!grown.truncated);
}

/// F42: grow stops at `4 × seeds + 64` found, says so, and does not stop at exactly that many.
#[test]
fn grow_says_when_its_size_cap_cut_the_growth_short() {
    assert_eq!((grow_cap(0), grow_cap(1), grow_cap(16)), (64, 68, 128));
    assert_eq!(grow_cap(usize::MAX), usize::MAX, "no wrap");
    // a seed with all 8 neighbours hot finds 8 of them in the first step; 16 seeds find 128 = 4 × 16 + 64: at the cap, not over it
    let scene = |seeds: usize| {
        let mut raw = mosaic(100, 60, Cfa::bayer("RGGB"), 1, 0.003, sky);
        let mut seeds_at = Vec::new();
        for k in 0..seeds {
            let (cx, cy) = (12 + 9 * (k % 9), 12 + 9 * (k / 9));
            for dy in 0..3 {
                for dx in 0..3 {
                    set(&mut raw, cx - 1 + dx, cy - 1 + dy, 0, 0.8);
                }
            }
            seeds_at.push(Fix { x: cx as u32, y: cy as u32, s: 0 });
        }
        (raw, seeds_at)
    };
    let (raw, seeds) = scene(16);
    let at_cap = grow(&raw, &seeds);
    assert_eq!(at_cap.fixes.len(), 128, "{} found", at_cap.fixes.len());
    assert!(!at_cap.truncated, "exactly at the cap is not over it");
    let (raw, seeds) = scene(17);
    let over = grow(&raw, &seeds);
    assert_eq!(over.fixes.len(), 136);
    assert!(over.truncated, "136 > 4 × 17 + 64 = 132 with the step left to take");
    // fewer: nowhere near
    let (raw, seeds) = scene(2);
    assert!(!grow(&raw, &seeds).truncated);
    // no seeds, nothing grown, nothing cut
    assert_eq!(grow(&mosaic(100, 80, Cfa::bayer("RGGB"), 1, 0.003, sky), &[]), Grown::default());
}

// ---- correct() ---------------------------------------------------------------------------------------------------------------

/// The 8 same-colour neighbours of the red photosite `(30, 30)` of an RGGB mosaic, set to 1000, 2000, … 8000 counts (nearest first)
/// on a flat field, and the sample itself to 15000.
fn ladder() -> (RawImage, Vec<(usize, usize)>) {
    let mut raw = flat(64, 60, Cfa::bayer("RGGB"), 100);
    let offs = same_colour_offsets(raw.cfa.as_ref().expect("cfa"), 0, 0);
    assert_eq!(offs.len(), 8);
    let at: Vec<(usize, usize)> = offs.iter().map(|&(dx, dy)| ((30 + dx) as usize, (30 + dy) as usize)).collect();
    for (k, &(x, y)) in at.iter().enumerate() {
        put(&mut raw, x, y, 1000 * (k as u16 + 1));
    }
    put(&mut raw, 30, 30, 15000);
    (raw, at)
}

fn target() -> Fix {
    Fix { x: 30, y: 30, s: 0 }
}

fn fix_of(&(x, y): &(usize, usize)) -> Fix {
    Fix { x: x as u32, y: y as u32, s: 0 }
}

/// An odd count of usable neighbours takes the middle one; an even count the mean of the middle pair (F20: the repair
/// convention, which the detector's upper-middle never contradicts).
#[test]
fn the_replacement_is_the_median_of_the_neighbours_that_are_not_fixes() {
    let (raw, at) = ladder();
    // 8 usable: 1000..8000 -> mean of 4000 and 5000
    let mut r = raw.clone();
    assert_eq!(correct(&mut r, &[target()]), 1);
    assert_eq!(counts_at(&r, 30, 30), 4500.0);
    // one neighbour (8000) is a fix too: 7 usable 1000..7000 -> 4000
    let mut r = raw.clone();
    assert_eq!(correct(&mut r, &[target(), fix_of(&at[7])]), 2);
    assert_eq!(counts_at(&r, 30, 30), 4000.0);
    // two (7000, 8000): 6 usable 1000..6000 -> 3500
    let mut r = raw.clone();
    let two: Vec<Fix> = [target()].into_iter().chain(at[6..].iter().map(fix_of)).collect();
    correct(&mut r, &two);
    assert_eq!(counts_at(&r, 30, 30), 3500.0);
    // the other end: 1000 and 2000 are fixes: 3000..8000 -> mean of 5000 and 6000
    let mut r = raw.clone();
    let low: Vec<Fix> = [target()].into_iter().chain(at[..2].iter().map(fix_of)).collect();
    correct(&mut r, &low);
    assert_eq!(counts_at(&r, 30, 30), 5500.0);
    // the repair lies between the neighbours' extremes, whichever neighbours are fixes: what `judge` measures against `hi`
    // and `lo`, so a repaired sample is never a defect by the detector's own measure
    for drop in 0..=6 {
        let mut r = raw.clone();
        let some: Vec<Fix> = [target()].into_iter().chain(at[..drop].iter().map(fix_of)).collect();
        correct(&mut r, &some);
        let v = counts_at(&r, 30, 30);
        assert!((1000.0 * (drop as f32 + 1.0)..=8000.0).contains(&v), "{drop} fixed neighbours: {v}");
    }
}

#[test]
fn a_sample_with_no_usable_neighbour_is_left_and_not_counted() {
    let (raw, at) = ladder();
    let mut r = raw.clone();
    let all: Vec<Fix> = [target()].into_iter().chain(at.iter().map(fix_of)).collect();
    // the 8 neighbours are rewritten from their own surroundings; the sample, whose 8 neighbours are all fixes, is not
    assert_eq!(correct(&mut r, &all), 8);
    assert_eq!(counts_at(&r, 30, 30), 15000.0);
}

/// A sample listed twice is rewritten once, and counted once (F58).
#[test]
fn a_duplicate_fix_is_written_and_counted_once() {
    let (raw, _) = ladder();
    let mut r = raw.clone();
    assert_eq!(correct(&mut r, &[target(), target(), target()]), 1);
    assert_eq!(counts_at(&r, 30, 30), 4500.0);
    // a replacement equal to the old value is still a rewrite: the count is of samples written
    let mut same = flat(64, 60, Cfa::bayer("RGGB"), 100);
    assert_eq!(correct(&mut same, &[target()]), 1);
    assert_eq!(counts_at(&same, 30, 30), 100.0);
}

/// Float data takes the replacement as it is (no rounding to a count, no clamp), the integer branch rounds.
#[test]
fn float_data_is_replaced_without_rounding() {
    let (raw, _) = ladder();
    let mut f = raw.clone();
    if let RawData::U16(d) = &raw.data {
        f.data = RawData::F32(d.iter().map(|&v| f32::from(v) + 0.25).collect());
    }
    assert_eq!(correct(&mut f, &[target()]), 1);
    let v = f.data.get(30 * 64 + 30) - BLACK;
    assert!((v - 4500.25).abs() < 1e-3, "{v}");
    // integer data: the mean of 4000 and 5001 is 4500.5, which rounds to 4501
    let mut r = raw.clone();
    let offs = same_colour_offsets(raw.cfa.as_ref().expect("cfa"), 0, 0);
    let (dx, dy) = offs[4];
    put(&mut r, (30 + dx) as usize, (30 + dy) as usize, 5001);
    correct(&mut r, &[target()]);
    assert_eq!(counts_at(&r, 30, 30), 4501.0);
}

/// A black level that varies by position, and by active-area origin: the replacement is the neighbours' median, each read
/// against its own site's black and range, put back on the sample's own site (`SiteNorm`).
#[test]
fn the_replacement_follows_the_black_level_of_its_own_position() {
    let (ax, ay, aw, ah) = (7usize, 5usize, 50usize, 44usize);
    // (the same normalised light everywhere, so the expected value is exact whatever the site's range)
    let light = 3000.0f32 / RANGE;
    let black = BlackLevel {
        repeat_rows: 1,
        repeat_cols: 1,
        values: vec![BLACK],
        delta_h: (0..aw).map(|i| ((i * 3) % 40) as f32).collect(),
        delta_v: (0..ah).map(|j| ((j * 5) % 35) as f32).collect(),
    };
    let build = |float: bool| {
        let mut raw = flat(64, 56, Cfa::bayer("RGGB"), 0);
        raw.active_area = Rect::new(ax, ay, aw, ah);
        raw.black = black.clone();
        let stored: Vec<f32> = (0..64usize * 56)
            .map(|i| {
                let b = black.at((i % 64).saturating_sub(ax), (i / 64).saturating_sub(ay), 0, 1);
                b + light * (raw.white[0] - b)
            })
            .collect();
        raw.data = if float { RawData::F32(stored) } else { RawData::U16(stored.iter().map(|v| v.round() as u16).collect()) };
        raw
    };
    for (x, y) in [(30usize, 25usize), (ax + MARGIN, ay + MARGIN), (ax + aw - MARGIN - 1, ay + ah - MARGIN - 1)] {
        for float in [false, true] {
            let mut raw = build(float);
            let b = black.at(x - ax, y - ay, 0, 1);
            let want = b + light * (raw.white[0] - b);
            let i = y * 64 + x;
            // the sample is hot: far above its own black + level
            match &mut raw.data {
                RawData::U16(d) => d[i] += 9000,
                RawData::F32(d) => d[i] += 9000.0,
            }
            assert_eq!(correct(&mut raw, &[Fix { x: x as u32, y: y as u32, s: 0 }]), 1);
            let got = raw.data.get(i);
            assert!(
                (got - want).abs() <= 1.01,
                "({x}, {y}) float {float}: {got} vs {want} (a black level taken from the wrong position is off by tens)"
            );
        }
    }
}

// ---- sample_fingerprint -----------------------------------------------------------------------------------------------------

/// The fingerprint before it checked anything, for comparison on every area inside the frame (the stored sensor maps
/// hold values of it).
fn legacy_fingerprint(raw: &RawImage) -> u64 {
    let a = raw.active_area;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for k in 0..64usize {
        let x = a.x + (a.width.saturating_sub(1)) * ((k * 37) % 64) / 63;
        let y = a.y + (a.height.saturating_sub(1)) * k / 63;
        let i = (y * raw.width + x) * raw.cpp;
        let v = match &raw.data {
            RawData::U16(v) => v.get(i).map_or(0, |&v| u64::from(v)),
            RawData::F32(v) => v.get(i).map_or(0, |v| u64::from(v.to_bits())),
        };
        h = (h ^ v).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Every sample gets its own pseudo-random value, so any two different positions read different numbers.
fn scrambled(w: usize, h: usize, cpp: usize) -> RawImage {
    let mut raw = mosaic(w, h, None, cpp, 0.0, |_, _| [0.0; 3]);
    if let RawData::U16(d) = &mut raw.data {
        for (i, v) in d.iter_mut().enumerate() {
            *v = (i.wrapping_mul(2_654_435_761) >> 7) as u16;
        }
    }
    raw
}

#[test]
fn the_fingerprint_tells_areas_and_data_apart_and_is_stable() {
    let mut raw = scrambled(200, 150, 1);
    let whole = sample_fingerprint(&raw);
    assert_eq!(whole, sample_fingerprint(&raw), "stable");
    assert_eq!(whole, sample_fingerprint(&raw.clone()), "a copy is the same photo");
    raw.active_area = Rect::new(10, 12, 120, 100);
    let inner = sample_fingerprint(&raw);
    assert_ne!(whole, inner, "another active area reads other samples");
    raw.active_area = Rect::new(11, 12, 120, 100);
    assert_ne!(inner, sample_fingerprint(&raw), "one column over");
    // other data, same area
    let mut other = scrambled(200, 150, 1);
    if let RawData::U16(d) = &mut other.data {
        for v in d.iter_mut() {
            *v = v.wrapping_add(1);
        }
    }
    assert_ne!(whole, sample_fingerprint(&other));
    // float data and three samples a pixel are read too
    let rgb = scrambled(60, 40, 3);
    assert_eq!(sample_fingerprint(&rgb), sample_fingerprint(&rgb.clone()));
    let mut f = scrambled(60, 40, 1);
    f.data = RawData::F32((0..60 * 40).map(|i| i as f32 * 0.37).collect());
    assert_ne!(sample_fingerprint(&f), sample_fingerprint(&scrambled(60, 40, 1)));
}

/// The stored fingerprints stay valid: for every active area inside the frame the checked version equals the old one.
#[test]
fn the_fingerprint_of_an_area_inside_the_frame_is_what_it_always_was() {
    let mut checked = 0;
    for (w, h, cpp) in [(200usize, 150usize, 1usize), (61, 47, 3), (9, 9, 1)] {
        let mut raw = scrambled(w, h, cpp);
        for (x, y, aw, ah) in [(0, 0, w, h), (3, 5, w - 7, h - 9), (w / 2, h / 2, w - w / 2, h - h / 2), (0, 0, 1, 1), (0, 0, 0, 0), (2, 2, 0, 5)] {
            raw.active_area = Rect::new(x, y, aw, ah);
            assert_eq!(sample_fingerprint(&raw), legacy_fingerprint(&raw), "{w} x {h} x {cpp}, area {:?}", raw.active_area);
            checked += 1;
        }
    }
    assert_eq!(checked, 18);
}

/// A hostile active area can neither wrap nor panic, and reads nothing it should not: positions out of the frame count as 0.
#[test]
fn a_hostile_active_area_gives_a_fingerprint_not_a_panic() {
    let zeros = {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for _ in 0..64 {
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    };
    let m = usize::MAX;
    let mut raw = scrambled(100, 80, 1);
    for area in [
        Rect::new(m, m, m, m),
        Rect::new(m, 0, 10, 10),
        Rect::new(0, m, 10, 10),
        Rect::new(m - 3, m - 3, 10, 10),
        Rect::new(0, 0, m, m),
        Rect::new(50, 40, m, m),
        Rect::new(1 << 62, 1 << 62, 1 << 62, 1 << 62),
        Rect::new(200, 200, 5, 5),
        Rect::new(100, 80, 0, 0),
    ] {
        raw.active_area = area;
        let f = sample_fingerprint(&raw);
        assert_eq!(f, sample_fingerprint(&raw), "{area:?}");
        if area.x >= 100 || area.y >= 80 {
            assert_eq!(f, zeros, "an area outside the frame reads nothing: {area:?}");
        }
    }
    // an area that reaches past the frame reads the part inside it, as the clipped area does
    raw.active_area = Rect::new(50, 40, m, m);
    let clipped = {
        let mut c = raw.clone();
        c.active_area = Rect::new(50, 40, 50, 40);
        sample_fingerprint(&c)
    };
    assert_eq!(sample_fingerprint(&raw), clipped);
    // a frame whose own size is hostile, or without data
    let mut odd = scrambled(10, 10, 1);
    odd.width = m;
    odd.cpp = m / 2;
    odd.active_area = Rect::new(0, 0, m, m);
    assert_eq!(sample_fingerprint(&odd), sample_fingerprint(&odd));
    let mut empty = scrambled(10, 10, 1);
    empty.data = RawData::U16(Vec::new());
    assert_eq!(sample_fingerprint(&empty), zeros);
    empty.data = RawData::F32(Vec::new());
    assert_eq!(sample_fingerprint(&empty), zeros);
    empty.width = 0;
    empty.height = 0;
    empty.active_area = Rect::new(0, 0, 0, 0);
    assert_eq!(sample_fingerprint(&empty), zeros);
}

// ---- F39: the quick test on a per-site black level -----------------------------------------------------------------------------

fn scene_with_deltas(level: u16, dh: Vec<f32>, dv: Vec<f32>) -> RawImage {
    let mut raw = flat(80, 70, Cfa::bayer("RGGB"), 0);
    let black = BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![BLACK], delta_h: dh, delta_v: dv };
    if let RawData::U16(d) = &mut raw.data {
        for (i, v) in d.iter_mut().enumerate() {
            *v = (black.at(i % 80, i / 80, 0, 1) + f32::from(level)).round() as u16;
        }
    }
    raw.black = black;
    raw
}

#[track_caller]
fn assert_taken_by_every_loop(raw: &RawImage, t: &Thresholds, at: (usize, usize), kind: DefectKind) {
    let all = detect_exhaustive(raw, t);
    assert_eq!(has(&all, at.0, at.1), Some(kind), "the scene must hold the defect for judge: {all:?}");
    assert_eq!(detect_plain(raw, t), all, "the quick test dropped a sample judge takes (plain loop)");
    assert_eq!(detect(raw, t), all, "the quick test or the pre-filter dropped a sample judge takes (fast loop)");
}

/// All four nearest neighbours sit on a higher black level than the candidate: in stored counts the candidate is only
/// `excess − 100` over the brightest of them, below the floor, while in normalised values it clears it. The quick test needs the
/// spread's slack, as the pre-filter has.
#[test]
fn a_hot_sample_whose_nearest_neighbours_sit_on_a_higher_black_is_still_found() {
    let (x, y) = (40usize, 30usize);
    let (mut dh, mut dv) = (vec![0.0f32; 80], vec![0.0f32; 70]);
    for d in [x - 2, x + 2] {
        dh[d] = 100.0;
    }
    for d in [y - 2, y + 2] {
        dv[d] = 100.0;
    }
    let t = Thresholds::LEARN;
    let floor_counts = t.floor * (WHITE - BLACK); // 127
    let i = y * 80 + x;
    // excess 200 counts: over the floor (127) in normalised values, under it (200 - 100) in stored counts against the nearest four
    let mut raw = scene_with_deltas(32, dh.clone(), dv.clone());
    if let RawData::U16(d) = &mut raw.data {
        d[i] += 200;
    }
    assert!(200.0 > floor_counts && 200.0 - 100.0 < floor_counts);
    assert_taken_by_every_loop(&raw, &t, (x, y), DefectKind::Hot);
    // and just under the floor in normalised values (excess 120) it is not a defect, in any loop
    let mut raw = scene_with_deltas(32, dh, dv);
    if let RawData::U16(d) = &mut raw.data {
        d[i] += 120;
    }
    assert_eq!(has(&detect_exhaustive(&raw, &t), x, y), None);
    assert_eq!(detect(&raw, &t), detect_exhaustive(&raw, &t));
}

/// The same on a repeating black pattern (4 × 4, the nearest four neighbours of the candidate all on the high half), where the
/// quick test's dark clause is too tight to let the sample through by itself: only the spread's slack on the bright clause
/// keeps it. (With large row and column deltas the dark clause's deviation slack passes nearly everything, which hides the
/// bright slack in the test above.)
#[test]
fn a_hot_sample_beside_a_higher_black_pattern_is_still_found() {
    // black = BLACK + 200 where (column / 2 + row / 2) is odd, BLACK where it is even
    let black = BlackLevel {
        repeat_rows: 4,
        repeat_cols: 4,
        values: (0..16).map(|k| BLACK + if (k % 4 / 2 + k / 4 / 2) % 2 == 1 { 200.0 } else { 0.0 }).collect(),
        delta_h: vec![],
        delta_v: vec![],
    };
    let (x, y) = (40usize, 32usize); // phase (0, 0): low; its nearest four, two columns and two rows away, are high
    let mut raw = flat(80, 70, Cfa::bayer("RGGB"), 0);
    if let RawData::U16(d) = &mut raw.data {
        for (i, v) in d.iter_mut().enumerate() {
            *v = (black.at(i % 80, i / 80, 0, 1) + 200.0) as u16;
        }
        d[y * 80 + x] += 250;
    }
    raw.black = black;
    let t = Thresholds::LEARN;
    // 250 counts over its level on its own black: over the floor (131); 250 − 200 = 50 over the brightest nearest neighbour in
    // stored counts: not
    assert_taken_by_every_loop(&raw, &t, (x, y), DefectKind::Hot);
}

/// The darkest of the four nearest sits on a much lower black level: `v − black` is not below half of `mn − black` in
/// stored counts, but the sample is dead in normalised values. The quick test needs the deviation's slack.
#[test]
fn a_dead_sample_beside_a_neighbour_on_a_lower_black_is_still_found() {
    let (x, y) = (40usize, 30usize);
    let mut dh = vec![0.0f32; 80];
    dh[x - 2] = -3600.0;
    let t = Thresholds::LEARN;
    let i = y * 80 + x;
    // neighbours at 6000 counts above their own black, the candidate at 1300 above its own: dead (1300 < 0.25 × 6000 = 1500)
    let mut raw = scene_with_deltas(6000, dh.clone(), vec![]);
    if let RawData::U16(d) = &mut raw.data {
        d[i] = (BLACK + 1300.0) as u16;
    }
    assert_taken_by_every_loop(&raw, &t, (x, y), DefectKind::Dead);
    // 1500 counts: not under the ratio, not dead anywhere
    let mut raw = scene_with_deltas(6000, dh, vec![]);
    if let RawData::U16(d) = &mut raw.data {
        d[i] = (BLACK + 1500.0) as u16;
    }
    assert_eq!(has(&detect_exhaustive(&raw, &t), x, y), None);
    assert_eq!(detect(&raw, &t), detect_exhaustive(&raw, &t));
}

/// The slack itself: 0 for a uniform black, the pattern's range and farthest entry from its mean, the deltas' ranges and
/// magnitudes (missing entries read 0), infinite for a non-finite entry.
#[test]
fn the_black_slack_bounds_what_per_site_black_levels_can_do() {
    let area = Rect::new(0, 0, 10, 8);
    let slack = |b: &BlackLevel| black_slack(b, area, RANGE);
    // (a deviation `d` moves a site's range, `RANGE − mean black`... by at most the share d / (RANGE − d) of its own)
    let rel = |d: f32| d / (RANGE - d);
    let with = |values: Vec<f32>, dh: Vec<f32>, dv: Vec<f32>| BlackLevel { repeat_rows: 2, repeat_cols: 2, values, delta_h: dh, delta_v: dv };
    assert_eq!(slack(&BlackLevel::uniform(BLACK)), BlackSlack { spread: 0.0, deviation: 0.0, rel: 0.0 });
    assert_eq!(slack(&with(vec![], vec![], vec![])), BlackSlack { spread: 0.0, deviation: 0.0, rel: 0.0 });
    // pattern 10 25 12 20: mean 16.75, range 15, farthest entry from the mean 8.25
    assert_eq!(slack(&with(vec![10.0, 25.0, 12.0, 20.0], vec![], vec![])), BlackSlack { spread: 15.0, deviation: 8.25, rel: rel(8.25) });
    // a column delta of 100 on every column: no spread, a deviation of 100 (the mean black does not include it)
    assert_eq!(slack(&with(vec![10.0], vec![100.0; 10], vec![])), BlackSlack { spread: 0.0, deviation: 100.0, rel: rel(100.0) });
    // ... and on fewer columns than the area: the missing ones read 0, so a spread of 100 and the same deviation
    assert_eq!(slack(&with(vec![10.0], vec![100.0; 9], vec![])), BlackSlack { spread: 100.0, deviation: 100.0, rel: rel(100.0) });
    assert_eq!(
        slack(&with(vec![10.0], vec![-30.0; 4], vec![50.0, -70.0])),
        BlackSlack { spread: 30.0 + 120.0, deviation: 30.0 + 70.0, rel: rel(100.0) }
    );
    for bad in [f32::NAN, f32::INFINITY] {
        let s = slack(&with(vec![10.0], vec![0.0, bad], vec![]));
        assert_eq!((s.spread, s.deviation, s.rel), (f32::INFINITY, f32::INFINITY, f32::INFINITY));
    }
    // entries whose spread overflows: an infinite spread, and a deviation that is at least as large as any count
    let s = slack(&with(vec![f32::MAX, -f32::MAX], vec![], vec![]));
    assert_eq!(s.spread, f32::INFINITY);
    assert!(s.deviation >= f32::MAX);
    assert_eq!(s.rel, f32::INFINITY);
    // the share is infinite when the deviation reaches the range (or no range is known: 0), 0 for a deviation of 0 whatever the range
    let dev100 = with(vec![10.0], vec![100.0; 10], vec![]);
    assert_eq!(black_slack(&dev100, area, 100.0).rel, f32::INFINITY, "deviation == range");
    assert!(black_slack(&dev100, area, 100.5).rel.is_finite(), "deviation just under the range");
    assert_eq!(black_slack(&dev100, area, 0.0).rel, f32::INFINITY);
    assert_eq!(black_slack(&BlackLevel::uniform(BLACK), area, 0.0).rel, 0.0);
}

/// The quick test on its own: the slack widens each side and a uniform black leaves it the plain comparison.
#[test]
fn the_quick_test_takes_the_slack_on_each_side() {
    let none = BlackSlack { spread: 0.0, deviation: 0.0, rel: 0.0 };
    // bright: v > mx + fr
    assert!(!quick_test(110.0, 100.0, 90.0, 10.0, 0.0, &none));
    assert!(quick_test(110.5, 100.0, 90.0, 10.0, 0.0, &none));
    let spread = BlackSlack { spread: 4.0, deviation: 0.0, rel: 0.0 };
    assert!(quick_test(106.5, 100.0, 90.0, 10.0, 0.0, &spread));
    assert!(!quick_test(106.0, 100.0, 90.0, 10.0, 0.0, &spread));
    // dark: v − black < 0.5 (mn − black) and mn − black > 0
    assert!(quick_test(40.0, 100.0, 100.0, 1000.0, 0.0, &none) && !quick_test(50.0, 100.0, 100.0, 1000.0, 0.0, &none));
    assert!(!quick_test(-5.0, 0.0, 0.0, 1000.0, 0.0, &none), "no lit neighbour: not a dark candidate");
    let dev = BlackSlack { spread: 0.0, deviation: 10.0, rel: 0.0 };
    assert!(quick_test(64.0, 100.0, 100.0, 1000.0, 0.0, &dev) && !quick_test(65.0, 100.0, 100.0, 1000.0, 0.0, &dev), "0.5 × 100 + 1.5 × 10 = 65");
    // an infinite slack lets everything through
    let inf = BlackSlack { spread: f32::INFINITY, deviation: f32::INFINITY, rel: f32::INFINITY };
    assert!(quick_test(0.0, 1e9, 0.0, 1.0, 0.0, &inf));
    // the range's share (1 %) of the magnitudes: bright, v > mx + fr − rel × (|v − black| + |mx − black| + 2 × deviation)
    let rel = BlackSlack { spread: 0.0, deviation: 0.0, rel: 0.01 };
    // (110 vs 100 and a floor of 10: the plain test refuses; the 1 % of 210 counts = 2.1 admits it)
    assert!(!quick_test(110.0, 100.0, 90.0, 10.0, 0.0, &none));
    assert!(quick_test(108.0, 100.0, 90.0, 10.0, 0.0, &rel), "108 > 100 + 10 − 0.01 × 208 = 107.92");
    assert!(!quick_test(107.9, 100.0, 90.0, 10.0, 0.0, &rel), "107.9 < 107.921");
    // ... and the dark test: v < 0.5 mn + rel × (v + 0.5 mn), i.e. v < 51.0101 for mn = 100
    assert!(quick_test(51.0, 100.0, 100.0, 1000.0, 0.0, &rel) && !quick_test(51.1, 100.0, 100.0, 1000.0, 0.0, &rel));
    assert!(!quick_test(51.0, 100.0, 100.0, 1000.0, 0.0, &none));
}

/// The floor of what `grow` takes in around a trusted pixel is `MIN_LIT_EXCESS`, the number the dark frame's hot list floors at
/// too (their own boundaries: `darkframe`'s hot-floor test): a sample next to a bright seed on a dark field is a cluster mate
/// from the first count whose normalised level is above 0.004 (65.536 counts at the 16384 range), not at or under it. The seed's
/// own excess over a hundred (0.003) is under it, so the floor is what binds.
#[test]
fn grow_takes_in_a_neighbour_only_above_the_lit_floor() {
    for (counts, want) in [(0u16, false), (64, false), (65, false), (66, true), (67, true), (200, true)] {
        let mut raw = flat(80, 70, Cfa::bayer("RGGB"), 0);
        put(&mut raw, 40, 30, 5000); // the trusted pixel: 0.305 over its field
        put(&mut raw, 41, 30, counts); // the next photosite along the row, a green one
        let grown = grow(&raw, &[Fix { x: 40, y: 30, s: 0 }]);
        let took = grown.fixes.contains(&Fix { x: 41, y: 30, s: 0 });
        assert_eq!(took, want, "{counts} counts: {:?}", grown.fixes);
    }
}

/// A frame of a merge is repaired before anything reads it: the defects it shows and its single outlier photosites,
/// each by its own switch, and a frame with neither is untouched.
#[test]
fn a_merge_frame_is_repaired_by_each_of_its_switches() {
    let truth = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.004, sky);
    let mut planted = truth.clone();
    let hot = get(&planted, 40, 30, 0) + 0.25;
    set(&mut planted, 40, 30, 0, hot);
    set(&mut planted, 81, 60, 1, 0.0); // dead green, lit neighbours
    let err = |raw: &RawImage, x: usize, y: usize| (get(raw, x, y, 0) - get(&truth, x, y, 0)).abs();

    // neither switch: the frame is left as it is
    let mut none = planted.clone();
    assert_eq!(none.repair_for_merge(MergeRepair { defects: false, outliers: false }), MergeRepaired::default());
    assert_eq!(none.data, planted.data);

    // the defect pass alone corrects both, and says how many
    let mut by_defects = planted.clone();
    let done = by_defects.repair_for_merge(MergeRepair { defects: true, outliers: false });
    assert!(done.defects >= 2 && done.outliers == 0, "{done:?}");
    assert!(err(&by_defects, 40, 30) < 0.03, "the hot photosite is replaced: {}", err(&by_defects, 40, 30));
    assert!((get(&by_defects, 81, 60, 1) - get(&truth, 81, 60, 1)).abs() < 0.03, "the dead one too");

    // the outlier pass alone replaces the hot photosite
    let mut by_outliers = planted.clone();
    let done = by_outliers.repair_for_merge(MergeRepair { defects: false, outliers: true });
    assert!(done.defects == 0 && done.outliers >= 1, "{done:?}");
    assert!(err(&by_outliers, 40, 30) < 0.03, "{}", err(&by_outliers, 40, 30));

    // the default is both, and a clean frame comes out of it unchanged where nothing is wrong
    assert_eq!(MergeRepair::default(), MergeRepair { defects: true, outliers: true });
    let mut both = planted.clone();
    both.repair_for_merge(MergeRepair::default());
    assert!(err(&both, 40, 30) < 0.03);
    let mut clean = truth.clone();
    let done = clean.repair_for_merge(MergeRepair::default());
    assert_eq!(done, MergeRepaired::default(), "a clean frame has nothing to repair");
    assert_eq!(clean.data, truth.data);
}

/// Hostile frames reach the merge repair too: nothing panics and nothing is rewritten.
#[test]
fn merge_repair_of_hostile_frames_does_not_panic() {
    let all = MergeRepair::default();
    // too small for either pass
    let mut tiny = mosaic(4, 4, Cfa::bayer("RGGB"), 1, 0.0, sky);
    assert_eq!(tiny.repair_for_merge(all), MergeRepaired::default());
    // no samples at all, and a buffer that doesn't match the size
    let mut empty = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.004, sky);
    empty.data = RawData::U16(Vec::new());
    assert_eq!(empty.repair_for_merge(all), MergeRepaired::default());
    let mut short = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.004, sky);
    if let RawData::U16(d) = &mut short.data {
        d.truncate(100);
    }
    assert_eq!(short.repair_for_merge(all), MergeRepaired::default());
    // an active area that is not inside the data, and a missing CFA on single-sample data
    let mut out = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.004, sky);
    out.active_area = Rect::new(usize::MAX - 10, 0, 100, 100);
    let _ = out.repair_for_merge(all);
    let mut no_cfa = mosaic(160, 120, None, 1, 0.004, sky);
    no_cfa.cfa = None;
    let _ = no_cfa.repair_for_merge(all);
    // float samples are left alone by the outlier pass
    let mut f = mosaic(160, 120, Cfa::bayer("RGGB"), 1, 0.004, sky);
    f.data = RawData::F32(vec![0.5; 160 * 120]);
    let _ = f.repair_for_merge(all);
}

// ---- F07: one normalisation rule (SiteNorm) for the detectors -----------------------------------------------------------------

/// The 2 × 2 black pattern of a spread of `s` counts between the two greens, red and blue in between (RGGB: red, green on a
/// red row, green on a blue row, blue).
fn site_pattern(s: f32) -> BlackLevel {
    BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![BLACK, BLACK + s, BLACK, BLACK + s / 2.0], delta_h: vec![], delta_v: vec![] }
}

/// Column and row offsets of up to `s` counts, a different one at every column and row.
fn site_offsets(s: f32, seed: u64) -> BlackLevel {
    let mut n = Noise(seed);
    let mut table = |len: usize| (0..len).map(|_| (n.next() * 0.3 + 0.5).clamp(0.0, 1.0) * s).collect::<Vec<f32>>();
    BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![BLACK], delta_h: table(80), delta_v: table(70) }
}

/// An 80 × 70 RGGB mosaic of one normalised `light` (0..1 of each site's own range, `WHITE` the white level) and a little
/// noise, on the position-dependent `black`.
fn lit_on_site_black(black: BlackLevel, light: f32) -> RawImage {
    let mut raw = mosaic(80, 70, Cfa::bayer("RGGB"), 1, 0.0015, |_, _| [light; 3]);
    let w = raw.width;
    if let RawData::U16(d) = &mut raw.data {
        for (i, v) in d.iter_mut().enumerate() {
            let n = (f32::from(*v) - BLACK) / (WHITE - BLACK);
            let b = black.at(i % w, i / w, 0, 1);
            *v = (b + n * (WHITE - b)).round().clamp(0.0, 65535.0) as u16;
        }
    }
    raw.black = black;
    raw
}

/// `count` of sample `(x, y)` that reads `light` of its own site's range.
fn site_count(raw: &RawImage, x: usize, y: usize, light: f32) -> u16 {
    let b = raw.black.at(x, y, 0, 1);
    (b + light * (WHITE - b)).round() as u16
}

/// F07: a sample at the white level reads exactly 1.0 and one at its own black level 0.0, at every site, whatever the black
/// levels differ by: the rule of `normalized()` (`SiteNorm`), not a range taken against the mean black level (which reads
/// `(white − black) / (white − mean)`: above 1 for a site under the mean, below it for one over).
#[test]
fn a_sample_at_white_reads_exactly_one_at_every_site() {
    for s in [0.0f32, 5.0, 20.0, 100.0, 800.0] {
        for (name, black) in [("pattern", site_pattern(s)), ("offsets", site_offsets(s, 3))] {
            for white in [WHITE, 4095.0, 65535.0, 15999.0] {
                let mut raw = lit_on_site_black(black.clone(), 0.2);
                raw.white = vec![white];
                let (w, h) = (raw.width, raw.height);
                let at_white: Vec<u16> = vec![white as u16; w * h];
                let own_black: Vec<u16> = (0..w * h).map(|i| raw.black.at(i % w, i / w, 0, 1).round() as u16).collect();
                for (what, data, want) in [("white", at_white, 1.0f32), ("black", own_black, 0.0)] {
                    raw.data = RawData::U16(data);
                    let view = View::new(&raw).expect("view");
                    for (x, y) in [(10usize, 10usize), (11, 10), (10, 11), (11, 11), (37, 29), (60, 50)] {
                        // (a pattern or offset entry that is not a whole number of counts reads off by the rounding)
                        let got = view.val(x, y, 0);
                        assert!(
                            if what == "white" { got == want } else { got.abs() < 5e-4 },
                            "{name} spread {s} white {white}: the sample at {what} at ({x}, {y}) reads {got}"
                        );
                    }
                }
            }
        }
    }
}

/// F07: a planted hot pixel and a planted stuck pixel (at the white level) are found, as what they are, and a clean photo of
/// the same light has no defects at all, at a black spread of 0, 5, 20 and 100 counts, on a 2 × 2 pattern and on random row
/// and column offsets, at both thresholds; every loop agrees with the one that judges every sample.
#[test]
fn a_planted_hot_and_stuck_pixel_are_found_at_every_black_spread_and_a_clean_photo_has_none() {
    let mut found = 0;
    for s in [0.0f32, 5.0, 20.0, 100.0] {
        for (name, black) in [("pattern", site_pattern(s)), ("offsets", site_offsets(s, 11))] {
            let clean = lit_on_site_black(black, 0.2);
            for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
                let all = detect_exhaustive(&clean, t);
                assert!(all.defects.is_empty(), "{name} {s}: false defects {:?}", all.defects);
                assert_eq!(detect(&clean, t), all, "{name} {s}");
            }
            let mut raw = clean.clone();
            let (hot, stuck) = ((30usize, 30usize), (51usize, 41usize));
            let (hi, si) = (hot.1 * raw.width + hot.0, stuck.1 * raw.width + stuck.0);
            let (hc, sc) = (site_count(&raw, hot.0, hot.1, 0.35), site_count(&raw, stuck.0, stuck.1, 1.0));
            if let RawData::U16(d) = &mut raw.data {
                d[hi] = hc;
                d[si] = sc;
            }
            for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
                let all = detect_exhaustive(&raw, t);
                assert_eq!(has(&all, hot.0, hot.1), Some(DefectKind::Hot), "{name} {s}: {all:?}");
                assert_eq!(has(&all, stuck.0, stuck.1), Some(DefectKind::Stuck), "{name} {s}: {all:?}");
                assert_eq!(all.defects.len(), 2, "{name} {s}: {:?}", all.defects);
                assert_eq!(detect(&raw, t), all, "{name} {s}");
                assert_eq!(detect_plain(&raw, t), all, "{name} {s}");
                found += all.defects.len();
            }
        }
    }
    assert_eq!(found, 4 * 2 * 2 * 2);
}

/// F07, the clip boundary: a sample at 0.975 of its OWN site's range is clipped (`CLIP` 0.97) and stuck, even where its black
/// level is 500 counts over the mean one (read against the mean range it would be 0.944 and only hot); one at 0.965 is hot.
#[test]
fn the_clip_level_is_a_share_of_the_sites_own_range() {
    // greens on a red row 800 counts over, blue 400 over: mean + 300, so the green candidate's site is 500 over it
    let black =
        BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![BLACK, BLACK + 800.0, BLACK, BLACK + 400.0], delta_h: vec![], delta_v: vec![] };
    let (x, y) = (31usize, 30usize);
    assert_eq!(black.at(x, y, 0, 1), BLACK + 800.0);
    for (light, want) in [(0.975f32, DefectKind::Stuck), (0.965, DefectKind::Hot)] {
        let mut raw = lit_on_site_black(black.clone(), 0.2);
        let c = site_count(&raw, x, y, light);
        let i = y * raw.width + x;
        if let RawData::U16(d) = &mut raw.data {
            d[i] = c;
        }
        for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
            let all = detect_exhaustive(&raw, t);
            assert_eq!(has(&all, x, y), Some(want), "light {light}: {all:?}");
            assert_eq!(detect(&raw, t), all, "light {light}");
        }
    }
}

/// F07: the stored-count tests (quick test, pre-filter) drop nothing `judge` takes when the range each site is divided by
/// differs from the mean one: bright photos, samples past the white level, large black spreads. Many small photos, judged
/// every way.
#[test]
fn the_stored_count_tests_drop_nothing_on_bright_photos_with_per_site_black_levels() {
    let mut n = Noise(4242);
    let mut rnd = move |amp: f32| n.next() * amp;
    let mut compared = 0;
    for round in 0..300u64 {
        let cfa = if round % 5 == 4 { Cfa::xtrans() } else { Cfa::bayer(["RGGB", "BGGR", "GRBG", "GBRG"][(round % 4) as usize]).expect("bayer") };
        // bright fields (0.5 .. 1.1 of the range: some past the white level), black levels that move by up to ~400 counts
        let level = 0.5 + 0.015 * (round % 40) as f32;
        let mut raw = mosaic(56, 56, Some(cfa), 1, 0.0015, |_, _| [level, level * 1.02, level * 0.98]);
        let amp = [40.0, 120.0, 300.0][(round % 3) as usize];
        let black = BlackLevel {
            repeat_rows: 2,
            repeat_cols: 2,
            values: (0..4).map(|_| BLACK + rnd(amp)).collect(),
            delta_h: (0..56).map(|_| rnd(amp)).collect(),
            delta_v: (0..56).map(|_| rnd(amp)).collect(),
        };
        let w = raw.width;
        if let RawData::U16(d) = &mut raw.data {
            for (i, v) in d.iter_mut().enumerate() {
                let light = (f32::from(*v) - BLACK) / (WHITE - BLACK);
                let b = black.at(i % w, i / w, 0, 1);
                *v = (b + light * (WHITE - b)).round().clamp(0.0, 65535.0) as u16;
            }
        }
        raw.black = black;
        sprinkle(&mut raw, round * 29 + 3);
        for t in [&Thresholds::LEARN, &Thresholds::CORRECT] {
            let want = detect_exhaustive(&raw, t);
            assert_eq!(detect_plain(&raw, t), want, "round {round}: the quick test dropped a defect judge takes");
            assert_eq!(detect(&raw, t), want, "round {round}: the pre-filter dropped a defect judge takes");
            compared += want.defects.len();
        }
    }
    assert!(compared > 300, "only {compared} defects compared");
}

/// F07, the range term of the slack: every site's black level is 400 counts over the mean one (a column offset on every
/// column: no spread at all), so each is divided by a range 400 counts under the mean one (`RANGE`) and a hot sample clears
/// the floor by `floor × (RANGE − 400)`, which is 3 counts under what the mean range says. The stored-count tests (quick test
/// and pre-filter) must keep the samples in that gap, which `judge` takes.
#[test]
fn a_hot_sample_in_the_gap_between_the_mean_range_and_its_own_is_still_found() {
    let (x, y) = (40usize, 30usize);
    let t = Thresholds::LEARN;
    let own = t.floor * (RANGE - 400.0); // 127.87
    let by_mean = 0.999 * t.floor * RANGE; // 130.9
    assert!(own < 128.0 && 130.0 < by_mean && by_mean < 131.0, "{own} {by_mean}");
    for e in 124u16..=134 {
        let mut raw = scene_with_deltas(0, vec![400.0; 80], vec![]);
        if let RawData::U16(d) = &mut raw.data {
            d[y * 80 + x] += e;
        }
        let all = detect_exhaustive(&raw, &t);
        // (judge: `excess > floor` in the site's own range, so from 128 counts on)
        assert_eq!(has(&all, x, y), (e >= 128).then_some(DefectKind::Hot), "excess {e}: {all:?}");
        assert_eq!(detect_plain(&raw, &t), all, "excess {e}: quick test");
        assert_eq!(detect(&raw, &t), all, "excess {e}: pre-filter");
    }
}
