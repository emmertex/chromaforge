//! HDR merge of exposure brackets.
//!
//! 1. **Order and reference.** Frames are ordered by brightness (EXIF exposure, or median
//!    luminance without EXIF; ties by content); the middle one is the reference (geometry, colour
//!    and the output's default brightness come from it). Everything below runs in that order, so
//!    the result is the same whatever order the frames come in.
//! 2. **Auto align** ([`crate::align`]): each frame is registered to the reference on small
//!    versions, the fit refined at full size ([`crate::refine`]), and the frame resampled into the
//!    reference's geometry (Lanczos-3, so the warp keeps fine detail).
//! 3. **Exposure normalisation.** The exposure ratio between brightness-adjacent frames is
//!    measured robustly — the median of log ratios over pixels well exposed in both — and chained
//!    to the reference; EXIF is the fallback when too few pixels overlap. Radiance
//!    `Rᵢ = vᵢ / kᵢ` is expressed in reference units.
//! 4. **Weights.** `wᵢ = kᵢ · (1 − smoothstep(0.80·clip, 0.96·clip, max channel within 1 px))`:
//!    longer exposures get more weight (shot-noise optimal for a linear sensor), saturated pixels
//!    none (all channels together, so a clipped channel never shifts colour), nor their neighbours,
//!    which demosaicing interpolated from clipped photosites. The darkest frame keeps a tiny weight
//!    so fully saturated pixels still get a value. Where the reference is at or near its clip, the scene is
//!    at least that bright: a frame reading far darker there saw something that moved (a star, the moon, a light) and is
//!    left out, so a clipped highlight of the reference is never replaced by content from another moment.
//! 5. **Deghost** (None/Low/Medium/High): on a ≤ 2048 px version, a per-pixel consistency test
//!    against the reference: the reference radiance (or, where the reference is clipped or black,
//!    the nearest well-exposed frame's) predicts what each frame should have recorded; frames that
//!    disagree by more than a threshold (in log units, with a noise floor) are masked there. Masks
//!    are dilated and feathered (Gaussian), upsampled, and remove the frame's weight. Their union
//!    is the deghost overlay.
//! 6. **Reference detail.** Where the reference is well exposed, the merge's finest detail (below
//!    [`DETAIL_SIGMA`]) is the reference's own: it is the one frame neither resampled nor aligned
//!    to only a fraction of a pixel ([`reference_detail`]).

use lcc_geom::Homography;
use lcc_raster::blur::gaussian;
use lcc_raster::{Plane, Rgb32f};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::align::{self, Alignment};
use crate::frame::{Frame, FrameColor, consensus_multipliers};
use crate::half::{HalfImage, HalfPlane};
use crate::{MergeError, Progress, Result, check};
use crate::{flow, refine};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deghost {
    #[default]
    None,
    Low,
    Medium,
    High,
}

impl Deghost {
    /// (log-ratio threshold, dilation/feather radius in deghost-map pixels).
    fn params(self) -> Option<(f32, usize)> {
        match self {
            Deghost::None => None,
            Deghost::Low => Some((1.0, 2)),
            Deghost::Medium => Some((0.6, 3)),
            Deghost::High => Some((0.35, 5)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HdrOptions {
    pub align: bool,
    pub deghost: Deghost,
}

impl Default for HdrOptions {
    fn default() -> Self {
        HdrOptions { align: true, deghost: Deghost::None }
    }
}

/// The merged result, in the reference frame's geometry and units.
#[derive(Clone, Debug)]
pub struct HdrResult {
    /// Scene-linear radiance; 1.0 = the reference frame's white level.
    pub radiance: Rgb32f,
    /// Deghost overlay (0..1, the union of the masks) at the radiance's size; empty without deghosting.
    pub ghost: Plane,
    /// Index (into the inputs) of the reference frame.
    pub reference: usize,
    /// Exposure of each input relative to the reference, in EV (as used for the merge).
    pub ev: Vec<f64>,
    /// The same from EXIF, when every frame had it.
    pub ev_exif: Option<Vec<f64>>,
    pub alignments: Vec<Alignment>,
    /// Per input: the largest local shift (pixels) left after its alignment and corrected tile by tile
    /// ([`crate::flow`]); 0 for the reference and frames not aligned.
    pub local_shift: Vec<f32>,
    pub color: FrameColor,
    pub raw: bool,
    pub orientation: lcc_geom::Orientation,
    pub metadata: lcc_meta::Metadata,
    pub baseline_exposure: f64,
    /// The reference frame's lens corrections, for `radiance` ([`Frame::lens`]).
    pub lens: Vec<lcc_raw::Opcode>,
    /// The reference frame's unread opcodes ([`Frame::unread_opcodes`]): the DNG written from `radiance` refuses them.
    pub unread_opcodes: usize,
    /// The inputs' as-shot white-balance multipliers they agree on ([`crate::frame::consensus_multipliers`]), already in
    /// `color`; kept so merged brackets stitched into a panorama can vote as frames of their own.
    pub wb_multipliers: Option<[f32; 3]>,
}

/// Most photos one merge takes: brackets are a handful of frames, and every extra frame is held at half precision
/// for the whole merge, so a longer list is a mistake (or a hostile one), refused before anything is allocated.
pub const MAX_FRAMES: usize = 32;

/// Most pixels a frame may have (2^29, over three times a 150 MP medium-format back): past it the merge refuses
/// instead of sizing buffers from the input.
pub const MAX_PIXELS: usize = 1 << 29;

/// Largest exposure difference (EV) between the brightest and darkest frame a merge accepts. Frames this far apart
/// share no pixels; a larger figure comes from damaged EXIF and, chained through `exp()`, would overflow a frame's
/// exposure factor to infinity or zero and fill the radiance with NaN.
const MAX_EXPOSURE_SPAN_EV: f64 = 60.0;

/// Long edge (at most) of the frames the deghost test compares: small moving things (a star at 200 mm) still span a few
/// pixels there.
const DEGHOST_EDGE: usize = 2048;

#[inline]
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn maxc(p: [f32; 3]) -> f32 {
    p[0].max(p[1]).max(p[2])
}

/// A frame as the HDR merge holds it: its pixels as half floats ([`crate::half`]), everything else as loaded. The
/// [`Frame::image`] of `frame` is emptied.
#[derive(Clone, Debug)]
pub struct HdrFrame {
    pub frame: Frame,
    pub pixels: HalfImage,
}

impl HdrFrame {
    /// Hold `f` at half the memory. A caller loading a bracket turns each frame into one as soon as it is decoded, so
    /// only one frame is ever at full precision.
    pub fn new(mut f: Frame) -> HdrFrame {
        let pixels = HalfImage::from_rgb32f(&f.image);
        f.image = Rgb32f::new(0, 0);
        HdrFrame { frame: f, pixels }
    }

    pub fn width(&self) -> usize {
        self.pixels.width
    }
    pub fn height(&self) -> usize {
        self.pixels.height
    }

    /// Run `op` on the frame with its pixels at full precision, then store them as half floats again.
    pub(crate) fn with_full(&mut self, op: impl FnOnce(&mut Frame)) {
        self.frame.image = self.pixels.to_rgb32f();
        op(&mut self.frame);
        self.pixels = HalfImage::from_rgb32f(&self.frame.image);
        self.frame.image = Rgb32f::new(0, 0);
    }
}

impl From<Frame> for HdrFrame {
    fn from(f: Frame) -> Self {
        HdrFrame::new(f)
    }
}

/// Merge exposure brackets. Frames must share their pixel size (and orientation). Each is held as half floats from
/// the start ([`HdrFrame`]); a caller that can should pass [`merge_hdr_frames`] frames converted as they load.
pub fn merge_hdr(frames: Vec<Frame>, opts: &HdrOptions, progress: &Progress) -> Result<HdrResult> {
    merge_hdr_frames(frames.into_iter().map(HdrFrame::new).collect(), opts, progress)
}

/// [`merge_hdr`] of frames already held as half floats.
pub fn merge_hdr_frames(frames: Vec<HdrFrame>, opts: &HdrOptions, progress: &Progress) -> Result<HdrResult> {
    merge_hdr_impl(frames, opts, progress, false).map(|(r, _)| r)
}

/// One input frame after the merge's alignment: resampled into the reference's geometry (global fit, full-size
/// refinement, local flow, Lanczos-3), in its own exposure's units (not normalised to the reference).
#[derive(Clone, Debug)]
pub struct AlignedFrame {
    pub pixels: HalfImage,
    /// Which pixels the warp could fill (`false`: pulled from outside the frame); `None` when the frame was not
    /// resampled (the reference, or alignment off), so every pixel is its own.
    pub valid: Option<Vec<bool>>,
}

/// [`merge_hdr_frames`], also returning every input aligned to the reference (in the caller's order), as the
/// merge used them: for writing the bracket as layers ready to blend by hand.
pub fn merge_hdr_frames_aligned(frames: Vec<HdrFrame>, opts: &HdrOptions, progress: &Progress) -> Result<(HdrResult, Vec<AlignedFrame>)> {
    merge_hdr_impl(frames, opts, progress, true)
}

fn merge_hdr_impl(mut frames: Vec<HdrFrame>, opts: &HdrOptions, progress: &Progress, keep: bool) -> Result<(HdrResult, Vec<AlignedFrame>)> {
    let n = frames.len();
    if n < 2 {
        return Err(MergeError::TooFew(n, 2));
    }
    if n > MAX_FRAMES {
        return Err(MergeError::Mismatch(format!("HDR merge takes at most {MAX_FRAMES} photos ({n} given)")));
    }
    // empty frames first: nothing below (orientation, the row loops) is defined for them
    if frames.iter().any(|f| f.width() == 0 || f.height() == 0) {
        return Err(MergeError::Mismatch("HDR merge got a photo with no pixels".into()));
    }
    // a bracket mixing portrait and landscape shots has swapped sizes until each is turned upright, so
    // orientations are normalised before sizes are compared
    if frames.iter().any(|f| f.frame.orientation != frames[0].frame.orientation) {
        for f in frames.iter_mut() {
            if f.frame.orientation != lcc_geom::Orientation::Normal {
                f.with_full(Frame::orient);
            }
        }
    }
    let (w, h) = (frames[0].width(), frames[0].height());
    if frames.iter().any(|f| f.width() != w || f.height() != h) {
        return Err(MergeError::Mismatch("HDR merge needs photos of the same size".into()));
    }
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|p| p > MAX_PIXELS) {
        return Err(MergeError::Mismatch(format!("HDR merge takes photos of 1 to {MAX_PIXELS} pixels (got {w}×{h})")));
    }
    check(progress, 0.02, "Analysing exposures")?;
    // JPEG / TIFF brackets: the camera's response curve undone, so every frame is linear in scene radiance
    crate::response::linearise(&mut frames);

    // 1. brightness order and reference
    // an exposure that is NaN or infinite is no exposure (the median path takes over)
    let exif: Option<Vec<f64>> = frames.iter().map(|f| f.frame.exposure.filter(|v| v.is_finite())).collect();
    let medians: Vec<f32> = frames.par_iter().map(|f| median_luma(&f.pixels, f.frame.clip)).collect();
    let brightness: Vec<f64> = match &exif {
        Some(e) if e.iter().any(|v| (v - e[0]).abs() > 0.1) => e.clone(),
        _ => medians.iter().map(|m| (*m as f64).log2()).collect(),
    };
    // ties (equal brightness) by content, never by position
    let fingerprint: Vec<f64> = frames
        .par_iter()
        .map(|f| {
            (0..f.pixels.len())
                .step_by(997)
                .map(|i| {
                    let p = f.pixels.get(i);
                    p[0] as f64 + 2.0 * p[1] as f64 + 3.0 * p[2] as f64
                })
                .sum()
        })
        .collect();
    let mut input: Vec<usize> = (0..n).collect();
    input.sort_by(|&a, &b| {
        brightness[a].total_cmp(&brightness[b]).then(medians[a].total_cmp(&medians[b])).then(fingerprint[a].total_cmp(&fingerprint[b]))
    });
    // From here on frames are in brightness order (`input[p]` is the caller's index of position `p`): alignment seeds,
    // sums and deghost masks no longer depend on the order the caller passed. Per-frame results go back at the end.
    let mut slots: Vec<Option<HdrFrame>> = frames.into_iter().map(Some).collect();
    let mut frames: Vec<HdrFrame> = input.iter().filter_map(|&i| slots.get_mut(i).and_then(Option::take)).collect();
    if frames.len() != n {
        return Err(MergeError::Mismatch("HDR merge lost a frame while ordering them".into()));
    }
    let exif: Option<Vec<f64>> = exif.map(|e| input.iter().map(|&i| e[i]).collect());
    let medians: Vec<f32> = input.iter().map(|&i| medians[i]).collect();
    let brightness: Vec<f64> = input.iter().map(|&i| brightness[i]).collect();
    let order: Vec<usize> = (0..n).collect();
    let reference = n / 2;

    // 2. alignment
    let mut alignments = vec![Alignment::identity(); n];
    let mut local_shift = vec![0f32; n];
    let mut valid: Vec<Option<Vec<bool>>> = vec![None; n];
    if opts.align {
        check(progress, 0.05, "Aligning")?;
        let g0 = 0.18 / medians[reference].max(1e-6);
        let rel: Vec<f32> = (0..n).map(|i| 2f64.powf(brightness[reference] - brightness[i]) as f32).collect();
        let rel: Vec<f32> = if exif.is_some() && brightness.iter().any(|b| (b - brightness[0]).abs() > 0.1) {
            rel
        } else {
            (0..n).map(|i| medians[reference] / medians[i].max(1e-6)).collect()
        };
        // the small versions one frame at a time (only one is at full precision), the features in parallel
        let work: Vec<(Plane, f64)> =
            frames.iter().enumerate().map(|(i, f)| align::work_image(&f.pixels.to_rgb32f(), g0 * rel[i], align::WORK_EDGE)).collect();
        let feats: Vec<(crate::features::Features, f64)> = work.into_par_iter().map(|(p, s)| (crate::features::detect(&p, 1500), s)).collect();
        check(progress, 0.25, "Aligning")?;
        let al: Vec<(usize, Alignment)> = (0..n)
            .into_par_iter()
            .filter(|&i| i != reference)
            .map(|i| (i, align::align_pair(&feats[reference].0, &feats[i].0, feats[i].1, w, h, i as u64 + 1)))
            .collect();
        for (i, a) in al {
            alignments[i] = a;
        }
        check(progress, 0.3, "Refining the alignment")?;
        // the fit on small versions refined at full size (a tenth of a work pixel is most of a full one), then the
        // frame resampled; one frame at a time (both are parallel inside): each warped copy replaces its frame
        // before the next is made
        let ref_luma = refine::luma(&frames[reference].pixels.to_rgb32f(), g0 * rel[reference], frames[reference].frame.clip);
        for i in (0..n).filter(|&i| i != reference) {
            check(progress, 0.3 + 0.15 * i as f32 / n as f32, "Refining the alignment")?;
            let full = frames[i].pixels.to_rgb32f();
            let luma = refine::luma(&full, g0 * rel[i], frames[i].frame.clip);
            // the small versions' fit refined at full size; where they found nothing (a bright frame mostly clipped),
            // patches at full size still may, searching wider
            let (start, radius) = if alignments[i].is_identity() {
                (Homography::IDENTITY, refine::RECOVER_RADIUS)
            } else {
                (alignments[i].h, refine::radius_for(feats[i].1))
            };
            if let Some(a) = refine::fit(&ref_luma, &luma, &start, radius, i as u64 + 1, &refine::ALL_MODELS) {
                alignments[i] = a;
            }
            if alignments[i].is_identity() {
                continue;
            }
            check(progress, 0.3 + 0.15 * i as f32 / n as f32, "Resampling")?;
            // what the one model leaves (parallax, distortion): shifts measured tile by tile
            let fl = flow::estimate(&ref_luma, &luma, &alignments[i].h, flow::RADIUS);
            drop(luma);
            local_shift[i] = fl.max();
            let (img, v) = flow::warp(&full, &alignments[i].h, &fl);
            drop(full);
            frames[i].pixels = HalfImage::from_rgb32f(&img);
            valid[i] = Some(v);
        }
    }
    check(progress, 0.45, "Normalising exposures")?;

    // 3. exposure ratios between brightness neighbours, chained to the reference (ln units)
    let mut step_ln = vec![0f64; n.saturating_sub(1)];
    for p in 0..n - 1 {
        let (a, b) = (order[p], order[p + 1]);
        let est = log_ratio(&frames[a], valid[a].as_deref(), &frames[b], valid[b].as_deref());
        step_ln[p] = match (est, &exif) {
            (Some(r), _) => r,
            (None, Some(e)) => (e[b] - e[a]) * std::f64::consts::LN_2,
            (None, None) => ((medians[b] / medians[a].max(1e-6)) as f64).max(1e-6).ln(),
        };
    }
    let mut ln_k = vec![0f64; n];
    let rpos = n / 2;
    for p in (0..rpos).rev() {
        ln_k[order[p]] = ln_k[order[p + 1]] - step_ln[p];
    }
    for p in rpos + 1..n {
        ln_k[order[p]] = ln_k[order[p - 1]] + step_ln[p - 1];
    }
    let (lo, hi) = ln_k.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
    if !(lo.is_finite() && hi.is_finite()) || hi - lo > MAX_EXPOSURE_SPAN_EV * std::f64::consts::LN_2 {
        return Err(MergeError::Mismatch(format!(
            "the photos' exposures differ by more than {MAX_EXPOSURE_SPAN_EV} EV, or by an amount that cannot be measured: the exposure data in the files looks damaged"
        )));
    }
    let k: Vec<f32> = ln_k.iter().map(|v| v.exp() as f32).collect();
    let ev: Vec<f64> = ln_k.iter().map(|v| v / std::f64::consts::LN_2).collect();
    let ev_exif = exif.as_ref().map(|e| e.iter().map(|v| v - e[reference]).collect());

    // 4./5. deghost maps (small scale)
    check(progress, 0.55, "Deghosting")?;
    let ghost_small: Option<(Vec<Plane>, usize)> = opts.deghost.params().map(|(thr, r)| deghost_maps(&frames, &valid, &k, &order, reference, thr, r));
    check(progress, 0.7, "Merging")?;

    let darkest = order[0];
    let clips: Vec<f32> = frames.iter().map(|f| f.frame.clip).collect();
    // how close each pixel of each frame is to saturation: its brightest channel within 1 px (see `saturation`), as
    // half floats too
    let sat: Vec<HalfPlane> = frames.iter().map(|f| HalfPlane::from_f32(&saturation(&f.pixels))).collect();
    let mut out = Rgb32f::try_new(w, h).map_err(|_| MergeError::Output("not enough memory for the HDR merge".into()))?;
    let fr = &frames;
    let vd = &valid;
    let gs = ghost_small.as_ref();
    out.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let i_px = y * w + x;
            let mut acc = [0f64; 3];
            let mut ws = 0f64;
            // the reference at or near its clip: the radiance is at least this
            let mr = maxc(fr[reference].pixels.get(i_px));
            let bound = if mr >= 0.80 * clips[reference] { mr / k[reference] } else { 0.0 };
            for i in 0..n {
                if vd[i].as_ref().is_some_and(|v| !v[i_px]) {
                    continue;
                }
                let v = fr[i].pixels.get(i_px);
                let m = sat[i].get(i_px);
                let mut wt = k[i] * (1.0 - smoothstep(0.80 * clips[i], 0.96 * clips[i], m));
                if i == darkest {
                    wt += 1e-6;
                }
                if i == reference {
                    wt += 1e-9;
                } else if bound > 0.0 {
                    // a frame far darker than that saw something that moved there
                    wt *= smoothstep(0.35, 0.6, m / k[i] / bound);
                }
                if i != reference
                    && let Some((maps, fac)) = gs
                {
                    let g = sample_plane(&maps[i], (x as f32 + 0.5) / *fac as f32, (y as f32 + 0.5) / *fac as f32);
                    wt *= 1.0 - g;
                }
                if wt <= 0.0 {
                    continue;
                }
                let inv = 1.0 / k[i];
                for c in 0..3 {
                    acc[c] += (wt * v[c] * inv) as f64;
                }
                ws += wt as f64;
            }
            if ws > 0.0 {
                row[x] = acc.map(|a| (a / ws) as f32);
            } else {
                row[x] = fr[reference].pixels.get(i_px);
            }
        }
    });
    check(progress, 0.9, "Merging")?;
    // 6. the reference's own fine detail where it is well exposed
    let sat_ref = sat.get(reference).map(HalfPlane::to_f32).unwrap_or_default();
    drop(sat);
    reference_detail(&mut out, &frames[reference], &sat_ref);
    check(progress, 0.92, "Merging")?;

    let ghost = match &ghost_small {
        Some((maps, fac)) => {
            let fac = *fac as f32;
            let mut g = Plane::new(w, h);
            g.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                for (x, o) in row.iter_mut().enumerate() {
                    let (sx, sy) = ((x as f32 + 0.5) / fac, (y as f32 + 0.5) / fac);
                    *o = (0..n).filter(|&i| i != reference).map(|i| sample_plane(&maps[i], sx, sy)).fold(0.0, f32::max);
                }
            });
            g
        }
        None => Plane::new(0, 0),
    };
    // per-frame results in the caller's order
    let mut ev_in = vec![0.0; n];
    let mut alignments_in = vec![Alignment::identity(); n];
    let mut local_in = vec![0f32; n];
    for (p, &i) in input.iter().enumerate() {
        ev_in[i] = ev[p];
        alignments_in[i] = alignments[p].clone();
        local_in[i] = local_shift[p];
    }
    let ev_exif = ev_exif.map(|e: Vec<f64>| {
        let mut v = vec![0.0; n];
        for (p, &i) in input.iter().enumerate() {
            v[i] = e[p];
        }
        v
    });
    let rf = &frames[reference].frame;
    // the merge's white balance is the median of its inputs', as a panorama's: a CR2's or NEF's colour tags have none
    let wb_multipliers = consensus_multipliers(frames.iter().map(|f| &f.frame));
    let mut color = rf.color.clone();
    if let Some(multipliers) = wb_multipliers {
        color.set_as_shot_multipliers(multipliers);
    }
    let result = HdrResult {
        radiance: out,
        ghost,
        reference: input[reference],
        ev: ev_in,
        ev_exif,
        alignments: alignments_in,
        local_shift: local_in,
        color,
        raw: rf.raw,
        orientation: rf.orientation,
        metadata: rf.metadata.clone(),
        baseline_exposure: rf.baseline_exposure,
        lens: rf.lens.clone(),
        unread_opcodes: rf.unread_opcodes,
        wb_multipliers,
    };
    if !keep {
        return Ok((result, Vec::new()));
    }
    // back to the caller's order, moving each frame's pixels out (no copy)
    let mut slots: Vec<Option<AlignedFrame>> = vec![None; n];
    for (p, (f, v)) in frames.into_iter().zip(valid).enumerate() {
        if let Some(s) = input.get(p).and_then(|&i| slots.get_mut(i)) {
            *s = Some(AlignedFrame { pixels: f.pixels, valid: v });
        }
    }
    let aligned: Vec<AlignedFrame> = slots.into_iter().flatten().collect();
    if aligned.len() != n {
        return Err(MergeError::Mismatch("HDR merge lost a frame while returning them".into()));
    }
    Ok((result, aligned))
}

/// [`align::median_luma`] of half-float pixels (the same rule, through [`align::median_luma_of`]).
fn median_luma(img: &HalfImage, clip: f32) -> f32 {
    align::median_luma_of(img.len(), |i| img.get(i), clip)
}

/// Below this scale (Gaussian σ, pixels) the merge's detail comes from the reference where it is well exposed.
const DETAIL_SIGMA: f32 = 2.0;

/// Give `out` (the merged radiance, in the reference's units) the reference frame's finest detail where the reference
/// is well exposed. Every other frame was resampled into the reference's geometry (Lanczos-3 still softens the finest
/// detail a little) and is aligned to a fraction of a pixel, not exactly; the brightest frames carry the most weight
/// in the midtones and shadows, so the merge was a little softer than the reference alone. On luminance in √ space:
/// `√Y' = √Y + α · (d − blur(d))` with `d = √Y_ref − √Y`, i.e. the merge's detail below [`DETAIL_SIGMA`] swapped for the
/// reference's, and every channel scaled by `Y'/Y` so colour stays the merge's. `α` fades out where the reference nears
/// its clip (its highlights come from darker frames) and where it is dark (there its detail is mostly noise, and the
/// brighter frames' is cleaner).
fn reference_detail(out: &mut Rgb32f, hf: &HdrFrame, sat: &[f32]) {
    let (w, h) = (out.width, out.height);
    if hf.width() != w || hf.height() != h || sat.len() != w * h || w == 0 {
        return;
    }
    // the reference's pixels are read straight from the half floats: no full-size copy of the frame
    let pixels = &hf.pixels;
    let y = |p: [f32; 3]| align::luma(p).max(0.0);
    let c = hf.frame.clip;
    let (lo, hi) = if hf.frame.raw { (0.01, 0.05) } else { (0.04, 0.12) };
    let d_at = |i: usize| {
        let (m, r) = (out.data.get(i).copied().unwrap_or_default(), pixels.get(i));
        let dv = y(r).sqrt() - y(m).sqrt();
        if dv.is_finite() { dv } else { 0.0 }
    };
    // α per pixel, and α·d (d = √Y_ref − √Y_merge)
    let mut alpha = Plane::new(w, h);
    let mut ad = Plane::new(w, h);
    alpha.data.par_chunks_mut(w).zip(ad.data.par_chunks_mut(w)).enumerate().for_each(|(row, (arow, drow))| {
        for (x, (a, dv)) in arow.iter_mut().zip(drow.iter_mut()).enumerate() {
            let i = row * w + x;
            let Some(&s) = sat.get(i) else { continue };
            let r = pixels.get(i);
            *a = smoothstep(lo * c, hi * c, maxc(r)) * (1.0 - smoothstep(0.8 * c, 0.95 * c, s));
            *dv = *a * d_at(i);
        }
    });
    // d's blur over the pixels it applies to only (normalised by α's blur): the reference's clipped highlights,
    // where d is far below zero, must not pull their neighbours' blur down (that left a bright rim around them)
    let (ba, bad) = (gaussian(&alpha, DETAIL_SIGMA), gaussian(&ad, DETAIL_SIGMA));
    drop(ad);
    out.data.par_chunks_mut(w).enumerate().for_each(|(row, orow)| {
        for (x, p) in orow.iter_mut().enumerate() {
            let i = row * w + x;
            let (Some(&a), Some(&wa), Some(&wd)) = (alpha.data.get(i), ba.data.get(i), bad.data.get(i)) else { continue };
            let ym = y(*p);
            if a <= 0.0 || wa <= 1e-4 || ym <= 1e-12 {
                continue;
            }
            let dv = {
                let (m, r) = (*p, pixels.get(i));
                let v = y(r).sqrt() - y(m).sqrt();
                if v.is_finite() { v } else { 0.0 }
            };
            let sq = (ym.sqrt() + a * (dv - wd / wa)).max(0.0);
            let scale = sq * sq / ym;
            if scale.is_finite() {
                *p = p.map(|v| v * scale);
            }
        }
    });
}

/// Bilinear sample of a plane at continuous coordinates (pixel centres at +0.5).
pub(crate) fn sample_plane(p: &Plane, x: f32, y: f32) -> f32 {
    if p.width == 0 || p.height == 0 {
        return 0.0;
    }
    crate::features::bilinear(p, x, y)
}

/// Median of ln(b / a) on the green channel over pixels well exposed in both (≥ 500 samples).
fn log_ratio(a: &HdrFrame, va: Option<&[bool]>, b: &HdrFrame, vb: Option<&[bool]>) -> Option<f64> {
    let len = a.pixels.len().min(b.pixels.len());
    let step = (len / 400_000).max(1);
    let (ca, cb) = (a.frame.clip, b.frame.clip);
    let lo = |f: &HdrFrame| if f.frame.raw { 0.01 } else { 0.04 };
    let (la, lb) = (lo(a) * ca, lo(b) * cb);
    let mut v: Vec<f32> = (0..len)
        .into_par_iter()
        .step_by(step)
        .filter_map(|i| {
            if va.is_some_and(|v| !v[i]) || vb.is_some_and(|v| !v[i]) {
                return None;
            }
            let (pa, pb) = (a.pixels.get(i), b.pixels.get(i));
            if maxc(pa) >= 0.8 * ca || maxc(pb) >= 0.8 * cb || pa[1] <= la || pb[1] <= lb {
                return None;
            }
            Some((pb[1] / pa[1]).ln())
        })
        .collect();
    if v.len() < 500 {
        return None;
    }
    v.sort_by(|x, y| x.total_cmp(y));
    Some(v[v.len() / 2] as f64)
}

/// Box-downsample by `fac` (with the fraction of valid source pixels).
fn shrink(img: &HalfImage, valid: Option<&[bool]>, fac: usize) -> (Rgb32f, Vec<f32>) {
    let (w, h) = (img.width.div_ceil(fac), img.height.div_ceil(fac));
    let mut out = Rgb32f::new(w, h);
    let mut vf = vec![0f32; w * h];
    out.data.par_chunks_mut(w).zip(vf.par_chunks_mut(w)).enumerate().for_each(|(y, (row, vrow))| {
        for x in 0..w {
            let mut s = [0f32; 3];
            let (mut nv, mut nt) = (0usize, 0usize);
            for sy in y * fac..((y + 1) * fac).min(img.height) {
                for sx in x * fac..((x + 1) * fac).min(img.width) {
                    let i = sy * img.width + sx;
                    nt += 1;
                    if valid.is_none_or(|v| v[i]) {
                        let p = img.get(i);
                        for c in 0..3 {
                            s[c] += p[c];
                        }
                        nv += 1;
                    }
                }
            }
            if nv > 0 {
                row[x] = s.map(|v| v / nv as f32);
            }
            vrow[x] = nv as f32 / nt.max(1) as f32;
        }
    });
    (out, vf)
}

/// Per-frame ghost masks (0..1) at 1/`fac` scale; the reference's is all zero.
fn deghost_maps(
    frames: &[HdrFrame],
    valid: &[Option<Vec<bool>>],
    k: &[f32],
    order: &[usize],
    reference: usize,
    thr: f32,
    r: usize,
) -> (Vec<Plane>, usize) {
    let n = frames.len();
    let (w, h) = (frames[0].width(), frames[0].height());
    let fac = w.max(h).div_ceil(DEGHOST_EDGE).max(1);
    // the dilation/feather radius was chosen for a 1024 px map: keep it the same share of the picture
    let r = (r as f32 * (w.max(h) as f32 / fac as f32 / 1024.0).max(1.0)).round() as usize;
    let small: Vec<(Rgb32f, Vec<f32>)> = (0..n).into_par_iter().map(|i| shrink(&frames[i].pixels, valid[i].as_deref(), fac)).collect();
    let (sw, sh) = (small[0].0.width, small[0].0.height);
    let rpos = order.iter().position(|&i| i == reference).unwrap_or(0);
    // `dark`: the share of the clip below which a frame's (averaged) pixel is too noisy to predict from
    let good = |i: usize, p: usize, dark: f32| -> bool {
        let f = &frames[i].frame;
        let m = maxc(small[i].0.data[p]);
        small[i].1[p] > 0.99 && m < 0.8 * f.clip && m > dark * f.clip
    };
    let dark = |i: usize| if frames[i].frame.raw { 0.01 } else { 0.04 };
    // predicted reference radiance per pixel
    let pred: Vec<[f32; 3]> = (0..sw * sh)
        .into_par_iter()
        .map(|p| {
            let rad = |i: usize| small[i].0.data[p].map(|v| v / k[i]);
            // the reference predicts down to a tenth of the other frames' floor (the map's averaging tames its noise): in a
            // dark sky the brighter frames must not predict themselves, or their ghosts would look consistent
            if good(reference, p, dark(reference) * 0.1) {
                return rad(reference);
            }
            let bright = maxc(small[reference].0.data[p]) >= 0.8 * frames[reference].frame.clip;
            if bright {
                for q in (0..rpos).rev() {
                    if good(order[q], p, dark(order[q])) {
                        return rad(order[q]);
                    }
                }
                rad(order[0])
            } else {
                for &i in &order[rpos + 1..] {
                    if good(i, p, dark(i)) {
                        return rad(i);
                    }
                }
                rad(reference)
            }
        })
        .collect();
    let maps: Vec<Plane> = (0..n)
        .into_par_iter()
        .map(|i| {
            if i == reference {
                return Plane::new(sw, sh);
            }
            let f = &frames[i].frame;
            let e = if f.raw { 0.01 } else { 0.03 } * f.clip;
            let mut m = Plane::new(sw, sh);
            for p in 0..sw * sh {
                if small[i].1[p] < 0.5 {
                    continue;
                }
                let obs = small[i].0.data[p];
                let mut d = 0f32;
                for c in 0..3 {
                    let o = obs[c].min(f.clip);
                    let pr = (pred[p][c] * k[i]).min(f.clip);
                    d = d.max(((o + e) / (pr + e)).ln().abs());
                }
                m.data[p] = smoothstep(thr * 0.7, thr, d);
            }
            // dilate (max filter, square r) then feather
            let dil = dilate(&m, r);
            let mut g = gaussian(&dil, r as f32);
            for v in g.data.iter_mut() {
                *v = v.clamp(0.0, 1.0);
            }
            g
        })
        .collect();
    (maps, fac)
}

fn dilate(p: &Plane, r: usize) -> Plane {
    let (w, h) = (p.width, p.height);
    if w == 0 || h == 0 {
        return p.clone();
    }
    let mut tmp = Plane::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
            tmp.data[y * w + x] = p.data[y * w + a..=y * w + b].iter().copied().fold(0.0, f32::max);
        }
    }
    let mut out = Plane::new(w, h);
    for y in 0..h {
        let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
        for x in 0..w {
            out.data[y * w + x] = (a..=b).map(|yy| tmp.data[yy * w + x]).fold(0.0, f32::max);
        }
    }
    out
}

/// A frame's saturation per pixel: the brightest channel within 1 px (3 × 3). A demosaiced pixel next to clipped
/// photosites is interpolated from them and reads low in the channel that clipped (green, in camera RGB), so it loses
/// its weight with them. On real ARW brackets the brightest frame's green was 3–5 % low within 2 px of clipped pixels
/// (and linear to 1 % elsewhere), and as that frame carries the most weight, bright windows got magenta fringes.
fn saturation(img: &HalfImage) -> Vec<f32> {
    let (w, h) = (img.width, img.height);
    let m: Vec<f32> = (0..img.len()).into_par_iter().map(|i| maxc(img.get(i))).collect();
    if w == 0 || h == 0 {
        return m;
    }
    let mut rows = vec![0f32; w * h];
    rows.par_chunks_mut(w).zip(m.par_chunks(w)).for_each(|(out, src)| {
        for (x, o) in out.iter_mut().enumerate() {
            *o = src[x.saturating_sub(1)..=(x + 1).min(w - 1)].iter().copied().fold(0.0, f32::max);
        }
    });
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let (a, b) = (y.saturating_sub(1), (y + 1).min(h - 1));
        for (x, v) in row.iter_mut().enumerate() {
            *v = (a..=b).map(|yy| rows[yy * w + x]).fold(0.0, f32::max);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::no_progress;
    use lcc_geom::Orientation;

    /// A flat grey raw-like frame of `w × h` at `level`, with the EXIF exposure `exposure`.
    fn flat(w: usize, h: usize, level: f32, exposure: Option<f64>) -> Frame {
        let mut f = Frame::from_linear_rec2020(Rgb32f::from_fn(w, h, |_, _| [level; 3]), exposure);
        f.raw = true;
        f.clip = 1.0;
        f
    }

    fn opts() -> HdrOptions {
        HdrOptions { align: false, deghost: Deghost::None }
    }

    fn merge(frames: Vec<Frame>) -> Result<HdrResult> {
        merge_hdr(frames, &opts(), &no_progress)
    }

    fn assert_all_finite(r: &HdrResult) {
        assert!(r.radiance.data.iter().flatten().all(|v| v.is_finite()), "NaN or infinite radiance");
        assert!(r.ev.iter().all(|v| v.is_finite()), "{:?}", r.ev);
    }

    /// The unread opcodes of the reference frame's file go to the result, for the DNG written from it to refuse.
    #[test]
    fn the_reference_frames_unread_opcodes_reach_the_result() {
        let frames = |unread: [usize; 3]| -> Vec<Frame> {
            [(0.2f32, 0.0), (0.4, 1.0), (0.8, 2.0)]
                .into_iter()
                .zip(unread)
                .map(|((v, ev), unread_opcodes)| {
                    let mut f = Frame::from_linear_rec2020(Rgb32f::from_fn(24, 16, |x, y| [v + 0.001 * x as f32, v + 0.001 * y as f32, v]), Some(ev));
                    f.unread_opcodes = unread_opcodes;
                    f
                })
                .collect()
        };
        let r = merge(frames([0, 0, 0])).unwrap();
        assert_eq!(r.unread_opcodes, 0);
        let r = merge(frames([5, 5, 5])).unwrap();
        assert_eq!(r.unread_opcodes, 5);
        // only the reference frame's own count is the result's
        let mut distinct = frames([0, 0, 0]);
        for (i, f) in distinct.iter_mut().enumerate() {
            f.unread_opcodes = 100 + i;
        }
        let r = merge(distinct).unwrap();
        assert_eq!(r.unread_opcodes, 100 + r.reference);
    }

    #[test]
    fn too_few_frames_are_refused() {
        assert!(matches!(merge(vec![flat(8, 8, 0.2, Some(0.0))]), Err(MergeError::TooFew(1, 2))));
        assert!(matches!(merge(Vec::new()), Err(MergeError::TooFew(0, 2))));
    }

    #[test]
    fn frames_of_different_sizes_are_refused() {
        let r = merge(vec![flat(8, 8, 0.2, Some(0.0)), flat(8, 9, 0.2, Some(1.0))]);
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
    }

    #[test]
    fn zero_sized_frames_are_an_error_not_a_panic() {
        // two 0 x 0 frames passed the count and equal-size checks, then par_chunks_mut(0) panicked
        for (a, b) in [((0, 0), (0, 0)), ((0, 5), (0, 5)), ((5, 0), (5, 0)), ((0, 0), (8, 8)), ((8, 8), (0, 0))] {
            let r = merge(vec![flat(a.0, a.1, 0.2, Some(0.0)), flat(b.0, b.1, 0.2, Some(1.0))]);
            assert!(matches!(r, Err(MergeError::Mismatch(_))), "{a:?} {b:?}: {r:?}");
        }
        // with alignment and deghosting on as well
        let both = HdrOptions { align: true, deghost: Deghost::Low };
        let r = merge_hdr(vec![flat(0, 0, 0.2, Some(0.0)), flat(0, 0, 0.2, Some(1.0))], &both, &no_progress);
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
    }

    #[test]
    fn the_frame_count_is_capped_at_the_boundary() {
        let bracket = |n: usize| (0..n).map(|i| flat(4, 4, 0.2, Some(i as f64 * 0.01))).collect::<Vec<_>>();
        assert!(merge(bracket(MAX_FRAMES)).is_ok(), "exactly the cap is fine");
        let r = merge(bracket(MAX_FRAMES + 1));
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
    }

    #[test]
    fn a_bracket_mixing_portrait_and_landscape_is_turned_upright_before_sizes_are_compared() {
        // one landscape frame as shot, one shot on its side: 16 x 24 pixels that Rotate90 turns into 24 x 16.
        let landscape = flat(24, 16, 0.2, Some(0.0));
        let mut portrait = flat(16, 24, 0.4, Some(1.0));
        portrait.orientation = Orientation::Rotate90;
        let r = merge(vec![landscape, portrait]).expect("same size once upright");
        assert_eq!((r.radiance.width, r.radiance.height), (24, 16));
        assert_all_finite(&r);
        // and two frames that really differ in size after turning are still refused
        let mut sideways = flat(16, 25, 0.4, Some(1.0));
        sideways.orientation = Orientation::Rotate90;
        let r = merge(vec![flat(24, 16, 0.2, Some(0.0)), sideways]);
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
    }

    /// Three identical flat frames whose EXIF says 0, 1 and 2 EV: the pixels measure a ratio of 1 (0 EV), so
    /// the ev vector shows which source the merge used.
    fn ev_of_identical_frames(w: usize, h: usize) -> Vec<f64> {
        let r = merge((0..3).map(|i| flat(w, h, 0.2, Some(i as f64))).collect()).unwrap();
        assert_all_finite(&r);
        r.ev
    }

    #[test]
    fn exposure_ratio_comes_from_the_pixels_at_500_well_exposed_samples_and_from_exif_below() {
        // 499 samples: too few to measure, so the chained EXIF steps (-1, 0, +1 EV about the middle frame)
        let below = ev_of_identical_frames(499, 1);
        for (got, want) in below.iter().zip([-1.0, 0.0, 1.0]) {
            assert!((got - want).abs() < 1e-9, "{below:?}");
        }
        // 500 and 501 samples: measured, and the frames are identical, so every ratio is 1
        for (w, h) in [(500, 1), (501, 1), (25, 20)] {
            let at = ev_of_identical_frames(w, h);
            assert!(at.iter().all(|v| v.abs() < 1e-6), "{w}x{h}: {at:?}");
        }
    }

    #[test]
    fn without_exif_the_medians_order_and_scale_the_frames() {
        // 0.2, 0.05, 0.1 in the caller's order, no exposure data, too few samples to measure ratios
        let r = merge(vec![flat(30, 1, 0.2, None), flat(30, 1, 0.05, None), flat(30, 1, 0.1, None)]).unwrap();
        assert_eq!(r.reference, 2, "the middle brightness is the reference");
        for (got, want) in r.ev.iter().zip([1.0, -1.0, 0.0]) {
            assert!((got - want).abs() < 0.01, "{:?}", r.ev);
        }
        assert!(r.ev_exif.is_none());
        assert_all_finite(&r);
    }

    #[test]
    fn a_nan_or_infinite_exposure_counts_as_missing() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let r = merge(vec![flat(30, 1, 0.2, Some(bad)), flat(30, 1, 0.05, Some(0.0)), flat(30, 1, 0.1, Some(1.0))]).unwrap();
            assert!(r.ev_exif.is_none(), "{bad}: the EXIF is unusable when one frame lacks it");
            for (got, want) in r.ev.iter().zip([1.0, -1.0, 0.0]) {
                assert!((got - want).abs() < 0.01, "{bad}: {:?}", r.ev);
            }
            assert_all_finite(&r);
        }
    }

    #[test]
    fn exposures_that_overflow_the_exposure_factor_are_an_error_not_nan_pixels() {
        // 500 EV apart: exp() of that overflows an f32 factor to infinity (and 1/k to zero), so
        // weight x pixel was inf x 0 = NaN in every output pixel
        let r = merge(vec![flat(30, 1, 0.2, Some(-500.0)), flat(30, 1, 0.2, Some(0.0)), flat(30, 1, 0.2, Some(500.0))]);
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
        // the largest finite exposures too
        let r = merge(vec![flat(30, 1, 0.2, Some(-f64::MAX)), flat(30, 1, 0.2, Some(0.0)), flat(30, 1, 0.2, Some(f64::MAX))]);
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
        // at the span limit it still merges (just below), and one EV past it does not
        let span = MAX_EXPOSURE_SPAN_EV;
        let r = merge(vec![flat(30, 1, 0.2, Some(0.0)), flat(30, 1, 0.2, Some(span / 2.0)), flat(30, 1, 0.2, Some(span - 0.5))]);
        assert!(r.is_ok(), "{r:?}");
        let r = merge(vec![flat(30, 1, 0.2, Some(0.0)), flat(30, 1, 0.2, Some(span / 2.0)), flat(30, 1, 0.2, Some(span + 0.5))]);
        assert!(matches!(r, Err(MergeError::Mismatch(_))), "{r:?}");
    }

    #[test]
    fn every_deghost_level_merges_a_small_bracket() {
        for deghost in [Deghost::None, Deghost::Low, Deghost::Medium, Deghost::High] {
            let frames = vec![flat(40, 30, 0.05, Some(-1.0)), flat(40, 30, 0.1, Some(0.0)), flat(40, 30, 0.2, Some(1.0))];
            let r = merge_hdr(frames, &HdrOptions { align: false, deghost }, &no_progress).unwrap();
            assert_all_finite(&r);
            assert_eq!(r.ghost.width == 0, deghost == Deghost::None, "{deghost:?}");
        }
    }

    #[test]
    fn the_half_float_median_is_the_float_median() {
        // one definition of the rule, two pixel types: values exact in half precision give identical answers
        let img = Rgb32f::from_fn(37, 29, |x, y| {
            let v = ((x * 7 + y * 13) % 64) as f32 / 64.0;
            [v, v * 0.5, v * 0.25]
        });
        let half = HalfImage::from_rgb32f(&img);
        for clip in [0.5f32, 1.0, 2.0, 0.001] {
            assert_eq!(median_luma(&half, clip), align::median_luma(&img, clip), "clip {clip}");
        }
        // every pixel clipped: both fall back to the clip level
        let white = Rgb32f::from_fn(4, 4, |_, _| [1.0; 3]);
        assert_eq!(median_luma(&HalfImage::from_rgb32f(&white), 1.0), align::median_luma(&white, 1.0));
    }
}
