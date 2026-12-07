//! Image-quality measurements for the Image Quality Scanner (issue #1313): the four technical
//! factors a cull by hand costs time for — blur (focus), noise, exposure and compression (JPEG
//! blockiness) — each 0..100 where 100 is clean, measured on a display-encoded luminance copy at a
//! fixed size so the numbers compare across photos, and combined into one 0..100 quality score with
//! per-factor weights.
//!
//! No learned model: the factors are classical measures with honest names (like
//! [`crate::cull`]'s). A learned aesthetic score may join them later through the AI backend
//! (`lcc_ml`, issue #488); this module says in [`QualityFactors`] what it measured and nothing it
//! did not.
//!
//! The luminance is made once per photo and the factors are finished from it by
//! [`factors_from_luma`], so the factors are computed once from a plane every caller shares rather
//! than twice from the pixels.
//!
//! Sharpness can be face-aware (issue #1857): when the photo carries detected face boxes,
//! [`QualityFactors::measure_with_faces`] reads the blur measure inside them instead of across the
//! whole frame, so a Portrait Mode / shallow depth-of-field photo whose background is deliberately
//! soft is scored on its subject, not its bokeh. Photos without a measurable face fall back to
//! whole-frame sharpness.

use lcc_geom::Rect;
use lcc_raster::Rgb32f;

/// The long edge (px) the factors are measured at: a photo is box-filtered to fit it, and a JPEG's 8-pixel block grid of
/// a source longer than this is narrower than a pixel there, so its blockiness cannot be seen (`compression` is `None`
/// for it: [`blockiness_visible`]). The scanner reads thumbnail-level sources, of at most this edge.
pub const MEASURE_EDGE: usize = crate::cull::EDGE;

/// Whether the JPEG block grid of a source `width` × `height` px survives the measure size: its long edge is at most
/// [`MEASURE_EDGE`]. (A thumbnail of a larger photo shows no grid either: the caller that reads one passes the photo's own
/// size, not the thumbnail's.)
#[must_use]
pub fn blockiness_visible(width: usize, height: usize) -> bool {
    width.max(height) <= MEASURE_EDGE
}

/// Display-ish luminance (sRGB-encoded, 0..1) at the measure size: assisted culling's own
/// luminance ([`crate::cull::luma`]), box filtered to fit 512 px — the size it measures at — so a
/// scan and a cull of one photo measure the same picture.
fn luma(img: &Rgb32f) -> (Vec<f32>, usize, usize) {
    crate::cull::luma(img)
}

/// Which quality factors a scan weighs, and how much (a weight of 0 leaves a factor out of the
/// score; it is still measured and reported).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualityWeights {
    pub blur: f32,
    pub noise: f32,
    pub exposure: f32,
    pub compression: f32,
}

impl Default for QualityWeights {
    /// The four factors weigh alike: a technical scan has no reason to trust one more than another.
    fn default() -> Self {
        QualityWeights { blur: 1.0, noise: 1.0, exposure: 1.0, compression: 1.0 }
    }
}

impl QualityWeights {
    /// Weights clamped to 0..=10 and swept for numbers that can't be (NaN, infinities): a weight
    /// that isn't a number measures nothing, never a NaN score.
    #[must_use]
    pub fn sane(self) -> QualityWeights {
        let one = |v: f32| if v.is_finite() { v.clamp(0.0, 10.0) } else { 0.0 };
        QualityWeights { blur: one(self.blur), noise: one(self.noise), exposure: one(self.exposure), compression: one(self.compression) }
    }
}

/// What a quality scan measured on one photo: four factors, each 0..100 where 100 is clean, and
/// the combined score. `None` where a factor could not be measured (compression on a raw photo,
/// which was never JPEG encoded).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualityFactors {
    /// Sharpness (blur's inverse): detail energy in the sharpest areas (photo.analyze's focus
    /// measure), 0..100. Measured inside the photo's face boxes when they are given and measurable
    /// ([`QualityFactors::measure_with_faces`]), else across the whole frame.
    pub sharpness: f32,
    /// Freedom from noise: 100 × (1 − this photo's grain / the visible-grain limit below), 0..100.
    pub noise: f32,
    /// Exposure: the share of the photo that isn't clipped, plus how close its tones sit to a
    /// well-exposed middle, 0..100.
    pub exposure: f32,
    /// Freedom from JPEG blockiness, 0..100; `None` when the source was not measured for it (a raw
    /// photo has no JPEG blocks of its own to see).
    pub compression: Option<f32>,
    /// The combined 0..100 score: the factors' weighted mean. `None` when no factor has a weight.
    pub score: Option<f32>,
}

impl QualityFactors {
    /// Measure `img` (a decoded source, any size, any number of pixels) with `weights`. `jpeg`:
    /// the source's encoded form is JPEG (or was derived from one), so blockiness is measured, unless `img` is longer
    /// than [`MEASURE_EDGE`], where it is scaled down past seeing the block grid: `compression` is then `None` (not
    /// measured), not a clean 100. Never panics on a hostile buffer: an empty or one-pixel image measures cleanly.
    ///
    /// Sharpness is measured across the whole frame; [`Self::measure_with_faces`] reads it inside
    /// the photo's face boxes instead (issue #1857).
    #[must_use]
    pub fn measure(img: &Rgb32f, weights: QualityWeights, jpeg: bool) -> QualityFactors {
        Self::measure_with_faces(img, weights, jpeg, &[])
    }

    /// [`Self::measure`] with face-aware sharpness (issue #1857): when `faces` carries measurable
    /// boxes, the blur/sharpness factor is read inside them rather than across the whole frame, so
    /// a sharp subject on a deliberately soft background (Portrait Mode, shallow depth of field)
    /// is not penalized for its bokeh. `faces` are normalized (0..1) boxes on the upright
    /// (EXIF-oriented) photo — the frame the catalog stores face regions in, and the frame a decoded
    /// source is in. The other three factors stay whole-frame: noise, exposure and JPEG blockiness
    /// describe the photo as a whole.
    ///
    /// Each box is measured on its own crop of the luminance and the scores combine by area, so the
    /// largest face (the primary subject) weighs most. A box that isn't a number, lies outside the
    /// frame, or is too small to measure at this size is left out; when no box is measurable (no
    /// faces, or all too small) sharpness falls back to the whole frame, exactly as [`Self::measure`].
    /// Never panics on hostile boxes or a hostile buffer.
    #[must_use]
    pub fn measure_with_faces(img: &Rgb32f, weights: QualityWeights, jpeg: bool, faces: &[Rect]) -> QualityFactors {
        let (l, w, h) = luma(img);
        factors_from_luma(&l, w, h, weights, jpeg && blockiness_visible(img.width, img.height), faces)
    }

    /// The combined score again from other weights (the factors are stored as measured, so a
    /// re-weighting needn't read the photo a second time).
    #[must_use]
    pub fn rescore(&self, weights: QualityWeights) -> Option<f32> {
        combine(self.sharpness, self.noise, self.exposure, self.compression, weights.sane())
    }
}

/// The factors of a luminance copy already made (box-filtered to fit 512 px by [`luma`]: `l` is
/// `w` × `h`, row-major, 0..=1 once encoded; every sample not finite is read as 0). `weights`,
/// `jpeg` and the weights' refusal of nothing-to-score behave as in [`QualityFactors::measure`].
/// [`QualityFactors::measure`] finishes through here, so a plane measured on its own and a photo
/// measured from its pixels cannot diverge in the factors (issue #1362).
///
/// `l` shorter than `w` × `h` measures only what is there. `faces` are the photo's face boxes
/// (normalized, upright); when one is measurable, sharpness is read inside them
/// ([`face_sharpness_luma`]), else across the whole frame.
#[must_use]
fn factors_from_luma(l: &[f32], w: usize, h: usize, weights: QualityWeights, jpeg: bool, faces: &[Rect]) -> QualityFactors {
    // a plane a caller built by hand may carry NaN or ±inf (a decode, a transfer, a copy): it is
    // read as 0 where it is one, so no factor can come out not a number
    let clean;
    let l = if l.iter().any(|v| !v.is_finite()) {
        clean = l.iter().map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }).collect::<Vec<f32>>();
        &clean
    } else {
        l
    };
    let sane = weights.sane();
    let sharpness = face_sharpness_luma(l, w, h, faces).unwrap_or_else(|| sharpness_luma(l, w, h));
    let noise = noise_luma(l, w, h);
    let exposure = exposure_luma(l);
    let compression = jpeg.then(|| compression_luma(l, w, h));
    let score = combine(sharpness, noise, exposure, compression, sane);
    QualityFactors { sharpness, noise, exposure, compression, score }
}

/// The weighted mean of the factors that have a value, `None` when no weight is positive.
fn combine(sharpness: f32, noise: f32, exposure: f32, compression: Option<f32>, w: QualityWeights) -> Option<f32> {
    let mut sum = 0.0f32;
    let mut weight = 0.0f32;
    for (value, weight_of) in [(Some(sharpness), w.blur), (Some(noise), w.noise), (Some(exposure), w.exposure), (compression, w.compression)] {
        let Some(value) = value.filter(|_| weight_of > 0.0) else { continue };
        if !value.is_finite() {
            continue;
        }
        sum += weight_of * value.clamp(0.0, 100.0);
        weight += weight_of;
    }
    (weight > 0.0).then(|| (sum / weight).clamp(0.0, 100.0))
}

/// The mean |photo − 3 × 3 smooth| that earns the full noise penalty: eight display-code levels at
/// this measurement size. The luminance is sRGB-encoded, so keeping the calibration in that code
/// scale distinguishes ordinary one- or two-level thumbnail/JPEG variation from visible grain.
/// The old sub-code reference (`0.0035`, less than one 8-bit level) called ordinary fine detail
/// maximum noise and collapsed the three-factor score when compression was not measurable (#1939).
const NOISE_FULL_PENALTY: f32 = 8.0 / 255.0;

/// The 3 × 3 mean of `l` (`w` × `h`), clamped at the borders: the grain and JPEG blocks a real
/// measure should not count as detail. Length matches `l`, zero where `l` is short.
fn smooth3(l: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; l.len()];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            let mut n = 0u32;
            for yy in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for xx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    if let Some(v) = l.get(yy * w + xx) {
                        acc += v;
                        n += 1;
                    }
                }
            }
            if let Some(slot) = out.get_mut(y * w + x) {
                *slot = if n > 0 { acc / n as f32 } else { 0.0 };
            }
        }
    }
    out
}

/// Sharpness 0..100: assisted culling's own focus measure ([`crate::cull::sharpness`]), taken on the
/// 3 × 3 smoothed luminance. Grain is exactly what that smoothing removes, so a noisy photo is not
/// read as a detailed one (a soft photo's noise otherwise scores as its sharpest detail).
fn sharpness_luma(l: &[f32], w: usize, h: usize) -> f32 {
    let l = smooth3(l, w, h);
    crate::cull::sharpness_luma(&l, w, h).clamp(0.0, 100.0)
}

/// The smallest face box (pixels at the measure size) sharpness is read from: below this a box
/// carries no detail the 16 × 16-block measure can see, so it is left out — and a photo whose faces
/// are all this small falls back to the whole frame.
const MIN_FACE_EDGE: usize = 8;
/// The most face boxes one photo's sharpness reads, the largest first: a group photo's faces are
/// all here, and a catalog carrying a runaway number of regions cannot make the measure unbounded.
const MAX_FACES: usize = 64;

/// Sharpness inside the face boxes, or `None` when none is measurable (no faces, or every box
/// unusable or too small): the caller falls back to the whole frame. Each box is clamped to the
/// frame, read as pixels on the `w` × `h` plane, and measured on its own crop of the luminance with
/// the same grain-smoothed focus measure the whole frame uses; the scores combine by area, so the
/// largest face (the primary subject) weighs most and a sharp face on a bokeh background reads as
/// the sharp photo it is while a blurred face still reads low (issue #1857).
fn face_sharpness_luma(l: &[f32], w: usize, h: usize, faces: &[Rect]) -> Option<f32> {
    if faces.is_empty() || w == 0 || h == 0 {
        return None;
    }
    // a normalized edge as a pixel index: a hostile box may carry NaN, an infinity or an edge
    // outside the frame, so it is clamped to 0..1 first and refused when it is not a number
    let edge = |v: f64, len: usize| -> Option<usize> {
        if !v.is_finite() {
            return None;
        }
        Some(((v.clamp(0.0, 1.0) * len as f64).round() as usize).min(len))
    };
    // (area, x0, y0, width, height) per measurable box
    let mut boxes: Vec<(usize, usize, usize, usize, usize)> = Vec::new();
    for r in faces {
        let (Some(x0), Some(y0), Some(x1), Some(y1)) = (edge(r.x0, w), edge(r.y0, h), edge(r.x1, w), edge(r.y1, h)) else { continue };
        let (cw, ch) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        if cw < MIN_FACE_EDGE || ch < MIN_FACE_EDGE {
            continue;
        }
        boxes.push((cw.saturating_mul(ch), x0, y0, cw, ch));
    }
    if boxes.is_empty() {
        return None;
    }
    // the largest faces first (the primary subjects), at most MAX_FACES; the position breaks an
    // area tie so the choice — and the score — is the same on every run
    boxes.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    boxes.truncate(MAX_FACES);
    let mut sum = 0.0f32;
    let mut area = 0.0f32;
    for (weight, x0, y0, cw, ch) in boxes {
        // the face's own crop of the luminance, row-major, measured as a photo of its own (a sample
        // past a short buffer reads as 0, as the whole-frame measure reads it)
        let mut crop = Vec::with_capacity(cw.saturating_mul(ch));
        for y in y0..y0 + ch {
            for x in x0..x0 + cw {
                crop.push(l.get(y * w + x).copied().unwrap_or(0.0));
            }
        }
        let weight = weight as f32;
        sum += sharpness_luma(&crop, cw, ch) * weight;
        area += weight;
    }
    // (every box kept has a positive area, so this is never a division by zero)
    Some((sum / area).clamp(0.0, 100.0))
}

/// Noise 0..100 (100: grain-free): the grain in the flattest half of the photo, where there is no
/// real detail to mistake for grain. Grain is what a 3 × 3 smoothing takes away; the blocks with
/// the smallest spread pick where that is measured, so an edge-heavy photo (a brick wall) doesn't
/// read as noisy.
fn noise_luma(l: &[f32], w: usize, h: usize) -> f32 {
    if w < 4 || h < 4 {
        return 100.0;
    }
    let smooth = smooth3(l, w, h);
    // per block: the mean grain and the block's own spread (its detail)
    const B: usize = 16;
    let mut blocks: Vec<(f32, f32)> = Vec::new();
    for by in (1..h.saturating_sub(1)).step_by(B) {
        for bx in (1..w.saturating_sub(1)).step_by(B) {
            let mut grain = 0.0f32;
            let mut sum = 0.0f32;
            let mut sum2 = 0.0f32;
            let mut n = 0u32;
            for y in by..(by + B).min(h - 1) {
                for x in bx..(bx + B).min(w - 1) {
                    let (Some(v), Some(s)) = (l.get(y * w + x), smooth.get(y * w + x)) else { continue };
                    // (a non-finite sample has no grain to measure: counting it would poison the
                    // block's mean rather than describe the photo)
                    if !v.is_finite() || !s.is_finite() {
                        continue;
                    }
                    grain += (v - s).abs();
                    sum += v;
                    sum2 += v * v;
                    n += 1;
                }
            }
            if n >= 8 {
                let mean = sum / n as f32;
                let spread = (sum2 / n as f32 - mean * mean).max(0.0).sqrt();
                blocks.push((grain / n as f32, spread));
            }
        }
    }
    if blocks.is_empty() {
        return 100.0;
    }
    // the flattest half, picked by rank: many blocks share a spread (a wall of windows, a sky),
    // and comparing them to the median value would take every one of them in — including the
    // detailed ones that tie with it
    blocks.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
    let half = blocks.len() / 2;
    let grain = if half > 0 {
        blocks[..half].iter().map(|(g, _)| *g).sum::<f32>() / half as f32
    } else {
        return 100.0;
    };
    (100.0 * (1.0 - (grain / NOISE_FULL_PENALTY).clamp(0.0, 1.0))).clamp(0.0, 100.0)
}

/// Exposure 0..100: 60 % the share of the photo that isn't clipped (blown highlights or crushed
/// blacks), 40 % how close its mean tone sits to a well-exposed middle (0.42). A blown-out or
/// crushed photo reads worse than a mid-toned one.
fn exposure_luma(l: &[f32]) -> f32 {
    let mut clipped = 0u32;
    let mut sum = 0f32;
    let mut n = 0u32;
    for v in l {
        if !v.is_finite() {
            continue;
        }
        if *v >= 0.985 || *v <= 0.002 {
            clipped += 1;
        }
        sum += *v;
        n += 1;
    }
    // (the shares are of the samples that carried a tone, not of the whole buffer: a photo with
    // unusable pixels is measured on the ones it has, rather than read as underexposed)
    let n = n.max(1) as f32;
    let clean = 1.0 - clipped as f32 / n;
    let mean = (sum / n).clamp(0.0, 1.0);
    let balance = 1.0 - ((mean - 0.42).abs() / 0.42).clamp(0.0, 1.0);
    (100.0 * (0.60 * clean + 0.40 * balance)).clamp(0.0, 100.0)
}

/// JPEG blockiness 0..100 (100: no blocks): the step across the 8-pixel grid lines (where JPEG's
/// transform blocks meet) beyond what the photo's other columns carry, against that ordinary
/// energy (a photo with strong real edges tolerates a larger step). A re-compressed or heavily
/// compressed JPEG reads lower than a mild one; a photo without blocks reads near 100.
///
/// Not measured past [`MEASURE_EDGE`]: the plane is the 512 px copy, where a larger photo's 8-pixel JPEG grid is narrower
/// than a pixel, so a source longer than that gets no compression factor at all ([`QualityFactors::measure`]; the scanner,
/// which reads thumbnails, asks per photo with [`blockiness_visible`]) rather than the clean 100 this measure would give it.
/// A full-resolution read is not done (docs/gaps.md, gap 39).
fn compression_luma(l: &[f32], w: usize, h: usize) -> f32 {
    if w < 32 || h < 32 {
        return 100.0;
    }
    // the mean |step| across each vertical boundary x − 1 | x, down the photo
    let mut across = vec![0f32; w];
    for y in 0..h {
        for x in 1..w {
            let (Some(a), Some(b)) = (l.get(y * w + x - 1), l.get(y * w + x)) else { continue };
            if let Some(slot) = across.get_mut(x) {
                *slot += (b - a).abs();
            }
        }
    }
    let scale = 1.0 / h.max(1) as f32;
    for v in &mut across {
        *v *= scale;
        if !v.is_finite() {
            *v = 0.0;
        }
    }
    let mean = |xs: &mut dyn Iterator<Item = usize>| -> f32 {
        let mut sum = 0f32;
        let mut n = 0u32;
        for x in xs {
            if let Some(v) = across.get(x) {
                sum += *v;
                n += 1;
            }
        }
        if n > 0 { sum / n as f32 } else { 0.0 }
    };
    let on = mean(&mut (8..w).step_by(8));
    let off = mean(&mut (1..w).filter(|x| x % 8 != 0));
    if on <= off || off <= 1e-6 {
        // no extra energy on the grid: no visible blocks (or a photo too flat to carry any)
        return 100.0;
    }
    let ratio = (on - off) / off;
    (100.0 * (1.0 - (ratio / 0.35).clamp(0.0, 1.0))).clamp(0.0, 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, mut f: impl FnMut(usize, usize) -> f32) -> Rgb32f {
        let mut img = Rgb32f { width: w, height: h, data: vec![[0f32; 3]; w * h] };
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                img.data[y * w + x] = [v, v, v];
            }
        }
        img
    }

    /// The three factors as the tests call them: measured on the same luminance `measure` uses.
    fn sharpness_score(img: &Rgb32f) -> f32 {
        let (l, w, h) = luma(img);
        sharpness_luma(&l, w, h)
    }

    fn noise_score(img: &Rgb32f) -> f32 {
        let (l, w, h) = luma(img);
        noise_luma(&l, w, h)
    }

    fn exposure_score(img: &Rgb32f) -> f32 {
        let (l, _, _) = luma(img);
        exposure_luma(&l)
    }

    fn compression_score(img: &Rgb32f) -> f32 {
        let (l, w, h) = luma(img);
        compression_luma(&l, w, h)
    }

    /// A clean, detailed, mid-toned photo scores high on every factor it is measured for: flat
    /// mid-tones on one side (where the grain is read) and fine detail on the other (the sharpness),
    /// never clipped.
    #[test]
    fn a_clean_photo_scores_high() {
        let img = image(256, 256, |x, y| {
            if x < 128 {
                0.45 + 0.06 * ((x / 64) % 2) as f32
            } else if (x / 4 + y / 4) % 2 == 0 {
                0.55
            } else {
                0.30
            }
        });
        let q = QualityFactors::measure(&img, QualityWeights::default(), true);
        assert!(q.sharpness > 20.0, "sharpness {}", q.sharpness);
        assert!(q.noise > 50.0, "freedom from noise {}", q.noise);
        assert!(q.exposure > 70.0, "exposure {}", q.exposure);
        assert!((0.0..=100.0).contains(&q.score.unwrap()), "{q:?}");
        assert!(q.compression.is_some_and(|c| (0.0..=100.0).contains(&c)), "{q:?}");
    }

    /// Grain reads as noise: a flat field with speckle scores lower for noise than the same field
    /// clean, and the combined score follows.
    #[test]
    fn grain_lowers_the_noise_score() {
        let clean = image(128, 128, |_, _| 0.5);
        let mut noisy = clean.clone();
        for (i, p) in noisy.data.iter_mut().enumerate() {
            let s = if i % 2 == 0 { 0.06 } else { -0.06 };
            *p = [0.5 + s, 0.5 + s, 0.5 + s];
        }
        let a = QualityFactors::measure(&clean, QualityWeights::default(), true);
        let b = QualityFactors::measure(&noisy, QualityWeights::default(), true);
        assert!(b.noise < a.noise, "grainy {} vs clean {}", b.noise, a.noise);
        assert!(b.score.unwrap() < a.score.unwrap(), "the combined score follows");
    }

    /// Low-level variation in an 8-bit thumbnail is not maximum noise: one or two code levels can
    /// come from ordinary fine detail, resampling and JPEG quantisation. Clearly visible grain still
    /// scores low. Keeping those apart prevents the available-factor score collapsing when a large
    /// JPEG's compression factor cannot be measured (#1939).
    #[test]
    fn thumbnail_detail_stays_distinct_from_visible_grain() {
        let texture = |amplitude: i32| {
            image(128, 128, |x, y| {
                let span = (amplitude * 2 + 1) as usize;
                let offset = ((x * 17 + y * 31) % span) as i32 - amplitude;
                let encoded = (112 + offset) as f32 / 255.0;
                lcc_color::transfer::srgb_to_linear(encoded)
            })
        };
        let subtle = noise_score(&texture(2));
        let visible = noise_score(&texture(16));
        assert!(subtle > 75.0, "one- or two-level thumbnail detail reads as noise {subtle}");
        assert!(visible < 20.0, "visible grain reads as freedom from noise {visible}");
        assert!(subtle > visible + 60.0, "subtle {subtle} vs visible {visible}");
    }

    /// A blown-out or crushed photo reads worse for exposure than a mid-toned one.
    #[test]
    fn clipping_and_off_mid_tones_cost_exposure() {
        let mid = image(64, 64, |x, y| 0.35 + 0.15 * (((x + y) % 7) as f32 / 7.0));
        let blown = image(64, 64, |_, _| 1.0);
        let crushed = image(64, 64, |_, _| 0.0);
        let m = exposure_score(&mid);
        assert!(m > exposure_score(&blown), "mid {m} vs blown {}", exposure_score(&blown));
        assert!(m > exposure_score(&crushed), "mid {m} vs crushed {}", exposure_score(&crushed));
    }

    /// JPEG blocks read as compression artifacts: a photo with 8-pixel steps scores lower than the
    /// same photo without them, and a photo that was never JPEG encoded (a raw) reports `None`.
    #[test]
    fn blockiness_lowers_the_compression_score() {
        // (a gradient carries the ordinary edge energy a photo has; the tiles' 8-pixel steps sit on
        // the JPEG grid, where a real edge does not)
        let blocks = image(128, 128, |x, y| 0.30 + 0.20 * (x as f32 / 128.0) + 0.05 * ((x / 8 + y / 8) % 2) as f32);
        let smooth = image(128, 128, |x, _| 0.30 + 0.20 * (x as f32 / 128.0));
        let b = compression_score(&blocks);
        let s = compression_score(&smooth);
        assert!(b < s, "blocky {b} vs smooth {s}");
        let raw = QualityFactors::measure(&smooth, QualityWeights::default(), false);
        assert_eq!(raw.compression, None, "a raw is not measured for JPEG blocks");
    }

    /// A source longer than the measure size is scaled past seeing its JPEG blocks: its blockiness is not measured
    /// (`None`), not scored as a clean 100; at the measure size exactly it is. The same blocky picture at 512 and 513 px
    /// (the long edge, either way round), and the score of the factors that are measured is not pulled up by the missing one.
    #[test]
    fn a_jpeg_longer_than_the_measure_size_has_no_compression_factor() {
        let blocky = |w: usize, h: usize| image(w, h, |x, y| 0.30 + 0.20 * (x as f32 / w as f32) + 0.08 * ((x / 8 + y / 8) % 2) as f32);
        let weights = QualityWeights::default();
        let at = QualityFactors::measure(&blocky(MEASURE_EDGE, 64), weights, true);
        assert!(at.compression.is_some_and(|c| c < 100.0), "at the measure size the blocks are seen: {at:?}");
        for (w, h) in [(MEASURE_EDGE + 1, 64), (64, MEASURE_EDGE + 1), (MEASURE_EDGE + 1, MEASURE_EDGE + 1)] {
            let over = QualityFactors::measure(&blocky(w, h), weights, true);
            assert_eq!(over.compression, None, "{w}x{h}");
            assert!(over.score.is_some(), "the other factors still score it");
        }
        let below = QualityFactors::measure(&blocky(MEASURE_EDGE - 1, 64), weights, true);
        assert!(below.compression.is_some());
        assert!(blockiness_visible(MEASURE_EDGE, 1) && !blockiness_visible(MEASURE_EDGE + 1, 1) && !blockiness_visible(1, MEASURE_EDGE + 1));
        // a missing factor is left out of the mean (as a raw's is), not read as 0 or 100: the score is that of the other three
        let three = QualityWeights { compression: 0.0, ..weights };
        let big = blocky(MEASURE_EDGE + 8, 64);
        assert_eq!(QualityFactors::measure(&big, weights, true).score, QualityFactors::measure(&big, three, true).score);
        assert_eq!(QualityFactors::measure(&big, weights, true).rescore(weights), QualityFactors::measure(&big, three, true).score);
    }

    /// Weights: a factor switched off stays measured but doesn't move the score, and weights that
    /// aren't numbers measure nothing rather than a NaN.
    #[test]
    fn weights_pick_the_factors_that_count() {
        let img = image(64, 64, |x, y| 0.3 + 0.2 * (((x * 3 + y) % 5) as f32 / 5.0));
        let only_blur = QualityWeights { blur: 1.0, noise: 0.0, exposure: 0.0, compression: 0.0 };
        let q = QualityFactors::measure(&img, only_blur, true);
        assert!((q.score.unwrap() - q.sharpness).abs() < 1e-4, "only blur counts");
        let none = QualityWeights { blur: 0.0, noise: 0.0, exposure: 0.0, compression: 0.0 };
        assert_eq!(QualityFactors::measure(&img, none, true).score, None, "no factor counts");
        let bad = QualityWeights { blur: f32::NAN, noise: f32::INFINITY, exposure: -3.0, compression: 2.0 };
        let q = QualityFactors::measure(&img, bad, true);
        assert!(q.score.is_some_and(|s| s.is_finite()), "hostile weights give a finite score");
    }

    /// Hostile buffers — empty, one-pixel, one shorter than its size claims, and one carrying NaN
    /// and infinite samples — measure without a division by zero, an index past the data, or a
    /// factor that is not a number.
    #[test]
    fn empty_and_tiny_images_measure_cleanly() {
        let poisoned = image(64, 64, |x, y| {
            if x < 8 && y < 8 {
                f32::NAN
            } else if x < 16 && y < 8 {
                f32::INFINITY
            } else if x < 24 && y < 8 {
                f32::NEG_INFINITY
            } else if x < 32 && y < 8 {
                f32::MAX
            } else {
                0.5
            }
        });
        // (a buffer that is entirely unusable, too: no finite sample to measure at all)
        let all_nan = Rgb32f { width: 64, height: 64, data: vec![[f32::NAN; 3]; 64 * 64] };
        for img in [
            Rgb32f { width: 0, height: 0, data: Vec::new() },
            Rgb32f { width: 1, height: 1, data: vec![[0.5; 3]] },
            Rgb32f { width: 64, height: 64, data: vec![[0.5; 3]; 7] },
            poisoned,
            all_nan,
        ] {
            let q = QualityFactors::measure(&img, QualityWeights::default(), true);
            assert!(q.score.is_some_and(|s| s.is_finite()), "{q:?}");
            // every factor is a number, not just the combined score: a NaN factor would be stored
            // on the photo and read back by the filters
            assert!(q.sharpness.is_finite(), "sharpness {q:?}");
            assert!(q.noise.is_finite(), "noise {q:?}");
            assert!(q.exposure.is_finite(), "exposure {q:?}");
            assert!(q.compression.is_some_and(f32::is_finite), "compression {q:?}");
        }
    }

    /// Grain is not detail: a noisy photo and a photograph of crisp edges must not both read as
    /// sharp. Sharpness is measured on the 3 × 3 smoothed luminance, which is what the grain
    /// smoothing removes, so noise alone can't be mistaken for the sharpest detail.
    #[test]
    fn grain_is_not_read_as_sharpness() {
        let mut n = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n >> 40) as f32 / (1u64 << 24) as f32
        };
        let noisy = image(128, 128, |_, _| (0.18 + (next() - 0.5) * 0.5).clamp(0.0, 1.0));
        let edges = image(128, 128, |x, y| if (x / 8 + y / 8) % 2 == 0 { 0.9 } else { 0.05 });
        let flat = image(128, 128, |_, _| 0.18);
        let (q_noisy, q_edges, q_flat) = (sharpness_score(&noisy), sharpness_score(&edges), sharpness_score(&flat));
        assert!(q_flat < 1.0, "flat {q_flat}");
        assert!(q_edges > q_noisy, "crisp edges {q_edges} must beat grain {q_noisy}");
        assert!(q_noisy < 95.0, "grain alone reads {q_noisy}, not as sharp as a detailed photo");
        // and a noisy photo's noise score is what says it is noisy
        assert!(noise_score(&noisy) < 20.0, "grain {}", noise_score(&noisy));
        assert!(noise_score(&flat) > 95.0, "clean {}", noise_score(&flat));
    }

    /// Finishing from a luminance plane gives exactly what measuring the same picture gives: the
    /// plane is the only thing the two paths share, so this is the invariant that lets
    /// `measure` and a hand-made plane agree.
    #[test]
    fn finishing_from_the_luma_plane_matches_measuring() {
        let img = image(192, 128, |x, y| 0.2 + 0.5 * (((x / 7 + y / 5) % 3) as f32 / 2.0));
        let (l, w, h) = luma(&img);
        let via_luma = factors_from_luma(&l, w, h, QualityWeights::default(), true, &[]);
        let via_measure = QualityFactors::measure(&img, QualityWeights::default(), true);
        assert_eq!(via_luma, via_measure);
        // and a plane carrying NaN and infinite samples is measured on the clean ones, as the
        // source measures it: no factor is not a number
        let mut poisoned = l.clone();
        if let Some(v) = poisoned.first_mut() {
            *v = f32::NAN;
        }
        if let Some(v) = poisoned.get_mut(3) {
            *v = f32::INFINITY;
        }
        let q = factors_from_luma(&poisoned, w, h, QualityWeights::default(), true, &[]);
        assert!(q.sharpness.is_finite() && q.noise.is_finite() && q.exposure.is_finite() && q.score.unwrap().is_finite());
    }

    /// A re-weighting gives the score measuring with those weights gives.
    #[test]
    fn rescoring_matches_measuring() {
        let img = image(96, 96, |x, y| 0.25 + 0.4 * (((x / 3 + y / 3) % 2) as f32));
        let w = QualityWeights { blur: 2.0, noise: 0.5, exposure: 1.5, compression: 0.0 };
        let q = QualityFactors::measure(&img, QualityWeights::default(), true);
        let again = q.rescore(w).unwrap();
        let direct = QualityFactors::measure(&img, w, true).score.unwrap();
        assert!((again - direct).abs() < 1e-3, "{again} vs {direct}");
    }

    /// The face box the portrait tests read: a fifth of the frame, small enough that the
    /// whole-frame sharpness percentile lands on the soft background rather than on it.
    fn face_box() -> Rect {
        Rect { x0: 0.35, y0: 0.30, x1: 0.55, y1: 0.55 }
    }

    /// Whether pixel (x, y) of a 256 × 256 photo lies in `r` (the same rounding the measure uses).
    fn in_box(x: usize, y: usize, r: Rect) -> bool {
        let (x0, y0, x1, y1) =
            ((r.x0 * 256.0).round() as usize, (r.y0 * 256.0).round() as usize, (r.x1 * 256.0).round() as usize, (r.y1 * 256.0).round() as usize);
        x >= x0 && x < x1 && y >= y0 && y < y1
    }

    /// A portrait: a smooth gradient background (the bokeh) with a fine-detail face box — the only
    /// sharp part of the frame. `sharp_face` off makes the face flat (an out-of-focus subject).
    fn portrait(face: Rect, sharp_face: bool) -> Rgb32f {
        image(256, 256, |x, y| {
            if in_box(x, y, face) {
                if sharp_face { if (x / 2 + y / 2) % 2 == 0 { 0.65 } else { 0.25 } } else { 0.45 }
            } else {
                0.30 + 0.30 * (x as f32 / 256.0)
            }
        })
    }

    /// A sharp face on a bokeh background reads as sharp when measured in its box, while the whole
    /// frame — most of it deliberately soft — reads as blur (issue #1857). The other three factors
    /// stay whole-frame: they describe the photo as a whole, not its subject.
    #[test]
    fn face_aware_sharpness_reads_the_face_not_the_bokeh() {
        let face = face_box();
        let img = portrait(face, true);
        let whole = QualityFactors::measure(&img, QualityWeights::default(), true);
        let aware = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[face]);
        assert!(whole.sharpness < 5.0, "the soft background drags the whole frame down: {}", whole.sharpness);
        assert!(aware.sharpness > 20.0, "the sharp face reads as sharp: {}", aware.sharpness);
        assert!(aware.sharpness > whole.sharpness + 15.0, "{} vs {}", aware.sharpness, whole.sharpness);
        assert_eq!(aware.noise, whole.noise, "noise stays whole-frame");
        assert_eq!(aware.exposure, whole.exposure, "exposure stays whole-frame");
        assert_eq!(aware.compression, whole.compression, "compression stays whole-frame");
    }

    /// The acceptance criterion: a Portrait Mode / bokeh photo with a sharp face scores sharpness
    /// comparable to a deep depth-of-field photo that is sharp everywhere — the subject's detail is
    /// the same, so the measure reads the same whether or not the background is soft.
    #[test]
    fn a_sharp_face_scores_like_a_deep_dof_photo() {
        let face = face_box();
        let bokeh = portrait(face, true);
        let deep = image(256, 256, |x, y| if (x / 2 + y / 2) % 2 == 0 { 0.65 } else { 0.25 });
        let bokeh_aware = QualityFactors::measure_with_faces(&bokeh, QualityWeights::default(), true, &[face]);
        let deep_aware = QualityFactors::measure_with_faces(&deep, QualityWeights::default(), true, &[face]);
        let deep_whole = QualityFactors::measure(&deep, QualityWeights::default(), true);
        assert!((bokeh_aware.sharpness - deep_aware.sharpness).abs() < 2.0, "bokeh {} vs deep-DoF {}", bokeh_aware.sharpness, deep_aware.sharpness);
        assert!((deep_aware.sharpness - deep_whole.sharpness).abs() < 2.0, "a sharp-everywhere photo reads the same in or out of the box");
    }

    /// An out-of-focus subject still reads low: face-aware sharpness rescues the deliberate bokeh,
    /// not a missed focus, so culling can still reject a blurred portrait.
    #[test]
    fn a_blurred_face_still_reads_low() {
        let face = face_box();
        let img = portrait(face, false);
        let aware = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[face]);
        assert!(aware.sharpness < 5.0, "a flat (blurred) face is not sharp: {}", aware.sharpness);
    }

    /// No faces: the measure is exactly the whole-frame one (the seamless fallback).
    #[test]
    fn no_faces_falls_back_to_the_whole_frame() {
        let img = portrait(face_box(), true);
        let whole = QualityFactors::measure(&img, QualityWeights::default(), true);
        let none = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[]);
        assert_eq!(none, whole);
    }

    /// Hostile boxes — not numbers, inverted, or too small to measure — are left out, and a photo
    /// whose boxes are all unusable falls back to the whole frame without a panic. A hostile buffer
    /// with a valid box measures cleanly too.
    #[test]
    fn hostile_and_tiny_boxes_fall_back() {
        let img = portrait(face_box(), true);
        let whole = QualityFactors::measure(&img, QualityWeights::default(), true);
        let hostile = [
            Rect { x0: f64::NAN, y0: 0.0, x1: 1.0, y1: 1.0 },
            Rect { x0: f64::INFINITY, y0: 0.0, x1: 1.0, y1: 1.0 },
            Rect { x0: 0.9, y0: 0.9, x1: 0.1, y1: 0.1 },
            Rect { x0: 0.5, y0: 0.5, x1: 0.51, y1: 0.51 },
        ];
        let q = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &hostile);
        assert_eq!(q, whole, "every box unusable: the whole frame is measured");
        let all_nan = Rgb32f { width: 64, height: 64, data: vec![[f32::NAN; 3]; 64 * 64] };
        let box64 = Rect { x0: 0.1, y0: 0.1, x1: 0.9, y1: 0.9 };
        let q = QualityFactors::measure_with_faces(&all_nan, QualityWeights::default(), true, &[box64]);
        assert!(q.sharpness.is_finite() && q.score.is_some_and(f32::is_finite), "{q:?}");
    }

    /// A box reaching outside the frame is clamped to it: a full-frame box measures the whole
    /// picture, exactly as the whole-frame path does.
    #[test]
    fn an_out_of_frame_box_clamps_to_the_frame() {
        let img = portrait(face_box(), true);
        let whole = QualityFactors::measure(&img, QualityWeights::default(), true);
        let full = Rect { x0: -0.5, y0: -0.5, x1: 1.5, y1: 1.5 };
        let q = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[full]);
        assert!((q.sharpness - whole.sharpness).abs() < 1e-3, "{} vs {}", q.sharpness, whole.sharpness);
    }

    /// Several faces combine by area: the large sharp subject dominates, and a small blurred face
    /// beside it only lowers the score a little (a group photo is judged mostly on its main subject).
    #[test]
    fn several_faces_combine_by_area() {
        let big = Rect { x0: 0.10, y0: 0.10, x1: 0.50, y1: 0.60 };
        let small = Rect { x0: 0.70, y0: 0.70, x1: 0.80, y1: 0.82 };
        let img = image(256, 256, |x, y| {
            if in_box(x, y, big) {
                if (x / 2 + y / 2) % 2 == 0 { 0.65 } else { 0.25 }
            } else if in_box(x, y, small) {
                0.45
            } else {
                0.30 + 0.30 * (x as f32 / 256.0)
            }
        });
        let two = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[big, small]);
        let big_only = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[big]);
        let small_only = QualityFactors::measure_with_faces(&img, QualityWeights::default(), true, &[small]);
        assert!(small_only.sharpness < 5.0, "the small face is blurred: {}", small_only.sharpness);
        assert!(big_only.sharpness > 20.0, "the large face is sharp: {}", big_only.sharpness);
        assert!(two.sharpness > 20.0, "the large sharp face dominates: {}", two.sharpness);
        assert!(two.sharpness <= big_only.sharpness + 1e-3, "the blurred face only lowers it: {} vs {}", two.sharpness, big_only.sharpness);
        assert!(two.sharpness >= big_only.sharpness - 5.0, "and only a little: {} vs {}", two.sharpness, big_only.sharpness);
    }
}
