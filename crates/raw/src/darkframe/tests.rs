use super::*;
use crate::defects::Fix;
use crate::defects::tests::{BLACK, RANGE, flat, mosaic, put};
use crate::{Cfa, RawData, Rect};

fn bayer() -> Option<Cfa> {
    Cfa::bayer("RGGB")
}

/// `count` samples of `raw` (one sample per pixel), spread evenly over the frame, set to `counts` above black.
fn light_spread(raw: &mut RawImage, count: usize, counts: u16) {
    let total = raw.width * raw.height;
    let stride = (total / count.max(1)).max(1);
    for k in 0..count {
        let i = k * stride;
        put(raw, i % raw.width, i / raw.width, counts);
    }
}

/// A noiseless three-samples-a-pixel frame at the black level.
fn dark_linear(w: usize, h: usize) -> RawImage {
    let mut raw = mosaic(w, h, None, 3, 0.0, |_, _| [0.0; 3]);
    raw.white = vec![BLACK + RANGE];
    if let RawData::U16(d) = &mut raw.data {
        d.fill(BLACK as u16);
    }
    raw
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

// ---- is_dark: each clause alone ---------------------------------------------------------------------------------------------

/// `q(0.5) < 0.01` on its own (every sample at one level, so the 99th percentile is that level, under 0.03). One count
/// either side of 0.01 × 16384 = 163.84.
#[test]
fn the_median_clause_alone_rejects_a_frame_a_little_above_black() {
    for (level, dark) in [(0u16, true), (100, true), (163, true), (164, false), (165, false), (400, false)] {
        assert_eq!(is_dark(&flat(100, 100, bayer(), level)), dark, "every sample {level} counts over black");
    }
}

/// `q(0.99) < 0.03` on its own (a black frame with a few lit samples, so the median is 0): the lit ones are 0.03 × 16384 =
/// 491.52 counts or more, and are 1 % of the samples in a 100 × 100 frame when there are 101 of them (index 9899 of 10000).
#[test]
fn the_percentile_clause_alone_rejects_a_frame_with_a_hundredth_of_it_lit() {
    let lit = |count: usize, counts: u16| {
        let mut raw = flat(100, 100, bayer(), 0);
        light_spread(&mut raw, count, counts);
        is_dark(&raw)
    };
    // the level of the lit samples, one count either side of 0.03: with 300 of them (3 %)
    assert!(lit(300, 491));
    assert!(!lit(300, 492));
    assert!(!lit(300, 8000));
    // how many: 100 samples lit (1.00 %) leave the 99th percentile on a dark one, 101 put it on a lit one
    assert!(lit(100, 8000));
    assert!(!lit(101, 8000));
    assert!(lit(0, 8000));
    // both clauses together: lit below 0.03 and a median under 0.01 is a dark frame, lit at 5 % or not
    assert!(lit(500, 300));
}

#[test]
fn the_dark_clauses_use_their_named_limits() {
    assert_eq!((DARK_MEDIAN_BELOW, DARK_P99_BELOW), (0.01, 0.03));
}

/// Three-sample data is judged in each channel: a frame lit in one channel only is not dark, whichever channel.
#[test]
fn a_linear_frame_is_dark_only_if_every_channel_is() {
    assert!(is_dark(&dark_linear(100, 100)));
    for lit_channel in 0..3 {
        let mut raw = dark_linear(100, 100);
        let n = raw.width * raw.height;
        if let RawData::U16(d) = &mut raw.data {
            for i in (0..n).step_by(20) {
                d[i * 3 + lit_channel] = BLACK as u16 + 8000;
            }
        }
        assert!(!is_dark(&raw), "channel {lit_channel} lit in 5 % of the pixels");
    }
}

#[test]
fn float_and_monochrome_frames_are_judged_too() {
    let mut f = flat(100, 100, bayer(), 0);
    if let RawData::U16(d) = &f.data {
        f.data = RawData::F32(d.iter().map(|&v| f32::from(v)).collect());
    }
    assert!(is_dark(&f));
    if let RawData::F32(d) = &mut f.data {
        for i in (0..d.len()).step_by(10) {
            d[i] = BLACK + 8000.0;
        }
    }
    assert!(!is_dark(&f));
    let mut mono = flat(100, 100, None, 0);
    assert!(is_dark(&mono));
    light_spread(&mut mono, 1000, 8000);
    assert!(!is_dark(&mono));
    // too small, or damaged: not a dark frame, whatever it holds
    assert!(!is_dark(&flat(7, 7, bayer(), 0)));
    let mut damaged = flat(100, 100, bayer(), 0);
    damaged.data = RawData::U16(vec![0; 10]);
    assert!(!is_dark(&damaged));
}

// ---- is_dark: which samples it looks at (F36) ---------------------------------------------------------------------------------

/// The probe grid's strides share no factor with the pattern's period, so every column parity and every phase of the CFA
/// is visited, and about the budgeted number of samples is read.
#[test]
fn the_probe_grid_visits_every_phase_of_the_pattern() {
    for (w, h) in [(6000usize, 4000usize), (4608, 3456), (5520, 3680), (700, 600), (1000, 1000), (300, 200), (64, 64)] {
        for period in [(1usize, 1usize), (2, 2), (6, 6)] {
            let area = Rect::new(3, 5, w, h);
            let (sx, sy) = probe_strides(area, period);
            assert_eq!((gcd(sx, period.0), gcd(sy, period.1)), (1, 1), "{w} x {h}, period {period:?}: strides {sx}, {sy}");
            let count = w.div_ceil(sx) * h.div_ceil(sy);
            if w * h <= DARK_PROBES {
                assert_eq!((sx, sy), (coprime_stride(1, period.0), coprime_stride(1, period.1)), "a small frame is read nearly whole");
            } else {
                assert!((DARK_PROBES / 16..=DARK_PROBES).contains(&count), "{w} x {h}, period {period:?}: {count} samples");
            }
            // every phase of the pattern is visited (the grid starts at the area's corner, which is not at a multiple of the period)
            let mut seen = std::collections::HashSet::new();
            for y in (area.y..area.y + h).step_by(sy) {
                for x in (area.x..area.x + w).step_by(sx) {
                    seen.insert((x % period.0, y % period.1));
                }
            }
            assert_eq!(seen.len(), period.0 * period.1, "{w} x {h}, period {period:?}: phases seen");
        }
    }
}

/// A frame lit only in its odd columns (the old single linear stride, 2 at 700 × 600, read even columns only), or only at its
/// blue photosites, is not dark.
#[test]
fn a_frame_lit_in_columns_or_colours_the_old_stride_skipped_is_not_dark() {
    let (w, h) = (700usize, 600usize);
    let cfa = Cfa::bayer("RGGB").expect("RGGB");
    let lit_where = |lit: &dyn Fn(usize, usize) -> bool| {
        let mut raw = flat(w, h, Some(cfa.clone()), 0);
        let (wd, ht) = (raw.width, raw.height);
        if let RawData::U16(d) = &mut raw.data {
            for y in 0..ht {
                for x in 0..wd {
                    if lit(x, y) {
                        d[y * wd + x] = BLACK as u16 + 8192;
                    }
                }
            }
        }
        raw
    };
    assert!(is_dark(&lit_where(&|_, _| false)));
    assert!(!is_dark(&lit_where(&|x, _| x % 2 == 1)), "odd columns lit");
    assert!(!is_dark(&lit_where(&|x, _| x % 2 == 0)), "even columns lit");
    assert!(!is_dark(&lit_where(&|x, y| cfa.color_at(x, y) == 2)), "blue photosites lit (a quarter of the samples)");
    assert!(!is_dark(&lit_where(&|x, y| cfa.color_at(x, y) == 0)), "red photosites lit");
    assert!(!is_dark(&lit_where(&|_, y| y % 2 == 1)), "odd rows lit");
}

// ---- analyze ------------------------------------------------------------------------------------------------------------------

fn analyzed(raw: &RawImage) -> DarkFrame {
    analyze(raw).expect("a dark frame")
}

/// The floor of the hot test (`σ = 0`): `v > o + 0.004` on a black frame, 0.004 × 16384 = 65.536 counts.
#[test]
fn the_hot_floor_is_one_count_wide() {
    for (counts, hot) in [(64u16, false), (65, false), (66, true), (67, true)] {
        let mut raw = flat(80, 80, bayer(), 0);
        put(&mut raw, 40, 30, counts);
        let df = analyzed(&raw);
        assert_eq!(df.hot.len(), usize::from(hot), "{counts} counts: {:?}", df.hot);
        assert_eq!(df.noise, [0.0; 3], "a noiseless frame");
    }
}

/// A frame whose rows 0 and 1 of every 8 hold a known spread of `m` counts, as three equal parts of each colour's samples
/// (30 % at −m, 40 % at 0, 30 % at +m): offset 0, MAD `m`, so `noise = 1.4826 m / 16384` exactly for every colour.
fn banded(w: usize, h: usize, m: u16) -> RawImage {
    let mut raw = flat(w, h, bayer(), 0);
    let pattern = [-1i32, -1, -1, 0, 0, 0, 0, 1, 1, 1];
    let cfa = raw.cfa.clone().expect("cfa");
    let mut counter = [0usize; 3];
    for y in (0..h).filter(|y| y % 8 < 2) {
        for x in 0..w {
            let c = cfa.color_at(x, y) as usize;
            let k = pattern[counter[c] % 10];
            counter[c] += 1;
            let i = y * w + x;
            if let RawData::U16(d) = &mut raw.data {
                d[i] = (i32::from(BLACK as u16) + k * i32::from(m)) as u16;
            }
        }
    }
    raw
}

/// The 10 sigma edge: with σ = 100 × 1.4826 / 16384 the threshold is 1482.6 counts above the colour's offset, so 1482 is
/// not hot and 1483 is (the 0.004 floor is far below it, so `10 σ` binds).
#[test]
fn ten_sigma_is_the_edge_of_a_hot_pixel() {
    let m = 100;
    for (counts, hot) in [(1400u16, false), (1481, false), (1482, false), (1483, true), (1484, true), (3000, true)] {
        let mut raw = banded(80, 80, m);
        put(&mut raw, 40, 30, counts); // a red photosite on a row outside the statistics rows
        let df = analyzed(&raw);
        let want_sigma = f32::from(m) / RANGE * 1.4826;
        for c in 0..3 {
            assert!((df.noise[c] - want_sigma).abs() < 1e-6, "colour {c}: {} vs {want_sigma}", df.noise[c]);
            assert_eq!(df.offset[c], 0.0);
        }
        assert_eq!(df.hot.len(), usize::from(hot), "{counts} counts: {:?}", df.hot);
        if hot {
            assert_eq!((df.hot[0].x, df.hot[0].y, df.hot[0].kind), (40, 30, DefectKind::Hot));
        }
    }
}

/// Stuck from the clip level up, hot below it: 0.97 × 16384 = 15892.48, the same number the detector uses.
#[test]
fn the_stuck_and_hot_kinds_split_at_the_clip_level() {
    for (counts, kind) in [(8192u16, DefectKind::Hot), (15892, DefectKind::Hot), (15893, DefectKind::Stuck), (16384, DefectKind::Stuck)] {
        let mut raw = flat(80, 80, bayer(), 0);
        put(&mut raw, 40, 30, counts);
        let df = analyzed(&raw);
        assert_eq!(df.hot.len(), 1, "{counts} counts");
        assert_eq!(df.hot[0].kind, kind, "{counts} counts");
        assert!((df.hot[0].level - f32::from(counts) / RANGE).abs() < 1e-6);
    }
}

/// F37: the hot list holds what `defects::correct` can repair: nothing within MARGIN of the active area's edge.
#[test]
fn the_hot_list_stops_where_the_correction_does() {
    let (ax, ay, aw, ah) = (5usize, 4usize, 60usize, 56usize);
    let mut raw = flat(80, 70, bayer(), 0);
    raw.active_area = Rect::new(ax, ay, aw, ah);
    let inner = View::new(&raw).expect("view").inner_area();
    assert_eq!((inner.x, inner.y), (ax + 3, ay + 3));
    let (x0, x1, y0, y1) = (inner.x, inner.x + inner.width - 1, inner.y, inner.y + inner.height - 1);
    let inside = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];
    let outside = [(x0 - 1, 30), (x1 + 1, 30), (30, y0 - 1), (30, y1 + 1), (ax, ay), (ax + aw - 1, ay + ah - 1), (0, 0)];
    for (k, &(x, y)) in inside.iter().chain(&outside).enumerate() {
        put(&mut raw, x, y, 4000 + 200 * k as u16);
    }
    let df = analyzed(&raw);
    let mut listed: Vec<(usize, usize)> = df.hot.iter().map(|d| (d.x as usize, d.y as usize)).collect();
    listed.sort_unstable();
    let mut want = inside.to_vec();
    want.sort_unstable();
    assert_eq!(listed, want);
    // and everything listed is something `correct` takes
    let fixes: Vec<Fix> = df.hot.iter().map(Fix::from).collect();
    assert_eq!(crate::defects::correct(&mut raw, &fixes), fixes.len());
    // strongest first
    assert!(df.hot.windows(2).all(|w| w[0].level >= w[1].level));
}

/// A hot sample of a three-samples-a-pixel frame is listed with its own sample index.
#[test]
fn a_linear_frame_lists_the_channel_that_is_hot() {
    let mut raw = dark_linear(80, 80);
    if let RawData::U16(d) = &mut raw.data {
        d[(30 * 80 + 40) * 3 + 2] = BLACK as u16 + 6000;
    }
    let df = analyzed(&raw);
    assert_eq!(df.hot.len(), 1);
    assert_eq!((df.hot[0].x, df.hot[0].y, df.hot[0].s), (40, 30, 2));
    assert!(df.cfa.is_none());
}

/// More than MAX_HOT lit pixels is not a dark frame, exactly at MAX_HOT it is. (A 3200 × 3200 frame: 1 % of it is
/// more than MAX_HOT, so the lit pixels do not trip the percentile test, which they are below anyway at 0.02.)
#[test]
fn max_hot_lit_pixels_are_listed_and_one_more_is_refused() {
    let (w, h) = (3200usize, 3200usize);
    let mut raw = flat(w, h, bayer(), 0);
    let mut spots = Vec::with_capacity(MAX_HOT + 1);
    let mut idx = 3 * w + 3;
    while spots.len() <= MAX_HOT {
        let (x, y) = (idx % w, idx / w);
        assert!(y < h - 3, "ran out of room");
        if (3..w - 3).contains(&x) {
            spots.push((x, y));
        }
        idx += 101;
    }
    // 328 counts: 0.0200, above the 0.004 floor, under the 0.03 of the dark test
    for &(x, y) in &spots[..MAX_HOT] {
        put(&mut raw, x, y, 328);
    }
    let df = analyze(&raw).expect("exactly MAX_HOT lit pixels");
    assert_eq!(df.hot.len(), MAX_HOT);
    let (x, y) = spots[MAX_HOT];
    put(&mut raw, x, y, 328);
    let err = analyze(&raw).expect_err("one more");
    assert!(err.contains("not a dark frame") && err.contains(&MAX_HOT.to_string()), "{err}");
}

#[test]
fn analyze_says_why_it_refused() {
    let lit = mosaic(100, 80, bayer(), 1, 0.003, crate::defects::tests::sky);
    assert!(analyze(&lit).expect_err("a lit photo").contains("lens cap"));
    assert!(analyze(&flat(7, 7, bayer(), 0)).is_err());
    let mut damaged = flat(100, 100, bayer(), 0);
    damaged.data = RawData::U16(vec![0; 10]);
    assert!(analyze(&damaged).is_err());
}

// ---- the small statistics ------------------------------------------------------------------------------------------------------

#[test]
fn the_sample_standard_deviation_of_few_values() {
    assert_eq!(std_dev(&[]), 0.0);
    assert_eq!(std_dev(&[5.0]), 0.0);
    assert!((std_dev(&[1.0, 3.0]) - std::f32::consts::SQRT_2).abs() < 1e-6);
    assert_eq!(std_dev(&[2.0, 2.0, 2.0]), 0.0);
}

#[test]
fn the_dark_frame_shares_the_detectors_numbers() {
    assert_eq!(HOT_SIGMAS, 10.0);
    assert_eq!(crate::defects::MIN_LIT_EXCESS, 0.004);
    assert_eq!(crate::defects::CLIP, 0.97);
    assert_eq!(MAX_HOT, 100_000);
}
