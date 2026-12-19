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

/// Runs smaller than this keep [`suggested_stars`] as they are: too few photos to rank against each other.
const SPREAD_MIN_PHOTOS: usize = 5;

/// The share of a run's photos (best first) that each star rank takes when [`spread_stars`] spreads it: 15 % five
/// stars, 25 % four, 30 % three, 20 % two, the last 10 % one.
const SPREAD_SHARES: [(u8, f32); 4] = [(5, 0.15), (4, 0.40), (3, 0.70), (2, 0.90)];

/// How far below its own [`suggested_stars`] the rank may take a photo: a technically good photo ranked low in a
/// strong run drops to three stars at most, never to a reject.
const SPREAD_MAX_DROP: u8 = 2;

/// Suggested stars for every photo of one culling run, spread by rank (issue #1769): fixed cuts put most of a good
/// folder at five stars (132 of 191 in the report), which hardly separates the photos. Each photo's stars are its rank
/// in the run ([`SPREAD_SHARES`]), never above its own [`suggested_stars`] and at most [`SPREAD_MAX_DROP`] below it, so
/// a weak run is not lifted and a strong one is not rejected. Equal scores share the better rank. Runs of fewer than
/// [`SPREAD_MIN_PHOTOS`] scored photos, and photos without a score, keep [`suggested_stars`].
#[must_use]
pub fn spread_stars(scores: &[Option<f32>]) -> Vec<Option<u8>> {
    let own: Vec<Option<u8>> = scores.iter().map(|s| s.and_then(suggested_stars)).collect();
    let mut ranked: Vec<(usize, f32)> =
        scores.iter().enumerate().filter_map(|(i, s)| s.filter(|v| !v.is_nan()).map(|v| (i, v.clamp(0.0, 1.0)))).collect();
    let n = ranked.len();
    if n < SPREAD_MIN_PHOTOS {
        return own;
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut out = own.clone();
    let mut tie_rank = 0usize;
    for (pos, &(i, v)) in ranked.iter().enumerate() {
        if pos == 0 || ranked.get(pos - 1).is_none_or(|p| p.1 != v) {
            tie_rank = pos;
        }
        // the share of the run ranked above this photo
        let above = tie_rank as f32 / n as f32;
        let rank_stars = SPREAD_SHARES.iter().find(|(_, upto)| above < *upto).map_or(1, |(stars, _)| *stars);
        if let (Some(slot), Some(Some(own_stars))) = (out.get_mut(i), own.get(i)) {
            let floor = own_stars.saturating_sub(SPREAD_MAX_DROP).max(1);
            *slot = Some(rank_stars.max(floor).min(*own_stars));
        }
    }
    out
}

/// The suggested flag (0 none, 1 pick, 2 reject) once a run's stars are spread: a Pick is a photo [`spread_stars`] left
/// at five stars, a Reject one whose own score is a reject ([`suggested_flag`]); the rank alone never rejects a photo.
#[must_use]
pub fn spread_flag(score: f32, spread: Option<u8>) -> u8 {
    match (suggested_flag(score), spread) {
        (2, _) => 2,
        (1, Some(5)) => 1,
        _ => 0,
    }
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

/// Share of underexposed / overexposed severity (0..100 each; 0 = clean, 100 = severely lost).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExposureIssues {
    /// Severity of shadow crushing / dark exposure (0..100).
    pub underexposed: f32,
    /// Severity of highlight clipping / blown exposure (0..100).
    pub overexposed: f32,
    /// Share of pixels at or below near-black (0..1).
    pub dark_share: f32,
    /// Share of pixels at or above near-white (0..1).
    pub bright_share: f32,
    /// Mean sRGB luminance (0..1).
    pub mean_luma: f32,
}

/// Complete single-pass classical measurements for Assisted Culling (`measure_frame`).
#[derive(Clone, Debug, PartialEq)]
pub struct FrameCullMetrics {
    /// Whole-frame 90th-percentile block focus score (0..100).
    pub frame_focus: f32,
    /// Face-aware subject focus score (0..100); equals `frame_focus` when no face box is measurable.
    pub subject_focus: f32,
    /// True when `subject_focus` was measured inside detected face boxes rather than the whole frame.
    pub face_aware: bool,
    /// Share of clipped pixels (crushed blacks + blown highlights, 0..1).
    pub clipped: f32,
    /// Under- and over-exposure severities (0..100).
    pub exposure: ExposureIssues,
    /// Likelihood of an accidental capture (lens-cap, pocket, blank, uniform smear), 0..100.
    pub misfire: f32,
    /// Likelihood of a document, receipt, whiteboard, or screen capture (dampened when faces exist), 0..100.
    pub document: f32,
    /// Classical aesthetic heuristic (1..10).
    pub aesthetic: f32,
    /// Zero-mean unit-norm 8 × 8 luminance signature for burst / near-duplicate similarity.
    pub signature: [f32; 64],
    /// Per-face focus measurements matching the input `face_boxes` order (`None` when a box is too small).
    pub face_sharpness: Vec<Option<f32>>,
    /// Per-face upper eye-band focus scores matching the input `face_boxes` order (`None` when too small).
    pub eye_band_sharpness: Vec<Option<f32>>,
}

/// Minimum side (pixels on the `EDGE` luminance plane) for a face crop to yield a reliable score.
const MIN_FACE_PX: usize = 8;
/// Maximum number of face boxes measured per frame (guards against runaway region lists).
const MAX_CULL_FACES: usize = 64;

#[inline]
fn finite_clamp(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { lo }
}

fn signature_luma(l: &[f32], w: usize, h: usize) -> [f32; 64] {
    let mut s = [0f32; 64];
    for (i, v) in s.iter_mut().enumerate() {
        let (cx, cy) = (i % 8, i / 8);
        let (x0, x1) = (cx * w / 8, (cx + 1) * w / 8);
        let (y0, y1) = (cy * h / 8, (cy + 1) * h / 8);
        let mut acc = 0.0f32;
        let mut n = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                if let Some(px) = l.get(y.saturating_mul(w).saturating_add(x)) {
                    acc += *px;
                    n += 1;
                }
            }
        }
        *v = acc / n.max(1) as f32;
    }
    let mean = s.iter().sum::<f32>() / 64.0;
    s.iter_mut().for_each(|v| *v -= mean);
    let norm = s.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 1e-6 && norm.is_finite() {
        s.iter_mut().for_each(|v| *v = finite_clamp(*v / norm, -1.0, 1.0));
    } else {
        s.fill(0.0);
    }
    s
}

/// Pack a unit-norm 8 × 8 signature into 64 bytes (full 8-bit dynamic range, re-normalized on read).
pub fn quantize_signature(sig: &[f32; 64]) -> Vec<u8> {
    let max_abs = sig.iter().copied().filter(|v| v.is_finite()).map(f32::abs).fold(0.0f32, f32::max);
    if max_abs <= 1e-6 {
        return vec![128u8; 64];
    }
    sig.iter()
        .map(|&v| {
            let scaled = if v.is_finite() { (v / max_abs) * 127.0 } else { 0.0 };
            (scaled.round() + 128.0).clamp(0.0, 255.0) as u8
        })
        .collect()
}

/// Restore a zero-mean unit-norm 8 × 8 signature from [`quantize_signature`].
pub fn dequantize_signature(bytes: &[u8]) -> Option<[f32; 64]> {
    if bytes.len() != 64 {
        return None;
    }
    let mut s = [0f32; 64];
    for (dst, &b) in s.iter_mut().zip(bytes.iter()) {
        *dst = b as f32 - 128.0;
    }
    let mean = s.iter().sum::<f32>() / 64.0;
    s.iter_mut().for_each(|v| *v -= mean);
    let norm = s.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 1e-6 && norm.is_finite() {
        s.iter_mut().for_each(|v| *v = finite_clamp(*v / norm, -1.0, 1.0));
    } else {
        s.fill(0.0);
    }
    Some(s)
}

/// Mean HSV-like saturation of `img` (sampled on a stride so large inputs stay fast), 0..1.
fn mean_saturation(img: &Rgb32f) -> f32 {
    if img.data.is_empty() {
        return 0.0;
    }
    let step = (img.data.len() / 16_384).max(1);
    let mut sum = 0.0f32;
    let mut n = 0u32;
    for c in img.data.iter().step_by(step) {
        let r = finite_clamp(c[0], 0.0, 1.0);
        let g = finite_clamp(c[1], 0.0, 1.0);
        let b = finite_clamp(c[2], 0.0, 1.0);
        let sr = lcc_color::transfer::linear_to_srgb(r);
        let sg = lcc_color::transfer::linear_to_srgb(g);
        let sb = lcc_color::transfer::linear_to_srgb(b);
        let hi = sr.max(sg).max(sb);
        let lo = sr.min(sg).min(sb);
        if hi > 0.04 {
            sum += (hi - lo) / hi;
        }
        n += 1;
    }
    finite_clamp(sum / n.max(1) as f32, 0.0, 1.0)
}

/// Exposure issue severities (underexposure and overexposure, each 0..100).
pub fn exposure_issues(img: &Rgb32f) -> ExposureIssues {
    let (l, _, _) = luma(img);
    exposure_issues_luma(&l)
}

fn exposure_issues_luma(l: &[f32]) -> ExposureIssues {
    if l.is_empty() {
        return ExposureIssues::default();
    }
    let mut hist = [0u32; 64];
    let mut sum = 0.0f32;
    let mut crushed = 0u32;
    let mut very_dark = 0u32;
    let mut blown = 0u32;
    let mut very_bright = 0u32;
    for &raw in l {
        let v = finite_clamp(raw, 0.0, 1.0);
        sum += v;
        if v <= 0.04 {
            crushed += 1;
        }
        if v <= 0.14 {
            very_dark += 1;
        }
        if v >= 0.96 {
            blown += 1;
        }
        if v >= 0.88 {
            very_bright += 1;
        }
        let bin = ((v * 63.0).round() as usize).min(63);
        if let Some(slot) = hist.get_mut(bin) {
            *slot = slot.saturating_add(1);
        }
    }
    let n = l.len() as f32;
    let mean = sum / n;
    let dark_share = crushed as f32 / n;
    let very_dark_share = very_dark as f32 / n;
    let bright_share = blown as f32 / n;
    let very_bright_share = very_bright as f32 / n;

    let pct = |q: f32| -> f32 {
        let target = (q * n) as u32;
        let mut acc = 0u32;
        for (i, &c) in hist.iter().enumerate() {
            acc = acc.saturating_add(c);
            if acc >= target {
                return i as f32 / 63.0;
            }
        }
        1.0
    };
    let p10 = pct(0.10);
    let p90 = pct(0.90);

    // Underexposure: combine crushed blacks, dark mass, low average tone, and absence of bright subject detail.
    let low_mean = ((0.28 - mean) / 0.28).clamp(0.0, 1.0);
    let low_p90 = ((0.45 - p90) / 0.45).clamp(0.0, 1.0);
    let crush_term = ((dark_share - 0.10) / 0.60).clamp(0.0, 1.0);
    let dark_term = ((very_dark_share - 0.35) / 0.55).clamp(0.0, 1.0);
    let under = (0.34 * crush_term + 0.24 * dark_term + 0.24 * low_mean + 0.18 * low_p90) * 100.0;

    // Overexposure: combine blown highlights, very bright mass, high average tone, and absence of shadow anchor.
    let high_mean = ((mean - 0.72) / 0.28).clamp(0.0, 1.0);
    let high_p10 = ((p10 - 0.55) / 0.45).clamp(0.0, 1.0);
    let blow_term = ((bright_share - 0.08) / 0.55).clamp(0.0, 1.0);
    let bright_term = ((very_bright_share - 0.35) / 0.55).clamp(0.0, 1.0);
    let over = (0.36 * blow_term + 0.24 * bright_term + 0.22 * high_mean + 0.18 * high_p10) * 100.0;

    ExposureIssues {
        underexposed: finite_clamp(under, 0.0, 100.0),
        overexposed: finite_clamp(over, 0.0, 100.0),
        dark_share: finite_clamp(dark_share, 0.0, 1.0),
        bright_share: finite_clamp(bright_share, 0.0, 1.0),
        mean_luma: finite_clamp(mean, 0.0, 1.0),
    }
}

/// Likelihood (0..100) that `img` is an accidental capture (lens cap, pocket, blank frame,
/// or featureless floor/wall motion smear). Classical zero-model heuristic.
pub fn misfire_score(img: &Rgb32f, has_sharp_face: bool) -> f32 {
    let (l, w, h) = luma(img);
    let sharp = sharpness_luma(&l, w, h);
    misfire_luma(&l, w, h, sharp, has_sharp_face)
}

fn misfire_luma(l: &[f32], w: usize, h: usize, sharp: f32, has_sharp_face: bool) -> f32 {
    if l.is_empty() || w < 4 || h < 4 {
        return 0.0;
    }
    let n = l.len() as f32;
    let mut sum = 0.0f32;
    let mut sum2 = 0.0f32;
    for &raw in l {
        let v = finite_clamp(raw, 0.0, 1.0);
        sum += v;
        sum2 += v * v;
    }
    let mean = sum / n;
    let std_dev = (sum2 / n - mean * mean).max(0.0).sqrt();

    // Share of pixels with meaningful gradient magnitude.
    let mut edge_hits = 0u32;
    let mut edge_total = 0u32;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let (Some(&left), Some(&right), Some(&up), Some(&down)) =
                (l.get(y * w + x - 1), l.get(y * w + x + 1), l.get((y - 1) * w + x), l.get((y + 1) * w + x))
            else {
                continue;
            };
            let g = (right - left).abs() + (down - up).abs();
            if g > 0.08 {
                edge_hits += 1;
            }
            edge_total += 1;
        }
    }
    let edge_share = edge_hits as f32 / edge_total.max(1) as f32;

    // Flat pitch-black (lens cap / pocket) or flat blown white.
    let flat = ((0.065 - std_dev) / 0.065).clamp(0.0, 1.0);
    let lens_cap = ((0.09 - mean) / 0.09).clamp(0.0, 1.0) * flat;
    let blank_white = ((mean - 0.91) / 0.09).clamp(0.0, 1.0) * flat;

    // Uniform / featureless pocket or severe global motion smear.
    let soft = ((18.0 - sharp) / 18.0).clamp(0.0, 1.0);
    let low_var = ((0.09 - std_dev) / 0.09).clamp(0.0, 1.0);
    let no_edges = ((0.025 - edge_share) / 0.025).clamp(0.0, 1.0);
    let featureless = 0.42 * soft + 0.33 * low_var + 0.25 * no_edges;

    // Extreme blur across the whole frame with almost no sharp edges (camera dropped / shutter bumped).
    let extreme_blur = ((7.5 - sharp) / 7.5).clamp(0.0, 1.0) * no_edges;

    let mut score = (lens_cap * 100.0).max(blank_white * 96.0).max(featureless * 88.0).max(extreme_blur * 82.0);
    if has_sharp_face {
        // Intentional low-key/high-key close-up portrait: never flag as a pocket/lens-cap shot.
        score *= 0.25;
    }
    finite_clamp(score, 0.0, 100.0)
}

/// Likelihood (0..100) that `img` is a photo of a document, receipt, slide, whiteboard, or screen.
/// When `has_faces` is true, a face guard strongly dampens the score so portraits against white
/// studio walls or holding papers are not falsely flagged.
pub fn document_score(img: &Rgb32f, has_faces: bool) -> f32 {
    let (l, w, h) = luma(img);
    let sat = mean_saturation(img);
    document_luma(&l, sat, w, h, has_faces)
}

fn document_luma(l: &[f32], mean_sat: f32, w: usize, h: usize, has_faces: bool) -> f32 {
    if l.is_empty() || w < 16 || h < 16 {
        return 0.0;
    }
    let n = l.len() as f32;
    let mut light_px = 0u32;
    let mut dark_px = 0u32;
    let mut mid_px = 0u32;
    for &raw in l {
        let v = finite_clamp(raw, 0.0, 1.0);
        if v >= 0.72 {
            light_px += 1;
        } else if v <= 0.25 {
            dark_px += 1;
        } else {
            mid_px += 1;
        }
    }
    let light_share = light_px as f32 / n;
    let dark_share = dark_px as f32 / n;
    let mid_share = mid_px as f32 / n;

    // Paper/receipt (bright background + dark ink) or dark-mode screen (dark background + bright text).
    let light_page = light_share >= 0.48 && dark_share >= 0.015;
    let dark_page = dark_share >= 0.52 && light_share >= 0.015;
    let bg_share = if light_page {
        light_share
    } else if dark_page {
        dark_share
    } else {
        light_share.max(dark_share)
    };
    let ink_share = if light_page {
        dark_share
    } else if dark_page {
        light_share
    } else {
        light_share.min(dark_share)
    };

    // High-contrast stroke edges and horizontal/vertical axis alignment + per-row ink transitions.
    let mut strong_edges = 0u32;
    let mut axis_aligned = 0u32;
    let mut total_inner = 0u32;
    let mut row_trans = Vec::with_capacity(h.saturating_sub(2));
    let mut prev_high = false;
    for y in 1..h - 1 {
        let mut flips = 0u32;
        for x in 1..w - 1 {
            let (Some(&c), Some(&left), Some(&right), Some(&up), Some(&down)) =
                (l.get(y * w + x), l.get(y * w + x - 1), l.get(y * w + x + 1), l.get((y - 1) * w + x), l.get((y + 1) * w + x))
            else {
                continue;
            };
            let gx = (right - left).abs();
            let gy = (down - up).abs();
            let g = gx + gy;
            if g > 0.22 {
                strong_edges += 1;
                let major = gx.max(gy);
                let minor = gx.min(gy);
                if minor <= major * 0.35 {
                    axis_aligned += 1;
                }
            }
            let high = c >= 0.50;
            if x > 1 && high != prev_high && (c - left).abs() > 0.16 {
                flips += 1;
            }
            prev_high = high;
            total_inner += 1;
        }
        row_trans.push(flips as f32 / w.max(1) as f32);
    }

    let edge_density = strong_edges as f32 / total_inner.max(1) as f32;
    if edge_density < 0.008 || ink_share < 0.008 {
        // Pure blank white/black frame is a misfire or exposure issue, not a document with text.
        return 0.0;
    }

    let axis_ratio = axis_aligned as f32 / strong_edges.max(1) as f32;
    // Printed text lines create strong contrast between quiet blank line-gaps and busy text rows.
    let text_rows = row_trans.iter().filter(|&&r| r >= 0.03).count() as f32 / row_trans.len().max(1) as f32;
    let blank_rows = row_trans.iter().filter(|&&r| r < 0.006).count() as f32 / row_trans.len().max(1) as f32;
    let row_mean = row_trans.iter().sum::<f32>() / row_trans.len().max(1) as f32;
    let row_std = (row_trans.iter().map(|&r| (r - row_mean) * (r - row_mean)).sum::<f32>() / row_trans.len().max(1) as f32).sqrt();

    let neutral = ((0.28 - mean_sat) / 0.24).clamp(0.0, 1.0);
    let bimodal = ((bg_share - 0.42) / 0.40).clamp(0.0, 1.0) * ((0.52 - mid_share) / 0.42).clamp(0.0, 1.0);
    let stroke_term = ((edge_density - 0.012) / 0.08).clamp(0.0, 1.0);
    let axis_term = ((axis_ratio - 0.42) / 0.35).clamp(0.0, 1.0);
    let line_pattern =
        ((text_rows * 2.2).clamp(0.0, 1.0) * 0.55 + (blank_rows * 2.0).clamp(0.0, 1.0) * 0.25 + (row_std * 18.0).clamp(0.0, 1.0) * 0.20)
            .clamp(0.0, 1.0);

    let mut score = (0.28 * neutral + 0.28 * bimodal + 0.16 * stroke_term + 0.14 * axis_term + 0.14 * line_pattern) * 100.0;
    // Require a page-like background AND low-to-moderate saturation so vivid signs/architecture don't trigger.
    if bg_share < 0.45 || mean_sat > 0.36 {
        score *= 0.40;
    }
    if has_faces {
        score *= 0.15;
    }
    finite_clamp(score, 0.0, 100.0)
}

/// Crop-level sharpness (0..100) for a normalized box `[x0, y0, x1, y1]` on an `EDGE` luminance plane.
fn crop_sharpness_luma(l: &[f32], w: usize, h: usize, rect: [f32; 4], min_px: usize) -> Option<(f32, usize)> {
    if w == 0 || h == 0 || !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let rx0 = rect[0].min(rect[2]).clamp(0.0, 1.0);
    let rx1 = rect[0].max(rect[2]).clamp(0.0, 1.0);
    let ry0 = rect[1].min(rect[3]).clamp(0.0, 1.0);
    let ry1 = rect[1].max(rect[3]).clamp(0.0, 1.0);
    let x0 = ((rx0 * w as f32).round() as usize).min(w);
    let x1 = ((rx1 * w as f32).round() as usize).min(w);
    let y0 = ((ry0 * h as f32).round() as usize).min(h);
    let y1 = ((ry1 * h as f32).round() as usize).min(h);
    let cw = x1.saturating_sub(x0);
    let ch = y1.saturating_sub(y0);
    if cw < min_px || ch < min_px {
        return None;
    }
    let mut crop = Vec::with_capacity(cw.saturating_mul(ch));
    for y in y0..y1 {
        for x in x0..x1 {
            crop.push(l.get(y.saturating_mul(w).saturating_add(x)).copied().unwrap_or(0.0));
        }
    }
    Some((finite_clamp(sharpness_luma(&crop, cw, ch), 0.0, 100.0), cw.saturating_mul(ch)))
}

/// Eye-patch sharpness (0..100) around two normalized eye landmark coordinates `(x, y)` on a
/// precomputed downscaled luma plane `(l, w, h)`.
pub fn eye_focus_landmarks_luma(l: &[f32], w: usize, h: usize, landmarks: &[(f32, f32)], face_width: f32) -> Option<f32> {
    let eyes = match landmarks.get(0..2) {
        Some(e) if e.iter().all(|(x, y)| x.is_finite() && y.is_finite()) => e,
        _ => return None,
    };
    if w < 16 || h < 16 || w.checked_mul(h).is_none_or(|n| l.len() < n) {
        return None;
    }
    let half = if face_width.is_finite() && face_width > 0.02 { (face_width * 0.22).clamp(0.015, 0.16) } else { 0.04 };
    let mut best: Option<f32> = None;
    for &(nx, ny) in eyes {
        let rect = [nx - half, ny - half * 0.8, nx + half, ny + half * 0.8];
        if let Some((s, _)) = crop_sharpness_luma(l, w, h, rect, 6) {
            best = Some(best.map_or(s, |cur| cur.max(s)));
        }
    }
    best
}

/// Eye-patch sharpness (0..100) around two normalized eye landmark coordinates `(x, y)` on `img`,
/// returning `None` if fewer than two finite coordinates exist or the image is too small.
pub fn eye_focus_landmarks(img: &Rgb32f, landmarks: &[(f32, f32)], face_width: f32) -> Option<f32> {
    let (l, w, h) = luma(img);
    eye_focus_landmarks_luma(&l, w, h, landmarks, face_width)
}

/// Measure all classical Assisted Culling metrics in one luminance pass.
/// `face_boxes` are normalized `[x0, y0, x1, y1]` rectangles (0..1); at most 64 are measured.
pub fn measure_frame(img: &Rgb32f, face_boxes: &[[f32; 4]]) -> FrameCullMetrics {
    let (l, w, h) = luma(img);
    measure_frame_from_luma(img, &l, w, h, face_boxes)
}

/// Measure all classical Assisted Culling metrics and per-face eye-landmark sharpness in a single
/// luminance pass so multi-face photos never recompute full-frame luma per face.
pub fn measure_frame_with_landmarks(
    img: &Rgb32f,
    face_boxes: &[[f32; 4]],
    face_landmarks: &[(&[(f32, f32)], f32)],
) -> (FrameCullMetrics, Vec<Option<f32>>) {
    let (l, w, h) = luma(img);
    let eye_focus = face_landmarks.iter().take(MAX_CULL_FACES).map(|&(lm, fw)| eye_focus_landmarks_luma(&l, w, h, lm, fw)).collect();
    (measure_frame_from_luma(img, &l, w, h, face_boxes), eye_focus)
}

fn measure_frame_from_luma(img: &Rgb32f, l: &[f32], w: usize, h: usize, face_boxes: &[[f32; 4]]) -> FrameCullMetrics {
    let frame_focus = finite_clamp(sharpness_luma(l, w, h), 0.0, 100.0);
    let clip = finite_clamp(clipped(img), 0.0, 1.0);
    let exposure = exposure_issues_luma(l);
    let sig = signature_luma(l, w, h);
    let sat = mean_saturation(img);
    let aest = finite_clamp(aesthetic(img), 1.0, 10.0);

    let cap = face_boxes.len().min(MAX_CULL_FACES);
    let mut face_sharpness = Vec::with_capacity(face_boxes.len());
    let mut eye_band_sharpness = Vec::with_capacity(face_boxes.len());
    let mut area_sum = 0.0f32;
    let mut focus_sum = 0.0f32;
    let mut has_sharp_face = false;

    for (idx, &rect) in face_boxes.iter().enumerate() {
        if idx >= cap {
            face_sharpness.push(None);
            eye_band_sharpness.push(None);
            continue;
        }
        let fs = crop_sharpness_luma(l, w, h, rect, MIN_FACE_PX);
        if let Some((s, area)) = fs {
            let wt = area as f32;
            focus_sum += s * wt;
            area_sum += wt;
            if s >= 25.0 {
                has_sharp_face = true;
            }
            face_sharpness.push(Some(s));
        } else {
            face_sharpness.push(None);
        }
        let band = if rect.iter().all(|v| v.is_finite()) {
            let x0 = rect[0].min(rect[2]);
            let x1 = rect[0].max(rect[2]);
            let y0 = rect[1].min(rect[3]);
            let y1 = rect[1].max(rect[3]);
            let fw = x1 - x0;
            let fh = y1 - y0;
            crop_sharpness_luma(l, w, h, [x0 + fw * 0.14, y0 + fh * 0.20, x0 + fw * 0.86, y0 + fh * 0.48], 6).map(|(s, _)| s)
        } else {
            None
        };
        eye_band_sharpness.push(band);
    }

    let (subject_focus, face_aware) = if area_sum > 0.0 { (finite_clamp(focus_sum / area_sum, 0.0, 100.0), true) } else { (frame_focus, false) };
    let has_faces = !face_boxes.is_empty();
    let misfire = misfire_luma(l, w, h, frame_focus.max(subject_focus), has_sharp_face);
    let document = document_luma(l, sat, w, h, has_faces);

    FrameCullMetrics {
        frame_focus,
        subject_focus,
        face_aware,
        clipped: clip,
        exposure,
        misfire,
        document,
        aesthetic: aest,
        signature: sig,
        face_sharpness,
        eye_band_sharpness,
    }
}

#[cfg(test)]
mod tests {
    /// Issue #1769: a strong run (every photo a keeper on its own) is spread over 5, 4 and 3 stars, not left at five;
    /// a photo never goes above its own stars nor more than two below, ties share a rank, and small runs are untouched.
    #[test]
    fn spread_stars_separates_a_strong_run_without_lifting_or_rejecting() {
        use super::{spread_flag, spread_stars, suggested_stars};
        let strong: Vec<Option<f32>> = (0..20).map(|i| Some(0.71 + i as f32 * 0.01)).collect();
        let spread = spread_stars(&strong);
        let count = |k: u8| spread.iter().filter(|s| **s == Some(k)).count();
        assert_eq!((count(5), count(4), count(3), count(2), count(1)), (3, 5, 12, 0, 0));
        assert_eq!(spread.get(19), Some(&Some(5)), "the best photo keeps five stars");
        assert!(spread.iter().zip(&strong).all(|(s, v)| s.unwrap() <= suggested_stars(v.unwrap()).unwrap()), "never lifted");

        let weak: Vec<Option<f32>> = (0..10).map(|i| Some(0.1 + i as f32 * 0.01)).collect();
        assert!(spread_stars(&weak).iter().all(|s| *s == Some(1)), "a weak run is not lifted by its rank");

        let tied = vec![Some(0.9); 8];
        assert!(spread_stars(&tied).iter().all(|s| *s == Some(5)), "equal scores share the best rank");

        let small = [Some(0.9), Some(0.8), None, Some(f32::NAN)];
        assert_eq!(spread_stars(&small), vec![Some(5), Some(5), None, None]);
        let with_gaps = [Some(0.9), None, Some(0.8), Some(0.75), Some(0.72), Some(0.71), Some(f32::NAN)];
        let s = spread_stars(&with_gaps);
        assert_eq!((s.get(1), s.get(6)), (Some(&None), Some(&None)), "no score, no stars");
        assert!(spread_stars(&[]).is_empty());

        assert_eq!(spread_flag(0.9, Some(5)), 1);
        assert_eq!(spread_flag(0.9, Some(4)), 0, "a keeper the rank moved down is not picked");
        assert_eq!(spread_flag(0.1, Some(1)), 2);
        assert_eq!(spread_flag(0.45, Some(1)), 0, "the rank alone never rejects");
    }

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

    fn solid(w: usize, h: usize, rgb: [f32; 3]) -> Rgb32f {
        Rgb32f { width: w, height: h, data: vec![rgb; w * h] }
    }

    fn synthetic_receipt(w: usize, h: usize) -> Rgb32f {
        let mut img = solid(w, h, [0.92, 0.92, 0.92]);
        for line in 0..14 {
            let y0 = 20 + line * 16;
            for y in y0..(y0 + 6).min(h - 10) {
                for x in 24..(w - 24) {
                    // Alternating crisp dark ink glyphs separated by spaces and margins
                    let glyph = ((x + line * 7) % 10) < 4 && ((x + line * 3) % 37) < 28;
                    if glyph {
                        img.data[y * w + x] = [0.02, 0.02, 0.02];
                    }
                }
            }
        }
        img
    }

    #[test]
    fn misfire_detects_lens_cap_and_blank_frames_but_not_scenes() {
        let black = solid(128, 96, [0.0, 0.0, 0.0]);
        let white = solid(128, 96, [1.0, 1.0, 1.0]);
        let scene = lcc_scenes::demo_library()[0].render(320, 240);
        assert!(misfire_score(&black, false) >= 85.0, "lens cap: {}", misfire_score(&black, false));
        assert!(misfire_score(&white, false) >= 80.0, "blank white: {}", misfire_score(&white, false));
        assert!(misfire_score(&scene, false) < 40.0, "natural scene: {}", misfire_score(&scene, false));
        assert!(misfire_score(&black, true) < 30.0, "sharp-face guard dampens low-key portrait");
    }

    #[test]
    fn exposure_issues_separates_under_over_and_balanced() {
        let dark = solid(128, 96, [0.001, 0.001, 0.001]);
        let bright = solid(128, 96, [0.99, 0.99, 0.99]);
        let mid = solid(128, 96, [0.22, 0.22, 0.22]);
        let d = exposure_issues(&dark);
        let b = exposure_issues(&bright);
        let m = exposure_issues(&mid);
        assert!(d.underexposed >= 75.0 && d.overexposed < 5.0, "{d:?}");
        assert!(b.overexposed >= 75.0 && b.underexposed < 5.0, "{b:?}");
        assert!(m.underexposed < 10.0 && m.overexposed < 10.0, "{m:?}");
    }

    #[test]
    fn document_detector_flags_receipt_and_respects_face_guard() {
        let receipt = synthetic_receipt(256, 256);
        let doc_no_face = document_score(&receipt, false);
        let doc_with_face = document_score(&receipt, true);
        let scene = lcc_scenes::demo_library()[0].render(320, 240);
        let doc_scene = document_score(&scene, false);
        let blank = solid(128, 128, [0.95, 0.95, 0.95]);
        assert!(doc_no_face >= 60.0, "receipt score {doc_no_face}");
        assert!(doc_with_face < 20.0, "face guard failed: {doc_with_face}");
        assert!(doc_scene < doc_no_face - 20.0, "scene {doc_scene} vs receipt {doc_no_face}");
        assert_eq!(document_score(&blank, false), 0.0, "blank frame is not a document");
    }

    #[test]
    fn face_aware_subject_focus_ignores_background_bokeh() {
        let (w, h) = (256, 256);
        // Smooth bokeh background with a sharp checkered face box in the centre
        let mut sharp_face_img = solid(w, h, [0.25, 0.28, 0.30]);
        for y in 96usize..160 {
            for x in 96usize..160 {
                let v = if (x + y).is_multiple_of(2) { 0.85 } else { 0.05 };
                sharp_face_img.data[y * w + x] = [v, v, v];
            }
        }
        // Sharp background with a flat blurred face box in the centre
        let mut soft_face_img = solid(w, h, [0.0, 0.0, 0.0]);
        for y in 0..h {
            for x in 0..w {
                let in_face = (96..160).contains(&x) && (96..160).contains(&y);
                let v = if in_face {
                    0.35
                } else if (x + y).is_multiple_of(2) {
                    0.85
                } else {
                    0.05
                };
                soft_face_img.data[y * w + x] = [v, v, v];
            }
        }
        let face = [[96.0 / 256.0, 96.0 / 256.0, 160.0 / 256.0, 160.0 / 256.0]];
        let sharp_m = measure_frame(&sharp_face_img, &face);
        let soft_m = measure_frame(&soft_face_img, &face);
        assert!(sharp_m.face_aware && soft_m.face_aware);
        assert!(sharp_m.subject_focus > 80.0, "sharp face on bokeh: {}", sharp_m.subject_focus);
        assert!(soft_m.subject_focus < 5.0, "blurred face on sharp bg: {}", soft_m.subject_focus);
    }

    #[test]
    fn signature_quantize_round_trip_preserves_similarity() {
        let a = signature(&lcc_scenes::demo_library()[0].render(240, 160));
        let b = signature(&lcc_scenes::demo_library()[5].render(240, 160));
        let qa = dequantize_signature(&quantize_signature(&a)).expect("64 bytes");
        let qb = dequantize_signature(&quantize_signature(&b)).expect("64 bytes");
        assert!(similarity(&a, &qa) > 0.999);
        assert!((similarity(&a, &b) - similarity(&qa, &qb)).abs() < 0.01);
        assert!(dequantize_signature(&[0u8; 12]).is_none());
    }

    #[test]
    fn hostile_nan_and_short_buffers_stay_finite() {
        let bad = Rgb32f { width: 64, height: 64, data: vec![[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]; 10] };
        let m = measure_frame(&bad, &[[f32::NAN, 0.0, 1.0, 1.0], [0.1, 0.1, 0.9, 0.9]]);
        assert!(m.frame_focus.is_finite() && m.subject_focus.is_finite());
        assert!(m.misfire.is_finite() && m.document.is_finite());
        assert!(m.exposure.underexposed.is_finite() && m.exposure.overexposed.is_finite());
        assert!(m.signature.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn measure_frame_with_landmarks_matches_standalone_eye_focus() {
        let img = lcc_scenes::demo_library()[0].render(240, 160);
        let boxes = [[0.15, 0.2, 0.45, 0.7], [0.55, 0.25, 0.85, 0.75]];
        let lm_a = [(0.24, 0.36), (0.36, 0.36)];
        let lm_b = [(0.64, 0.42), (0.76, 0.42)];
        let (m, eyes) = measure_frame_with_landmarks(&img, &boxes, &[(&lm_a[..], 0.30), (&lm_b[..], 0.30)]);
        assert_eq!(eyes.len(), 2);
        assert_eq!(eyes[0], eye_focus_landmarks(&img, &lm_a, 0.30));
        assert_eq!(eyes[1], eye_focus_landmarks(&img, &lm_b, 0.30));
        assert_eq!(m.subject_focus, measure_frame(&img, &boxes).subject_focus);
        assert_eq!(eye_focus_landmarks_luma(&[0.0; 4], 32, 32, &lm_a, 0.30), None);
    }
}
