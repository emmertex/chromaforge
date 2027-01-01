//! What a generative fill uploads: the photo as the file has it, less what the edit keeps out of sight.
//!
//! * Generative patches the photo shows are part of it.
//! * Where a retouching spot hides something (every spot but those that only even tone), the upload holds a smooth
//!   fill of the surroundings. The edit is applied on top of any result, so what the upload holds there never shows.
//! * Pixels outside the person's crop are blank (their mean colour), except what they painted. Nothing is blanked for
//!   the model on this computer: nothing leaves it.
//! * The person's Rotate and Flip are applied, and undone on the reply.
//!
//! Tone, masks and local blur are not applied: the dialog says so.

use std::sync::Arc;

use lcc_develop::{DevelopSettings, EmbeddedLens, Spot, SpotMode};
use lcc_genfill::PatchLayer;
use lcc_genfill::patch::SourcePos;
use lcc_geom::{Orientation, Point};
use lcc_pipeline::genpatch::{GenStore, transformed_to_source};
use lcc_pipeline::geometry::Frame;
use lcc_raster::{Image, Rgb32f};

/// A disc on the source: centre and radius, source px.
pub(crate) type Disc = (f64, f64, f64);

/// The colour of a blank pixel when no pixel of the photo is left to take a mean of.
const NOTHING_LEFT: [f32; 3] = [0.18; 3];

/// Steps along each side of the crop (lens corrections bend them on the source).
const CROP_STEPS: usize = 64;

/// The most a spot's radius counts as, in long edges (the render's own bound).
const MAX_SPOT_SIZE: f64 = 2.0;

/// The person's Rotate and Flip.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Turn {
    orientation: Orientation,
    flip_h: bool,
    flip_v: bool,
}

impl Turn {
    pub(crate) fn of(s: &DevelopSettings) -> Turn {
        Turn { orientation: s.orientation, flip_h: s.crop.flip_h, flip_v: s.crop.flip_v }
    }

    /// Whether the person sees the width as the height.
    pub(crate) fn swaps_axes(self) -> bool {
        self.orientation.swaps_axes()
    }

    /// `img`, a piece of the source, as the person sees it.
    pub(crate) fn turn<T: Copy + Default + Send + Sync>(self, img: Image<T>) -> Image<T> {
        let img = img.into_oriented(self.orientation);
        let img = if self.flip_h { img.into_oriented(Orientation::FlipH) } else { img };
        if self.flip_v { img.into_oriented(Orientation::FlipV) } else { img }
    }

    /// [`Self::turn`] undone.
    pub(crate) fn back<T: Copy + Default + Send + Sync>(self, img: Image<T>) -> Image<T> {
        let img = if self.flip_v { img.into_oriented(Orientation::FlipV) } else { img };
        let img = if self.flip_h { img.into_oriented(Orientation::FlipH) } else { img };
        img.into_oriented(self.orientation.inverse())
    }
}

/// The dabs of `spot`'s stroke on the source, each `grow × radius + extra` (in pixels of the transformed image) as a
/// disc that holds it whole: a warp stretches a circle, so the radius is the furthest of eight directions. `None` when
/// a dab cannot be placed.
fn discs(frame: &Frame, spot: &Spot, grow: f64, extra: f64) -> Option<Vec<Disc>> {
    let long = frame.ow.max(frame.oh);
    let size = if spot.size.is_nan() { 0.0 } else { spot.size.min(MAX_SPOT_SIZE) };
    let r = (size * long).max(1.0) * grow + extra;
    spot.points
        .iter()
        .map(|p| {
            let c = transformed_to_source(frame, *p);
            let mut furthest = 0.0f64;
            for k in 0..8 {
                let a = f64::from(k) * std::f64::consts::FRAC_PI_4;
                let e = transformed_to_source(frame, Point::new(p.x + a.cos() * r / frame.ow, p.y + a.sin() * r / frame.oh));
                let d = c.dist(e);
                if !d.is_finite() {
                    return None;
                }
                furthest = furthest.max(d);
            }
            (c.x.is_finite() && c.y.is_finite()).then_some((c.x, c.y, furthest))
        })
        .collect()
}

/// Which pixels of a `w × h` grid lie in any of `discs`. Pixel `(x, y)` is at source px
/// `origin + ((x, y) + 0.5) / k`.
pub(crate) fn stamp(discs: &[Disc], origin: (f64, f64), k: f64, w: usize, h: usize) -> Vec<bool> {
    let mut out = vec![false; w.saturating_mul(h)];
    for &(cx, cy, r) in discs {
        let (cx, cy, r) = ((cx - origin.0) * k, (cy - origin.1) * k, r * k);
        if !(cx.is_finite() && cy.is_finite() && r.is_finite()) {
            continue;
        }
        let (y0, y1) = ((cy - r - 0.5).floor().max(0.0) as usize, ((cy + r).ceil().max(0.0) as usize).min(h));
        for y in y0..y1 {
            let dy = y as f64 + 0.5 - cy;
            if dy.abs() > r {
                continue;
            }
            let half = (r * r - dy * dy).max(0.0).sqrt();
            let (x0, x1) = ((cx - half - 0.5).ceil().max(0.0) as usize, ((cx + half - 0.5).floor() + 1.0).max(0.0) as usize);
            if let Some(row) = out.get_mut(y * w + x0.min(w)..y * w + x1.min(w)) {
                row.fill(true);
            }
        }
    }
    out
}

/// What one send keeps out of its uploads.
pub(crate) struct Scrub {
    src_w: usize,
    src_h: usize,
    turn: Turn,
    /// The generative fills the photo shows, by their spot's stroke key; `None` when its file cannot be read.
    patches: Vec<(u64, Option<Arc<PatchLayer>>)>,
    /// Where retouching hides something, by stroke key.
    hidden: Vec<(u64, Vec<Disc>)>,
    /// The holes of the photo's Generate spots, by stroke key.
    generate_holes: Vec<(u64, Vec<Disc>)>,
    /// The crop's outline on the source; `None` when cropped-out pixels may be sent (nothing leaves the computer),
    /// empty when it could not be placed (then all of the photo counts as outside).
    crop: Option<Vec<(f64, f64)>>,
}

impl Scrub {
    /// For a source of `src_w × src_h` px developed with `s`.
    pub(crate) fn new(
        src_w: usize,
        src_h: usize,
        s: &DevelopSettings,
        lens: Option<&EmbeddedLens>,
        store: Option<&GenStore>,
        leaves_the_computer: bool,
    ) -> Result<Scrub, String> {
        let frame = Frame::with_lens(src_w, src_h, s, false, lens);
        let mut hidden = Vec::new();
        let mut patches = Vec::new();
        let mut generate_holes = Vec::new();
        for spot in &s.spots {
            let key = spot.stroke_key();
            if spot.mode == SpotMode::Generate
                && let Some(d) = discs(&frame, spot, f64::from(lcc_pipeline::spots::GROW), 1.0)
            {
                generate_holes.push((key, d));
            }
            if let Some(grow) = lcc_pipeline::spots::hides(spot) {
                let found = discs(&frame, spot, f64::from(grow), 1.0).ok_or("a retouched area could not be placed on the photo: nothing was sent")?;
                // a margin: soft edges and the resampling between here and the render
                hidden.push((key, found.into_iter().map(|(x, y, r)| (x, y, r + (r * 0.08).max(3.0))).collect()));
            }
            if let Some(g) = spot.shown_gen() {
                patches.push((key, store.and_then(|st| st.0.patch(&g.id, g.variant))));
            }
        }
        let crop = leaves_the_computer.then(|| crop_outline(src_w, src_h, s, lens));
        Ok(Scrub { src_w, src_h, turn: Turn::of(s), patches, hidden, generate_holes, crop })
    }

    pub(crate) fn turn(&self) -> Turn {
        self.turn
    }

    /// The holes of the Generate spots other than `own`'s, on a grid (see [`stamp`]).
    pub(crate) fn other_holes(&self, own: Option<u64>, origin: (f64, f64), k: f64, w: usize, h: usize) -> Vec<bool> {
        let all: Vec<Disc> = self.generate_holes.iter().filter(|(s, _)| Some(*s) != own).flat_map(|(_, d)| d.iter().copied()).collect();
        stamp(&all, origin, k, w, h)
    }

    /// Make `img`, a grid on the source (see [`stamp`]), what may be uploaded. `painted` says which of its pixels the
    /// person painted (with the blend margin): those are sent even outside the crop. Says for each pixel whether it is
    /// no longer the photo's own. Pixels past the photo's edges are left as they are.
    ///
    /// `own` is the stroke key of the area the picture is of: that spot's own fill and retouching are not put on it
    /// (it is generated again from the photo). Every other spot's are, also those of other areas in the same send.
    pub(crate) fn apply(
        &self,
        img: &mut Rgb32f,
        origin: (f64, f64),
        k: f64,
        painted: &dyn Fn(usize) -> bool,
        own: Option<u64>,
    ) -> Result<Vec<bool>, String> {
        // (a fill that cannot be read would leave what it covers in a picture the person believes is without it)
        if self.crop.is_some() && self.patches.iter().any(|(s, p)| p.is_none() && Some(*s) != own) {
            return Err("another spot's generative fill on this photo cannot be read, so what it covers would be sent: delete that spot or put its fill back. Nothing was sent.".into());
        }
        let (w, h) = (img.width, img.height);
        let n = img.data.len();
        if w == 0 || h == 0 || n != w.saturating_mul(h) || !(k > 0.0 && k.is_finite()) {
            // (a grid that is not one: none of it is the photo's own)
            img.data.fill(NOTHING_LEFT);
            return Ok(vec![true; n]);
        }
        let (sw, sh) = (self.src_w as f64, self.src_h as f64);
        let at = |i: usize| (origin.0 + ((i % w) as f64 + 0.5) / k, origin.1 + ((i / w) as f64 + 0.5) / k);
        let on_photo: Vec<bool> = (0..n)
            .map(|i| {
                let (x, y) = at(i);
                x >= 0.0 && y >= 0.0 && x < sw && y < sh
            })
            .collect();
        let on = |i: usize| on_photo.get(i) == Some(&true);
        for layer in self.patches.iter().filter(|(s, _)| Some(*s) != own).filter_map(|(_, p)| p.as_ref()) {
            let [x0, _, x1, _] = layer.info.rect;
            let footprint = layer.rgb.width as f64 / ((x1 - x0) * sw * k).max(1e-9);
            let candidates = (0..n).filter(|i| on(*i)).map(|i| {
                let (x, y) = at(i);
                (i, SourcePos { nx: x / sw.max(1.0), ny: y / sh.max(1.0), gain: 1.0 })
            });
            lcc_genfill::patch::composite(img, layer, candidates, footprint);
        }
        let inside = self.crop.as_ref().map(|outline| rasterise(outline, origin, k, w, h));
        let outside: Vec<bool> = (0..n).map(|i| on(i) && inside.as_ref().is_some_and(|m| m.get(i) != Some(&true)) && !painted(i)).collect();
        let is_outside = |i: usize| outside.get(i) == Some(&true);
        let hidden: Vec<Disc> = self.hidden.iter().filter(|(s, _)| Some(*s) != own).flat_map(|(_, d)| d.iter().copied()).collect();
        let mut covered = stamp(&hidden, origin, k, w, h);
        for (i, c) in covered.iter_mut().enumerate() {
            *c &= on(i) && !is_outside(i);
        }
        smooth_over(img, &covered, &|i| on(i) && !is_outside(i));
        let altered: Vec<bool> = covered.iter().zip(&outside).map(|(a, b)| *a || *b).collect();
        let mean = mean_of(img, |i| on(i) && altered.get(i) == Some(&false));
        for (p, out) in img.data.iter_mut().zip(&outside) {
            if *out {
                *p = mean;
            }
        }
        Ok(altered)
    }
}

/// The mean of the pixels `of` picks.
pub(crate) fn mean_of(img: &Rgb32f, of: impl Fn(usize) -> bool) -> [f32; 3] {
    let (mut sum, mut n) = ([0.0f64; 3], 0u64);
    for (i, p) in img.data.iter().enumerate() {
        if of(i) && p.iter().all(|v| v.is_finite()) {
            sum = [sum[0] + f64::from(p[0]), sum[1] + f64::from(p[1]), sum[2] + f64::from(p[2])];
            n += 1;
        }
    }
    if n == 0 { NOTHING_LEFT } else { sum.map(|v| (v / n as f64) as f32) }
}

/// Replace the `covered` pixels with a smooth fill from the `known` pixels around them (no network model, the same
/// every time).
fn smooth_over(img: &mut Rgb32f, covered: &[bool], known: &dyn Fn(usize) -> bool) {
    let (w, h) = (img.width, img.height);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (i, _) in covered.iter().enumerate().filter(|(_, c)| **c) {
        let (x, y) = (i % w, i / w);
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
    }
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    // room around the covered area for the fill to start from
    let pad = ((x1 - x0).max(y1 - y0) / 8).max(16);
    let (x0, y0, x1, y1) = (x0.saturating_sub(pad), y0.saturating_sub(pad), (x1 + pad).min(w), (y1 + pad).min(h));
    let (bw, bh) = (x1 - x0, y1 - y0);
    let index = |j: usize| (y0 + j / bw) * w + x0 + j % bw;
    let hole: Vec<bool> = (0..bw * bh).map(|j| covered.get(index(j)) == Some(&true) || !known(index(j))).collect();
    if hole.iter().all(|h| *h) {
        let mean = mean_of(img, |i| known(i) && covered.get(i) == Some(&false));
        for (p, c) in img.data.iter_mut().zip(covered) {
            if *c {
                *p = mean;
            }
        }
        return;
    }
    let flat: Vec<f32> = (0..bw * bh).flat_map(|j| img.data.get(index(j)).copied().unwrap_or_default().map(|v| v.max(0.0).sqrt())).collect();
    let out = lcc_inpaint::membrane_fill(bw, bh, 3, &flat, &hole);
    for (j, px) in out.as_chunks::<3>().0.iter().enumerate() {
        let i = index(j);
        if covered.get(i) == Some(&true)
            && let Some(d) = img.data.get_mut(i)
        {
            *d = px.map(|c| c * c);
        }
    }
}

/// The outline of the crop `s` draws, on the source (px); empty when a point of it cannot be placed.
fn crop_outline(src_w: usize, src_h: usize, s: &DevelopSettings, lens: Option<&EmbeddedLens>) -> Vec<(f64, f64)> {
    let frame = Frame::with_lens(src_w, src_h, s, true, lens);
    let q = frame.crop_quad_norm();
    let mut out = Vec::with_capacity(4 * CROP_STEPS);
    for i in 0..4 {
        let (Some(a), Some(b)) = (q.get(i), q.get((i + 1) % 4)) else { return Vec::new() };
        for k in 0..CROP_STEPS {
            let t = k as f64 / CROP_STEPS as f64;
            let p = transformed_to_source(&frame, Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
            if !(p.x.is_finite() && p.y.is_finite()) {
                return Vec::new();
            }
            out.push((p.x, p.y));
        }
    }
    out
}

/// Which pixels of a grid (see [`stamp`]) lie inside the polygon `outline` (source px).
fn rasterise(outline: &[(f64, f64)], origin: (f64, f64), k: f64, w: usize, h: usize) -> Vec<bool> {
    let mut out = vec![false; w.saturating_mul(h)];
    let pts: Vec<(f64, f64)> = outline.iter().map(|p| ((p.0 - origin.0) * k, (p.1 - origin.1) * k)).collect();
    let mut cuts = Vec::new();
    for y in 0..h {
        let cy = y as f64 + 0.5;
        cuts.clear();
        for (a, b) in pts.iter().zip(pts.iter().cycle().skip(1)) {
            if (a.1 <= cy) != (b.1 <= cy) {
                cuts.push(a.0 + (cy - a.1) / (b.1 - a.1) * (b.0 - a.0));
            }
        }
        cuts.sort_by(f64::total_cmp);
        for &[l, r] in cuts.as_chunks::<2>().0 {
            // (a hair of slack: a crop along the photo's edge keeps its outermost pixels)
            let (x0, x1) = ((l - 0.501).ceil().max(0.0) as usize, ((r - 0.499).floor() + 1.0).max(0.0) as usize);
            if let Some(row) = out.get_mut(y * w + x0.min(w)..y * w + x1.min(w)) {
                row.fill(true);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genfill::{Limits, area_upload, free_shape, plan, receive};

    const BACKGROUND: [f32; 3] = [0.2, 0.2, 0.2];
    const RED: [f32; 3] = [0.8, 0.02, 0.02];
    const FIXED: Limits = Limits { max_side: 1536, sizes: &[(1024, 1024), (1536, 1024), (1024, 1536)] };
    const FREE: Limits = Limits { max_side: 2048, sizes: &[] };

    /// A grey `600 × 400` photo with a red object of radius 20 about `(x, y)`.
    fn with_object(x: f64, y: f64) -> Rgb32f {
        Rgb32f::from_fn(600, 400, |px, py| if (px as f64 + 0.5 - x).hypot(py as f64 + 0.5 - y) < 20.0 { RED } else { BACKGROUND })
    }

    fn red(img: &Rgb32f) -> usize {
        img.data.iter().filter(|p| p[0] > 0.4 && p[1] < 0.15).count()
    }

    fn spot(mode: SpotMode, x: f64, y: f64, size: f64) -> Spot {
        Spot { mode, points: vec![Point::new(x, y)], size, ..Default::default() }
    }

    fn with_spot(spot: Spot) -> DevelopSettings {
        DevelopSettings { spots: vec![spot], ..Default::default() }
    }

    fn uploaded(src: &Rgb32f, s: &DevelopSettings, sending: &[u64], leaves: bool, painted: &dyn Fn(usize) -> bool) -> Rgb32f {
        let scrub = Scrub::new(src.width, src.height, s, None, None, leaves).unwrap();
        let mut img = src.clone();
        let own = sending.first().copied();
        scrub.apply(&mut img, (0.0, 0.0), 1.0, painted, own).unwrap();
        img
    }

    #[test]
    fn what_a_retouching_spot_hides_is_not_uploaded() {
        let src = with_object(150.0, 200.0);
        assert!(red(&src) > 1000);
        for mode in [SpotMode::Remove, SpotMode::Heal, SpotMode::Clone, SpotMode::Fill, SpotMode::Cable] {
            // (the spot's radius is 24 px; a barely visible one hides all the same)
            let s = with_spot(Spot { opacity: 1.0, ..spot(mode, 0.25, 0.5, 0.04) });
            assert_eq!(red(&uploaded(&src, &s, &[], true, &|_| false)), 0, "{mode:?}");
            // the model on this computer gets it the same: removed content does not come back
            assert_eq!(red(&uploaded(&src, &s, &[], false, &|_| false)), 0, "{mode:?}");
        }
        // Even Out changes the tone of what stays there
        let s = with_spot(spot(SpotMode::Flat, 0.25, 0.5, 0.04));
        assert_eq!(red(&uploaded(&src, &s, &[], true, &|_| false)), red(&src));
        // the area being generated hides nothing from its own upload
        let s = with_spot(spot(SpotMode::Fill, 0.25, 0.5, 0.04));
        assert_eq!(red(&uploaded(&src, &s, &[s.spots[0].stroke_key()], true, &|_| false)), red(&src));
    }

    #[test]
    fn a_spot_is_found_on_a_turned_and_lens_corrected_photo() {
        let mut s = with_spot(spot(SpotMode::Fill, 0.3, 0.2, 0.05));
        s.orientation = Orientation::Rotate90;
        s.optics.distortion = 40.0;
        let frame = Frame::with_lens(600, 400, &s, false, None);
        let c = transformed_to_source(&frame, s.spots[0].points[0]);
        let src = with_object(c.x, c.y);
        assert!(red(&src) > 1000, "{c:?}");
        assert_eq!(red(&uploaded(&src, &s, &[], true, &|_| false)), 0);
    }

    #[test]
    fn what_the_crop_leaves_out_is_blank() {
        let src = with_object(500.0, 200.0);
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = lcc_geom::Rect::new(0.0, 0.0, 0.5, 1.0);
        let out = uploaded(&src, &s, &[], true, &|_| false);
        assert_eq!(red(&out), 0);
        assert!(out.data.iter().all(|p| p.iter().zip(BACKGROUND).all(|(a, b)| (a - b).abs() < 1e-4)), "the mean of what is left");
        // what the person painted is sent wherever it is; on this computer nothing is blanked
        assert_eq!(red(&uploaded(&src, &s, &[], true, &|i| i % 600 >= 450)), red(&src));
        assert_eq!(red(&uploaded(&src, &s, &[], false, &|_| false)), red(&src));
        // a photo that is not cropped loses nothing, to its last row and column
        assert_eq!(uploaded(&src, &DevelopSettings::default(), &[], true, &|_| false), src);
    }

    /// A service that sends back what it was sent: the picture lands where it was cut from, whichever way up it went,
    /// padded or scaled.
    #[test]
    fn an_echoed_upload_comes_back_where_it_was_cut() {
        // (near grey: the upload's sRGB encoding clips what sRGB cannot hold)
        let src = Rgb32f::from_fn(600, 400, |x, y| [0.3 + x as f32 / 4000.0, 0.3 + y as f32 / 3000.0, 0.35]);
        let small = Limits { max_side: 256, sizes: &[] };
        let mut padded = 0;
        for orientation in (1..=8).map(Orientation::from_exif) {
            for (flip, lim) in [(false, FIXED), (true, FIXED), (false, FREE), (true, small)] {
                let mut s = with_spot(spot(SpotMode::Generate, 0.3, 0.4, if lim.max_side == 256 { 0.12 } else { 0.03 }));
                (s.orientation, s.crop.flip_h, s.crop.flip_v) = (orientation, flip, false);
                let p = plan(&s.spots[0], &s, None, 600, 400, lim).unwrap();
                padded += usize::from(p.tile.pad != [0; 4]);
                let stroke = s.spots[0].stroke_key();
                let scrub = Scrub::new(600, 400, &s, None, None, true).unwrap();
                let up = area_upload(&src, &p, &scrub, stroke).unwrap();
                let turned = if orientation.swaps_axes() { (p.tile.send.1, p.tile.send.0) } else { p.tile.send };
                assert_eq!(up.size, turned);
                if lim.sizes.is_empty() {
                    assert!(up.size.0.is_multiple_of(16) && up.size.1.is_multiple_of(16), "{:?}", up.size);
                }
                let echo = lcc_genfill::cloud::Image { width: up.size.0, height: up.size.1, rgb: up.rgb.clone() };
                let back = receive(&echo, up.neutral, &p.tile, scrub.turn()).unwrap();
                let [x0, y0, x1, y1] = p.tile.crop;
                assert_eq!((back.width, back.height), (x1 - x0, y1 - y0));
                // (away from the crop's edge, which resampling mixes with the padding)
                for y in 8..back.height - 8 {
                    for x in 8..back.width - 8 {
                        let (got, want) = (back.get(x, y), src.get(x0 + x, y0 + y));
                        let close = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.012);
                        assert!(close, "{orientation:?} flip {flip} max {} at {x},{y}: {got:?} for {want:?}", lim.max_side);
                    }
                }
                // the mask, turned back, covers the dab's centre and not the canvas's corner
                let mask = scrub.turn().back(Image { width: up.size.0, height: up.size.1, data: up.mask.clone() });
                let (cw, ch) = p.tile.canvas();
                let (dx, dy, _) = p.dabs[0];
                let at = |v: f64, crop: usize, pad: usize, canvas: usize, sent: usize| {
                    ((v - crop as f64 + pad as f64) * sent as f64 / canvas as f64) as usize
                };
                let (mx, my) = (at(dx, x0, p.tile.pad[0], cw, mask.width), at(dy, y0, p.tile.pad[1], ch, mask.height));
                assert_eq!(mask.get(mx, my), 255);
                assert_eq!(mask.get(0, 0), 0);
            }
        }
        assert!(padded > 0, "a small photo sent at a fixed size is padded");
    }

    #[test]
    fn a_free_size_is_at_most_three_to_one_in_steps_of_sixteen() {
        assert_eq!(free_shape(960, 320, 2048), (960, 320));
        assert_eq!(free_shape(961, 320, 2048), (976, 336));
        assert_eq!(free_shape(959, 320, 2048), (960, 320));
        assert_eq!(free_shape(320, 961, 2048), (336, 976));
        assert_eq!(free_shape(0, 0, 2048), (16, 16));
        assert_eq!(free_shape(2048, 100, 2048), (2048, 688));
        assert_eq!(free_shape(1025, 1025, 1024), (1024, 1024));
        // a long thin stroke: the crop is widened, not sent as a strip
        let s = DevelopSettings::default();
        let wire =
            Spot { points: (0..40).map(|i| Point::new(0.1 + f64::from(i) * 0.01, 0.3)).collect(), ..spot(SpotMode::Generate, 0.0, 0.0, 0.003) };
        for lim in [FREE, FIXED] {
            let p = plan(&wire, &s, None, 6000, 4000, lim).unwrap();
            let (cw, ch) = p.tile.canvas();
            assert!(cw <= 3 * ch && p.tile.send.0 <= 3 * p.tile.send.1, "{:?} {:?}", (cw, ch), p.tile.send);
        }
    }

    #[test]
    fn fill_edges_uploads_neither_what_was_removed_nor_what_was_cropped_away() {
        // red in the sent picture: high red, low green
        let sent_red = |rgb: &[u8]| rgb.as_chunks::<3>().0.iter().filter(|p| p[0] > p[1].saturating_add(60)).count();
        for (object, spots) in [((300.0, 200.0), vec![spot(SpotMode::Fill, 0.5, 0.5, 0.04)]), ((60.0, 200.0), Vec::new())] {
            let src = with_object(object.0, object.1);
            let mut s = DevelopSettings { spots, ..Default::default() };
            s.crop.extend = true;
            // cut on the left, reaching past the photo on the right
            s.crop.geometry.rect = lcc_geom::Rect::new(0.2, 0.0, 1.2, 1.0);
            let rect = crate::expand::fill_area(&s, None, 600, 400).unwrap();
            for turned in [Orientation::Normal, Orientation::Rotate90] {
                let mut s = s.clone();
                if turned != Orientation::Normal {
                    // (the same pixels of the file, seen on their side)
                    s.orientation = turned;
                    s.spots.clear();
                    s.crop.geometry.rect = lcc_geom::Rect::new(0.0, 0.2, 1.0, 1.2);
                }
                let Some(area) = crate::expand::fill_area(&s, None, 600, 400) else { continue };
                let scrub = Scrub::new(600, 400, &s, None, None, true).unwrap();
                let up = crate::expand::edge_prepare(lcc_genfill::cloud::Provider::Bfl, &src, area, &scrub).unwrap();
                if turned == Orientation::Normal {
                    assert_eq!(area, rect);
                    assert_eq!(sent_red(&up.rgb), 0, "object at {object:?}");
                }
                assert!(up.send.0.is_multiple_of(16) && up.send.1.is_multiple_of(16), "{:?}", up.send);
                let echo = lcc_genfill::cloud::Image { width: up.send.0, height: up.send.1, rgb: up.rgb.clone() };
                crate::expand::edge_finish(&up, &echo, "bfl").unwrap();
            }
        }
    }

    #[test]
    fn every_other_spots_fill_is_in_an_upload_and_an_unreadable_one_stops_it() {
        let src = with_object(300.0, 200.0);
        let info = lcc_genfill::patch::PatchInfo { source_w: 600, source_h: 400, ..Default::default() };
        let layer = PatchLayer::new(info, Rgb32f::from_fn(600, 400, |_, _| BACKGROUND), Image::from_fn(600, 400, |_, _| 1.0f32)).unwrap();
        let mut scrub = Scrub::new(600, 400, &DevelopSettings::default(), None, None, true).unwrap();
        scrub.patches = vec![(7, Some(Arc::new(layer)))];
        let upload = |scrub: &Scrub, own: u64| {
            let mut img = src.clone();
            scrub.apply(&mut img, (0.0, 0.0), 1.0, &|_| false, Some(own)).map(|_| red(&img))
        };
        // the fill removed the object: no other area's upload has it, and its own is generated from the photo again
        assert_eq!(upload(&scrub, 8), Ok(0));
        assert_eq!(upload(&scrub, 7), Ok(red(&src)));
        scrub.patches = vec![(7, None)];
        assert!(upload(&scrub, 8).unwrap_err().contains("Nothing was sent"));
        assert_eq!(upload(&scrub, 7), Ok(red(&src)), "its own is not needed");
        scrub.crop = None;
        assert!(upload(&scrub, 8).is_ok(), "nothing leaves this computer");
    }

    #[test]
    fn a_disc_is_stamped_by_pixel_centres() {
        // radius 1 about the corner shared by four pixels: their centres are 0.71 away
        let m = stamp(&[(2.0, 2.0, 1.0)], (0.0, 0.0), 1.0, 4, 4);
        assert_eq!(m.iter().filter(|v| **v).count(), 4);
        assert!(m[5] && m[6] && m[9] && m[10]);
        assert!(stamp(&[(2.0, 2.0, 0.7)], (0.0, 0.0), 1.0, 4, 4).iter().all(|v| !v));
        // off the grid, or not a number: nothing, and no panic
        assert!(stamp(&[(-50.0, 2.0, 3.0), (f64::NAN, 0.0, 1.0), (2.0, 90.0, f64::INFINITY)], (0.0, 0.0), 1.0, 4, 4).iter().all(|v| !v));
    }

    #[test]
    fn an_outline_that_could_not_be_placed_holds_nothing() {
        assert!(rasterise(&[], (0.0, 0.0), 1.0, 3, 3).iter().all(|v| !v));
        let all = rasterise(&[(0.0, 0.0), (3.0, 0.0), (3.0, 3.0), (0.0, 3.0)], (0.0, 0.0), 1.0, 3, 3);
        assert!(all.iter().all(|v| *v), "{all:?}");
    }

    #[test]
    fn what_is_turned_comes_back() {
        let img = Image::from_fn(3, 2, |x, y| (10 * y + x) as u8);
        for orientation in (1..=8).map(Orientation::from_exif) {
            for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                let t = Turn { orientation, flip_h, flip_v };
                let back = t.back(t.turn(img.clone()));
                assert_eq!((back.width, back.height, &back.data), (img.width, img.height, &img.data), "{t:?}");
            }
        }
    }
}
