//! Remove / Heal / Clone spots, rendered at output resolution in scene-linear light.
//!
//! - **Clone** copies the source patch with a feathered edge.
//! - **Heal** copies the source's *detail* and keeps the target's *tone*: result = src + blur(target − src)
//!   (frequency separation — a fast, stable approximation of gradient-domain healing).
//! - **Remove** picks its own way: a spot with a source (a click: the app chooses the best match
//!   nearby, scored by how well the source's surrounding annulus matches the target's, and chooses
//!   again when the spot moves) heals from it; a spot without one (a brushed stroke, which no single
//!   source fits) is rebuilt from its surroundings like Fill ([`synthesises`]).
//! - **Fill** (Content-Aware) rebuilds the spot from its surroundings instead of one source: a local
//!   network (MI-GAN, or LaMa when chosen in Settings; [`lcc_inpaint::ai`]) sees a window of the photo
//!   around the spot at its own 512 × 512 size and makes the spot's pixels, which are laid back at the
//!   photo's full resolution. The source offset is ignored.

use lcc_develop::{Process, Spot, SpotMode};
use lcc_geom::{Point, Rect, Vec2};
use lcc_raster::Rgb32f;

use crate::geometry::Frame;

use lcc_raster::smoothstep as smooth;

/// Most a spot's size counts for, in long edges: a size read from a sidecar isn't held to the slider's range, and one
/// far past the picture (or infinite) made the radius, the blur it heals with and the patch it reads from unbounded
/// (issue #1519). Two long edges cover the whole frame from anywhere in it.
const MAX_SPOT_SIZE: f64 = 2.0;

/// A spot's radius in output pixels, `ppl` output pixels to the long edge: at least a pixel (a size that is not a
/// number too), at most [`MAX_SPOT_SIZE`] long edges.
fn radius_px(size: f64, ppl: f64) -> f64 {
    let size = if size.is_nan() { 0.0 } else { size.min(MAX_SPOT_SIZE) };
    (size * ppl).max(1.0)
}

/// Spokes [`ring_stats`] samples along.
pub const RING_SPOKES: usize = 24;
/// Radii on each spoke (inner, middle, outer: [`score_radii`]).
pub const RING_RADII: usize = 3;
/// How much the inside of a source (texture continuity) counts in [`score`], against the surroundings' match.
pub const SCORE_INSIDE_WEIGHT: f32 = 0.5;

/// Directions (cos, sin) of the [`RING_SPOKES`] spokes [`ring_stats`] samples along.
pub fn ring_dirs() -> [(f32, f32); RING_SPOKES] {
    std::array::from_fn(|i| {
        let a = i as f32 / RING_SPOKES as f32 * std::f32::consts::TAU;
        (a.cos(), a.sin())
    })
}

/// The radii (inner, middle, outer) of the rings a source is scored on for a spot of radius `r`:
/// the surroundings (compared between target and source) and the inside of the source.
pub fn score_radii(r: f32) -> [[f32; RING_RADII]; 2] {
    let ring = |r0: f32, r1: f32| [r0, (r0 + r1) / 2.0, r1];
    [ring(r * 1.05, r * 1.6), ring(r * 0.2, r * 0.9)]
}

/// Samples of `img` along the spokes at three radii (spoke by spoke); `None` when one falls
/// outside the image.
fn ring_stats(img: &Rgb32f, c: (f32, f32), radii: [f32; RING_RADII]) -> Option<Vec<[f32; 3]>> {
    let mut out = Vec::new();
    for (cos, sin) in ring_dirs() {
        for rr in radii {
            let (x, y) = (c.0 + cos * rr, c.1 + sin * rr);
            if x < 0.0 || y < 0.0 || x >= img.width as f32 || y >= img.height as f32 {
                return None;
            }
            out.push(img.sample_bilinear(x, y));
        }
    }
    Some(out)
}

fn score(img: &Rgb32f, target: (f32, f32), source: (f32, f32), r: f32) -> f32 {
    let [around, within] = score_radii(r);
    let (Some(a), Some(b)) = (ring_stats(img, target, around), ring_stats(img, source, around)) else { return f32::MAX };
    // also compare the inside of the source against the target's surroundings (texture continuity)
    let inside = ring_stats(img, source, within);
    let mut s = 0.0;
    for (p, q) in a.iter().zip(&b) {
        for c in 0..3 {
            let (u, v) = (p[c].max(0.0).sqrt(), q[c].max(0.0).sqrt());
            s += (u - v) * (u - v);
        }
    }
    if let Some(ins) = inside {
        let mean_a: f32 = a.iter().map(|p| p[1].max(0.0).sqrt()).sum::<f32>() / a.len() as f32;
        let var: f32 = ins.iter().map(|p| (p[1].max(0.0).sqrt() - mean_a).powi(2)).sum::<f32>() / ins.len() as f32;
        s += var * a.len() as f32 * SCORE_INSIDE_WEIGHT;
    }
    s
}

/// Candidate source offsets (output pixels) for a spot of radius `r` at `target`, best first
/// (candidates reaching outside the image are left out).
pub fn ranked_sources(img: &Rgb32f, target: (f32, f32), r: f32) -> Vec<(f32, f32)> {
    let cands = candidates(r);
    let scores: Vec<f32> = cands.iter().map(|d| score(img, target, (target.0 + d.0, target.1 + d.1), r)).collect();
    rank(&cands, &scores)
}

/// The rings (in spot radii) the candidate sources lie on: the one table [`candidates`] is built from and
/// [`source_reach`], and so the window growth of [`window_for_reads_checked_with`], is read from.
const SOURCE_RINGS: [f32; 3] = [2.4, 3.2, 4.2];
/// Directions on each ring of [`SOURCE_RINGS`].
const SOURCE_DIRECTIONS: usize = 16;

/// The farthest a candidate source lies from its target, in spot radii.
pub fn source_reach() -> f32 {
    SOURCE_RINGS.iter().copied().fold(0.0, f32::max)
}

/// The source offsets [`ranked_sources`] tries for a spot of radius `r`, in order: [`SOURCE_DIRECTIONS`]
/// directions on each of the [`SOURCE_RINGS`].
pub fn candidates(r: f32) -> Vec<(f32, f32)> {
    let mut c = Vec::with_capacity(SOURCE_RINGS.len() * SOURCE_DIRECTIONS);
    for ring in SOURCE_RINGS {
        for i in 0..SOURCE_DIRECTIONS {
            let a = i as f32 / SOURCE_DIRECTIONS as f32 * std::f32::consts::TAU;
            c.push((a.cos() * r * ring, a.sin() * r * ring));
        }
    }
    c
}

/// `candidates` ordered by `scores` (best first, ties in candidate order), leaving out those
/// that scored `f32::MAX` (they reach outside the image).
pub fn rank(candidates: &[(f32, f32)], scores: &[f32]) -> Vec<(f32, f32)> {
    let mut c: Vec<(f32, (f32, f32))> = scores.iter().zip(candidates).filter(|(s, _)| **s < f32::MAX).map(|(s, d)| (*s, *d)).collect();
    c.sort_by(|a, b| a.0.total_cmp(&b.0));
    c.into_iter().map(|(_, d)| d).collect()
}

/// The offset used when no candidate fits in the image.
pub fn fallback_source(r: f32) -> (f32, f32) {
    (r * 2.5, 0.0)
}

/// Pick a source offset (in output pixels) for a remove/heal spot.
pub fn auto_source(img: &Rgb32f, target: (f32, f32), r: f32) -> (f32, f32) {
    ranked_sources(img, target, r).first().copied().unwrap_or_else(|| fallback_source(r))
}

/// The fixed-size picture of the whole frame a source is picked on ([`pick_source_in`]): the photo resampled to 512 px
/// under `s`'s framing. Built once for every spot of a plan that needs one.
pub struct PickBasis {
    frame: Frame,
    w: usize,
    h: usize,
    img: Rgb32f,
}

impl PickBasis {
    /// The picture of `src` developed with `s`; `None` when the frame has no pixels.
    pub fn new(src: &Rgb32f, info: &crate::SourceInfo, s: &lcc_develop::DevelopSettings) -> Option<PickBasis> {
        let frame = crate::frame_for(src, info, s, true);
        let (w, h) = frame.fit(512, 512);
        if w == 0 || h == 0 {
            return None;
        }
        let img = frame.sample(src, w, h);
        Some(PickBasis { frame, w, h, img })
    }
}

/// A source offset (normalized, as [`Spot::source_offset`]) for `spot` on `src` developed with
/// `s`: the best match, or with `avoid` (the current offset) the best one at least a spot radius
/// away from it ("refresh source"). `None` when no candidate fits in the image.
pub fn pick_source(src: &Rgb32f, info: &crate::SourceInfo, s: &lcc_develop::DevelopSettings, spot: &Spot, avoid: Option<Point>) -> Option<Point> {
    pick_source_in(&PickBasis::new(src, info, s)?, spot, avoid)
}

/// [`pick_source`] on a picture already made ([`PickBasis::new`]): the plan's spots share one.
pub fn pick_source_in(basis: &PickBasis, spot: &Spot, avoid: Option<Point>) -> Option<Point> {
    let PickBasis { frame, w, h, img } = basis;
    let (w, h) = (*w, *h);
    let (to_out, to_norm) = (frame.norm_to_out(w, h), frame.out_to_norm(w, h));
    let t = to_out.apply(*spot.points.first()?);
    let r = radius_px(spot.size, frame.px_per_long(w)) as f32;
    let avoid = avoid.map(|o| {
        let (a, b) = (to_out.apply(Point::new(0.0, 0.0)), to_out.apply(o));
        ((b.x - a.x) as f32, (b.y - a.y) as f32)
    });
    let far = |d: &(f32, f32)| avoid.is_none_or(|a| ((d.0 - a.0).powi(2) + (d.1 - a.1).powi(2)).sqrt() > r);
    let d = ranked_sources(img, (t.x as f32, t.y as f32), r).into_iter().find(far)?;
    let (n0, n1) = (to_norm.apply(t), to_norm.apply(Point::new(t.x + d.0 as f64, t.y + d.1 as f64)));
    Some(Point::new(n1.x - n0.x, n1.y - n0.y))
}

/// The most a window grows to take in the spots that touch it.
const MAX_SPOT_SPAN: usize = if cfg!(target_arch = "wasm32") { 4096 } else { 8192 };
/// Strokes with more dabs than this are not examined dab by dab (the render would be too slow anyway).
const MAX_DABS_CONSIDERED: usize = 200_000;

/// (A convenience of the tests: the render asks [`window_for_reads_checked_with`] through [`crate::render_window`].)
/// `win` (a window of the `full_w × full_h` output of `frame`) grown to hold, for every spot (or
/// Auto Mask stroke) that reaches into it, the whole spot and the patch it reads from: [`apply`] works on the pixels it
/// is given, so a spot cut by the window's edge, or whose source lies outside it, would come out
/// different from the same spot in the whole render. The boxes come from [`spot_reads`], that is from
/// [`layout`] and the candidate rings, not from a copy of their numbers. Growth that would pass
/// [`MAX_SPOT_SPAN`] pixels is not done (the window comes back as asked; see [`window_for_reads_checked`] to know).
#[cfg(test)]
pub fn window_for_reads(
    s: &lcc_develop::DevelopSettings,
    frame: &Frame,
    full_w: usize,
    full_h: usize,
    ppl: f64,
    win: crate::PixelWindow,
) -> crate::PixelWindow {
    window_for_reads_with(s, frame, full_w, full_h, ppl, win, &[])
}

/// [`window_for_reads`] that also holds every box of `patches` (output pixels: [`crate::genpatch::patch_boxes`]) it
/// touches, whole.
#[cfg(test)]
pub fn window_for_reads_with(
    s: &lcc_develop::DevelopSettings,
    frame: &Frame,
    full_w: usize,
    full_h: usize,
    ppl: f64,
    win: crate::PixelWindow,
    patches: &[Rect],
) -> crate::PixelWindow {
    window_for_reads_checked_with(s, frame, full_w, full_h, ppl, win, patches).unwrap_or(win)
}

/// What [`apply`] reads and writes for `spot` in the `w × h` output of `frame`, in output pixels: the box the spot
/// works in, and the box its pixels are read from (the first wholly inside the second).
///
/// The target box is [`layout`]'s own box (the one function that sizes it, for the CPU and the GPU renderer alike)
/// with a pixel of slack, since a window lays the same box out in its own coordinates and rounds its edges there. The
/// source box is the target box moved by the source offset [`layout`] gives (a spot that rebuilds or evens out its own
/// pixels has offset zero, so reads nothing outside its box); a spot that picks its own source reads every
/// candidate ([`source_reach`] radii out, taking in the patch around each) and the rings [`score`] compares
/// around the first point ([`score_radii`] out from each candidate). A Content-Aware fill also reads the window of the
/// photo its network sees ([`network_view`]). `None` for a spot that works on no pixel, or whose source offset is not a
/// number.
pub fn spot_reads(spot: &Spot, frame: &Frame, w: usize, h: usize, ppl: f64) -> Option<(Rect, Rect)> {
    let l = layout(spot, frame, w, h, ppl)?;
    let target = Rect::new(l.bx as f64, l.by as f64, (l.bx + l.bw) as f64, (l.by + l.bh) as f64).inflate(1.0, 1.0);
    let source = match l.offset {
        Some((dx, dy)) => target.translate(Vec2::new(f64::from(dx), f64::from(dy))),
        None => {
            let r = f64::from(l.r);
            let search = f64::from(source_reach()) * r + 1.0;
            let scored = (f64::from(source_reach()) * r + f64::from(score_radii(l.r)[0][2])) + 1.0;
            let first = l.pts.first().map_or(target.center(), |p| Point::new(f64::from(p.0), f64::from(p.1)));
            target.inflate(search, search).union(&Rect::from_center(first, 2.0 * scored, 2.0 * scored))
        }
    };
    // (Generate draws a stored patch, not a network fill)
    let source = match network_view(&l, w, h) {
        Some(seen) if l.fill && spot.mode != SpotMode::Generate => source.union(&seen),
        _ => source,
    };
    let finite = |r: &Rect| [r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite());
    (finite(&target) && finite(&source)).then_some((target, source))
}

/// The part of a `w × h` output a network sees to fill the spot laid out as `l`, with a few pixels to spare. A zoomed
/// view is drawn in pieces: each that holds this shows the network the same surroundings, so they fill the spot alike
/// (and one run of it serves them all).
fn network_view(l: &SpotLayout, w: usize, h: usize) -> Option<Rect> {
    // the stroke's pixels, and the one more [`fill_box`] takes
    let reach = l.reach + 1.5;
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &l.pts {
        x0 = x0.min(p.0 - reach);
        y0 = y0.min(p.1 - reach);
        x1 = x1.max(p.0 + reach);
        y1 = y1.max(p.1 + reach);
    }
    let low = |v: f32| v.max(0.0).floor() as usize;
    let high = |v: f32, edge: usize| (v.max(0.0).ceil() as usize).min(edge);
    let (x, y, side) = model::view(w, h, (low(x0), low(y0), high(x1, w), high(y1, h)))?;
    Some(Rect::new(x as f64, y as f64, x.saturating_add(side) as f64, y.saturating_add(side) as f64).inflate(4.0, 4.0))
}

/// What an Auto Mask dab reaches beyond its own radius, in radii: the surroundings the stroke weighs each dab against
/// and the refine that follows it ([`masks::auto_refine`]). The window takes in at least what the refine reads
/// ([`masks::auto_stroke_sigma`] gives its blur).
const AUTO_DAB_REACH: f64 = 2.5;

/// [`window_for_reads`], or `None` when holding everything the window reads would take more than
/// [`MAX_SPOT_SPAN`] pixels along an axis, or an Auto Mask stroke holds more than [`MAX_DABS_CONSIDERED`] dabs: a caller that can show something else (the loupe's
/// whole-frame render) must, because the window alone would come out wrong.
#[cfg(test)]
pub fn window_for_reads_checked(
    s: &lcc_develop::DevelopSettings,
    frame: &Frame,
    full_w: usize,
    full_h: usize,
    ppl: f64,
    win: crate::PixelWindow,
) -> Option<crate::PixelWindow> {
    window_for_reads_checked_with(s, frame, full_w, full_h, ppl, win, &[])
}

/// [`window_for_reads_checked`] that also holds every box of `patches` (output pixels: [`crate::genpatch::patch_boxes`])
/// that the window touches, whole: the grain a generated patch gets is fitted from the pixels of its whole rectangle, so a
/// window with part of it would fit other noise than the whole render does. `None` when that takes more than
/// [`MAX_SPOT_SPAN`] pixels along an axis, like everything else a window reads.
pub fn window_for_reads_checked_with(
    s: &lcc_develop::DevelopSettings,
    frame: &Frame,
    full_w: usize,
    full_h: usize,
    ppl: f64,
    win: crate::PixelWindow,
    patches: &[Rect],
) -> Option<crate::PixelWindow> {
    let spots = &s.spots;
    let autos: Vec<&lcc_develop::BrushStroke> = s
        .masks
        .iter()
        .filter(|m| m.visible)
        .flat_map(|m| &m.components)
        .filter_map(|c| match &c.shape {
            lcc_develop::MaskShape::Brush { strokes } => Some(strokes),
            _ => None,
        })
        .flatten()
        .filter(|st| st.auto_mask)
        .collect();
    if spots.is_empty() && autos.is_empty() && patches.is_empty() {
        return Some(win);
    }
    let mut reads: Vec<(Rect, Rect)> = spots.iter().filter_map(|spot| spot_reads(spot, frame, full_w, full_h, ppl)).collect();
    // (a patch is read whole: it is its own box and its own source)
    reads.extend(patches.iter().map(|p| (*p, *p)));
    // Auto Mask strokes weigh each dab by its similarity to the pixel under the dab's centre and
    // refine the stroke over a couple of radii: each dab matters to pixels that far
    let mut dab_boxes: Vec<Rect> = Vec::new();
    for st in autos {
        // One more than the window takes, so a stroke past it is still recognised as past it
        // without the other 1.8 million dabs being built first (#1520).
        let dabs = crate::masks::brush_dabs_within(st, frame, full_w, full_h, MAX_DABS_CONSIDERED + 1);
        // (a stroke too long to look at dab by dab cannot be held by a window we know the size of: no answer, never a
        // window that cuts it at its edge)
        if dabs.dabs.len() > MAX_DABS_CONSIDERED {
            return None;
        }
        let reach = (AUTO_DAB_REACH * dabs.r).max(dabs.r + crate::masks::auto_stroke_margin(&dabs));
        for d in &dabs.dabs {
            let b = Rect::from_center(*d, 2.0 * reach, 2.0 * reach);
            if [b.x0, b.y0, b.x1, b.y1].iter().all(|v| v.is_finite()) {
                dab_boxes.push(b);
            }
        }
    }
    let frame_box = Rect::new(0.0, 0.0, full_w as f64, full_h as f64);
    let too_wide = |r: &Rect| r.width() > MAX_SPOT_SPAN as f64 || r.height() > MAX_SPOT_SPAN as f64;
    let touches = |a: &Rect, b: &Rect| !a.intersect(b).is_empty();
    let mut r = Rect::from_xywh(win.x as f64, win.y as f64, win.w as f64, win.h as f64);
    // a dab reaching the requested window needs its surroundings, once: the pixels that brings in
    // are only read, not drawn on (unlike spots, whose patches other spots may read)
    let asked = r;
    for b in dab_boxes.iter().filter(|b| touches(&asked, b)) {
        r = r.union(b);
    }
    r = r.intersect(&frame_box);
    if too_wide(&r) {
        return None;
    }
    // a spot that reaches in brings in its box and its source, and another spot may reach into those: until it settles
    for _ in 0..=reads.len() {
        let mut grown = r;
        for (t, s) in &reads {
            if touches(&r, t) {
                grown = grown.union(t).union(s);
            }
        }
        let grown = grown.intersect(&frame_box);
        if grown == r {
            break;
        }
        if too_wide(&grown) {
            return None;
        }
        r = grown;
    }
    let r = r.round_out();
    let (x, y) = (r.x0 as usize, r.y0 as usize);
    Some(
        crate::PixelWindow { x, y, w: (r.x1 as usize).saturating_sub(x).max(1), h: (r.y1 as usize).saturating_sub(y).max(1) }.clamped(full_w, full_h),
    )
}

/// The padding around a spot's stroke box that [`apply`] works in, in spot radii. Content-aware
/// fill reads the spot's surroundings (3 radii: a patch of them as big as the hole, clear of it, lends the fill its
/// fine texture, [`crate::fill_texture`]); clone, heal and remove read their tone ring (1.5 radii).
/// [`layout`] adds it to the box, and [`spot_reads`] (so the window growth of [`window_for_reads_checked_with`]) takes the box from there.
fn box_pad(spot: &Spot) -> f32 {
    match spot.mode {
        // a cable is thin: the fill reads grain from beside it, well off
        SpotMode::Cable => 12.0,
        _ if synthesises(spot) => 3.0,
        _ => 1.5,
    }
}

/// How far `spot` hides what is under it, as a factor of its radius; `None` when it hides nothing of its own. What
/// generative fill must not upload. A match with no wildcard: a new mode has to answer.
pub fn hides(spot: &Spot) -> Option<f32> {
    match spot.mode {
        SpotMode::Remove | SpotMode::Heal | SpotMode::Clone | SpotMode::Fill | SpotMode::Cable => Some(if synthesises(spot) { GROW } else { 1.0 }),
        // evens the tone: what is there stays there
        SpotMode::Flat => None,
        // what it shows is its generated patch, which the upload composites; without one it changes nothing
        SpotMode::Generate => None,
    }
}

/// Whether `spot` is rebuilt from its surroundings (content-aware synthesis) rather than copied from
/// one source: Fill, Generate and a Remove spot without a source. (A Generate spot is laid out as a fill, which is what
/// [`apply`] would draw; the render skips one whose patch is not there, so it changes nothing until it is.)
pub fn synthesises(spot: &Spot) -> bool {
    matches!(spot.mode, SpotMode::Fill | SpotMode::Generate | SpotMode::Cable) || (spot.mode == SpotMode::Remove && stored_source(spot).is_none())
}

/// Whether `spot` copies its pixels from a source patch: Clone, Heal and a Remove with a source. Fill and Generate
/// rebuild from the box around them, Even Out ([`SpotMode::Flat`]) rescales its own pixels, and a Remove without a
/// source is a fill ([`synthesises`]): none of those has a source to read or to choose.
pub fn reads_a_source(spot: &Spot) -> bool {
    !synthesises(spot) && spot.mode != SpotMode::Flat
}

/// Whether `spot` reads a source patch and has not been given one: the app chooses it ([`pick_source`]) before the
/// render, the same way for every render of the edit (a window, the whole frame, an export).
pub fn needs_picked_source(spot: &Spot) -> bool {
    reads_a_source(spot) && stored_source(spot).is_none()
}

/// The source offset stored on `spot` when it is a place: a stored offset that is not a number (or is infinite) is no
/// source (it would sample as the photo's top-left corner), so the spot is one that has none to read.
pub fn stored_source(spot: &Spot) -> Option<Point> {
    spot.source_offset.filter(|o| o.x.is_finite() && o.y.is_finite())
}

/// Whether a Remove spot's stroke is brushed (its points spread further than its radius): one
/// source rarely fits such an area, so Remove rebuilds it from its surroundings instead.
pub fn brushed(spot: &Spot) -> bool {
    let Some(first) = spot.points.first() else { return false };
    let r = if spot.size.is_finite() { spot.size.max(0.0) } else { 0.0 };
    spot.points.iter().any(|p| (p.x - first.x).hypot(p.y - first.y) > r)
}

/// Whether Heal takes its tone from the stroke's edge ([`heal_patch`], from process V12) rather than from a blur of
/// everything around the spot (`surround_field`, how V1–V11 edits keep rendering). The GPU renderer asks here too.
pub fn heals_from_edge(process: Process) -> bool {
    match process {
        Process::V1
        | Process::V2
        | Process::V3
        | Process::V4
        | Process::V5
        | Process::V6
        | Process::V7
        | Process::V8
        | Process::V9
        | Process::V10
        | Process::V11 => false,
        Process::V12 | Process::V13 | Process::V14 | Process::V15 | Process::V16 | Process::V17 | Process::V18 => true,
    }
}

/// A pixel whose stroke alpha is under this is outside the stroke: the surroundings the tone correction is read from.
/// With [`WEIGHT_FLOOR`], [`GAIN_RANGE`], [`GAIN_OWN_FLOOR`] and the two sigmas below, the numbers of the Heal tone
/// correction up to process V11 and of Even Out, which the GPU kernels (`spot.wgsl`) are given by the GPU's
/// `constants()` and the renderer's sigmas from the functions here: one recipe, `surround_field`.
pub const OUTSIDE_ALPHA: f32 = 0.02;
/// The least a blurred weight counts as, where the stroke leaves no surroundings in reach.
pub const WEIGHT_FLOOR: f32 = 1e-4;
/// The range of Even Out's gain, and the least tone of the spot's own it divides by.
pub const GAIN_RANGE: [f32; 2] = [0.5, 3.0];
pub const GAIN_OWN_FLOOR: f32 = 1e-5;

/// The blur (pixels) that interpolates the surroundings' tone across the stroke, for a spot of radius `r`.
pub fn surround_sigma(r: f32) -> f32 {
    (r * 0.6).max(1.0)
}

/// The finer blur (pixels) of Even Out's own smooth tone: finer than the shadow, coarser than grain.
pub fn own_sigma(r: f32) -> f32 {
    (r * 0.15).max(1.0)
}

/// Normalized convolution of `value` over the pixels outside the stroke (`alpha < OUTSIDE_ALPHA`) of a `bw × bh` box: per
/// pixel the smooth field those pixels make, interpolated across the stroke (a membrane-like interpolation).
fn surround_field(alpha: &[f32], bw: usize, bh: usize, r: f32, value: impl Fn(usize) -> [f32; 3]) -> Vec<[f32; 3]> {
    let outside: Vec<f32> = alpha.iter().map(|a| if *a < OUTSIDE_ALPHA { 1.0 } else { 0.0 }).collect();
    let around = Rgb32f {
        width: bw,
        height: bh,
        data: outside
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let v = value(i);
                [v[0] * m, v[1] * m, v[2] * m]
            })
            .collect(),
    };
    let wts = lcc_raster::Plane { width: bw, height: bh, data: outside };
    let sigma = surround_sigma(r);
    let (ba, bm) = (lcc_raster::blur::gaussian(&around, sigma), lcc_raster::blur::gaussian(&wts, sigma));
    ba.data
        .iter()
        .zip(&bm.data)
        .map(|(a, m)| {
            let m = m.max(WEIGHT_FLOOR);
            [a[0] / m, a[1] / m, a[2] / m]
        })
        .collect()
}

/// The least a channel counts as where Heal compares the patch with the surroundings by ratio (linear light).
const HEAL_FLOOR: f32 = 1.0 / 1024.0;
/// How far (natural log of the ratio) a pixel may stand off the edge's overall trend before it counts as something
/// else than what is being healed: a lock of hair, the edge of a dress.
const HEAL_OTHER: f32 = 0.22;
/// How far an edge value may stand off the trend and be followed as it is. From there it fades back to the trend,
/// which it reaches at twice this.
const HEAL_OUTLIER: f32 = 0.12;
/// How far a value may stand off while the trend is being fitted; further off it counts for nothing.
const HEAL_FIT_LIMIT: f64 = 0.25;
/// Relaxation sweeps at each size of the membrane solve.
const HEAL_SWEEPS: usize = 16;

/// One pixel of the membrane: not part of it, to be solved, or held at the edge's value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cell {
    Away,
    Free,
    Held,
}

/// Heal: gives the patch `src` the colour and brightness of the target's surroundings, and keeps the patch's texture.
/// `alpha`, `tgt` and `src` hold the `bw × bh` box around the stroke; `r` is the spot's radius in pixels. Both
/// renderers call this.
///
/// The ratio target / patch is read along the stroke's edge and spread across the stroke as a membrane (the smoothest
/// surface that meets those edge values), so the tone follows a gradient across the spot and meets the surroundings
/// without a seam. As a ratio, the patch's texture keeps its contrast relative to its new brightness.
///
/// Where the stroke runs into something else that carries on past it (hair beside skin, the edge of a dress), that part
/// of the target is left as it is ([`kept_structures`]) and the colour is read from the rest of the edge only. Healing
/// over it would end it in the shape of the brush, and following its colour would smear it across the patch. A mark
/// that lies inside the stroke, or something thin crossing it, is healed.
pub fn heal_patch(alpha: &[f32], tgt: &[[f32; 3]], src: &mut [[f32; 3]], bw: usize, bh: usize, r: f32) {
    let n = bw.saturating_mul(bh);
    if n == 0 || alpha.len() != n || tgt.len() != n || src.len() != n {
        return;
    }
    let r = if r.is_finite() { r.max(1.0) } else { 1.0 };
    let inside: Vec<bool> = alpha.iter().map(|a| *a >= OUTSIDE_ALPHA).collect();
    let outside: Vec<bool> = inside.iter().map(|i| !i).collect();
    let rim = ring(&inside, bw);
    let value = surround_ratio(tgt, src, &outside, bw, bh, r);
    let trend = Trend::fit(&rim, &value, bw, r);

    // how far each pixel is from "the patch, in the surroundings' tone"
    let sigma = (r * 0.05).max(1.0);
    let smooth_of = |data: &[[f32; 3]]| lcc_raster::blur::gaussian(&Rgb32f { width: bw, height: bh, data: data.to_vec() }, sigma).data;
    let off: Vec<f32> = smooth_of(tgt)
        .iter()
        .zip(smooth_of(src))
        .enumerate()
        .map(|(i, (t, s))| {
            let want = trend.at(i % bw, i / bw);
            let log = log_ratio(*t, s);
            (0..3).map(|c| (log[c] - want[c]).abs()).fold(0.0, f32::max)
        })
        .collect();
    let keep = kept_structures(&off, &inside, &rim, bw, bh, r);

    let solve: Vec<bool> = inside.iter().zip(&keep).map(|(i, k)| *i && *k <= 0.9).collect();
    let beside = dilate(&keep.iter().map(|k| *k > 0.25).collect::<Vec<_>>(), bw, bh, 2);
    // the colour comes only from surroundings of the same material
    let same: Vec<bool> = (0..n).map(|i| !inside[i] && !beside[i] && off[i] < HEAL_OTHER * 0.7).collect();
    let solve_rim = ring(&solve, bw);
    let same = if solve_rim.iter().zip(&same).filter(|(a, b)| **a && **b).count() < 8 { outside } else { same };
    let mut value = surround_ratio(tgt, src, &same, bw, bh, r);
    let mut held: Vec<bool> = solve_rim.iter().zip(&same).map(|(a, b)| *a && *b).collect();
    if held.iter().filter(|h| **h).count() < 8 {
        held = rim;
    }
    let trend = Trend::fit(&held, &value, bw, r);
    for (i, v) in value.iter_mut().enumerate() {
        let want = trend.at(i % bw, i / bw);
        let far = (0..3).map(|c| (v[c] - want[c]).abs()).fold(0.0, f32::max);
        if far > HEAL_OUTLIER {
            let left = (2.0 * HEAL_OUTLIER - far).max(0.0) / far;
            *v = std::array::from_fn(|c| want[c] + (v[c] - want[c]) * left);
        }
    }
    let cells: Vec<Cell> = (0..n)
        .map(|i| {
            if solve[i] {
                Cell::Free
            } else if held[i] {
                Cell::Held
            } else {
                Cell::Away
            }
        })
        .collect();
    let membrane = membrane_over_stroke(&cells, &value, bw);
    for (i, s) in src.iter_mut().enumerate() {
        if alpha[i] <= 0.0 {
            continue;
        }
        let m = if solve[i] {
            membrane[i]
        } else if inside[i] {
            trend.at(i % bw, i / bw)
        } else {
            value[i]
        };
        let healed: [f32; 3] = std::array::from_fn(|c| ((s[c].max(0.0) + HEAL_FLOOR) * m[c].clamp(-4.0, 4.0).exp() - HEAL_FLOOR).max(0.0));
        let k = keep[i];
        *s = if k > 0.0 { std::array::from_fn(|c| healed[c] + (finite_or(tgt[i][c], healed[c]) - healed[c]) * k) } else { healed };
    }
}

fn finite_or(v: f32, other: f32) -> f32 {
    if v.is_finite() { v } else { other }
}

/// ln(target / patch) per channel; 0 where that is not a number.
fn log_ratio(t: [f32; 3], s: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|c| {
        let v = ((t[c].max(0.0) + HEAL_FLOOR) / (s[c].max(0.0) + HEAL_FLOOR)).ln();
        if v.is_finite() { v } else { 0.0 }
    })
}

/// The ratio target / patch around each pixel, taken from the pixels marked `from` alone and smoothed a little, so that
/// single grains don't set the tone.
fn surround_ratio(tgt: &[[f32; 3]], src: &[[f32; 3]], from: &[bool], bw: usize, bh: usize, r: f32) -> Vec<[f32; 3]> {
    let ratio: Vec<[f32; 3]> = tgt.iter().zip(src).zip(from).map(|((t, s), f)| if *f { log_ratio(*t, *s) } else { [0.0; 3] }).collect();
    let weight: Vec<f32> = from.iter().map(|f| if *f { 1.0 } else { 0.0 }).collect();
    let sigma = (r * 0.15).max(1.0);
    let sum = lcc_raster::blur::gaussian(&Rgb32f { width: bw, height: bh, data: ratio }, sigma);
    let weight = lcc_raster::blur::gaussian(&lcc_raster::Plane { width: bw, height: bh, data: weight }, sigma);
    sum.data.iter().zip(&weight.data).map(|(s, w)| s.map(|v| v / w.max(WEIGHT_FLOOR))).collect()
}

/// The pixels just outside `mask`: those that touch it on a side.
fn ring(mask: &[bool], bw: usize) -> Vec<bool> {
    let at = |i: Option<usize>| i.and_then(|i| mask.get(i)).copied().unwrap_or(false);
    (0..mask.len())
        .map(|i| {
            let x = i % bw;
            !mask[i] && (at((x > 0).then(|| i - 1)) || at((x + 1 < bw).then(|| i + 1)) || at(i.checked_sub(bw)) || at(Some(i + bw)))
        })
        .collect()
}

/// How many set pixels each pixel has within `k` in both directions, and how many pixels that window holds in the box.
fn window_counts(mask: &[bool], bw: usize, bh: usize, k: usize) -> Vec<(u32, u32)> {
    let stride = bw + 1;
    let mut sums = vec![0u32; stride * (bh + 1)];
    for y in 0..bh {
        let mut row = 0u32;
        for x in 0..bw {
            row += u32::from(mask.get(y * bw + x).copied().unwrap_or(false));
            let above = sums.get(y * stride + x + 1).copied().unwrap_or(0);
            if let Some(s) = sums.get_mut((y + 1) * stride + x + 1) {
                *s = above + row;
            }
        }
    }
    let sum = |x: usize, y: usize| sums.get(y * stride + x).copied().unwrap_or(0);
    (0..bw * bh)
        .map(|i| {
            let (x, y) = (i % bw, i / bw);
            let (x0, y0, x1, y1) = (x.saturating_sub(k), y.saturating_sub(k), (x + k + 1).min(bw), (y + k + 1).min(bh));
            let count = (sum(x1, y1) + sum(x0, y0)).saturating_sub(sum(x0, y1) + sum(x1, y0));
            (count, ((x1 - x0) * (y1 - y0)) as u32)
        })
        .collect()
}

/// `mask` grown by a square of reach `k`.
fn dilate(mask: &[bool], bw: usize, bh: usize, k: usize) -> Vec<bool> {
    window_counts(mask, bw, bh, k).into_iter().map(|(set, _)| set > 0).collect()
}

/// `mask` shrunk by a square of reach `k`.
fn erode(mask: &[bool], bw: usize, bh: usize, k: usize) -> Vec<bool> {
    window_counts(mask, bw, bh, k).into_iter().map(|(set, all)| set == all).collect()
}

/// The pixels of `within` that connect to a pixel of `seeds` inside it.
fn connected(seeds: &[bool], within: &[bool], bw: usize) -> Vec<bool> {
    let mut out = vec![false; within.len()];
    let mut next: Vec<usize> = (0..within.len()).filter(|&i| within[i] && seeds.get(i).copied().unwrap_or(false)).collect();
    for &i in &next {
        out[i] = true;
    }
    while let Some(i) = next.pop() {
        let x = i % bw;
        let around = [(x > 0).then(|| i - 1), (x + 1 < bw).then(|| i + 1), i.checked_sub(bw), Some(i + bw)];
        for j in around.into_iter().flatten() {
            if within.get(j).copied().unwrap_or(false)
                && let Some(o) = out.get_mut(j)
                && !*o
            {
                *o = true;
                next.push(j);
            }
        }
    }
    out
}

/// How much of each pixel of the target Heal leaves alone (0..1). `off` is how far each pixel is from the patch in the
/// surroundings' tone. Left alone: what differs from it, is thick somewhere, and runs out of the stroke there, with the
/// strands joined to it and the small gaps between them. All zero when that would be most of the stroke: the user is
/// then painting that thing out.
fn kept_structures(off: &[f32], inside: &[bool], rim: &[bool], bw: usize, bh: usize, r: f32) -> Vec<f32> {
    let other: Vec<bool> = off.iter().map(|o| *o > HEAL_OTHER).collect();
    let k = ((r * 0.15).round() as usize).max(2);
    let thick = dilate(&erode(&other, bw, bh, k), bw, bh, k);
    let seeds: Vec<bool> = dilate(rim, bw, bh, 2).iter().zip(&thick).map(|(a, b)| *a && *b).collect();
    let core = connected(&seeds, &thick, bw);
    let strands = connected(&core, &other, bw);
    let closed = erode(&dilate(&strands, bw, bh, k), bw, bh, k);
    let kept: Vec<bool> = closed.iter().zip(&strands).map(|(a, b)| *a || *b).collect();
    let covered = inside.iter().filter(|i| **i).count();
    let left = kept.iter().zip(inside).filter(|(k, i)| **k && **i).count();
    if left == 0 || left * 5 > covered * 3 {
        return vec![0.0; off.len()];
    }
    // soft where the structure itself fades out
    let near = dilate(&kept, bw, bh, k);
    let weight: Vec<f32> = (0..off.len())
        .map(|i| {
            if kept[i] {
                1.0
            } else if near[i] {
                ((off[i] - HEAL_OTHER * 0.5) / (HEAL_OTHER * 0.7)).clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
        .collect();
    lcc_raster::blur::gaussian(&lcc_raster::Plane { width: bw, height: bh, data: weight }, 0.8).data.into_iter().map(|w| w.clamp(0.0, 1.0)).collect()
}

/// The overall tone of the stroke's edge: per channel a value and its slope across the spot.
struct Trend {
    /// Rows: the value, the slope along x, the slope along y; one column per channel.
    plane: [[f64; 3]; 3],
    origin: (f64, f64),
    scale: f64,
}

impl Trend {
    /// Fitted to `value` at the pixels marked `on`, with those that stand far off it (in any channel) left out.
    fn fit(on: &[bool], value: &[[f32; 3]], bw: usize, r: f32) -> Trend {
        let held: Vec<usize> = (0..on.len().min(value.len())).filter(|&i| on[i]).collect();
        let count = held.len().max(1) as f64;
        // from the middle of the edge, so the same pixels give the same plane whatever box they are in
        let origin = (held.iter().map(|&i| (i % bw) as f64).sum::<f64>() / count, held.iter().map(|&i| (i / bw) as f64).sum::<f64>() / count);
        let mut trend = Trend { plane: [[0.0; 3]; 3], origin, scale: 1.0 / f64::from(r.max(1.0)) };
        if held.is_empty() {
            return trend;
        }
        // start from the median, which a minority of outliers can't move
        for c in 0..3 {
            let mut sorted: Vec<f32> = held.iter().map(|&i| value[i][c]).collect();
            sorted.sort_by(f32::total_cmp);
            trend.plane[0][c] = f64::from(sorted[sorted.len() / 2]);
        }
        for pass in 0..8 {
            // the sums of the weighted least squares: the same matrix for every channel
            let mut m = [[0.0f64; 3]; 3];
            let mut rhs = [[0.0f64; 3]; 3];
            for &i in &held {
                let (x, y) = trend.offset(i % bw, i / bw);
                let want = trend.at(i % bw, i / bw);
                let far = f64::from((0..3).map(|c| (value[i][c] - want[c]).abs()).fold(0.0, f32::max));
                let w = if pass < 4 {
                    if far <= HEAL_FIT_LIMIT * 0.5 { 1.0 } else { (HEAL_FIT_LIMIT * 0.5 / far).powi(2) }
                } else {
                    (1.0 - (far / HEAL_FIT_LIMIT).powi(2)).max(0.0).powi(2) + 1e-6
                };
                let row = [1.0, x, y];
                for a in 0..3 {
                    for b in 0..3 {
                        m[a][b] += w * row[a] * row[b];
                    }
                    for c in 0..3 {
                        rhs[a][c] += w * row[a] * f64::from(value[i][c]);
                    }
                }
            }
            let mut next = trend.plane;
            for c in 0..3 {
                let system = std::array::from_fn(|a| [m[a][0], m[a][1], m[a][2], rhs[a][c]]);
                let Some(solved) = solve3(system) else { return trend };
                for a in 0..3 {
                    next[a][c] = solved[a];
                }
            }
            trend.plane = next;
        }
        trend
    }

    fn offset(&self, x: usize, y: usize) -> (f64, f64) {
        ((x as f64 - self.origin.0) * self.scale, (y as f64 - self.origin.1) * self.scale)
    }

    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let (x, y) = self.offset(x, y);
        std::array::from_fn(|c| (self.plane[0][c] + self.plane[1][c] * x + self.plane[2][c] * y) as f32)
    }
}

/// Solves the 3 × 3 system `m` (three rows of coefficients and the right-hand side); `None` when it has no one answer
/// (every edge pixel in a line). A slight pull of the two slopes towards flat keeps a thin edge from tilting wildly.
fn solve3(m: [[f64; 4]; 3]) -> Option<[f64; 3]> {
    let [mut a, mut b, mut c] = m;
    b[1] += 1e-3 * a[0];
    c[2] += 1e-3 * a[0];
    let det = |p: [f64; 3], q: [f64; 3], s: [f64; 3]| {
        p[0] * (q[1] * s[2] - q[2] * s[1]) - p[1] * (q[0] * s[2] - q[2] * s[0]) + p[2] * (q[0] * s[1] - q[1] * s[0])
    };
    let rows = |a: [f64; 4]| [a[0], a[1], a[2]];
    let d = det(rows(a), rows(b), rows(c));
    if !d.is_finite() || d.abs() < 1e-9 {
        return None;
    }
    let mut out = [0.0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let swap = |row: &mut [f64; 4]| {
            let mut v = [row[0], row[1], row[2]];
            if let Some(x) = v.get_mut(k) {
                *x = row[3];
            }
            v
        };
        *o = det(swap(&mut a), swap(&mut b), swap(&mut c)) / d;
    }
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// [`solve_membrane`] on the part of the box the stroke and its edge take up. The box can be a pixel larger or smaller
/// in a zoomed render than in the whole one; solved from the stroke's own corner, both get the same answer.
fn membrane_over_stroke(cells: &[Cell], value: &[[f32; 3]], bw: usize) -> Vec<[f32; 3]> {
    let mut out = value.to_vec();
    let used = || cells.iter().enumerate().filter(|(_, c)| **c != Cell::Away).map(|(i, _)| (i % bw, i / bw));
    let Some((x0, y0, x1, y1)) = used().fold(None, |b: Option<(usize, usize, usize, usize)>, (x, y)| {
        let (x0, y0, x1, y1) = b.unwrap_or((x, y, x, y));
        Some((x0.min(x), y0.min(y), x1.max(x), y1.max(y)))
    }) else {
        return out;
    };
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
    let at = |i: usize| (y0 + i / w) * bw + x0 + i % w;
    let part_cells: Vec<Cell> = (0..w * h).map(|i| cells.get(at(i)).copied().unwrap_or(Cell::Away)).collect();
    let part: Vec<[f32; 3]> = (0..w * h).map(|i| value.get(at(i)).copied().unwrap_or_default()).collect();
    for (i, v) in solve_membrane(&part_cells, &part, w, h, 0).into_iter().enumerate() {
        if let Some(o) = out.get_mut(at(i)) {
            *o = v;
        }
    }
    out
}

/// The membrane over the free pixels that meets the held ones: solved at half size first (and so on down) for a start,
/// then relaxed. Away pixels take no part.
fn solve_membrane(cells: &[Cell], value: &[[f32; 3]], w: usize, h: usize, depth: usize) -> Vec<[f32; 3]> {
    let mut out = value.to_vec();
    let small = w <= 4 || h <= 4 || depth >= 16;
    if small {
        let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
        for (_, v) in cells.iter().zip(value).filter(|(c, _)| **c == Cell::Held) {
            sum = [sum[0] + v[0], sum[1] + v[1], sum[2] + v[2]];
            n += 1.0;
        }
        let mean = sum.map(|s| s / n.max(1.0));
        for (o, _) in out.iter_mut().zip(cells).filter(|(_, c)| **c == Cell::Free) {
            *o = mean;
        }
    } else {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut coarse_cells = vec![Cell::Away; cw * ch];
        let mut coarse = vec![[0.0f32; 3]; cw * ch];
        let mut held = vec![0.0f32; cw * ch];
        for (i, (cell, v)) in cells.iter().zip(value).enumerate() {
            let j = (i / w / 2) * cw + (i % w) / 2;
            let (Some(cc), Some(cv), Some(count)) = (coarse_cells.get_mut(j), coarse.get_mut(j), held.get_mut(j)) else { continue };
            match cell {
                Cell::Held => {
                    *cc = Cell::Held;
                    *cv = [cv[0] + v[0], cv[1] + v[1], cv[2] + v[2]];
                    *count += 1.0;
                }
                Cell::Free if *cc == Cell::Away => *cc = Cell::Free,
                _ => {}
            }
        }
        for (v, n) in coarse.iter_mut().zip(&held) {
            *v = v.map(|s| s / n.max(1.0));
        }
        let solved = solve_membrane(&coarse_cells, &coarse, cw, ch, depth + 1);
        for (i, (o, cell)) in out.iter_mut().zip(cells).enumerate() {
            if *cell == Cell::Free
                && let Some(v) = solved.get((i / w / 2) * cw + (i % w) / 2)
            {
                *o = *v;
            }
        }
    }
    let free: Vec<usize> = cells.iter().enumerate().filter(|(_, c)| **c == Cell::Free).map(|(i, _)| i).collect();
    let sweeps = if small { 4 * HEAL_SWEEPS } else { HEAL_SWEEPS };
    for _ in 0..sweeps {
        for &i in &free {
            let (x, y) = (i % w, i / w);
            let around = [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)];
            let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
            for j in around.into_iter().flatten() {
                if cells.get(j).is_some_and(|c| *c != Cell::Away)
                    && let Some(v) = out.get(j)
                {
                    sum = [sum[0] + v[0], sum[1] + v[1], sum[2] + v[2]];
                    n += 1.0;
                }
            }
            if n > 0.0
                && let Some(o) = out.get_mut(i)
            {
                // over-relaxed, to settle in fewer sweeps
                *o = std::array::from_fn(|c| o[c] + 1.5 * (sum[c] / n - o[c]));
            }
        }
    }
    out
}

/// Even Out ([`SpotMode::Flat`]): per pixel and channel, the gain that lifts the box's smooth tone under the stroke
/// to the tone its surroundings reach there (a membrane-like interpolation from outside the stroke:
/// [`surround_field`]), so a soft shadow — sensor dust, a transmission dip — is divided out and the
/// texture inside stays.
fn flat_gain(tgt: &[[f32; 3]], alpha: &[f32], bw: usize, bh: usize, r: f32) -> Vec<[f32; 3]> {
    let wanted = surround_field(alpha, bw, bh, r, |i| tgt.get(i).copied().unwrap_or_default());
    // the spot's own smooth tone: blurred finer than the shadow, coarser than grain
    let own = lcc_raster::blur::gaussian(&Rgb32f { width: bw, height: bh, data: tgt.to_vec() }, own_sigma(r));
    wanted
        .iter()
        .zip(&own.data)
        .map(|(want, has)| {
            std::array::from_fn(|c| {
                let (want, has) = (want[c], has[c]);
                if has > GAIN_OWN_FLOOR && want.is_finite() { (want / has).clamp(GAIN_RANGE[0], GAIN_RANGE[1]) } else { 1.0 }
            })
        })
        .collect()
}

/// One spot as both renderers lay it out, in output pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotLayout {
    /// Radius.
    pub r: f32,
    /// The stroke's points.
    pub pts: Vec<(f32, f32)>,
    /// Where the patch is read from, relative to the target; `None`: chosen automatically
    /// ([`auto_source`] around the first point, on the image as the earlier spots left it).
    pub offset: Option<(f32, f32)>,
    /// The box the spot works in: left, top, width, height (inside the image, never empty).
    pub bx: usize,
    pub by: usize,
    pub bw: usize,
    pub bh: usize,
    /// Alpha at distance d from the stroke: `(1 − smoothstep(inner, reach, d)) · opacity`.
    pub inner: f32,
    /// The stroke's outer edge: `r`, grown by [`GROW`] for the spots rebuilt from their surroundings.
    pub reach: f32,
    pub opacity: f32,
    /// Heal / Remove (tone from the surroundings) rather than Clone or Fill.
    pub heal: bool,
    /// Rebuilt from the box around it ([`synthesises`]: Fill, Generate, a Remove without a source;
    /// CPU only: the GPU renderer runs this stage on the CPU for such a photo).
    pub fill: bool,
    /// Even Out ([`SpotMode::Flat`]; the GPU renderer's `spot_apply` mirrors [`flat_gain`]).
    pub flat: bool,
}

/// A spot's stroke in output pixels, and the box around it, not yet clipped to the image.
pub(crate) struct Extent {
    r: f32,
    pts: Vec<(f32, f32)>,
    reach: f32,
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
}

/// `spot`'s extent in a `w × h` output of `frame`; `None` when it has no points.
pub(crate) fn extent(spot: &Spot, frame: &Frame, w: usize, h: usize, ppl: f64) -> Option<Extent> {
    let to_out = frame.norm_to_out(w, h);
    let r = radius_px(spot.size, ppl) as f32;
    let pts: Vec<(f32, f32)> = spot
        .points
        .iter()
        .map(|p| {
            let q = to_out.apply(*p);
            (q.x as f32, q.y as f32)
        })
        .collect();
    pts.first()?;
    // a rebuilt area grows by itself, to take in an object's soft edge
    let reach = if synthesises(spot) { r * GROW + 1.0 } else { r };
    // Bounding box of the stroke.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &pts {
        x0 = x0.min(p.0 - reach);
        y0 = y0.min(p.1 - reach);
        x1 = x1.max(p.0 + reach);
        y1 = y1.max(p.1 + reach);
    }
    let pad = box_pad(spot) * r;
    Some(Extent { r, pts, reach, left: x0 - pad, top: y0 - pad, right: x1 + pad, bottom: y1 + pad })
}

/// `spot`'s layout in a `w × h` output of `frame` (`ppl` = output pixels per long-edge unit);
/// `None` when it has no points or its box misses the image.
pub fn layout(spot: &Spot, frame: &Frame, w: usize, h: usize, ppl: f64) -> Option<SpotLayout> {
    let Extent { r, pts, reach, left, top, right, bottom } = extent(spot, frame, w, h, ppl)?;
    let to_out = frame.norm_to_out(w, h);
    let fill = synthesises(spot);
    let flat = spot.mode == SpotMode::Flat;
    let offset = if !reads_a_source(spot) {
        Some((0.0, 0.0))
    } else {
        stored_source(spot).map(|o| {
            let a = to_out.apply(Point::new(0.0, 0.0));
            let b = to_out.apply(o);
            ((b.x - a.x) as f32, (b.y - a.y) as f32)
        })
    };
    let (bx0, by0) = ((left.floor().max(0.0)) as usize, (top.floor().max(0.0)) as usize);
    let (bx1, by1) = ((right.ceil() as usize).min(w), (bottom.ceil() as usize).min(h));
    if bx1 <= bx0 || by1 <= by0 {
        return None;
    }
    let feather = (spot.feather / 100.0).clamp(0.0, 1.0) as f32;
    Some(SpotLayout {
        r,
        pts,
        offset,
        bx: bx0,
        by: by0,
        bw: bx1 - bx0,
        bh: by1 - by0,
        inner: reach * (1.0 - feather * 0.8),
        reach,
        opacity: (spot.opacity / 100.0).clamp(0.0, 1.0) as f32,
        heal: matches!(spot.mode, SpotMode::Remove | SpotMode::Heal),
        fill,
        flat,
    })
}

/// Content-Aware fill of the box: `src` becomes `tgt` with every pixel under the stroke (`alpha > 0`) rebuilt by a local
/// network (MI-GAN, or LaMa when chosen in Settings; [`lcc_inpaint::ai`]), which sees a window of the photo around
/// the hole at its own 512 × 512 size and gives back only the hole's pixels, so the fill is at the photo's full
/// resolution. With no network installed (the first run, before MI-GAN is fetched) it is a smooth membrane fill.
#[allow(clippy::too_many_arguments)]
fn fill_box(img: &Rgb32f, (bx0, by0): (usize, usize), src: &mut [[f32; 3]], tgt: &[[f32; 3]], alpha: &[f32], bw: usize, bh: usize) -> Filled {
    let stop = fill_cancel();
    let cancelled = || stop.load(std::sync::atomic::Ordering::Relaxed);
    if cancelled() {
        return Filled::Cancelled;
    }
    // one more pixel than drawn: the fill's edge never shows
    let hole = lcc_inpaint::dilate(bw, bh, &alpha.iter().map(|a| in_hole(*a)).collect::<Vec<_>>(), 1);
    let done = model::fill(img, (bx0, by0, bw, bh), &hole, &cancelled);
    if cancelled() {
        return Filled::Cancelled;
    }
    if let Some(done) = done
        && done.len() == src.len()
    {
        src.copy_from_slice(&done);
        return Filled::Done;
    }
    let flat: Vec<f32> = tgt.iter().flatten().map(|v| v.max(0.0).sqrt()).collect();
    let out = lcc_inpaint::membrane_fill(bw, bh, 3, &flat, &hole);
    let (pixels, _) = out.as_chunks::<3>();
    for (d, v) in src.iter_mut().zip(pixels) {
        *d = v.map(|c| c * c);
    }
    // a smooth fill is the answer when there is no network; when there is one and it gave nothing, it stands in
    if model::id() == 0 { Filled::Done } else { Filled::StandIn }
}

/// How a fill came out of [`fill_box`].
enum Filled {
    /// Made as it should be: kept in memory and on disk.
    Done,
    /// A smooth fill in place of a network that gave nothing: kept in memory only, so the next session tries again.
    StandIn,
    /// Cancelled: left out of the picture.
    Cancelled,
}

/// Set by the "Filling spots" row's cancel: a fill being solved stops, and is left out of the picture.
pub fn fill_cancel() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    static FLAG: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> = std::sync::OnceLock::new();
    FLAG.get_or_init(Default::default).clone()
}

/// Fills the user cancelled, by key: left out of renders until the spot or the photo around it changes
/// (a new key), so a cancelled fill is not started again by the next render.
static FILLS_CANCELLED: std::sync::Mutex<Vec<u128>> = std::sync::Mutex::new(Vec::new());

fn cancelled_fills() -> std::sync::MutexGuard<'static, Vec<u128>> {
    FILLS_CANCELLED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Cable spot fill (`lcc_cable::fill`): thin `hole` rebuilt smooth across the line with its sides' grain. `src` ends
/// up holding the whole box (pixels outside the hole unchanged).
fn fill_cable(src: &mut [[f32; 3]], tgt: &[[f32; 3]], hole: &[bool], bw: usize, bh: usize, seed: u64) {
    let flat: Vec<f32> = tgt.iter().flatten().copied().collect();
    let out = lcc_cable::fill(bw, bh, &flat, hole, seed);
    let (pixels, _) = out.as_chunks::<3>();
    for (d, v) in src.iter_mut().zip(pixels) {
        *d = *v;
    }
}

/// Dabs extending a cable's stroke three radii past both ends along its direction. A stroke often stops partway along
/// a cable; reading the cable just past it as surroundings smeared its colour into the end. Only widens what the fill
/// solves: the stroke's alpha still decides which pixels change.
fn past_the_ends(pts: &[(f32, f32)], reach: f32) -> Vec<(f32, f32)> {
    let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else { return Vec::new() };
    // end direction: from the nearest dab two radii back along the stroke
    let far = |end: (f32, f32), q: &(f32, f32)| (q.0 - end.0).hypot(q.1 - end.1) >= 2.0 * reach;
    let ends = [(first, pts.iter().find(|q| far(first, q))), (last, pts.iter().rev().find(|q| far(last, q)))];
    ends.into_iter()
        .filter_map(|(end, back)| back.map(|b| (end, (end.0 - b.0, end.1 - b.1))))
        .flat_map(|(end, (dx, dy))| {
            let len = dx.hypot(dy);
            (1..=6u8).map(move |k| {
                let t = f32::from(k) * 0.5 * reach / len;
                (end.0 + dx * t, end.1 + dy * t)
            })
        })
        .collect()
}

/// The network side of [`fill_box`]; the web build has none (its fills are smooth).
#[cfg(not(target_arch = "wasm32"))]
mod model {
    use lcc_raster::Rgb32f;

    /// The box with its hole filled by the model in use, or `None` (none installed or loaded, or the hole does not fit).
    pub fn fill(img: &Rgb32f, rect: (usize, usize, usize, usize), hole: &[bool], stop: &(dyn Fn() -> bool + Sync)) -> Option<Vec<[f32; 3]>> {
        let Some(runner) = lcc_inpaint::ai::active() else {
            lcc_inpaint::ai::note_wanted();
            return None;
        };
        lcc_inpaint::ai::fill_box(&runner, &img.data, (img.width, img.height), rect, hole, stop)
    }

    /// The square `(x, y, side)` of a `w × h` picture a network sees around a hole bounded by `[x0, x1) × [y0, y1)`.
    pub fn view(w: usize, h: usize, hole: (usize, usize, usize, usize)) -> Option<(usize, usize, usize)> {
        lcc_inpaint::ai::choose_window(w, h, hole).map(|v| (v.x0, v.y0, v.side))
    }

    /// What a network fill depends on besides the box's pixels (see [`lcc_inpaint::ai::context_key`]).
    pub fn context(img: &Rgb32f, rect: (usize, usize, usize, usize), hole: &[bool]) -> u128 {
        lcc_inpaint::ai::context_key(&img.data, (img.width, img.height), rect, hole)
    }

    /// The model in use ([`lcc_inpaint::ai::active_id`]).
    pub fn id() -> u64 {
        lcc_inpaint::ai::active_id()
    }

    /// Every state the fill's model can be in: none in use, or each network ([`lcc_inpaint::ai::all_ids`]).
    pub fn ids() -> Vec<u64> {
        lcc_inpaint::ai::all_ids()
    }
}

#[cfg(target_arch = "wasm32")]
mod model {
    use lcc_raster::Rgb32f;

    pub fn fill(_: &Rgb32f, _: (usize, usize, usize, usize), _: &[bool], _: &(dyn Fn() -> bool + Sync)) -> Option<Vec<[f32; 3]>> {
        None
    }

    pub fn view(_: usize, _: usize, _: (usize, usize, usize, usize)) -> Option<(usize, usize, usize)> {
        None
    }

    pub fn context(_: &Rgb32f, _: (usize, usize, usize, usize), _: &[bool]) -> u128 {
        0
    }

    pub fn id() -> u64 {
        0
    }

    pub fn ids() -> Vec<u64> {
        vec![0]
    }
}

/// Which network the Content-Aware spots among `spots` are filled with, as a stamp for render caches: `0` when no spot
/// is filled by one. It changes when another model is chosen, or one arrives or goes, so a picture made without it is
/// drawn again.
pub fn fill_model_stamp(spots: &[Spot]) -> u64 {
    // (Generate draws a stored patch, not a network fill)
    if !spots.iter().any(|s| s.mode != SpotMode::Generate && synthesises(s)) {
        return 0;
    }
    #[cfg(test)]
    if let Some(id) = TEST_MODEL_ID.get() {
        return stamp_of(id);
    }
    stamp_of(model::id())
}

/// Every value [`fill_model_stamp`] can have for a photo with a network fill: one for each state the fill's model can
/// be in (no network installed, each network in use). A render kept while the fill was in one of these states is under
/// the key of that stamp, so one that looks for what a photo had kept tries each ([`fill_model_stamp`] is the state
/// now).
pub fn fill_model_stamps() -> Vec<u64> {
    model::ids().into_iter().map(stamp_of).collect()
}

fn stamp_of(id: u64) -> u64 {
    id.wrapping_add(1).wrapping_mul(0x9fb2_1c65_1e98_df25)
}

#[cfg(test)]
thread_local! {
    /// The model a test on this thread pretends is in use (the real choice is process-wide).
    pub(crate) static TEST_MODEL_ID: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// How far Fill and Generate grow the painted area by themselves (to take in an object's soft
/// edge and the start of its shadow): radius `r` becomes `r · GROW + 1` px.
pub const GROW: f32 = 1.12;

/// For each pixel of the `bw × bh` box at (`bx0`, `by0`): the distance from its centre to the
/// nearest of `pts`, where one lies within `reach` (elsewhere `f32::MAX`: the stroke paints nothing
/// there). Each point stamps only the pixels it can reach, instead of every pixel of the box
/// measuring every point: a patch outline of hundreds of points over a large box took seconds per
/// render (a OneSlips test note). The same distances as measuring every point.
fn nearest_point_distance(pts: &[(f32, f32)], bx0: usize, by0: usize, bw: usize, bh: usize, reach: f32) -> Vec<f32> {
    let mut near = vec![f32::MAX; bw.saturating_mul(bh)];
    // (one pixel of slack: the stamp holds every pixel centre within `reach`)
    let r = if reach.is_finite() { reach.max(0.0) + 1.0 } else { f32::MAX };
    for p in pts {
        if !(p.0.is_finite() && p.1.is_finite()) {
            continue; // measured as NaN, which the nearest-point minimum skips
        }
        let (lx, ly) = (p.0 - bx0 as f32, p.1 - by0 as f32);
        let (xa, xb) = (((lx - r).floor().max(0.0)) as usize, ((lx + r).ceil().max(0.0) as usize).min(bw));
        let (ya, yb) = (((ly - r).floor().max(0.0)) as usize, ((ly + r).ceil().max(0.0) as usize).min(bh));
        for y in ya..yb {
            let py = (by0 + y) as f32 + 0.5;
            for x in xa..xb {
                let px = (bx0 + x) as f32 + 0.5;
                let d = ((px - p.0).powi(2) + (py - p.1).powi(2)).sqrt();
                if let Some(n) = near.get_mut(y * bw + x) {
                    *n = n.min(d);
                }
            }
        }
    }
    near
}

/// Content-aware fills already solved (their box's pixels after the fill), by everything the fill
/// reads ([`fill_key`]): every render of the photo that holds the same box — the loupe and its
/// drafts, the before view, a thumbnail at the same size — takes the patch instead of solving it
/// again (a network run per spot per render made one finished patch outline keep every
/// core busy for over a minute: a OneSlips test note).
struct FillCache {
    entries: Vec<(u128, std::sync::Arc<Vec<[f32; 3]>>)>,
    bytes: usize,
}

/// Most bytes of solved fills kept (least recently used dropped first).
const FILL_CACHE_BYTES: usize = if cfg!(target_arch = "wasm32") { 32 << 20 } else { 192 << 20 };

impl FillCache {
    fn get(&mut self, key: u128) -> Option<std::sync::Arc<Vec<[f32; 3]>>> {
        let i = self.entries.iter().position(|(k, _)| *k == key)?;
        let e = self.entries.remove(i);
        let v = e.1.clone();
        self.entries.push(e);
        Some(v)
    }

    fn put(&mut self, key: u128, v: std::sync::Arc<Vec<[f32; 3]>>) {
        let size = v.len().saturating_mul(12);
        if size > FILL_CACHE_BYTES / 2 {
            return;
        }
        if let Some(i) = self.entries.iter().position(|(k, _)| *k == key) {
            let (_, old) = self.entries.remove(i);
            self.bytes = self.bytes.saturating_sub(old.len().saturating_mul(12));
        }
        while self.bytes.saturating_add(size) > FILL_CACHE_BYTES && !self.entries.is_empty() {
            let (_, old) = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(old.len().saturating_mul(12));
        }
        self.bytes = self.bytes.saturating_add(size);
        self.entries.push((key, v));
    }
}

/// The process's [`FillCache`] (a poisoned lock is taken over: the cache only holds finished results).
fn fills() -> std::sync::MutexGuard<'static, FillCache> {
    static CACHE: std::sync::Mutex<FillCache> = std::sync::Mutex::new(FillCache { entries: Vec::new(), bytes: 0 });
    CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The folder solved fills are also kept in, so a restart or another session of the same library takes them instead of
/// solving them again (a big fill takes a minute): the library's own folder, set by the engine. `None`: memory only.
static FILL_DISK: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Most files kept in the fill folder; the least recently written are removed past it.
const FILL_DISK_FILES: usize = 400;
const FILL_MAGIC: &[u8; 8] = b"CFFILL1\0";

/// Where fills are kept on disk (`None`: nowhere). The key already covers the box's pixels, the stroke and the seed.
pub fn set_fill_cache_dir(dir: Option<std::path::PathBuf>) {
    let mut d = FILL_DISK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *d != dir {
        *d = dir;
    }
}

fn fill_file(key: u128) -> Option<std::path::PathBuf> {
    let d = FILL_DISK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()?;
    Some(d.join(format!("{key:032x}.fill")))
}

/// A fill kept on disk, `pixels` long; `None` when absent, damaged or of another size.
fn fill_from_disk(key: u128, pixels: usize) -> Option<Vec<[f32; 3]>> {
    let bytes = std::fs::read(fill_file(key)?).ok()?;
    let body = bytes.strip_prefix(FILL_MAGIC.as_slice())?;
    if body.len() != pixels.checked_mul(12)? {
        return None;
    }
    let (px, _) = body.as_chunks::<12>();
    let v: Vec<[f32; 3]> = px
        .iter()
        .map(|c| [0, 4, 8].map(|o| c.get(o..o + 4).and_then(|b| <[u8; 4]>::try_from(b).ok()).map_or(f32::NAN, f32::from_le_bytes)))
        .collect();
    v.iter().all(|p| p.iter().all(|c| c.is_finite())).then_some(v)
}

/// Keep a solved fill on disk (best effort: a full disk or a missing folder just means it is solved again next time).
fn fill_to_disk(key: u128, v: &[[f32; 3]]) {
    let Some(path) = fill_file(key) else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut bytes = Vec::with_capacity(8 + v.len() * 12);
    bytes.extend_from_slice(FILL_MAGIC);
    for p in v {
        for c in p {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    let tmp = path.with_extension("fill.tmp");
    if std::fs::write(&tmp, &bytes).is_err() || std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    // keep the folder bounded
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "fill"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() > FILL_DISK_FILES {
        files.sort();
        for (_, f) in files.iter().take(files.len() - FILL_DISK_FILES * 3 / 4) {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// The keys of the fills solved so far, in order (tests).
#[cfg(test)]
static FILLS_SOLVED: std::sync::Mutex<Vec<(u128, u64)>> = std::sync::Mutex::new(Vec::new());
/// The keys of the fills solved so far, with the thread (test) that solved each (tests).
#[cfg(test)]
static FILLS_SOLVED_BY: std::sync::Mutex<Vec<(u128, std::thread::ThreadId)>> = std::sync::Mutex::new(Vec::new());
/// Held for writing by a test that empties the memory cache of fills, for reading by those that count on it.
#[cfg(test)]
static FILL_CACHE_TESTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// The seed of `spot`'s fill: what its stored source offset hashes to (a fill ignores the offset's place, but keeps the
/// pattern it gave), or 1.
fn fill_seed(spot: &Spot) -> u64 {
    spot.source_offset.map(|o| (o.x.to_bits() ^ o.y.to_bits().rotate_left(32)).wrapping_add(1)).unwrap_or(1)
}

/// Whether a pixel of stroke alpha `a` is part of the hole a fill rebuilds: the stroke covers it at all. The one predicate
/// [`fill_box`] (the hole it completes), [`fill_key`] (what it is cached by) and the grain it adds ([`apply_skipping`]) share.
fn in_hole(a: f32) -> bool {
    a > 0.0
}

/// Key of a fill: the box's pixels, which of them the stroke covers (the hole [`fill_box`] rebuilds: `alpha > 0`; how
/// much it shows, Opacity and Feather, is applied after the fill and is not part of what it solves), where the box is
/// and the seed (two independent 64-bit hashes).
fn fill_key(tgt: &[[f32; 3]], alpha: &[f32], geometry: [u64; 4], seed: u64) -> u128 {
    use std::hash::{Hash, Hasher};
    let half = |salt: u64| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        salt.hash(&mut h);
        geometry.hash(&mut h);
        seed.hash(&mut h);
        for c in tgt {
            c.map(f32::to_bits).hash(&mut h);
        }
        for a in alpha {
            in_hole(*a).hash(&mut h);
        }
        h.finish()
    };
    (u128::from(half(0x9e37_79b9_7f4a_7c15)) << 64) | u128::from(half(0x2545_f491_4f6c_dd1d))
}

/// Apply all spots to `img` (output resolution). `ppl` = output pixels per long-edge unit.
pub fn apply(img: &mut Rgb32f, spots: &[Spot], frame: &Frame, ppl: f64) {
    apply_skipping(img, spots, frame, ppl, 1.0, &[], &[], Process::LATEST);
}

/// [`apply`], leaving out the spots marked in `skip` (generative spots whose patch was composited
/// already, see [`crate::genpatch`]); the caller also marks a generative spot that has no patch (not generated yet, moved
/// since, or its file missing): it changes nothing, with no content-aware stand-in.
/// Content-Aware networks make the hole's pixels and copy nothing, so `_avoid` (face boxes in output pixels) is unused;
/// kept for the callers. A spot whose working buffers don't fit in memory is left out ([`crate::spot_memory`]);
/// `detail_scale` is the output's pixels per photo pixel, by which its size at full resolution is known.
#[allow(clippy::too_many_arguments)]
pub fn apply_skipping(
    img: &mut Rgb32f,
    spots: &[Spot],
    frame: &Frame,
    ppl: f64,
    detail_scale: f32,
    skip: &[bool],
    _avoid: &[[f32; 4]],
    process: Process,
) {
    if spots.is_empty() {
        return;
    }
    let from_edge = heals_from_edge(process);
    let (w, h) = (img.width, img.height);
    for (k, spot) in spots.iter().enumerate() {
        if skip.get(k).copied().unwrap_or(false) {
            continue;
        }
        let Some(laid) = layout(spot, frame, w, h, ppl) else { continue };
        if !crate::spot_memory::fits(spot, &laid, frame, w, h, ppl, detail_scale) {
            continue;
        }
        let SpotLayout { r, pts, offset, bx: bx0, by: by0, bw, bh, inner, reach, opacity, heal, fill, flat } = laid;
        let Some(&first) = pts.first() else { continue };
        let offset = offset.unwrap_or_else(|| auto_source(img, first, r));
        // alpha of the stroke and source patch in the box
        let mut alpha = vec![0.0f32; bw * bh];
        let mut src = vec![[0.0f32; 3]; bw * bh];
        let mut tgt = vec![[0.0f32; 3]; bw * bh];
        let near = nearest_point_distance(&pts, bx0, by0, bw, bh, reach);
        for y in 0..bh {
            for x in 0..bw {
                let (px, py) = ((bx0 + x) as f32 + 0.5, (by0 + y) as f32 + 0.5);
                let d = near.get(y * bw + x).copied().unwrap_or(f32::MAX);
                alpha[y * bw + x] = (1.0 - smooth(inner, reach, d)) * opacity;
                src[y * bw + x] = img.sample_bilinear(px + offset.0, py + offset.1);
                tgt[y * bw + x] = img.get(bx0 + x, by0 + y);
            }
        }
        if fill {
            let seed = fill_seed(spot);
            // what the fill depends on besides the box: the model in use and the window of the photo it sees
            let hole = lcc_inpaint::dilate(bw, bh, &alpha.iter().map(|a| in_hole(*a)).collect::<Vec<_>>(), 1);
            let mut key = fill_key(&tgt, &alpha, [bw, bh, bx0, by0].map(|v| v as u64), seed) ^ model::context(img, (bx0, by0, bw, bh), &hole);
            // a cable's fill solves the same stroke differently: cached separately so a mode change gets the new fill
            if spot.mode == SpotMode::Cable {
                key = !key;
            }
            if cancelled_fills().contains(&key) {
                continue;
            }
            // the memory lock is released before the disk is read (a held guard would deadlock the put)
            let in_memory = fills().get(key);
            let cached = in_memory.or_else(|| {
                let v = std::sync::Arc::new(fill_from_disk(key, bw * bh)?);
                fills().put(key, v.clone());
                Some(v)
            });
            src = match cached {
                Some(done) => done.as_ref().clone(),
                None => {
                    #[cfg(test)]
                    FILLS_SOLVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, seed));
                    #[cfg(test)]
                    FILLS_SOLVED_BY.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, std::thread::current().id()));
                    let filled = if spot.mode == SpotMode::Cable {
                        let past = nearest_point_distance(&past_the_ends(&pts, reach), bx0, by0, bw, bh, reach);
                        let hole: Vec<bool> = alpha.iter().zip(&past).map(|(a, d)| in_hole(*a) || *d <= reach).collect();
                        fill_cable(&mut src, &tgt, &hole, bw, bh, seed);
                        Filled::Done
                    } else {
                        fill_box(img, (bx0, by0), &mut src, &tgt, &alpha, bw, bh)
                    };
                    match filled {
                        Filled::Cancelled => {
                            let mut gone = cancelled_fills();
                            gone.push(key);
                            if gone.len() > 64 {
                                gone.remove(0);
                            }
                            continue;
                        }
                        Filled::Done => fill_to_disk(key, &src),
                        Filled::StandIn => {}
                    }
                    fills().put(key, std::sync::Arc::new(src.clone()));
                    src
                }
            };
            // the fill is smoother than the photo (the network works at its own size; the stand-in has no texture):
            // give it the fine detail of a patch of its surroundings, pores on skin, before the grain is matched
            if spot.mode != SpotMode::Cable {
                let hole = lcc_inpaint::dilate(bw, bh, &alpha.iter().map(|a| in_hole(*a)).collect::<Vec<_>>(), 1);
                crate::fill_texture::restore(&tgt, &mut src, &hole, bw, bh, r);
            }
            // the network's picture is cleaner than a photo: give the fill the noise of its surroundings
            let ring: Vec<usize> = alpha.iter().enumerate().filter(|(_, a)| **a <= 0.0).map(|(i, _)| i).collect();
            let around = Rgb32f { width: bw, height: bh, data: tgt.clone() };
            // (a cable's fill already takes grain from beside the line)
            if spot.mode != SpotMode::Cable
                && let Some(photo) = lcc_genfill::noise::estimate(&around, &ring)
            {
                let mut filled = Rgb32f { width: bw, height: bh, data: std::mem::take(&mut src) };
                let inner: Vec<usize> = alpha.iter().enumerate().filter(|(_, a)| **a >= 0.99 * opacity.max(1e-3)).map(|(i, _)| i).collect();
                let own = lcc_genfill::noise::estimate(&filled, &inner);
                let changed: Vec<(usize, f32)> = alpha.iter().enumerate().filter(|(_, a)| in_hole(**a)).map(|(i, _)| (i, 1.0)).collect();
                let (vx, vy) = frame.view.map_or((0, 0), |v| (v.x.max(0.0) as u64, v.y.max(0.0) as u64));
                let noise_seed = spot.stroke_key() ^ k as u64;
                lcc_genfill::noise::add(&mut filled, &changed, &photo, own.as_ref(), noise_seed, |i| {
                    ((by0 + i / bw) as u64 + vy) << 32 | ((bx0 + i % bw) as u64 + vx)
                });
                src = filled.data;
            }
        }
        // Clone: Direct 1:1 copy of source patch, feathered and opacity-blended.
        // Heal: Texture transfer from source patch with tone/gradient separation matching target surroundings.
        // Remove: with a source, Heal from it; without one (a brushed stroke) it is a Fill ([`synthesises`]).
        // Fill: Direct content-aware patch-match completion.
        let low = if heal && !from_edge {
            // Up to V11: tone correction from the spot's *surroundings* only: normalized convolution of
            // (target − source) over pixels outside the stroke (a membrane-like interpolation).
            let diff = |i: usize| {
                let (t, s) = (tgt.get(i).copied().unwrap_or_default(), src.get(i).copied().unwrap_or_default());
                [t[0] - s[0], t[1] - s[1], t[2] - s[2]]
            };
            Some(Rgb32f { width: bw, height: bh, data: surround_field(&alpha, bw, bh, r, diff) })
        } else {
            None
        };
        if heal && from_edge {
            heal_patch(&alpha, &tgt, &mut src, bw, bh, r);
        }
        let gain = if flat { Some(flat_gain(&tgt, &alpha, bw, bh, r)) } else { None };
        for y in 0..bh {
            for x in 0..bw {
                let i = y * bw + x;
                let a = alpha[i];
                if a <= 0.0 {
                    continue;
                }
                let mut v = src[i];
                if let Some(l) = &low {
                    let d = l.data[i];
                    v = [v[0] + d[0], v[1] + d[1], v[2] + d[2]];
                }
                if let Some(g) = gain.as_ref().and_then(|g| g.get(i)) {
                    v = [tgt[i][0] * g[0], tgt[i][1] * g[1], tgt[i][2] * g[2]];
                }
                let t = tgt[i];
                img.set(bx0 + x, by0 + y, [t[0] + (v[0] - t[0]) * a, t[1] + (v[1] - t[1]) * a, t[2] + (v[2] - t[2]) * a].map(|c| c.max(0.0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::DevelopSettings;

    #[test]
    fn hard_edge_spots_at_zero_opacity_leave_every_pixel_unchanged() {
        for mode in [SpotMode::Clone, SpotMode::Heal, SpotMode::Remove, SpotMode::Fill] {
            for (cx, cy) in [(32.5, 24.5), (0.5, 0.5)] {
                let original = Rgb32f::from_fn(64, 48, |x, y| [0.2 + x as f32 / 128.0, 0.3 + y as f32 / 128.0, 0.4]);
                let mut img = original.clone();
                let frame = Frame::new(64, 48, &DevelopSettings::default(), true);
                let spot = Spot {
                    mode,
                    points: vec![Point::new(cx / 64.0, cy / 48.0)],
                    size: 5.0 / 64.0,
                    feather: 0.0,
                    opacity: 0.0,
                    source_offset: Some(Point::new(8.0 / 64.0, 0.0)),
                    generated: None,
                    auto: None,
                    selection: None,
                };
                apply(&mut img, &[spot], &frame, frame.px_per_long(64));
                for (i, (actual, expected)) in img.data.iter().zip(&original.data).enumerate() {
                    assert_eq!(actual, expected, "zero-opacity {mode:?} at ({cx}, {cy}), pixel {i}");
                }
            }
        }
    }

    #[test]
    fn hard_edge_clone_copies_inside_and_preserves_pixels_on_the_radius() {
        for (w, h, cx, cy, radius) in [(64, 48, 32.5, 24.5, 5.0), (128, 96, 64.5, 48.5, 10.0)] {
            let original = Rgb32f::from_fn(w, h, |x, y| [0.2 + x as f32 / w as f32, y as f32 / h as f32, 0.4]);
            let mut img = original.clone();
            let frame = Frame::new(w, h, &DevelopSettings::default(), true);
            let spot = Spot {
                mode: SpotMode::Clone,
                points: vec![Point::new(cx / w as f64, cy / h as f64)],
                size: radius / w as f64,
                feather: 0.0,
                opacity: 100.0,
                source_offset: Some(Point::new(0.125, 0.0)),
                generated: None,
                auto: None,
                selection: None,
            };
            apply(&mut img, &[spot], &frame, frame.px_per_long(w));
            let (x, y) = (cx as usize, cy as usize);
            assert_eq!(img.get(x, y), original.get(x + w / 8, y), "inside copies the source at {w}px");
            assert_eq!(img.get(x + radius as usize, y), original.get(x + radius as usize, y), "radius stays unchanged at {w}px");
            assert!(img.data.iter().flatten().all(|v| v.is_finite()));
        }
    }

    /// The tools differ: a brushed Remove without a source is rebuilt from its surroundings (as with Content-Aware:
    /// the blot is gone, the pixels are the picture's tones) and has no GPU kernel; a Remove with a source
    /// heals from it (as Heal); Clone copies it as it is. (No network is installed in a test: the rebuild is the smooth one.)
    #[test]
    fn remove_rebuilds_a_brushed_stroke_and_heals_a_click() {
        let (w, h) = (200, 160);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let stroke = Spot {
            mode: SpotMode::Remove,
            points: vec![Point::new(0.47, 0.5), Point::new(0.53, 0.5)],
            size: 0.05,
            feather: 0.0,
            ..Default::default()
        };
        let mut img = striped_with_blot(w, h, 8);
        apply(&mut img, std::slice::from_ref(&stroke), &frame, frame.px_per_long(w));
        for x in 90..110 {
            let v = img.get(x, 80)[0];
            assert!((0.15..=0.75).contains(&v), "the blot is rebuilt from the stripes' tones at x = {x}: {v}");
        }
        // with a source: the same pixels as Heal from it
        let click = Spot { points: vec![Point::new(0.5, 0.5)], source_offset: Some(Point::new(0.0, 0.3)), ..stroke };
        let (mut a, mut b) = (striped_with_blot(w, h, 8), striped_with_blot(w, h, 8));
        apply(&mut a, std::slice::from_ref(&click), &frame, frame.px_per_long(w));
        apply(&mut b, &[Spot { mode: SpotMode::Heal, ..click.clone() }], &frame, frame.px_per_long(w));
        assert_eq!(a.data, b.data);
    }

    /// Even Out lifts a soft dust shadow on a textured gradient and keeps the texture inside it.
    #[test]
    fn even_out_divides_out_a_soft_shadow_and_keeps_texture() {
        let tex = |x: usize, y: usize| 0.02 * (((x * 7 + y * 13) % 5) as f32 - 2.0) / 2.0;
        let clean = Rgb32f::from_fn(160, 120, |x, y| [0.3 + 0.001 * x as f32 + tex(x, y); 3]);
        let mut img = clean.clone();
        for y in 0..120 {
            for x in 0..160 {
                let d2 = (x as f32 - 80.0).powi(2) + (y as f32 - 60.0).powi(2);
                let t = 1.0 - 0.12 * (-d2 / (2.0 * 6.0 * 6.0)).exp();
                let c = img.get(x, y);
                img.set(x, y, c.map(|v| v * t));
            }
        }
        let frame = Frame::new(160, 120, &DevelopSettings::default(), true);
        let spot = Spot { mode: SpotMode::Flat, points: vec![Point::new(0.5, 0.5)], size: 16.0 / 160.0, feather: 50.0, ..Default::default() };
        apply(&mut img, &[spot], &frame, frame.px_per_long(160));
        // the centre is back to its tone, and the pattern is still there (not a smooth patch)
        let err = |x: usize, y: usize| (img.get(x, y)[0] - clean.get(x, y)[0]).abs();
        assert!(err(80, 60) < 0.012, "{} vs {}", img.get(80, 60)[0], clean.get(80, 60)[0]);
        let (a, b) = (img.get(80, 60)[0] - img.get(81, 60)[0], clean.get(80, 60)[0] - clean.get(81, 60)[0]);
        assert!((a - b).abs() < 0.008, "texture kept: {a} vs {b}");
    }

    /// Vertical stripes (period `period` px) with a black blot over the middle.
    fn striped_with_blot(w: usize, h: usize, period: usize) -> Rgb32f {
        let mut img = Rgb32f::from_fn(w, h, |x, _| if (x / period).is_multiple_of(2) { [0.2; 3] } else { [0.7; 3] });
        let (cx, cy, r) = (w as f32 / 2.0, h as f32 / 2.0, w as f32 * 0.04);
        for y in 0..h {
            for x in 0..w {
                if (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) < r {
                    img.set(x, y, [0.0; 3]);
                }
            }
        }
        img
    }

    fn fill_spot() -> Spot {
        // a source offset is ignored by Fill
        Spot {
            mode: SpotMode::Fill,
            points: vec![Point::new(0.5, 0.5)],
            size: 0.06,
            feather: 0.0,
            source_offset: Some(Point::new(0.3, 0.0)),
            ..Default::default()
        }
    }

    /// A fill is solved once: the next render holding the same box (another view of the photo, a
    /// queued render of the same edit) takes the solved patch, with the same pixels.
    #[test]
    fn a_fill_is_solved_once_for_every_render_of_the_same_box() {
        let _cache = FILL_CACHE_TESTS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (w, h) = (210, 150);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let solved = || FILLS_SOLVED.lock().unwrap().clone();
        let before = solved().len();
        let mut a = striped_with_blot(w, h, 7);
        apply(&mut a, &[fill_spot()], &frame, frame.px_per_long(w));
        let first: Vec<u128> = solved()[before..].iter().map(|(k, _)| *k).collect();
        assert!(!first.is_empty(), "the first render solves it");
        let mid = solved().len();
        let mut b = striped_with_blot(w, h, 7);
        apply(&mut b, &[fill_spot()], &frame, frame.px_per_long(w));
        assert!(solved()[mid..].iter().all(|(k, _)| !first.contains(k)), "the second render solved it again");
        assert_eq!(a.data, b.data);
    }

    /// A solved fill is kept in the library's fill folder: after the memory cache is gone (a restart) the same
    /// render takes it from there, with the same pixels, without solving.
    #[test]
    fn a_solved_fill_survives_a_restart_on_disk() {
        let _cache = FILL_CACHE_TESTS.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("lcc-fills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        set_fill_cache_dir(Some(dir.clone()));
        let (w, h) = (230, 150);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let mut a = striped_with_blot(w, h, 9);
        apply(&mut a, &[fill_spot()], &frame, frame.px_per_long(w));
        let files = std::fs::read_dir(&dir).map(|r| r.flatten().count()).unwrap_or(0);
        assert!(files >= 1, "the solved fill was not written to {}", dir.display());
        // a restart: the memory cache is empty
        fills().entries.clear();
        fills().bytes = 0;
        let mid = FILLS_SOLVED_BY.lock().unwrap().len();
        let mut b = striped_with_blot(w, h, 9);
        apply(&mut b, &[fill_spot()], &frame, frame.px_per_long(w));
        // other tests solve fills at the same time: only the keys kept in this folder count
        let kept: Vec<u128> = std::fs::read_dir(&dir)
            .map(|r| r.flatten().filter_map(|e| u128::from_str_radix(e.path().file_stem()?.to_str()?, 16).ok()).collect())
            .unwrap_or_default();
        // (other tests solve fills into this folder while it is set: only this test's own solves count)
        let me = std::thread::current().id();
        let solved_again: Vec<u128> =
            FILLS_SOLVED_BY.lock().unwrap()[mid..].iter().filter(|(_, t)| *t == me).map(|(k, _)| *k).filter(|k| kept.contains(k)).collect();
        set_fill_cache_dir(None);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(solved_again.is_empty(), "the fill was solved again instead of read from disk");
        assert_eq!(a.data, b.data);
    }

    /// The stamped nearest-point distance is the one measuring every point gives, for an outline of
    /// many points, points off the box and a point that is not a number.
    #[test]
    fn stamped_distances_match_measuring_every_point() {
        let (bx, by, bw, bh) = (10, 20, 90, 70);
        let mut pts: Vec<(f32, f32)> = (0..300).map(|i| (5.0 + 0.4 * i as f32, 30.0 + 25.0 * ((i as f32) * 0.05).sin())).collect();
        pts.push((f32::NAN, 40.0));
        pts.push((-500.0, -500.0));
        for reach in [0.5f32, 6.0, 30.0, 1e6] {
            let near = nearest_point_distance(&pts, bx, by, bw, bh, reach);
            for y in 0..bh {
                for x in 0..bw {
                    let (px, py) = ((bx + x) as f32 + 0.5, (by + y) as f32 + 0.5);
                    let d = pts.iter().map(|p| ((px - p.0).powi(2) + (py - p.1).powi(2)).sqrt()).fold(f32::MAX, f32::min);
                    let got = near[y * bw + x];
                    if d < reach {
                        assert_eq!(got, d, "({x}, {y}) reach {reach}");
                    } else {
                        assert!(got >= reach, "({x}, {y}) reach {reach}: {got}");
                    }
                }
            }
        }
    }

    // Switching the Content-Aware model (or its download finishing) has to draw the photo again: the settings are the
    // same, so the render caches need the model in their keys.
    #[test]
    fn another_fill_model_is_another_picture_to_the_render_caches() {
        let src = Rgb32f::from_fn(64, 48, |x, _| [x as f32 / 64.0; 3]);
        let keys = |mode: SpotMode, model: u64| {
            let mut s = lcc_develop::DevelopSettings::default();
            let source_offset = (mode == SpotMode::Clone).then(|| Point::new(0.2, 0.0));
            s.spots.push(Spot { mode, points: vec![Point::new(0.5, 0.5)], size: 0.1, source_offset, ..Default::default() });
            super::TEST_MODEL_ID.set(Some(model));
            let plan = crate::plan(&src, &crate::SourceInfo::default(), &s, &crate::RenderRequest::fit(64, 48));
            let keys = [plan.lin_key, plan.frame_lin_key, plan.pre_nr_key, super::fill_model_stamp(&s.spots)];
            super::TEST_MODEL_ID.set(None);
            keys
        };
        let (smooth, migan, lama) = (keys(SpotMode::Fill, 0), keys(SpotMode::Fill, 1), keys(SpotMode::Fill, 2));
        for i in 0..4 {
            assert!(smooth[i] != migan[i] && migan[i] != lama[i] && smooth[i] != lama[i], "key {i}");
        }
        assert_eq!(keys(SpotMode::Fill, 1), migan, "the same model, the same keys");
        // a photo with no network fill keeps its caches whatever the model
        assert_eq!(keys(SpotMode::Clone, 1), keys(SpotMode::Clone, 2));
        assert_eq!(keys(SpotMode::Clone, 1)[3], 0);
    }

    #[test]
    fn fill_removes_the_blot_deterministically() {
        let (w, h) = (200, 160);
        let mut img = striped_with_blot(w, h, 8);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        apply(&mut img, &[fill_spot()], &frame, frame.px_per_long(w));
        // the blot is gone: the pixels in its place are the surroundings' tones
        for x in 90..110 {
            let v = img.get(x, 80)[0];
            assert!((0.15..=0.75).contains(&v), "x = {x}: {v}");
        }
        let mut again = striped_with_blot(w, h, 8);
        apply(&mut again, &[fill_spot()], &frame, frame.px_per_long(w));
        assert_eq!(img.data, again.data);
    }

    /// Skin with pores and a blemish, removed with Content-Aware (issue #1987): the fill keeps the skin's fine texture
    /// (Laplacian variance within 25 % of the surrounding ring's, not a smooth disc) and shows no seam at its edge.
    #[test]
    fn a_fill_on_skin_keeps_the_pores() {
        let (w, h) = (240, 180);
        let raw: Vec<f32> = (0..w * h)
            .map(|i| {
                ((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 40) as f32
                    / (1u64 << 24) as f32
                    - 0.5
            })
            .collect();
        let pores = lcc_raster::blur::gaussian(&lcc_raster::Plane { width: w, height: h, data: raw }, 1.0);
        let sd = (pores.data.iter().map(|v| v * v).sum::<f32>() / pores.data.len() as f32).sqrt();
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let skin = |x: usize, y: usize| {
            let t = 1.0 + 0.05 * pores.data[y * w + x] / sd;
            let shade = 0.8 + 0.2 * x as f32 / w as f32;
            let blemish = if (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) < 6.0 { 0.5 } else { 1.0 };
            [0.45 * shade * t * blemish, 0.32 * shade * t * blemish, 0.26 * shade * t * blemish]
        };
        let mut img = Rgb32f::from_fn(w, h, skin);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let spot = Spot { mode: SpotMode::Remove, points: vec![Point::new(0.5, 0.5)], size: 0.04, feather: 0.0, ..Default::default() };
        let ppl = frame.px_per_long(w);
        let r = radius_px(spot.size, ppl) as f32;
        apply(&mut img, std::slice::from_ref(&spot), &frame, ppl);
        let lum = |p: [f32; 3]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
        // variance of the Laplacian of luminance, relative to the mean level, over the pixels at distances d0..d1
        let lap_var = |d0: f32, d1: f32| {
            let (mut sum, mut sq, mut n) = (0.0f64, 0.0f64, 0usize);
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let d = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
                    if d < d0 || d >= d1 {
                        continue;
                    }
                    let c = lum(img.get(x, y));
                    let l = lum(img.get(x - 1, y)) + lum(img.get(x + 1, y)) + lum(img.get(x, y - 1)) + lum(img.get(x, y + 1)) - 4.0 * c;
                    let l = f64::from(l / c.max(1e-4));
                    sum += l;
                    sq += l * l;
                    n += 1;
                }
            }
            let m = sum / n.max(1) as f64;
            sq / n.max(1) as f64 - m * m
        };
        let reach = r * GROW + 1.0;
        let (fill, ring) = (lap_var(0.0, reach - 2.0), lap_var(reach + 3.0, reach + 3.0 + r));
        assert!((fill / ring - 1.0).abs() <= 0.25, "fill {fill} vs ring {ring} (r = {r})");
        // no smooth band just inside the edge, and nothing stronger there either
        let edge = lap_var(reach - 3.0, reach);
        assert!(edge > 0.6 * ring && edge < 1.4 * ring, "edge {edge} vs ring {ring}");
        // the blemish is gone
        let centre = lum(img.get(w / 2, h / 2));
        let beside = lum(skin(w / 2, h / 2 - (reach as usize + 4)));
        assert!((centre / beside - 1.0).abs() < 0.2, "centre {centre} vs skin {beside}");
    }

    #[test]
    fn fill_matches_between_preview_and_export_size() {
        // the same photo at two sizes: the half-size fill matches the full-size one, downsampled
        let (mut big, mut small) = (striped_with_blot(320, 240, 16), striped_with_blot(160, 120, 8));
        let (fb, fs) = (Frame::new(320, 240, &DevelopSettings::default(), true), Frame::new(160, 120, &DevelopSettings::default(), true));
        apply(&mut big, &[fill_spot()], &fb, fb.px_per_long(320));
        apply(&mut small, &[fill_spot()], &fs, fs.px_per_long(160));
        let (mut err, mut n) = (0.0f32, 0);
        for y in 50..70 {
            for x in 70..90 {
                let b: f32 = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| big.get(2 * x + dx, 2 * y + dy)[0]).sum::<f32>() / 4.0;
                err += (b - small.get(x, y)[0]).abs();
                n += 1;
            }
        }
        assert!(err / n as f32 <= 0.08, "mean difference {}", err / n as f32);
    }

    #[test]
    fn fill_survives_hostile_spots() {
        let frame = Frame::new(40, 30, &DevelopSettings::default(), true);
        for (p, size) in [((0.0, 0.0), 2.0), ((-5.0, 9.0), 0.1), ((0.5, 0.5), 0.0), ((f64::NAN, 0.5), 0.1), ((0.5, 0.5), f64::INFINITY)] {
            let mut img = Rgb32f::from_fn(40, 30, |x, _| [x as f32 / 40.0; 3]);
            let spot = Spot { mode: SpotMode::Fill, points: vec![Point::new(p.0, p.1)], size, ..Default::default() };
            apply(&mut img, &[spot], &frame, frame.px_per_long(40));
            assert!(img.data.iter().flatten().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn heal_and_remove_render_with_tone_matching_and_respect_source_offset() {
        // Image with smooth gradient: dark on left (0.2), bright on right (0.8)
        let (w, h) = (100, 100);
        let orig = Rgb32f::from_fn(w, h, |x, _| [0.2 + 0.6 * (x as f32 / w as f32); 3]);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);

        // Put a bright blot in the dark area (target at x=25, y=50)
        let mut with_blot = orig.clone();
        for dy in 47..=53 {
            for dx in 22..=28 {
                with_blot.set(dx, dy, [1.0; 3]);
            }
        }

        // 1. Remove spot reading from source offset (+0.3, 0.0) -> donor at x=55
        let remove_spot = Spot {
            mode: SpotMode::Remove,
            points: vec![Point::new(0.25, 0.50)],
            size: 0.05,
            feather: 0.0,
            source_offset: Some(Point::new(0.30, 0.0)),
            ..Default::default()
        };
        let mut img_remove = with_blot.clone();
        apply(&mut img_remove, &[remove_spot], &frame, frame.px_per_long(w));

        // Blot has been healed: target tone matched with surroundings, not 1.0 blot anymore
        let target_val = img_remove.get(25, 50)[0];
        assert!(target_val < 0.5, "Remove healed blot with tone matching: {target_val}");

        // Pixels outside the box (radius 5 px plus 1.5 radii of tone ring: 12.5 px) are completely unchanged
        for y in 0..h {
            for x in 0..w {
                let dx = (x as isize - 25).abs();
                let dy = (y as isize - 50).abs();
                if dx * dx + dy * dy > 12 * 12 {
                    assert_eq!(img_remove.get(x, y), with_blot.get(x, y), "outside pixels untouched at ({x}, {y})");
                }
            }
        }

        // 2. Heal spot with same settings matches Remove spot with same source_offset
        let heal_spot = Spot {
            mode: SpotMode::Heal,
            points: vec![Point::new(0.25, 0.50)],
            size: 0.05,
            feather: 0.0,
            source_offset: Some(Point::new(0.30, 0.0)),
            ..Default::default()
        };
        let mut img_heal = with_blot.clone();
        apply(&mut img_heal, &[heal_spot], &frame, frame.px_per_long(w));
        assert_eq!(img_remove.data, img_heal.data, "Heal and Remove render identically given the same source_offset");
    }

    /// Grain that is the same on every run, in −1..1.
    fn grain(x: usize, y: usize) -> f32 {
        let h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
        let h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
        ((h >> 8) & 0xffff) as f32 / 32767.5 - 1.0
    }

    fn healed(img: &Rgb32f, at: Point, from: Point) -> Rgb32f {
        let frame = Frame::new(img.width, img.height, &DevelopSettings::default(), true);
        let spot = Spot { mode: SpotMode::Heal, points: vec![at], size: 0.1, feather: 0.0, source_offset: Some(from), ..Default::default() };
        let mut out = img.clone();
        apply(&mut out, &[spot], &frame, frame.px_per_long(img.width));
        out
    }

    /// Mean and spread of the red channel within `r` pixels of (`cx`, `cy`).
    fn disc(img: &Rgb32f, cx: usize, cy: usize, r: usize) -> (f32, f32) {
        let mut v = Vec::new();
        for y in cy - r..=cy + r {
            for x in cx - r..=cx + r {
                if (x as f32 - cx as f32).hypot(y as f32 - cy as f32) <= r as f32 {
                    v.push(img.get(x, y)[0]);
                }
            }
        }
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        (mean, (v.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / v.len() as f32).sqrt())
    }

    #[test]
    fn heal_follows_the_shading_across_the_spot_and_keeps_the_patchs_texture() {
        // skin: shading from 0.3 to 0.6 across the frame with 5 % grain, a dark blemish, and a source in the brighter part
        let shade = |x: usize| 0.3 + 0.3 * x as f32 / 200.0;
        let img = Rgb32f::from_fn(200, 200, |x, y| {
            let blemish = if (x as f32 - 70.0).hypot(y as f32 - 100.0) < 8.0 { 0.35 } else { 1.0 };
            [shade(x) * (1.0 + 0.05 * grain(x, y)) * blemish; 3]
        });
        let out = healed(&img, Point::new(0.35, 0.5), Point::new(0.4, 0.0));
        for cx in [58, 70, 82] {
            let (mean, spread) = disc(&out, cx, 100, 5);
            assert!((mean - shade(cx)).abs() < 0.02, "tone at x={cx}: {mean} for {}", shade(cx));
            assert!(spread > 0.005 && spread < 0.03, "texture at x={cx}: {spread}");
        }
    }

    #[test]
    fn heal_keeps_something_bright_beside_the_spot_out_of_it() {
        // grass: dark with strong grain, and a white shape whose edge touches the right side of the spot
        let img = Rgb32f::from_fn(200, 200, |x, y| if x >= 119 { [0.9; 3] } else { [0.12 * (1.0 + 0.3 * grain(x, y)); 3] });
        let out = healed(&img, Point::new(0.5, 0.5), Point::new(-0.3, 0.0));
        for cx in [90, 100, 110] {
            let (mean, _) = disc(&out, cx, 100, 6);
            assert!((mean - 0.12).abs() < 0.025, "no halo at x={cx}: {mean}");
        }
    }

    #[test]
    fn heal_leaves_a_lock_of_hair_where_it_is_and_heals_the_skin_beside_it() {
        // skin with grain, and hair that comes into the spot from the right and carries on past it
        let img = Rgb32f::from_fn(200, 200, |x, y| if x >= 108 { [0.05; 3] } else { [0.4 * (1.0 + 0.05 * grain(x, y)); 3] });
        let out = healed(&img, Point::new(0.5, 0.5), Point::new(-0.3, 0.15));
        for x in [111, 114, 117] {
            assert!(out.get(x, 100)[0] < 0.08, "the hair stays at x={x}: {:?}", out.get(x, 100));
        }
        // no smear and no disc: the skin keeps its tone right up to the hair, with the patch's grain
        for (cx, cy) in [(88, 100), (100, 100), (100, 88), (100, 112)] {
            let (mean, spread) = disc(&out, cx, cy, 4);
            assert!((mean - 0.4).abs() < 0.012, "skin tone at ({cx}, {cy}): {mean}");
            assert!(spread > 0.005, "grain at ({cx}, {cy}): {spread}");
        }
    }

    #[test]
    fn heal_removes_a_thin_line_that_reaches_into_the_spot() {
        let img = Rgb32f::from_fn(200, 200, |x, y| if (99..=100).contains(&y) && x < 105 { [0.1; 3] } else { [0.4 * (1.0 + 0.05 * grain(x, y)); 3] });
        let out = healed(&img, Point::new(0.5, 0.5), Point::new(-0.3, 0.2));
        for x in [90, 95, 100] {
            assert!((out.get(x, 100)[0] - 0.4).abs() < 0.05, "the line is gone at x={x}: {:?}", out.get(x, 100));
        }
    }

    #[test]
    fn heal_survives_a_spot_that_covers_its_whole_box_and_hostile_pixels() {
        let alpha = vec![1.0; 36];
        let tgt = vec![[f32::NAN, f32::INFINITY, -1.0]; 36];
        let mut src = vec![[0.5; 3]; 36];
        heal_patch(&alpha, &tgt, &mut src, 6, 6, 40.0);
        assert!(src.iter().flatten().all(|v| v.is_finite()), "{src:?}");
        heal_patch(&alpha, &tgt, &mut src, 7, 6, 40.0);
        heal_patch(&[], &[], &mut [], 0, 0, 0.0);
    }

    #[test]
    fn heal_on_an_older_process_renders_as_it_did() {
        // grainy shading with a white shape beside the spot, where the old and new Heal differ most
        let img = Rgb32f::from_fn(200, 200, |x, y| {
            let v = (0.1 + 0.002 * y as f32) * (1.0 + 0.3 * grain(x, y));
            if x >= 119 { [0.9; 3] } else { [v, v * 0.8, v * 0.6] }
        });
        let frame = Frame::new(200, 200, &DevelopSettings::default(), true);
        let spot = Spot {
            mode: SpotMode::Heal,
            points: vec![Point::new(0.5, 0.5)],
            size: 0.1,
            feather: 50.0,
            source_offset: Some(Point::new(-0.3, 0.0)),
            ..Default::default()
        };
        let on = |process| {
            let mut out = img.clone();
            apply_skipping(&mut out, std::slice::from_ref(&spot), &frame, frame.px_per_long(200), 1.0, &[], &[], process);
            out
        };
        let old = on(Process::V11);
        // recorded from the renderer as it was before V12
        for (x, y, want) in [
            (90, 100, [0.33492428, 0.2699336, 0.20494288]),
            (100, 100, [0.48608214, 0.4287808, 0.3714795]),
            (110, 100, [0.6585499, 0.6365824, 0.61461526]),
            (100, 88, [0.2886092, 0.2569243, 0.22523947]),
            (100, 112, [0.36757916, 0.31842336, 0.26926753]),
            (114, 100, [0.6684674, 0.6337714, 0.59907544]),
        ] {
            let got = old.get(x, y);
            assert!(got.iter().zip(want).all(|(g, w): (&f32, f32)| (g - w).abs() < 1e-4), "({x}, {y}): {got:?}, was {want:?}");
        }
        assert_eq!(on(Process::V1).data, old.data, "every earlier process shares the old Heal");
        let new = on(Process::V12);
        assert!(old.get(110, 100)[0] - new.get(110, 100)[0] > 0.3, "V12 keeps the white shape out: {:?}", new.get(110, 100));
    }

    #[test]
    fn clone_copies_source() {
        let mut img = Rgb32f::from_fn(100, 100, |x, _| if x < 50 { [0.1; 3] } else { [0.9; 3] });
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let spot = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.25, 0.5)],
            size: 0.05,
            feather: 0.0,
            source_offset: Some(Point::new(0.5, 0.0)),
            ..Default::default()
        };
        apply(&mut img, &[spot], &frame, frame.px_per_long(100));
        assert!(img.get(25, 50)[0] > 0.8);
        assert!(img.get(5, 50)[0] < 0.2);
    }

    fn with_spots(spots: Vec<Spot>) -> DevelopSettings {
        DevelopSettings { spots, ..Default::default() }
    }

    fn spot_at(x: f64, y: f64, size: f64, offset: Option<Point>) -> Spot {
        Spot { points: vec![Point::new(x, y)], size, source_offset: offset, ..Default::default() }
    }

    #[test]
    fn a_window_grows_to_hold_the_spots_that_touch_it_and_their_sources() {
        use crate::PixelWindow;
        let frame = Frame::new(4000, 3000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(4000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // none: the window is left alone
        assert_eq!(window_for_reads(&with_spots(vec![]), &frame, 4000, 3000, ppl, win), win);
        // a spot far away is no business of this window
        let far = spot_at(0.9, 0.9, 0.01, Some(Point::new(0.02, 0.0)));
        assert_eq!(window_for_reads(&with_spots(vec![far]), &frame, 4000, 3000, ppl, win), win);
        // a spot inside it, reading from 300 px to the right, widens it to the source
        let near = spot_at(0.30, 0.38, 0.01, Some(Point::new(0.075, 0.0)));
        let g = window_for_reads(&with_spots(vec![near]), &frame, 4000, 3000, ppl, win);
        assert!(g.x <= win.x && g.x + g.w >= 1200 + 300 + 80 && g.y <= win.y && g.y + g.h >= win.y + win.h, "{g:?}");
        // a spot that only reaches in with its edge counts too
        let edge = spot_at(0.24, 0.38, 0.01, Some(Point::new(-0.05, 0.0)));
        assert!(window_for_reads(&with_spots(vec![edge]), &frame, 4000, 3000, ppl, win).x < win.x);
    }

    /// A spot that reaches into another spot's box or source pulls that spot in too, and so on down the chain until the
    /// window settles: spot A (in the window) reads from 300 px to the right, which reaches spot B's box (not the
    /// window's), and B reads from 400 px further on. A single pass held A and cut B at the window's edge, with its source
    /// read edge-clamped there.
    #[test]
    fn a_window_follows_a_chain_of_spots_that_reach_into_each_other() {
        use crate::PixelWindow;
        let frame = Frame::new(4000, 3000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(4000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let a = spot_at(0.30, 0.38, 0.01, Some(Point::new(0.075, 0.0)));
        // (1650 px: its box, 1550..1751, is clear of the window (ends at 1400), inside A's source box (1399..1601))
        let b = spot_at(0.4125, 0.38, 0.01, Some(Point::new(0.1, 0.0)));
        let only_a = window_for_reads(&with_spots(vec![a.clone()]), &frame, 4000, 3000, ppl, win);
        assert!(only_a.x + only_a.w < 1700, "A alone ends at its source: {only_a:?}");
        // B alone is no business of the window
        assert_eq!(window_for_reads(&with_spots(vec![b.clone()]), &frame, 4000, 3000, ppl, win), win);
        // together, in either order, the window holds B's source too (the box of B at 1650 + 400 = 2050, 100 px each way)
        for spots in [vec![a.clone(), b.clone()], vec![b, a]] {
            let g = window_for_reads(&with_spots(spots), &frame, 4000, 3000, ppl, win);
            assert!(g.x <= win.x && g.x + g.w >= 2150, "the chain is held to the end: {g:?}");
        }
    }

    #[test]
    fn spot_windows_are_bounded_and_survive_hostile_spots() {
        use crate::PixelWindow;
        let frame = Frame::new(40_000, 30_000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(40_000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // a spot whose source is a long way off would need an enormous window: not granted
        let wide = spot_at(0.03, 0.04, 0.01, Some(Point::new(0.6, 0.0)));
        let g = window_for_reads(&with_spots(vec![wide]), &frame, 40_000, 30_000, ppl, win);
        assert!(g.w <= MAX_SPOT_SPAN && g.h <= MAX_SPOT_SPAN, "{g:?}");
        for bad in [f64::NAN, f64::INFINITY, 1e300, -1e300] {
            let s = spot_at(bad, bad, bad, Some(Point::new(bad, bad)));
            let g = window_for_reads(&with_spots(vec![s]), &frame, 40_000, 30_000, ppl, win);
            assert_eq!(g, win);
        }
        let empty = Spot { points: vec![], ..Default::default() };
        assert_eq!(window_for_reads(&with_spots(vec![empty]), &frame, 40_000, 30_000, ppl, win), win);
    }

    // Given an Auto Mask stroke reaching into the window, the window grows to hold all of it
    #[test]
    fn a_window_grows_to_hold_an_auto_mask_stroke() {
        use crate::PixelWindow;
        use lcc_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
        let frame = Frame::new(4000, 3000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(4000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let stroke =
            |auto| BrushStroke { points: vec![Point::new(0.30, 0.38), Point::new(0.5, 0.38)], size: 0.01, auto_mask: auto, ..Default::default() };
        let mask = |auto| Mask {
            components: vec![MaskComponent {
                anchor: None,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Brush { strokes: vec![stroke(auto)] },
            }],
            ..Default::default()
        };
        let plain = DevelopSettings { masks: vec![mask(false)], ..Default::default() };
        assert_eq!(window_for_reads(&plain, &frame, 4000, 3000, ppl, win), win, "a plain stroke reads nothing around it");
        let auto = DevelopSettings { masks: vec![mask(true)], ..Default::default() };
        let g = window_for_reads(&auto, &frame, 4000, 3000, ppl, win);
        // the dabs near the window, not the whole stroke (it runs on to x = 2000)
        assert!(g.x <= 1000 && g.x + g.w > 1400 && g.x + g.w < 1700, "{g:?}");
        // a window at the far end of a long stroke does not grow back along all of it
        let far = window_for_reads(&auto, &frame, 4000, 3000, ppl, PixelWindow { x: 1900, ..win });
        assert!(far.x > 1500, "{far:?}");
        // a hidden mask reads nothing
        let hidden = DevelopSettings { masks: vec![Mask { visible: false, ..auto.masks[0].clone() }], ..Default::default() };
        assert_eq!(window_for_reads(&hidden, &frame, 4000, 3000, ppl, win), win);
    }

    // Given a window that would have to grow past the cap, there is no answer (never a wrong one)
    #[test]
    fn a_window_that_cannot_hold_what_it_reads_is_refused() {
        use crate::PixelWindow;
        let frame = Frame::new(40_000, 30_000, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(40_000);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let far = with_spots(vec![spot_at(0.03, 0.04, 0.01, Some(Point::new(0.6, 0.0)))]);
        assert_eq!(window_for_reads_checked(&far, &frame, 40_000, 30_000, ppl, win), None);
        let near = with_spots(vec![spot_at(0.03, 0.04, 0.01, Some(Point::new(0.02, 0.0)))]);
        assert!(window_for_reads_checked(&near, &frame, 40_000, 30_000, ppl, win).is_some());
        // a spot that doesn't touch the window is no business of it, however far it reads
        let elsewhere = with_spots(vec![spot_at(0.9, 0.9, 0.01, Some(Point::new(-0.8, 0.0)))]);
        assert_eq!(window_for_reads_checked(&elsewhere, &frame, 40_000, 30_000, ppl, win), Some(win));
    }

    // ---- the window grows by what the spot reads (PIPE1-103/152/105/204/205) ----

    fn grown(spot: Spot, win: crate::PixelWindow) -> crate::PixelWindow {
        let frame = Frame::new(4000, 3000, &DevelopSettings::default(), true);
        window_for_reads(&with_spots(vec![spot]), &frame, 4000, 3000, frame.px_per_long(4000), win)
    }

    /// A spot of radius 40 px at (2000, 1500) of a 4000 x 3000 frame, and a window inside it.
    fn mode_spot(mode: SpotMode, offset: Option<Point>) -> Spot {
        Spot { mode, points: vec![Point::new(0.5, 0.5)], size: 0.01, source_offset: offset, ..Default::default() }
    }
    const R: f64 = 40.0;
    const AT: crate::PixelWindow = crate::PixelWindow { x: 1950, y: 1450, w: 100, h: 100 };

    fn holds(g: crate::PixelWindow, x0: f64, y0: f64, x1: f64, y1: f64) -> bool {
        g.x as f64 <= x0 && g.y as f64 <= y0 && (g.x + g.w) as f64 >= x1 && (g.y + g.h) as f64 >= y1
    }

    /// A Clone or Heal without a source chooses among the candidate sources: every one of them may be copied, so the window
    /// holds the spot's whole box moved to each candidate, and the ring that scores it (the reach is read from
    /// `candidates` and `score_radii`, never typed again).
    #[test]
    fn a_window_holds_every_candidate_source_of_a_spot_that_picks_its_own() {
        for mode in [SpotMode::Heal, SpotMode::Clone] {
            let g = grown(mode_spot(mode, None), AT);
            let outer = f64::from(score_radii(R as f32)[0][2]);
            // (the box a Heal or Clone works in: its radius and 1.5 radii of tone ring)
            let half = R + 1.5 * R;
            for (dx, dy) in candidates(R as f32) {
                let (cx, cy) = (2000.0 + f64::from(dx), 1500.0 + f64::from(dy));
                assert!(holds(g, cx - half, cy - half, cx + half, cy + half), "{mode:?}: the patch at candidate ({dx}, {dy}) is outside {g:?}");
                assert!(holds(g, cx - outer, cy - outer, cx + outer, cy + outer), "{mode:?}: the ring at candidate ({dx}, {dy}) is outside {g:?}");
            }
        }
        // (the farthest candidate is 4.2 radii out, as the picker's rings say)
        assert!((source_reach() - 4.2).abs() < 1e-6);
    }

    /// A Fill, Generate, Even Out or brushed Remove reads no source: its window is its own box (and, filled by a
    /// network, the 512 pixels square the network sees), not the search a Heal makes (a Flat dust spot is far the
    /// commonest; growing every loupe window by a search it never makes was PIPE1-61), and a stored source offset on a
    /// Fill or Even Out is not read either.
    #[test]
    fn a_window_does_not_search_for_a_source_a_spot_never_reads() {
        let search = (source_reach() as f64 + 1.0) * R;
        for (mode, offset) in [
            (SpotMode::Flat, None),
            (SpotMode::Flat, Some(Point::new(0.1, 0.0))),
            (SpotMode::Fill, None),
            (SpotMode::Fill, Some(Point::new(0.1, 0.0))),
            (SpotMode::Generate, Some(Point::new(0.1, 0.0))),
            (SpotMode::Remove, None),
        ] {
            let spot = mode_spot(mode, offset);
            // (half of what the network sees, and the few pixels to spare)
            let reach = if synthesises(&spot) && mode != SpotMode::Generate { 256.0 + 8.0 } else { search };
            let g = grown(spot, AT);
            assert!(g.x as f64 > 2000.0 - reach && ((g.x + g.w) as f64) < 2000.0 + reach, "{mode:?} {offset:?}: {g:?}");
            assert!(g.y as f64 > 1500.0 - reach && ((g.y + g.h) as f64) < 1500.0 + reach, "{mode:?} {offset:?}: {g:?}");
        }
    }

    /// A Fill or Generate is solved in a box of its stroke grown by [`GROW`], a pixel and the two radii of surroundings
    /// it reads, and the window holds all of it from whichever side the window touches: with or without a stored source
    /// offset (a Heal switched to Fill keeps its offset, which used to shift the window's box instead of widening it).
    #[test]
    fn a_window_holds_the_whole_box_a_fill_is_solved_in() {
        let half = R * f64::from(GROW) + 1.0 + 2.0 * R;
        // windows that touch the box from the left, the right, above and below
        for win in [
            crate::PixelWindow { x: 2100, y: 1450, w: 100, h: 100 },
            crate::PixelWindow { x: 1800, y: 1450, w: 100, h: 100 },
            crate::PixelWindow { x: 1950, y: 1600, w: 100, h: 100 },
            crate::PixelWindow { x: 1950, y: 1300, w: 100, h: 100 },
        ] {
            for mode in [SpotMode::Fill, SpotMode::Generate] {
                for offset in [None, Some(Point::new(0.1, 0.0)), Some(Point::new(-0.05, 0.02))] {
                    let g = grown(mode_spot(mode, offset), win);
                    assert!(holds(g, 2000.0 - half, 1500.0 - half, 2000.0 + half, 1500.0 + half), "{mode:?} {offset:?} {win:?}: {g:?}");
                }
            }
        }
    }

    /// A spot with a stored source reads the patch it points at: the window holds the target's box moved by the offset.
    #[test]
    fn a_window_holds_the_patch_a_stored_source_points_at() {
        for mode in [SpotMode::Heal, SpotMode::Clone, SpotMode::Remove] {
            // 400 px right and 120 px up
            let g = grown(mode_spot(mode, Some(Point::new(0.1, -0.04))), AT);
            let half = R + 1.5 * R;
            assert!(holds(g, 2400.0 - half, 1380.0 - half, 2400.0 + half, 1380.0 + half), "{mode:?}: {g:?}");
            assert!(holds(g, 2000.0 - half, 1500.0 - half, 2000.0 + half, 1500.0 + half), "{mode:?}: the target's own box: {g:?}");
        }
    }

    /// A fill rebuilds the pixels within `GROW r + 1` of its stroke, taking in an object's soft edge: a speck just
    /// inside that reach is gone, one just outside is untouched (the `+ 1` and [`GROW`] are the contract, and the window
    /// is sized from the same layout).
    #[test]
    fn a_fill_takes_in_pixels_up_to_its_grown_reach() {
        let (w, h) = (200usize, 160usize);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        // radius 10 px at a pixel centre: the reach is 10 * 1.12 + 1 = 12.2 px
        let spot = Spot {
            mode: SpotMode::Fill,
            points: vec![Point::new(100.5 / 200.0, 80.5 / 160.0)],
            size: 10.0 / 200.0,
            feather: 0.0,
            ..Default::default()
        };
        let plain = Rgb32f::from_fn(w, h, |x, y| [0.4 + 0.0005 * x as f32, 0.4, 0.4 + 0.0005 * y as f32]);
        let mut img = plain.clone();
        let specks = [(100 + 12, 80), (100 + 13, 80), (100, 80 + 12), (100, 80 + 13)];
        for (x, y) in specks {
            img.set(x, y, [0.0, 0.0, 0.0]);
        }
        apply(&mut img, &[spot], &frame, frame.px_per_long(w));
        for (x, y) in [(112, 80), (100, 92)] {
            assert!(img.get(x, y)[0] > 0.2, "the speck at ({x}, {y}), 12 px out, is taken in: {:?}", img.get(x, y));
        }
        for (x, y) in [(113, 80), (100, 93)] {
            assert_eq!(img.get(x, y), [0.0, 0.0, 0.0], "the speck at ({x}, {y}), 13 px out, is left alone");
        }
    }

    /// The cap on a window is a number of pixels: a read that takes the window to just under it is granted, one
    /// just over it is refused. (The 8192 is typed here on purpose: the cap is a contract a test against the
    /// constant itself can not pin.)
    #[test]
    fn a_window_may_grow_to_8192_pixels_and_no_further() {
        use crate::PixelWindow;
        let cap: usize = if cfg!(target_arch = "wasm32") { 4096 } else { 8192 };
        assert_eq!(MAX_SPOT_SPAN, cap);
        // powers of two, so every product below is exact
        let (fw, fh) = (32768usize, 24576usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // a clone of radius 20 px at x = 1100: its box spans 1049..1151 (the radius, 1.5 radii and a pixel of slack),
        // its source box the same, `dx` px to the right: the window then spans 1000..1151 + dx
        let spot = |dx: usize| Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(1100.0 / fw as f64, 1100.0 / fh as f64)],
            size: 20.0 / fw as f64,
            source_offset: Some(Point::new(dx as f64 / fw as f64, 0.0)),
            ..Default::default()
        };
        let reads = |dx: usize| window_for_reads_checked(&with_spots(vec![spot(dx)]), &frame, fw, fh, ppl, win);
        let below = reads(cap - 152).unwrap_or_else(|| panic!("{} px is granted", cap - 1));
        assert_eq!(below.w, cap - 1);
        assert_eq!(reads(cap - 151).map(|g| g.w), Some(cap), "exactly the cap is granted");
        assert_eq!(reads(cap - 150), None, "one pixel over the cap is refused");
        assert_eq!(reads(cap + 1000), None);
    }

    /// The cap counts the height as it counts the width: a read that takes the window to just under it is granted, one just
    /// over it is refused, on the vertical axis too (the width test never moved the height).
    #[test]
    fn a_window_may_grow_to_8192_pixels_tall_and_no_further() {
        use crate::PixelWindow;
        let cap = MAX_SPOT_SPAN;
        let (fw, fh) = (32768usize, 32768usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // a clone of radius 20 px at y = 1100 (its box spans 1049..1151 high), its source `dy` px below it
        let spot = |dy: usize| Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(1100.0 / fw as f64, 1100.0 / fh as f64)],
            size: 20.0 / fw as f64,
            source_offset: Some(Point::new(0.0, dy as f64 / fh as f64)),
            ..Default::default()
        };
        let reads = |dy: usize| window_for_reads_checked(&with_spots(vec![spot(dy)]), &frame, fw, fh, ppl, win);
        let below = reads(cap - 152).unwrap_or_else(|| panic!("{} px is granted", cap - 1));
        assert_eq!(below.h, cap - 1);
        assert_eq!(reads(cap - 151).map(|g| g.h), Some(cap), "exactly the cap is granted");
        assert_eq!(reads(cap - 150), None, "one pixel over the cap is refused");
        assert_eq!(reads(cap + 1000), None);
    }

    /// An Auto Mask dab reaches `2.5` of its radii around it (the contract, typed here on purpose: the stroke weighs
    /// each dab against its surroundings that far). For a stroke of the ordinary model the blur of the refine always
    /// reaches farther, so the number only binds for a Lightroom-model stroke, which keeps its pixel-sharp cut: a window
    /// that a dab 2 radii outside it reaches into grows to hold the dab's whole reach, one it cannot reach is left.
    #[test]
    fn a_window_holds_the_reach_of_a_lightroom_model_auto_mask_dab() {
        use crate::PixelWindow;
        use lcc_develop::{BRUSH_MODEL_LRC, BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
        let (fw, fh) = (4000usize, 3000usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let one_dab = |x: f64, model| {
            let stroke =
                BrushStroke { points: vec![Point::new(x / fw as f64, 1150.0 / fh as f64)], size: 0.01, auto_mask: true, model, ..Default::default() };
            let mask = Mask {
                components: vec![MaskComponent {
                    anchor: None,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke] },
                }],
                ..Default::default()
            };
            DevelopSettings { masks: vec![mask], ..Default::default() }
        };
        let lrc = |x: f64| one_dab(x, BRUSH_MODEL_LRC);
        let radius = {
            let s = lrc(1500.0);
            let MaskShape::Brush { strokes } = &s.masks[0].components[0].shape else { panic!("a brush") };
            let dabs = crate::masks::brush_dabs_within(&strokes[0], &frame, fw, fh, 8);
            assert_eq!(dabs.dabs.len(), 1, "one dab");
            assert!(dabs.lrc.is_some() && crate::masks::auto_stroke_sigma(&dabs) == 0.0, "no refine to read around it");
            dabs.r
        };
        // a dab centred 2 radii past the window's right edge reaches into it (2.5 radii) and the window takes in its whole reach
        let at = 1400.0 + 2.0 * radius;
        let g = window_for_reads_checked(&lrc(at), &frame, fw, fh, ppl, win).expect("held");
        assert!(g.x + g.w >= (at + 2.5 * radius).floor() as usize, "the dab's reach is held: {g:?} for a dab at {at} of radius {radius}");
        assert!(g.x <= win.x && g.y <= win.y && g.y + g.h >= win.y + win.h, "{g:?}");
        // one 3 radii past the edge cannot reach the window: nothing to hold
        assert_eq!(window_for_reads_checked(&lrc(1400.0 + 3.0 * radius), &frame, fw, fh, ppl, win), Some(win));
    }

    /// A window holds everything the refine of an Auto Mask stroke works on: the rectangle `auto_stroke_reach_in` gives the
    /// stroke (its dabs and the refine's margin) lies inside the window grown for a dab that reaches into it, for the
    /// ordinary model (where the refine's blur sets the reach) and the Lightroom model (which has no refine).
    #[test]
    fn a_window_holds_the_rectangle_the_refine_of_an_auto_mask_stroke_works_on() {
        use crate::PixelWindow;
        use lcc_develop::{BRUSH_MODEL_LEGACY, BRUSH_MODEL_LRC, BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
        let (fw, fh) = (4000usize, 3000usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        for (name, model) in [("ordinary", BRUSH_MODEL_LEGACY), ("Lightroom", BRUSH_MODEL_LRC)] {
            let stroke = BrushStroke { points: vec![Point::new(0.0, 1150.0 / fh as f64)], size: 0.01, auto_mask: true, model, ..Default::default() };
            let r = crate::masks::brush_dabs_within(&BrushStroke { points: vec![Point::new(0.35, 0.4)], ..stroke.clone() }, &frame, fw, fh, 8).r;
            // a dab 1.5 radii past the window's right edge reaches into it (the window's own pixels are within its reach)
            let at = 1400.0 + 1.5 * r;
            let stroke = BrushStroke { points: vec![Point::new(at / fw as f64, 1150.0 / fh as f64)], ..stroke };
            let dabs = crate::masks::brush_dabs_within(&stroke, &frame, fw, fh, 8);
            let (_, _, rect_x1, _) = crate::masks::auto_stroke_reach_in(&dabs, (0.0, 0.0), fw, fh).expect("on the plane");
            let mask = Mask {
                components: vec![MaskComponent {
                    anchor: None,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke] },
                }],
                ..Default::default()
            };
            let s = DevelopSettings { masks: vec![mask], ..Default::default() };
            let g = window_for_reads_checked(&s, &frame, fw, fh, ppl, win).expect("held");
            assert!(g.x + g.w >= rect_x1, "{name}: the refine works on to x = {rect_x1}, the window ends at {}", g.x + g.w);
        }
    }

    /// The dab boxes are clipped to the frame before the cap is asked: a stroke at the frame's edge whose reach hangs
    /// over it counts only the part inside, so a window that is exactly as wide as the cap and the frame is granted.
    #[test]
    fn dabs_hanging_over_the_frames_edge_do_not_count_toward_the_cap() {
        use crate::PixelWindow;
        use lcc_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
        let (fw, fh) = (MAX_SPOT_SPAN, 3000usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = PixelWindow { x: 0, y: 1000, w: fw, h: 300 };
        let stroke =
            BrushStroke { points: vec![Point::new(100.0 / fw as f64, 1150.0 / fh as f64)], size: 0.01, auto_mask: true, ..Default::default() };
        let mask = Mask {
            components: vec![MaskComponent {
                anchor: None,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Brush { strokes: vec![stroke] },
            }],
            ..Default::default()
        };
        let s = DevelopSettings { masks: vec![mask], ..Default::default() };
        // (the dab's reach, more than its 100 px of distance from the edge, hangs over it)
        let hang = crate::masks::brush_dabs_within(&stroke_of(&s), &frame, fw, fh, 8).r * 2.5 - 100.0;
        assert!(hang > 0.0, "the fixture's dab hangs {hang} px over the edge");
        let g = window_for_reads_checked(&s, &frame, fw, fh, ppl, win);
        let g = g.expect("the frame's own width is granted, whatever hangs over its edge");
        assert_eq!((g.x, g.w), (0, fw), "the window spans the frame, no more");
        assert!(g.h > win.h, "and it did grow to hold the dab: {g:?}");
    }

    fn stroke_of(s: &DevelopSettings) -> lcc_develop::BrushStroke {
        let lcc_develop::MaskShape::Brush { strokes } = &s.masks[0].components[0].shape else { panic!("a brush") };
        strokes[0].clone()
    }

    /// The hole a fill rebuilds is where the stroke covers a pixel at all: at, below and above zero (an alpha of zero or less, or
    /// not a number, is outside it), and the key a fill is cached by hashes the same predicate.
    #[test]
    fn the_hole_of_a_fill_is_where_the_stroke_covers_a_pixel_at_all() {
        for (a, inside) in [(f32::MIN_POSITIVE, true), (1e-30, true), (1.0, true), (0.0, false), (-0.0, false), (-1.0, false), (f32::NAN, false)] {
            assert_eq!(in_hole(a), inside, "alpha {a:?}");
        }
        let tgt = vec![[0.1f32, 0.2, 0.3]; 3];
        let key = |alpha: &[f32]| fill_key(&tgt, alpha, [1, 2, 3, 4], 7);
        assert_eq!(
            key(&[0.0, 0.0, 0.5]),
            key(&[-0.0, -1.0, 0.9]),
            "outside the hole is outside, however far outside, and how much it shows is not in the key"
        );
        assert_ne!(key(&[f32::MIN_POSITIVE, 0.0, 0.5]), key(&[0.0, 0.0, 0.5]), "the first pixel is in the hole in one and not the other");
    }

    /// A stored source offset that is not a place (not a number, or infinite) is no source: the spot is one that picks its
    /// own, and a Remove with one is rebuilt from its surroundings, instead of copying from the photo's top-left corner.
    #[test]
    fn a_stored_source_that_is_not_a_place_is_no_source() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for at in [Point::new(bad, 0.1), Point::new(0.1, bad)] {
                let clone = mode_spot(SpotMode::Clone, Some(at));
                assert!(needs_picked_source(&clone) && stored_source(&clone).is_none(), "{at:?}");
                let frame = Frame::new(400, 300, &DevelopSettings::default(), true);
                assert_eq!(layout(&clone, &frame, 400, 300, 400.0).map(|l| l.offset), Some(None), "{at:?}: left to the auto source");
                assert!(synthesises(&mode_spot(SpotMode::Remove, Some(at))), "{at:?}: a Remove without a source is rebuilt");
            }
        }
        let fine = mode_spot(SpotMode::Clone, Some(Point::new(0.1, -0.2)));
        assert!(!needs_picked_source(&fine) && stored_source(&fine) == Some(Point::new(0.1, -0.2)));
        assert!(!synthesises(&mode_spot(SpotMode::Remove, Some(Point::new(0.1, 0.0)))));
    }

    /// A window that touches a generated patch's box holds it whole (the grain is fitted from the whole rectangle), one that
    /// does not is left as asked, and a box past the cap is refused like any other read.
    #[test]
    fn a_window_holds_the_whole_of_a_patch_it_touches() {
        let (fw, fh) = (4000usize, 3000usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = crate::PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        let patch = Rect::new(900.0, 800.0, 1600.0, 1500.0);
        let s = with_spots(vec![]);
        // touching: the window grows to the patch's box (not one pixel more of it)
        let g = window_for_reads_checked_with(&s, &frame, fw, fh, ppl, win, &[patch]).expect("held");
        assert_eq!((g.x, g.y, g.w, g.h), (900, 800, 700, 700), "{g:?}");
        // a patch the window does not touch changes nothing; with none given nothing changes either
        let far = Rect::new(3000.0, 2000.0, 3500.0, 2500.0);
        assert_eq!(window_for_reads_checked_with(&s, &frame, fw, fh, ppl, win, &[far]), Some(win));
        assert_eq!(window_for_reads_checked_with(&s, &frame, fw, fh, ppl, win, &[]), Some(win));
        // one pixel short of touching, and one pixel touching
        let just_clear = Rect::new(1400.0, 1000.0, 1700.0, 1300.0);
        assert_eq!(window_for_reads_checked_with(&s, &frame, fw, fh, ppl, win, &[just_clear]), Some(win), "the window ends at 1400");
        let just_in = Rect::new(1399.0, 1000.0, 1700.0, 1300.0);
        assert_eq!(window_for_reads_checked_with(&s, &frame, fw, fh, ppl, win, &[just_in]).map(|g| g.w), Some(700), "1000..1700");
        // wider than the cap: refused (the loupe then draws the whole frame), and the lenient form returns the window as asked
        let huge = Rect::new(0.0, 900.0, (MAX_SPOT_SPAN + 1) as f64, 1200.0);
        let wide = Frame::new(20_000, 3000, &DevelopSettings::default(), true);
        let wppl = wide.px_per_long(20_000);
        assert_eq!(window_for_reads_checked_with(&s, &wide, 20_000, 3000, wppl, win, &[huge]), None);
        assert_eq!(window_for_reads_with(&s, &wide, 20_000, 3000, wppl, win, &[huge]), win);
    }

    /// The radius floor, the cap and the brushed test, at each side of their boundary.
    #[test]
    fn radius_and_brushed_boundaries() {
        // never under a pixel, whatever the size (or if it is not a number)
        assert_eq!(radius_px(0.0, 1000.0), 1.0);
        assert_eq!(radius_px(0.0004, 1000.0), 1.0);
        assert_eq!(radius_px(f64::NAN, 1000.0), 1.0);
        assert_eq!(radius_px(0.0015, 1000.0), 1.5);
        // never past two long edges
        assert_eq!(radius_px(2.0, 1000.0), 2000.0);
        assert_eq!(radius_px(2.5, 1000.0), 2000.0);
        assert_eq!(radius_px(f64::INFINITY, 1000.0), 2000.0);
        assert_eq!(radius_px(1.5, 1000.0), 1500.0);
        // a stroke is brushed when its points spread further than its radius: exactly the radius is a click
        let stroke = |dx: f64| Spot { points: vec![Point::new(0.25, 0.5), Point::new(0.25 + dx, 0.5)], size: 0.125, ..Default::default() };
        assert!(!brushed(&stroke(0.0625)), "under the radius");
        assert!(!brushed(&stroke(0.125)), "exactly the radius");
        assert!(brushed(&stroke(0.1875)), "past the radius");
        assert!(!brushed(&Spot { points: vec![], ..Default::default() }));
    }

    /// Fallback and candidates stay on the rings the window growth reads its reach from.
    #[test]
    fn the_fallback_source_and_every_candidate_lie_within_the_search_reach() {
        for r in [1.0f32, 7.5, 40.0] {
            let reach = source_reach() * r;
            assert!(candidates(r).iter().all(|(x, y)| x.hypot(*y) <= reach * 1.0001));
            assert!(candidates(r).iter().any(|(x, y)| (x.hypot(*y) - reach).abs() < reach * 1e-4), "something sits on the farthest ring");
            assert!(fallback_source(r).0.hypot(fallback_source(r).1) <= reach);
        }
    }

    /// Opacity and Feather change how much of a solved fill shows, not what it solves: dragging them takes the patch
    /// from the cache instead of running the network again.
    #[test]
    fn dragging_opacity_or_feather_does_not_solve_a_fill_again() {
        let _cache = FILL_CACHE_TESTS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (w, h) = (214, 154);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let spot = |opacity: f64, feather: f64| Spot {
            mode: SpotMode::Fill,
            points: vec![Point::new(0.5, 0.5)],
            size: 0.06,
            feather,
            opacity,
            // (a seed no other test uses)
            source_offset: Some(Point::new(0.271828, 0.0)),
            ..Default::default()
        };
        let seed = fill_seed(&spot(100.0, 0.0));
        let solved = || FILLS_SOLVED.lock().unwrap().iter().filter(|(_, s)| *s == seed).count();
        let mut a = striped_with_blot(w, h, 9);
        apply(&mut a, &[spot(100.0, 0.0)], &frame, frame.px_per_long(w));
        let first = solved();
        assert!(first >= 1, "the first render solves it");
        for (opacity, feather) in [(40.0, 0.0), (100.0, 90.0), (65.0, 30.0)] {
            let mut b = striped_with_blot(w, h, 9);
            apply(&mut b, &[spot(opacity, feather)], &frame, frame.px_per_long(w));
            assert_eq!(solved(), first, "opacity {opacity}, feather {feather} solved it again");
            assert_ne!(a.data, b.data, "(and the picture does change with them)");
        }
        // a stroke that covers other pixels is another fill
        let mut c = striped_with_blot(w, h, 9);
        apply(&mut c, &[Spot { size: 0.07, ..spot(100.0, 0.0) }], &frame, frame.px_per_long(w));
        assert!(solved() > first);
    }

    /// However small the zoomed view and whichever side of the spot it is on, it is drawn with all that the network sees
    /// around a Content-Aware spot: 512 pixels square for a small one.
    #[test]
    fn a_zoomed_view_holds_all_the_network_sees_around_a_fill() {
        let (w, h) = (4000, 3000);
        let spot = Spot { mode: SpotMode::Fill, points: vec![Point::new(0.5, 0.5)], size: 0.005, ..Default::default() };
        let s = DevelopSettings { spots: vec![spot], ..Default::default() };
        let frame = Frame::new(w, h, &s, true);
        let ppl = frame.px_per_long(w);
        let l = layout(&s.spots[0], &frame, w, h, ppl).unwrap();
        assert!(l.bw < 200 && l.bh < 200, "the spot's own box is far smaller than what the network sees: {} x {}", l.bw, l.bh);
        let before = crate::PixelWindow { x: l.bx - 90, y: l.by, w: 100, h: 50 };
        let after = crate::PixelWindow { x: l.bx + l.bw - 10, y: l.by + l.bh - 10, w: 100, h: 100 };
        for view in [before, after] {
            let held = window_for_reads(&s, &frame, w, h, ppl, view);
            assert!(held.x <= 2000 - 256 && held.x + held.w >= 2000 + 256, "{view:?} is drawn as {held:?}");
            assert!(held.y <= 1500 - 256 && held.y + held.h >= 1500 + 256, "{view:?} is drawn as {held:?}");
        }
    }

    /// The one recipe both Heal's tone correction and Even Out read their surroundings with: the field is made of the
    /// pixels outside the stroke only (what lies under it, however wild, is ignored), a pixel counts as outside only
    /// while its alpha is under [`OUTSIDE_ALPHA`], and with no surroundings at all it is finite (zero), not NaN.
    #[test]
    fn the_surround_field_is_made_of_the_pixels_outside_the_stroke() {
        let (bw, bh) = (40usize, 40usize);
        let disc = |i: usize| (((i % bw) as f32 + 0.5 - 20.0).powi(2) + ((i / bw) as f32 + 0.5 - 20.0).powi(2)).sqrt() < 8.0;
        let alpha: Vec<f32> = (0..bw * bh).map(|i| if disc(i) { 1.0 } else { 0.0 }).collect();
        // the surroundings are one tone; under the stroke is garbage
        let field = surround_field(&alpha, bw, bh, 8.0, |i| if disc(i) { [9.0, -9.0, 50.0] } else { [0.3, 0.5, 0.7] });
        for (i, v) in field.iter().enumerate().filter(|(i, _)| disc(*i)) {
            assert!((v[0] - 0.3).abs() < 1e-3 && (v[1] - 0.5).abs() < 1e-3 && (v[2] - 0.7).abs() < 1e-3, "pixel {i}: {v:?}");
        }
        // just under OUTSIDE_ALPHA is outside, at it is not (strict), whatever the value there
        let all = |a: f32| surround_field(&vec![a; bw * bh], bw, bh, 8.0, |_| [5.0; 3]);
        assert!(all(0.019).iter().all(|v| (v[0] - 5.0).abs() < 1e-3), "a nearly clear stroke is all surroundings");
        assert!(all(0.02).iter().all(|v| v.iter().all(|c| *c == 0.0)), "no surroundings: zero, not NaN");
        assert!(all(1.0).iter().all(|v| v.iter().all(|c| c.is_finite())));
        // the blurs follow the radius, never under a pixel
        assert_eq!(surround_sigma(0.5), 1.0);
        assert_eq!(surround_sigma(10.0), 6.0);
        assert_eq!(own_sigma(2.0), 1.0);
        assert_eq!(own_sigma(40.0), 6.0);
    }

    /// A fill copies nothing from the photo (the network, or the smooth membrane without one, makes the hole's pixels), so
    /// the boxes of faces and other spots to keep out change nothing, and no stripes are carried into the hole.
    #[test]
    fn a_fill_copies_nothing_so_faces_to_avoid_change_nothing() {
        let (w, h) = (80, 60);
        let make = || Rgb32f::from_fn(w, h, |x, _| if (x / 4) % 2 == 0 { [0.2; 3] } else { [0.7; 3] });
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let spot = Spot { mode: SpotMode::Fill, points: vec![Point::new(0.5, 0.5)], size: 0.1, feather: 0.0, ..Default::default() };
        let row = |img: &Rgb32f| (34..46).map(|x| img.get(x, 30)[0]).collect::<Vec<f32>>();
        let spread = |v: &[f32]| v.iter().cloned().fold(f32::MIN, f32::max) - v.iter().cloned().fold(f32::MAX, f32::min);
        let mut open = make();
        apply(&mut open, std::slice::from_ref(&spot), &frame, frame.px_per_long(w));
        assert!(spread(&row(&open)) < 0.25, "{:?}", row(&open));
        let mut avoided = make();
        apply_skipping(
            &mut avoided,
            std::slice::from_ref(&spot),
            &frame,
            frame.px_per_long(w),
            1.0,
            &[],
            &[[0.0, 0.0, w as f32, h as f32]],
            Process::LATEST,
        );
        assert_eq!(open.data, avoided.data);
        assert!(avoided.data.iter().flatten().all(|v| v.is_finite()));
    }

    /// An Auto Mask stroke of more than 200,000 dabs is not looked at dab by dab, so a window cannot be sized to hold it:
    /// the answer is none (the caller draws the whole frame), never a window that cuts the stroke at its edge. One just
    /// under the limit is held as any other.
    #[test]
    fn a_window_refuses_an_auto_mask_stroke_too_long_to_hold() {
        use crate::PixelWindow;
        use lcc_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
        let (fw, fh) = (40_000usize, 30_000usize);
        let frame = Frame::new(fw, fh, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(fw);
        let win = PixelWindow { x: 1000, y: 1000, w: 400, h: 300 };
        // a zigzag over the frame, a pixel-wide brush: `passes` passes of 30,000 px of path, about a dab a pixel
        let settings = |passes: usize| {
            let points: Vec<Point> =
                (0..=passes).map(|k| Point::new(0.02 + 0.96 * (k % 2) as f64, 0.02 + 0.96 * (k as f64 / passes.max(1) as f64))).collect();
            let stroke = BrushStroke { points, size: 0.00002, auto_mask: true, ..Default::default() };
            let mask = Mask {
                components: vec![MaskComponent {
                    anchor: None,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke] },
                }],
                ..Default::default()
            };
            DevelopSettings { masks: vec![mask], ..Default::default() }
        };
        let dabs_of = |s: &DevelopSettings| {
            let lcc_develop::MaskShape::Brush { strokes } = &s.masks[0].components[0].shape else { return 0 };
            crate::masks::brush_dabs_within(&strokes[0], &frame, fw, fh, MAX_DABS_CONSIDERED + 1).dabs.len()
        };
        let long = settings(40);
        assert!(dabs_of(&long) > MAX_DABS_CONSIDERED, "the fixture is a stroke of {} dabs", dabs_of(&long));
        assert_eq!(window_for_reads_checked(&long, &frame, fw, fh, ppl, win), None);
        let short = settings(2);
        assert!(dabs_of(&short) < MAX_DABS_CONSIDERED, "{} dabs", dabs_of(&short));
        assert!(window_for_reads_checked(&short, &frame, fw, fh, ppl, win).is_some());
    }

    /// A Cable spot rebuilds a thin bright line from its sides (grain included), leaving the rest alone.
    #[test]
    fn a_cable_spot_removes_a_thin_line_and_touches_nothing_else() {
        let (w, h) = (160usize, 120usize);
        let noise = |x: usize, y: usize| ((x * 7919 + y * 104_729) % 97) as f32 / 97.0 - 0.5;
        let original = Rgb32f::from_fn(w, h, |x, y| {
            let line = if (59..=61).contains(&y) && (20..140).contains(&x) { 0.5 } else { 0.0 };
            let v = 0.3 + 0.1 * y as f32 / h as f32 + 0.03 * noise(x, y) + line;
            [v, v, v]
        });
        let mut img = original.clone();
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let spot = Spot {
            mode: SpotMode::Cable,
            points: (20..140).step_by(2).map(|x| Point::new((x as f64 + 0.5) / w as f64, 60.5 / h as f64)).collect(),
            size: 3.5 / w as f64,
            feather: 20.0,
            opacity: 100.0,
            source_offset: None,
            generated: None,
            selection: None,
            auto: None,
        };
        apply(&mut img, &[spot], &frame, frame.px_per_long(w));
        let row = |im: &Rgb32f, y: usize| (30..130).map(|x| im.data[y * w + x][0]).sum::<f32>() / 100.0;
        assert!(row(&original, 60) > row(&original, 40) + 0.3, "the line is there to begin with");
        assert!(
            (row(&img, 60) - row(&original, 40) - 0.1 * 20.0 / h as f32).abs() < 0.04,
            "line row {} vs neighbours {}",
            row(&img, 60),
            row(&original, 40)
        );
        // far from the line nothing changed; grain inside not flattened
        for y in (0..40).chain(80..h) {
            for x in 0..w {
                assert_eq!(img.data[y * w + x], original.data[y * w + x]);
            }
        }
        let mean = row(&img, 60);
        let var = (30..130).map(|x| (img.data[60 * w + x][0] - mean).powi(2)).sum::<f32>() / 100.0;
        assert!(var > 1e-6, "the rebuilt line keeps grain");
    }

    #[test]
    fn a_spot_switched_between_cable_and_content_aware_is_filled_afresh() {
        let _cache = FILL_CACHE_TESTS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (w, h) = (96usize, 72usize);
        let original = Rgb32f::from_fn(w, h, |x, y| [0.2 + 0.002 * ((x * 13 + y * 29) % 31) as f32; 3]);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        // (offset unique to this test: the fill's seed derives from it, so its solves can be counted)
        let spot = |mode| Spot {
            mode,
            points: (20..60).step_by(2).map(|x| Point::new((x as f64 + 0.5) / w as f64, 36.5 / h as f64)).collect(),
            size: 3.0 / w as f64,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.123_456, 0.065_432)),
            generated: None,
            selection: None,
            auto: None,
        };
        let seed = fill_seed(&spot(SpotMode::Cable));
        for mode in [SpotMode::Cable, SpotMode::Fill] {
            apply(&mut original.clone(), &[spot(mode)], &frame, frame.px_per_long(w));
        }
        let solved = FILLS_SOLVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().filter(|(_, s)| *s == seed).count();
        assert_eq!(solved, 2, "the content-aware spot took the cable's fill");
    }

    #[test]
    fn a_stroke_that_stops_partway_along_a_cable_leaves_no_smear_at_its_end() {
        let (w, h) = (160usize, 120usize);
        // a dark line across the whole width of a bright, plain background
        let original = Rgb32f::from_fn(w, h, |_, y| if (59..=61).contains(&y) { [0.05; 3] } else { [0.6; 3] });
        let mut img = original.clone();
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let spot = Spot {
            mode: SpotMode::Cable,
            points: (20..=80).step_by(2).map(|x| Point::new((x as f64 + 0.5) / w as f64, 60.5 / h as f64)).collect(),
            size: 3.5 / w as f64,
            feather: 0.0,
            opacity: 100.0,
            source_offset: None,
            generated: None,
            selection: None,
            auto: None,
        };
        apply(&mut img, &[spot], &frame, frame.px_per_long(w));
        for x in 25..=80 {
            assert!(img.data[60 * w + x][0] > 0.55, "the line still shows at x {x}: {}", img.data[60 * w + x][0]);
        }
        // past the stroke the line is as it was
        assert_eq!(img.data[60 * w + 100], original.data[60 * w + 100]);
    }
}
