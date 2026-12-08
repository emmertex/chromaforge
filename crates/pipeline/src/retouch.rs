//! Retouch of the parts of people (beyond Lightroom; ported from OneSlips): Teeth so far. Each part
//! found on the photo ([`RetouchAnalysis`]) is changed by its section's sliders ([`Retouch`]),
//! blended in by the part's coverage, so nothing outside it changes. It runs on the scene-linear
//! image right after Smooth Skin (before exposure, tone and colour). Both renderers run this code:
//! the GPU renderer reads the scene-linear image back for it, as for Smooth Skin, so a preview and
//! an export match.
//!
//! The changes are made in log luminance and log colour ratios (`R/G`, `B/G`; neutral is 0), the
//! same terms Smooth Skin works in: a brightness change is a change of stops, a whiter tooth has
//! less yellow (red over green and green over blue moved towards neutral).
//!
//! Sources: own design (OneSlips), per-pixel shifts in log colour ratios.

use lcc_develop::{DevelopSettings, PartRequest, Retouch, RetouchAnalysis, RetouchPart, SegMask};
use lcc_geom::Point;
use lcc_raster::{Plane, Rgb32f, par_rows};

use crate::geometry::Frame;
use crate::local::log_lum;
use crate::masks::{SegGrid, refine_seg_logits};
use crate::skin::{MIN_COVER, fast_exp2, shifted, to_lab};

/// The stored analysis, when it is for the photo as it is turned now (in the coordinates read here: older ones are found
/// again, never applied) and the section is on.
fn analysis(s: &DevelopSettings) -> Option<&RetouchAnalysis> {
    if !s.section_enabled("retouch") || s.retouch.is_default() {
        return None;
    }
    s.retouch_analysis.as_ref().filter(|a| a.is_for(s.orientation))
}

/// The parts this render retouches, each with its stored segmentation (none when off, its eye is
/// off, or nothing was found for it).
fn parts(s: &DevelopSettings) -> Vec<(PartRequest, &SegMask)> {
    let Some(a) = analysis(s) else { return Vec::new() };
    let wanted = s.retouch.wanted(|k| s.retouch_section_on(k));
    wanted.into_iter().filter_map(|r| Some((r, a.mask(r)?.seg.as_ref()?))).collect()
}

/// Whether the retouch changes this render (it runs on the CPU, after Smooth Skin).
pub fn active(s: &DevelopSettings) -> bool {
    !parts(s).is_empty()
}

/// What the retouch's result depends on (`None` when it does nothing): a stage-cache key.
pub fn key(s: &DevelopSettings) -> Option<u64> {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    let parts = parts(s);
    if parts.is_empty() {
        return None;
    }
    let segs: Vec<(PartRequest, u32, &str, Option<[u64; 4]>)> =
        parts.iter().map(|(r, m)| (*r, m.side, m.data.as_str(), m.rect.map(|q| q.map(f64::to_bits)))).collect();
    let t = s.retouch.teeth;
    Some(BuildHasherDefault::<DefaultHasher>::default().hash_one(([t.whiten, t.brighten].map(f64::to_bits), t.person, segs)))
}

/// How far (output pixels) the retouch reads around a pixel it changes: nothing, it is per pixel.
pub fn reach(_s: &DevelopSettings, _ppl: f64) -> f64 {
    0.0
}

/// The change section settings `r` make to part `part` at a pixel `v` (log luminance, log `R/G`,
/// log `B/G`).
fn shift(part: RetouchPart, r: &Retouch, v: [f32; 3]) -> [f32; 3] {
    let f = |x: f64| if x.is_finite() { (x / 100.0).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let [_, a, b] = v;
    match part {
        RetouchPart::Teeth => {
            let (w, br) = (f(r.teeth.whiten), f(r.teeth.brighten));
            // yellow is red over green and blue under green: both moved towards neutral, and a
            // whiter tooth reads a touch brighter (Brighten: up to about half a stop)
            [0.45 * br + 0.12 * w, -0.6 * w * a.max(0.0), -0.75 * w * b.min(0.0)]
        }
    }
}

/// Apply the retouch to `img` (the output-resolution, scene-linear image `frame` draws, before
/// exposure), `ppl` output pixels per unit of the long edge. Does nothing when nothing was found
/// or the stored parts are damaged.
pub fn apply(img: &mut Rgb32f, s: &DevelopSettings, frame: &Frame, ppl: f64) {
    let (w, h) = (img.width, img.height);
    if w < 2 || h < 2 || !(ppl.is_finite() && ppl > 0.0) {
        return;
    }
    let r = s.retouch;
    for (req, seg) in parts(s) {
        let Some(grid) = SegGrid::new(seg) else { continue };
        let Some((x0, y0, cover)) = refined_coverage(&grid, frame, img, w, h) else { continue };
        let cw = cover.width;
        let end = y0.saturating_add(cover.height).min(h).saturating_mul(w);
        let Some(rows) = img.data.get_mut(y0.saturating_mul(w)..end) else { continue };
        par_rows(rows, w, |y, row| {
            for x in 0..cw {
                let m = cover.data.get(y * cw + x).copied().unwrap_or(0.0);
                if m < MIN_COVER {
                    continue;
                }
                let Some(px) = row.get(x0 + x).copied() else { continue };
                let Some(v) = to_lab(px) else { continue };
                let [dl, da, db] = shift(req.part, &r, v);
                let out = shifted(px, dl, da, db);
                if let Some(o) = row.get_mut(x0 + x) {
                    *o = std::array::from_fn(|k| px[k] + m * (out[k] - px[k]));
                }
            }
        });
    }
}

/// The coverage of `grid` over the output pixels it touches: the box's top-left corner and the
/// coverage there (`None` when it covers nothing of the output). The grid's own contour, which the tests of the
/// mapping compare against; the render uses [`refined_coverage`].
#[cfg(test)]
pub(crate) fn coverage(grid: &SegGrid, frame: &Frame, w: usize, h: usize) -> Option<(usize, usize, Plane)> {
    // the stored grid is on the photo before the warp: its coordinates go through the frame's mask seam
    let b = grid.bounds_above(crate::skin::MIN_LOGIT)?;
    let (x0, x1, y0, y1) = crate::skin::photo_box_in_output(frame, b, w, h)?;
    Some((x0, y0, crate::skin::grid_coverage(grid, frame, w, h, (x0, x1, y0, y1))))
}

/// The coverage of `grid` over the output pixels it touches, with the photo's own edges in it. The model's grid is much coarser than the output (its cells are tens of
/// pixels on a full-size photo) and the bilinear contour passes up to half a cell from the real edge, which shows as
/// blocks along a tooth. As for an AI mask, the grid's logits are guided-filtered by the photo's log luminance
/// ([`refine_seg_logits`]) so the contour lands on the tooth's edge, and the box grows by the filter's window (two cells)
/// so the contour can move out to it.
pub(crate) fn refined_coverage(grid: &SegGrid, frame: &Frame, img: &Rgb32f, w: usize, h: usize) -> Option<(usize, usize, Plane)> {
    let b = grid.bounds_above_padded(crate::skin::MIN_LOGIT, 2.0)?;
    let (x0, x1, y0, y1) = crate::skin::photo_box_in_output(frame, b, w, h)?;
    let to_photo = frame.for_mask(true).out_to_mask(w, h);
    let (mw, mh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let mut cover = Plane::new(mw, mh);
    par_rows(&mut cover.data, mw.max(1), |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = to_photo.apply(Point::new((x0 + x) as f64 + 0.5, (y0 + y) as f64 + 0.5));
            *v = if grid.contains(n) { grid.logit(n) } else { -16.0 };
        }
    });
    let mut guide = Plane::new(mw, mh);
    for y in 0..mh {
        let Some(row) = img.data.get((y0 + y) * w + x0..(y0 + y) * w + x1) else { continue };
        for (g, px) in guide.data[y * mw..(y + 1) * mw].iter_mut().zip(row) {
            *g = log_lum(*px);
        }
    }
    refine_seg_logits(grid, frame, w, &guide, &mut cover);
    cover.map_in_place(|l| 1.0 / (1.0 + fast_exp2(-l * std::f32::consts::LOG2_E)));
    Some((x0, y0, cover))
}
