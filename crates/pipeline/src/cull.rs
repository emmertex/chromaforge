//! Assisted culling measurements on a decoded source (any size): focus, a tiny signature for finding
//! similar shots (bursts) and the luminance-based terms of the aesthetic score are measured on a
//! fixed-size copy so scores compare across photos; clipping and the colour term read the source
//! itself (the colour term samples about 4096 of its pixels, so it does not grow with the size).
//! Also classical eyes-open heuristics. No learned models and no weights.

use lcc_raster::Rgb32f;

/// Long edge the measurements run at.
/// The long edge (px) assisted culling and the quality scanner measure at ([`crate::quality::MEASURE_EDGE`]).
pub(crate) const EDGE: usize = 512;

/// Display-ish luminance (sRGB-encoded) of `img` resampled to fit `EDGE` (box filter). Also the
/// Image Quality Scanner's starting point (`crate::quality`), so a scan and a cull of one photo
/// measure the same luminance.
pub(crate) fn luma(img: &Rgb32f) -> (Vec<f32>, usize, usize) {
    // a buffer shorter than its size claims (a hostile or damaged source) reads only what it has:
    // the scan and the cull never index past `data`, and a height far beyond the data (whose rows
    // would wrap the row arithmetic below into an endless range) is held to it too
    let have = img.data.len().max(1);
    let (w, h) = (img.width.max(1).min(have), img.height.max(1).min(have));
    let s = (EDGE as f64 / w.max(h) as f64).min(1.0);
    let (ow, oh) = (((w as f64 * s).round() as usize).max(8), ((h as f64 * s).round() as usize).max(8));
    let mut out = vec![0f32; ow * oh];
    for (y, row) in out.chunks_mut(ow).enumerate() {
        let (y0, y1) = (y * h / oh, ((y + 1) * h / oh).max(y * h / oh + 1).min(h));
        for (x, v) in row.iter_mut().enumerate() {
            let (x0, x1) = (x * w / ow, ((x + 1) * w / ow).max(x * w / ow + 1).min(w));
            let mut acc = 0.0f32;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let Some(c) = img.data.get(yy * w + xx) else { continue };
                    acc += 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
                }
            }
            let l = acc / ((y1 - y0) * (x1 - x0)).max(1) as f32;
            // (a NaN or infinite sample — a hostile or damaged source — has no tone to measure:
            // `clamp` would pass it straight through, so it is dropped rather than carried into
            // every factor that reads this luminance)
            let l = if l.is_finite() { l } else { 0.0 };
            *v = lcc_color::transfer::linear_to_srgb(l.clamp(0.0, 1.0));
        }
    }
    (out, ow, oh)
}

/// Focus 0..100: detail energy (Laplacian) of the sharpest areas — the 90th percentile of
/// 16 × 16-pixel blocks, so a sharp subject on a soft background still reads as sharp.
pub fn sharpness(img: &Rgb32f) -> f32 {
    let (l, w, h) = luma(img);
    sharpness_luma(&l, w, h)
}

/// The focus measure on a luminance copy already made ([`luma`], `w` × `h`), so the Image Quality
/// Scanner can measure its grain-smoothed luminance with the cull's own measure rather than a
/// second copy of it.
pub(crate) fn sharpness_luma(l: &[f32], w: usize, h: usize) -> f32 {
    let b = 16;
    let mut blocks = Vec::new();
    for by in (1..h.saturating_sub(1)).step_by(b) {
        for bx in (1..w.saturating_sub(1)).step_by(b) {
            let mut e = 0.0f32;
            let mut n = 0;
            for y in by..(by + b).min(h - 1) {
                for x in bx..(bx + b).min(w - 1) {
                    // (a luminance shorter than `w` × `h` claims — a hostile or damaged source, or a
                    // caller that handed over less than it said — reads only what is there)
                    let (Some(c), Some(left), Some(right), Some(up), Some(down)) =
                        (l.get(y * w + x), l.get(y * w + x - 1), l.get(y * w + x + 1), l.get((y - 1) * w + x), l.get((y + 1) * w + x))
                    else {
                        continue;
                    };
                    let lap = 4.0 * c - left - right - up - down;
                    e += lap * lap;
                    n += 1;
                }
            }
            if n > 0 {
                blocks.push(e / n as f32);
            }
        }
    }
    if blocks.is_empty() {
        return 0.0;
    }
    let k = (blocks.len() as f32 * 0.9) as usize;
    let k = k.min(blocks.len() - 1);
    let (_, v, _) = blocks.select_nth_unstable_by(k, f32::total_cmp);
    // map energy to 0..100: a crisp, ordinary photo at 512 px reads ≈ 50–80 (calibrated on the
    // CC0 corpus), soft ones well below
    100.0 * (1.0 - (-*v / 0.012).exp())
}

/// Share of clipped pixels (crushed blacks + blown highlights), 0..1.
pub fn clipped(img: &Rgb32f) -> f32 {
    let n = img.data.len().max(1);
    let c = img.data.iter().filter(|p| p.iter().any(|v| *v >= 0.985) || p.iter().all(|v| *v <= 0.002)).count();
    c as f32 / n as f32
}

/// A tiny look-alike signature: 8 × 8 luminance, normalised to zero mean and unit norm.
pub fn signature(img: &Rgb32f) -> [f32; 64] {
    let (l, w, h) = luma(img);
    let mut s = [0f32; 64];
    for (i, v) in s.iter_mut().enumerate() {
        let (cx, cy) = (i % 8, i / 8);
        let (x0, x1) = (cx * w / 8, (cx + 1) * w / 8);
        let (y0, y1) = (cy * h / 8, (cy + 1) * h / 8);
        let mut acc = 0.0;
        for y in y0..y1 {
            for x in x0..x1 {
                acc += l[y * w + x];
            }
        }
        *v = acc / ((x1 - x0) * (y1 - y0)).max(1) as f32;
    }
    let mean = s.iter().sum::<f32>() / 64.0;
    s.iter_mut().for_each(|v| *v -= mean);
    let norm = s.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
    s.iter_mut().for_each(|v| *v /= norm);
    s
}

/// Similarity of two signatures: 1 = the same picture, 0 = unrelated.
pub fn similarity(a: &[f32; 64], b: &[f32; 64]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>().clamp(-1.0, 1.0)
}

/// How much each term of [`aesthetic`] counts, in the order sharpness, exposure, contrast, clipping, colour, rule of thirds:
/// a convex combination (the weights sum to 1), so a picture's score is its terms' weighted mean and no weight is a
/// hidden scale.
const AESTHETIC_WEIGHTS: [f32; 6] = [0.28, 0.22, 0.18, 0.16, 0.10, 0.06];

/// Mean `|R - G| + |G - B|` at which a picture's colour counts fully in [`aesthetic`] (a vivid picture), linear light.
const COLOUR_FULL: f32 = 0.4;

/// Classical aesthetic, 1..10 (NIMA-like scale): sharpness, exposure, contrast, colour, a weak
/// rule-of-thirds term. Honest about being a heuristic, not a trained head.
pub fn aesthetic(img: &Rgb32f) -> f32 {
    let (l, w, h) = luma(img);
    let n = l.len().max(1) as f32;
    let mean = l.iter().sum::<f32>() / n;
    let var = l
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f32>()
        / n;
    let contrast = var.sqrt().clamp(0.0, 0.5) / 0.5;
    let exposure = 1.0 - (mean - 0.45).abs().clamp(0.0, 0.45) / 0.45;
    let clip = 1.0 - clipped(img).clamp(0.0, 1.0);
    let sharp = (sharpness(img) / 100.0).clamp(0.0, 1.0);
    let (iw, ih) = (img.width.max(1), img.height.max(1));
    let step = (iw.saturating_mul(ih) / 4096).max(1);
    let mut chroma = 0.0f32;
    let mut cn = 0u32;
    for p in img.data.iter().step_by(step) {
        // (a NaN or infinite sample has no colour to measure: skipped, as `luma` drops it, so one bad
        // pixel cannot turn the whole score into NaN)
        if p.iter().all(|v| v.is_finite()) {
            chroma += (p[0] - p[1]).abs() + (p[1] - p[2]).abs();
            cn += 1;
        }
    }
    let colour = (chroma / cn.max(1) as f32 / COLOUR_FULL).clamp(0.0, 1.0);
    let thirds = rule_of_thirds(&l, w, h);
    let terms = [sharp, exposure, contrast, clip, colour, thirds];
    let s: f32 = AESTHETIC_WEIGHTS.iter().zip(terms).map(|(w, t)| w * t).sum();
    (1.0 + 9.0 * s.clamp(0.0, 1.0)).clamp(1.0, 10.0)
}

/// The cull score from which a photo is a clear keeper: five stars, and a suggested Pick.
const KEEPER_FROM: f32 = 0.70;
/// The cull score below which a photo is a one-star reject: a suggested Reject.
const REJECT_BELOW: f32 = 0.25;

/// Suggested star rating 1..=5 from the combined cull score: bulk-culling starting points, not
/// verdicts — the engine only applies them to unrated photos. Thresholds on [`cull_score`]: a clear keeper
/// ([`KEEPER_FROM`], 0.70) is 5, then 4 from 0.55, 3 from 0.40, 2 from [`REJECT_BELOW`] (0.25) and 1 star below it
/// (each cut belongs to the higher rating).
/// `None` for a score that is not a number: no measurement is no suggestion (it must not read as one star).
pub fn suggested_stars(score: f32) -> Option<u8> {
    if score.is_nan() {
        return None;
    }
    let s = score.clamp(0.0, 1.0);
    Some(if s >= KEEPER_FROM {
        5
    } else if s >= 0.55 {
        4
    } else if s >= 0.40 {
        3
    } else if s >= REJECT_BELOW {
        2
    } else {
        1
    })
}

/// Suggested Pick / Reject flag from the combined cull score: the worst shots (below [`REJECT_BELOW`]) are
/// rejected, the clear keepers (at least [`KEEPER_FROM`]) picked, and everything between is left alone for
/// the user. The cuts of [`suggested_stars`]: one star is a reject, five a pick.
#[must_use]
pub fn suggested_flag(score: f32) -> u8 {
    // 0 = no flag, 1 = pick, 2 = reject (numbers, not `lcc_catalog::Flag`: this crate sits below
    // the catalog and must not depend on it)
    // (the cuts are the star ladder's: one source for where a keeper begins and where a reject ends)
    match suggested_stars(score) {
        Some(5) => 1,
        Some(1) => 2,
        _ => 0,
    }
}

/// What a photo whose eyes were not measured (no face, no model) counts as in [`cull_score`]: a
/// neutral middle value, so the missing term neither lifts nor sinks the score. It is only the score's
/// stand-in; the photo's `eyes_open` stays unknown.
const NEUTRAL_EYES: f32 = 0.55;

/// Combined 0..1 cull score from classical measures (no personal model). `None` when a measure is
/// not a number (the score would be NaN, which no suggestion or stored value may carry).
pub fn cull_score(sharp: f32, clip: f32, best: bool, grouped: bool, eyes: Option<f32>, aesthetic_10: f32) -> Option<f32> {
    let focus = (sharp / 100.0).clamp(0.0, 1.0);
    let clean = 1.0 - clip.clamp(0.0, 1.0);
    let burst = if grouped { if best { 1.0 } else { 0.35 } } else { 0.75 };
    let eyes_t = eyes.unwrap_or(NEUTRAL_EYES);
    let aes = ((aesthetic_10 - 1.0) / 9.0).clamp(0.0, 1.0);
    let score = (0.34 * focus + 0.18 * clean + 0.18 * burst + 0.15 * eyes_t + 0.15 * aes).clamp(0.0, 1.0);
    score.is_finite().then_some(score)
}

/// Eyes-open 0..1 from the face model's five-point landmarks on a luma image: local contrast around each eye.
/// Five-point landmarks cannot measure eyelid gap; this is an honest pupil/iris contrast heuristic.
/// `landmarks` are fractions of width/height (y down); the first two are the eyes.
pub fn eyes_open(img: &Rgb32f, landmarks: &[(f32, f32)]) -> Option<f32> {
    let eyes = match landmarks.get(0..2) {
        Some(e) if e.iter().all(|(x, y)| x.is_finite() && y.is_finite()) => e,
        _ => return None,
    };
    let (l, w, h) = luma(img);
    if w < 8 || h < 8 {
        return None;
    }
    let mut scores = [0.0f32; 2];
    for (i, (x, y)) in eyes.iter().enumerate() {
        if let Some(slot) = scores.get_mut(i) {
            *slot = eye_contrast(&l, w, h, *x, *y);
        }
    }
    Some(((scores[0] + scores[1]) * 0.35 + scores[0].min(scores[1]) * 0.30).clamp(0.0, 1.0))
}

fn rule_of_thirds(l: &[f32], w: usize, h: usize) -> f32 {
    if w < 8 || h < 8 {
        return 0.5;
    }
    let mut at = 0.0f32;
    let mut centre = 0.0f32;
    let mut n_at = 0u32;
    let mut n_c = 0u32;
    let (t1x, t2x, t1y, t2y) = (w / 3, (2 * w) / 3, h / 3, (2 * h) / 3);
    let r = (w.min(h) / 10).max(1);
    let acc = |x0: usize, y0: usize, out: &mut f32, n: &mut u32| {
        for y in y0.saturating_sub(r)..(y0 + r + 1).min(h) {
            for x in x0.saturating_sub(r)..(x0 + r + 1).min(w) {
                if let Some(v) = l.get(y.saturating_mul(w).saturating_add(x)) {
                    *out += *v;
                    *n += 1;
                }
            }
        }
    };
    acc(t1x, t1y, &mut at, &mut n_at);
    acc(t2x, t1y, &mut at, &mut n_at);
    acc(t1x, t2y, &mut at, &mut n_at);
    acc(t2x, t2y, &mut at, &mut n_at);
    acc(w / 2, h / 2, &mut centre, &mut n_c);
    let a = at / n_at.max(1) as f32;
    let c = centre / n_c.max(1) as f32;
    (0.55 + 0.45 * (a - c).abs().clamp(0.0, 0.4) / 0.4).clamp(0.0, 1.0)
}

fn eye_contrast(l: &[f32], w: usize, h: usize, nx: f32, ny: f32) -> f32 {
    let x = ((nx.clamp(0.0, 1.0) * w as f32).round() as usize).min(w.saturating_sub(1));
    let y = ((ny.clamp(0.0, 1.0) * h as f32).round() as usize).min(h.saturating_sub(1));
    let r = (w.min(h) / 16).max(2);
    let mut sum = 0.0f32;
    let mut sum2 = 0.0f32;
    let mut n = 0u32;
    let mut centre = 0.0f32;
    let mut cn = 0u32;
    let cr = (r / 3).max(1);
    for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
        for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
            if let Some(v) = l.get(yy.saturating_mul(w).saturating_add(xx)) {
                sum += *v;
                sum2 += *v * *v;
                n += 1;
                if yy.abs_diff(y) <= cr && xx.abs_diff(x) <= cr {
                    centre += *v;
                    cn += 1;
                }
            }
        }
    }
    if n < 4 {
        return 0.5;
    }
    let mean = sum / n as f32;
    let var = (sum2 / n as f32 - mean * mean).max(0.0);
    let ring = var.sqrt().clamp(0.0, 0.25) / 0.25;
    let pupil = if cn > 0 { (mean - centre / cn as f32).clamp(0.0, 0.4) / 0.4 } else { 0.0 };
    (0.55 * ring + 0.45 * pupil).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blur(img: &Rgb32f, r: usize) -> Rgb32f {
        let (w, h) = (img.width, img.height);
        let mut out = img.clone();
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0f32; 3];
                let mut n = 0.0;
                for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                    for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                        let c = img.data[yy * w + xx];
                        acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                        n += 1.0;
                    }
                }
                out.data[y * w + x] = acc.map(|v| v / n);
            }
        }
        out
    }

    #[test]
    fn blur_lowers_focus_and_signatures_match() {
        let img = lcc_scenes::demo_library()[0].render(480, 320);
        let soft = blur(&img, 4);
        let (a, b) = (sharpness(&img), sharpness(&soft));
        assert!(a > b + 10.0, "sharp {a} vs blurred {b}");
        assert!(similarity(&signature(&img), &signature(&soft)) > 0.95, "the same picture");
        let other = lcc_scenes::demo_library()[5].render(480, 320);
        assert!(similarity(&signature(&img), &signature(&other)) < 0.9);
        assert!(clipped(&img) < 0.5);
        let aest = aesthetic(&img);
        assert!((1.0..=10.0).contains(&aest), "{aest}");
        assert!(cull_score(80.0, 0.01, true, true, Some(0.9), aest) > cull_score(20.0, 0.4, false, true, Some(0.1), 2.0));
    }

    /// The largest `f32` below / the smallest above `x` (positive, finite `x`).
    fn below(x: f32) -> f32 {
        f32::from_bits(x.to_bits() - 1)
    }
    fn above(x: f32) -> f32 {
        f32::from_bits(x.to_bits() + 1)
    }

    /// Every cut of the star ladder, at / just below / just above: a cut belongs to the higher
    /// rating (`>=`), and the ladder stays inside 1..=5 with the extremes at the ends.
    #[test]
    fn every_star_cut_belongs_to_the_higher_rating() {
        for (cut, stars) in [(0.25f32, 2u8), (0.40, 3), (0.55, 4), (0.70, 5)] {
            assert_eq!(suggested_stars(below(cut)), Some(stars - 1), "just below {cut}");
            assert_eq!(suggested_stars(cut), Some(stars), "at {cut}");
            assert_eq!(suggested_stars(above(cut)), Some(stars), "just above {cut}");
        }
        assert_eq!(suggested_stars(0.0), Some(1));
        assert_eq!(suggested_stars(1.0), Some(5));
        // out-of-range scores are clamped, not panicked on
        assert_eq!(suggested_stars(-1.0), Some(1));
        assert_eq!(suggested_stars(2.0), Some(5));
        assert_eq!(suggested_stars(f32::INFINITY), Some(5));
        assert_eq!(suggested_stars(f32::NEG_INFINITY), Some(1));
    }

    /// The flag cuts: a score of 0.70 is picked and one just below it is not; 0.25 is left alone and
    /// one just below it is rejected.
    #[test]
    fn the_pick_and_reject_cuts_at_below_and_above() {
        assert_eq!(suggested_flag(below(0.70)), 0);
        assert_eq!(suggested_flag(0.70), 1, "0.70 is a pick");
        assert_eq!(suggested_flag(above(0.70)), 1);
        assert_eq!(suggested_flag(below(0.25)), 2, "just under 0.25 is a reject");
        assert_eq!(suggested_flag(0.25), 0, "0.25 is the user's call");
        assert_eq!(suggested_flag(above(0.25)), 0);
        assert_eq!(suggested_flag(0.40), 0);
        assert_eq!(suggested_flag(0.5), 0);
        assert_eq!(suggested_flag(0.0), 2, "the worst is rejected");
        assert_eq!(suggested_flag(1.0), 1, "the best is picked");
    }

    /// The flag and the stars share their thresholds (documented): one star is a reject, five a
    /// pick, nothing between flags, over the whole range.
    #[test]
    fn flags_agree_with_the_star_ladder() {
        let mut last = 0;
        for i in 0..=1000u32 {
            let score = i as f32 / 1000.0;
            let stars = suggested_stars(score).expect("a number has stars");
            assert!((1..=5).contains(&stars));
            assert!(stars >= last, "stars fall at {score}");
            last = stars;
            let want = match stars {
                1 => 2,
                5 => 1,
                _ => 0,
            };
            assert_eq!(suggested_flag(score), want, "score {score}, {stars} stars");
        }
    }

    /// A score that is not a number suggests nothing: no stars (they must not read as one star and
    /// be written as a rating) and no flag.
    #[test]
    fn nan_scores_suggest_nothing() {
        assert_eq!(suggested_flag(f32::NAN), 0);
        assert_eq!(suggested_stars(f32::NAN), None);
    }

    /// A measure that is not a number gives no score at all, so nothing downstream suggests from it.
    #[test]
    fn a_nan_measure_gives_no_cull_score() {
        let ok = cull_score(60.0, 0.05, false, false, Some(0.6), 5.0);
        assert!(ok.is_some_and(|s| (0.0..=1.0).contains(&s)));
        assert_eq!(cull_score(f32::NAN, 0.05, false, false, Some(0.6), 5.0), None, "sharpness");
        assert_eq!(cull_score(60.0, f32::NAN, false, false, Some(0.6), 5.0), None, "clipping");
        assert_eq!(cull_score(60.0, 0.05, false, false, Some(f32::NAN), 5.0), None, "eyes");
        assert_eq!(cull_score(60.0, 0.05, false, false, Some(0.6), f32::NAN), None, "aesthetic");
        // infinite measures are clamped like out-of-range ones
        assert!(cull_score(f32::INFINITY, 0.05, false, false, None, f32::INFINITY).is_some_and(f32::is_finite));
    }

    /// Burst membership moves the score the way the culling strip means it: the best of a burst
    /// outranks a photo that is in no burst, which outranks a burst's also-ran.
    #[test]
    fn a_burst_also_ran_scores_below_the_best_and_below_a_single() {
        let score = |best, grouped| cull_score(60.0, 0.05, best, grouped, Some(0.6), 5.0).expect("a score");
        let (best, single, also_ran) = (score(true, true), score(false, false), score(false, true));
        assert!(best > single, "best {best} vs single {single}");
        assert!(single > also_ran, "single {single} vs also-ran {also_ran}");
    }

    /// A photo whose eyes were not measured is scored as a middle value: better than one with
    /// closed eyes, worse than one with open eyes, never the same as either extreme.
    #[test]
    fn unmeasured_eyes_count_as_neither_open_nor_shut() {
        let score = |eyes| cull_score(60.0, 0.05, false, false, eyes, 5.0).expect("a score");
        let (shut, unknown, open) = (score(Some(0.0)), score(None), score(Some(1.0)));
        assert!(shut < unknown && unknown < open, "{shut} < {unknown} < {open}");
    }

    fn flat(w: usize, h: usize, px: [f32; 3]) -> Rgb32f {
        Rgb32f { width: w, height: h, data: vec![px; w * h] }
    }

    /// Every measure of `img` is finite and in its range, and nothing panics.
    fn assert_sane(img: &Rgb32f, what: &str) {
        let sharp = sharpness(img);
        assert!(sharp.is_finite() && (0.0..=100.0).contains(&sharp), "{what}: sharpness {sharp}");
        let aest = aesthetic(img);
        assert!(aest.is_finite() && (1.0..=10.0).contains(&aest), "{what}: aesthetic {aest}");
        let clip = clipped(img);
        assert!(clip.is_finite() && (0.0..=1.0).contains(&clip), "{what}: clipped {clip}");
        let (l, w, h) = luma(img);
        assert!(w >= 8 && h >= 8 && l.len() == w * h, "{what}: luma shape");
        assert!(l.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{what}: luma values");
        assert!(signature(img).iter().all(|v| v.is_finite()), "{what}: signature");
    }

    /// A NaN or infinite sample (a hostile or damaged source) is dropped, not carried into the
    /// luminance, the focus, the aesthetic or the signature.
    #[test]
    fn a_nan_or_infinite_pixel_does_not_poison_the_measures() {
        for (name, bad) in [
            ("NaN", [f32::NAN; 3]),
            ("one NaN channel", [0.5, f32::NAN, 0.5]),
            ("inf", [f32::INFINITY; 3]),
            ("inf and -inf", [f32::INFINITY, f32::NEG_INFINITY, 0.0]),
        ] {
            // 64 × 64 = 4096 pixels: the colour term looks at every one, so it meets the bad pixel too
            let mut img = flat(64, 64, [0.4, 0.5, 0.3]);
            img.data[64 * 20 + 30] = bad;
            assert_sane(&img, name);
            let clean = aesthetic(&flat(64, 64, [0.4, 0.5, 0.3]));
            let hit = aesthetic(&img);
            assert!((clean - hit).abs() < 1.0, "{name}: one pixel moved the aesthetic {clean} -> {hit}");
        }
        // an image of nothing but NaN still measures (as black), it does not turn into NaN
        assert_sane(&flat(32, 32, [f32::NAN; 3]), "all NaN");
    }

    /// Zero-size and short-buffer images (the buffer shorter than the size claims) measure without
    /// panicking, even with a size whose pixel count would overflow.
    #[test]
    fn empty_and_short_images_measure_without_panicking() {
        assert_sane(&Rgb32f { width: 0, height: 0, data: Vec::new() }, "0 x 0");
        assert_sane(&Rgb32f { width: 0, height: 40, data: Vec::new() }, "0 wide");
        assert_sane(&Rgb32f { width: 40, height: 0, data: Vec::new() }, "0 tall");
        assert_sane(&Rgb32f { width: 100, height: 100, data: vec![[0.5; 3]; 30] }, "short buffer");
        assert_sane(&Rgb32f { width: 100, height: 100, data: Vec::new() }, "no data");
        assert_sane(&Rgb32f { width: usize::MAX, height: 3, data: vec![[0.5; 3]; 10] }, "overflowing size");
        assert_sane(&Rgb32f { width: 3, height: usize::MAX, data: vec![[0.5; 3]; 10] }, "overflowing height");
    }

    #[test]
    fn eyes_open_needs_two_landmarks_and_is_in_range() {
        let img = lcc_scenes::demo_library()[0].render(240, 160);
        assert!(eyes_open(&img, &[]).is_none());
        assert!(eyes_open(&img, &[(0.3, 0.4)]).is_none());
        let s = eyes_open(&img, &[(0.35, 0.4), (0.62, 0.4)]).expect("two eyes");
        assert!((0.0..=1.0).contains(&s), "{s}");
        // a landmark that is not a number is no landmark
        assert!(eyes_open(&img, &[(f32::NAN, 0.4), (0.62, 0.4)]).is_none());
    }

    /// The aesthetic score is a weighted mean of its terms: the weights sum to one, so a term is never counted for more
    /// than its share and the 1..10 scale is not stretched by one that is too large.
    #[test]
    fn the_aesthetic_weights_are_a_convex_combination_led_by_sharpness() {
        let sum: f32 = AESTHETIC_WEIGHTS.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6, "the weights sum to {sum}");
        assert!(AESTHETIC_WEIGHTS.iter().all(|w| *w > 0.0));
        let lead = AESTHETIC_WEIGHTS.iter().copied().fold(f32::MIN, f32::max);
        assert_eq!(AESTHETIC_WEIGHTS[0], lead, "sharpness counts most");
    }

    /// A flat picture of the given mean colourfulness `|R - G| + |G - B|` and the same luminance (0.45), so the colour term
    /// is the only one that differs between two of them.
    fn flat_of_colourfulness(chroma: f32) -> Rgb32f {
        // offset (a, -0.38746 a, 0) from grey has no luminance (0.2627 a = 0.678 * 0.38746 a) and colourfulness 1.774 a
        let a = chroma / 1.774;
        let c = [0.45 + a, 0.45 - 0.38746 * a, 0.45];
        Rgb32f::from_fn(64, 64, |_, _| c)
    }

    /// A vivid picture counts its colour fully, a dull one only in part: the score rises with colourfulness until a vivid
    /// picture and stays there for any more (the colour term saturates; a scale too generous would still be counting a
    /// vivid picture short of full).
    #[test]
    fn a_vivid_picture_gets_the_whole_colour_term_and_a_dull_one_less() {
        let (dull, middling, vivid, vivider) = (
            aesthetic(&flat_of_colourfulness(0.1)),
            aesthetic(&flat_of_colourfulness(0.25)),
            aesthetic(&flat_of_colourfulness(0.45)),
            aesthetic(&flat_of_colourfulness(0.7)),
        );
        assert!(dull < middling && middling < vivid, "{dull} {middling} {vivid}");
        assert!((vivid - vivider).abs() < 1e-4, "a vivid picture is at the top of the colour scale already: {vivid} against {vivider}");
    }
}
