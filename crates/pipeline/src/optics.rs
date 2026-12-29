//! Lens corrections (Optics) and the geometric warp.
//!
//! [`Warp`] is the complete inverse map from the *transformed* image (what the user sees before the crop:
//! after lens correction and perspective) back to the source pixels, evaluated once per output pixel inside the
//! single geometry resample:
//!
//! transformed px → (inverse perspective) → lens-corrected px → (manual distortion, embedded DNG warp,
//! per-channel lateral CA scale) → source px
//!
//! plus a radial vignetting gain evaluated at the source position (an embedded `FixVignetteRadial` too, whatever its
//! place in the file's opcode list: `lcc_raw::opcodes::apply_list3` follows the list order, so a list that warps first
//! differs from this render; `engine/src/tests_lens_parity.rs` pins both). Every parameter is relative (normalized radii,
//! dimensionless scales), so a 400 px preview and a full-size export are warped identically.
//!
//! Also here: automatic lateral chromatic aberration estimation ([`estimate_lateral_ca`]) and [`defringe`].
//! Profile corrections use lens data embedded in the files (DNG `WarpRectilinear` / `WarpRectilinear2` /
//! `FixVignetteRadial`, and the raw readers' equivalent of a camera's own correction, e.g. Panasonic / Leica RW2
//! distortion), or a lens database profile in the same form (`lcc_lensdb`).

use std::sync::Mutex;

use lcc_color::perceptual::{oklab_from_2020, oklab_to_2020};
use lcc_develop::{DevelopSettings, EmbeddedLens, EmbeddedVignette, EmbeddedWarp, EmbeddedWarpStage};
use lcc_geom::{Affine, Homography, Interval, Orientation, Point, Real};
use lcc_raster::{Coverage, Plane, Rgb32f};

use crate::for_rows;

/// Manual "Distortion" ±100 → radial coefficient (r normalized to the half diagonal).
const DISTORTION_K: f64 = 0.2;
/// Manual vignetting ±100 → stops of gain at the corners.
const VIGNETTE_STOPS: f64 = 1.5;
/// Manual CA ±100 → radial scale difference of a colour plane.
const CA_SCALE: f64 = 0.003;

/// The inverse map transformed → source, in pixels of the (user-)oriented source image `w × h`.
#[derive(Clone, Debug, PartialEq)]
pub struct Warp {
    pub w: f64,
    pub h: f64,
    /// Forward perspective (lens-corrected → transformed), in centred coordinates `(p − centre) / (long edge / 2)`.
    pub persp: Homography,
    /// Its inverse (transformed → lens-corrected).
    pub persp_inv: Homography,
    /// Manual radial distortion: source radius = r·(1 + k1·r²), r relative to the half diagonal.
    pub k1: f64,
    /// Manual vignetting: gain = 2^(amount·r^power) stops at source radius r (half-diagonal units).
    pub vig_stops: f64,
    pub vig_power: f64,
    /// Lateral CA: per-channel radial scale about the image centre (R, G, B).
    pub ca: [f64; 3],
    /// Embedded DNG lens corrections (already in this oriented frame) and their strengths (1 = as recorded).
    pub lens: Option<EmbeddedLens>,
    pub lens_dist: f64,
    pub lens_vig: f64,
    /// A flat-field map's gain over this frame ([`crate::vignetting_calibration`]): applied whatever the lens profile says, and
    /// in place of the profile's vignetting while there is one ([`crate::geometry::Frame::add_vignetting_calibration`]).
    pub field: Option<std::sync::Arc<crate::vignetting_calibration::FieldGain>>,
}

impl Warp {
    pub fn identity(w: f64, h: f64) -> Warp {
        Warp {
            w,
            h,
            persp: Homography::IDENTITY,
            persp_inv: Homography::IDENTITY,
            k1: 0.0,
            vig_stops: 0.0,
            vig_power: 4.0,
            ca: [0.0; 3],
            lens: None,
            lens_dist: 0.0,
            lens_vig: 0.0,
            field: None,
        }
    }

    /// The lens part of the warp from the settings (optics section) and optional embedded lens data.
    pub fn from_settings(w: f64, h: f64, s: &DevelopSettings, lens: Option<&EmbeddedLens>) -> Warp {
        let mut wp = Warp::identity(w, h);
        if !s.section_enabled("optics") {
            return wp;
        }
        let o = &s.optics;
        wp.k1 = -DISTORTION_K * o.distortion / 100.0;
        wp.vig_stops = VIGNETTE_STOPS * o.vignetting / 100.0;
        wp.vig_power = 1.0 + 6.0 * (o.vignetting_midpoint / 100.0).clamp(0.0, 1.0);
        wp.ca = [CA_SCALE * o.ca_red / 100.0, 0.0, CA_SCALE * o.ca_blue / 100.0];
        if o.lens_profile
            && let Some(l) = lens
        {
            wp.lens = Some(*l);
            wp.lens_dist = (o.profile_distortion / 100.0).clamp(0.0, 2.0);
            wp.lens_vig = (o.profile_vignetting / 100.0).clamp(0.0, 2.0);
        }
        wp
    }

    fn half_long(&self) -> f64 {
        self.w.max(self.h) / 2.0
    }

    fn centre(&self) -> Point {
        Point::new(self.w / 2.0, self.h / 2.0)
    }

    // The embedded lens's parts that are in effect. A part acts only when its strength is not 0 AND the lens
    // carries it; every predicate below and the map itself ask these, so a new lens part is added in one place.

    /// The embedded `WarpRectilinear` distortion, when the profile's distortion strength is not 0.
    fn lens_warp(&self) -> Option<EmbeddedWarp> {
        if self.lens_dist != 0.0 { self.lens.and_then(|l| l.warp) } else { None }
    }

    /// The embedded `WarpRectilinear2` chain, when the profile's distortion strength is not 0.
    fn lens_stages(&self) -> Option<EmbeddedLens> {
        if self.lens_dist != 0.0 { self.lens.filter(|l| l.has_stages()) } else { None }
    }

    /// The embedded `FixVignetteRadial`, when the profile's vignetting strength is not 0.
    fn lens_vignette(&self) -> Option<EmbeddedVignette> {
        if self.lens_vig != 0.0 { self.lens.and_then(|l| l.vignette) } else { None }
    }

    /// Whether pixels move at all.
    pub fn moves_pixels(&self) -> bool {
        self.persp != Homography::IDENTITY
            || self.k1 != 0.0
            || self.ca.iter().any(|c| *c != 0.0)
            || self.lens_warp().is_some()
            || self.lens_stages().is_some()
    }

    /// Whether the embedded lens warp is a `WarpRectilinear2` chain, whose degree-14 polynomials are ill-conditioned
    /// in `f32` (terms of 1e5 cancelling to 1): a renderer that works in `f32` must sample on the CPU.
    pub fn needs_f64(&self) -> bool {
        self.lens_stages().is_some()
    }

    /// Whether the colour planes are sampled at different positions.
    pub fn per_channel(&self) -> bool {
        self.ca[0] != self.ca[1]
            || self.ca[1] != self.ca[2]
            || self.lens_warp().is_some_and(|w| w.planes[0] != w.planes[1] || w.planes[1] != w.planes[2])
            || self.lens_stages().is_some_and(|l| l.stages.iter().flatten().any(|s| s.planes[0] != s.planes[1] || s.planes[1] != s.planes[2]))
    }

    pub fn has_gain(&self) -> bool {
        self.vig_stops != 0.0 || self.lens_vignette().is_some() || self.field_amount() != 0.0
    }

    /// The flat-field map's amount (0 without one).
    pub fn field_amount(&self) -> f32 {
        self.field.as_ref().map_or(0.0, |f| f.amount)
    }

    pub fn is_identity(&self) -> bool {
        !self.moves_pixels() && !self.has_gain()
    }

    /// Transformed px → lens-corrected px (inverse perspective).
    pub fn to_corrected(&self, p: Point) -> Point {
        let (x, y) = self.to_corrected_real(p.x, p.y);
        Point::new(x, y)
    }

    /// [`Warp::to_corrected`] for any [`Real`].
    fn to_corrected_real<T: Real>(&self, x: T, y: T) -> (T, T) {
        if self.persp == Homography::IDENTITY {
            return (x, y);
        }
        let (c, l) = (self.centre(), self.half_long());
        let (qx, qy) = self.persp_inv.apply_real((x - c.x) / l, (y - c.y) / l);
        (qx * l + c.x, qy * l + c.y)
    }

    /// Lens-corrected px → transformed px (forward perspective).
    pub fn from_corrected(&self, p: Point) -> Point {
        if self.persp == Homography::IDENTITY {
            return p;
        }
        let (c, l) = (self.centre(), self.half_long());
        let q = self.persp.apply(Point::new((p.x - c.x) / l, (p.y - c.y) / l));
        Point::new(c.x + q.x * l, c.y + q.y * l)
    }

    /// Lens-corrected px → source px for colour plane `ch` (0 = R, 1 = G, 2 = B).
    pub fn corrected_to_source(&self, p: Point, ch: usize) -> Point {
        let (x, y) = self.corrected_to_source_real(p.x, p.y, ch);
        Point::new(x, y)
    }

    /// [`Warp::corrected_to_source`] for any [`Real`].
    fn corrected_to_source_real<T: Real>(&self, x: T, y: T, ch: usize) -> (T, T) {
        let c = self.centre();
        let hd = (self.w.hypot(self.h) / 2.0).max(1e-9);
        let (mut qx, mut qy) = (x, y);
        if self.k1 != 0.0 {
            let (dx, dy) = (qx - c.x, qy - c.y);
            let r2 = (dx * dx + dy * dy) / (hd * hd);
            let f = r2 * self.k1 + 1.0;
            (qx, qy) = (dx * f + c.x, dy * f + c.y);
        }
        if let Some(wp) = self.lens_warp() {
            let (sx, sy) = embedded_warp_real(&wp, qx, qy, ch, self.w, self.h);
            (qx, qy) = (qx + (sx - qx) * self.lens_dist, qy + (sy - qy) * self.lens_dist);
        }
        if let Some(l) = self.lens_stages() {
            // each opcode warps the image the one before it made, so the last one maps the output position first
            let (mut sx, mut sy) = (qx, qy);
            for st in l.stages.iter().rev().flatten() {
                (sx, sy) = embedded_stage_real(st, sx, sy, ch, self.w, self.h);
            }
            (qx, qy) = (qx + (sx - qx) * self.lens_dist, qy + (sy - qy) * self.lens_dist);
        }
        let k = self.ca[ch];
        if k != 0.0 {
            (qx, qy) = ((qx - c.x) * (1.0 + k) + c.x, (qy - c.y) * (1.0 + k) + c.y);
        }
        (qx, qy)
    }

    /// Transformed px → source px for plane `ch`.
    pub fn to_source(&self, p: Point, ch: usize) -> Point {
        self.corrected_to_source(self.to_corrected(p), ch)
    }

    /// Source px → transformed px (green plane): the inverse of [`Warp::to_source`], by Newton's
    /// method on it (the warps are smooth and close to the identity, so a few steps reach a
    /// hundredth of a pixel). `None` when it doesn't converge (a point far outside a strong warp).
    pub fn from_source(&self, s: Point) -> Option<Point> {
        if !(s.x.is_finite() && s.y.is_finite()) {
            return None;
        }
        let f = |p: Point| self.to_source(p, 1);
        // start from where the perspective alone puts it (the lens part moves pixels little)
        let mut t = self.from_corrected(s);
        let h = 1e-3 * self.w.max(self.h).max(1.0);
        for _ in 0..24 {
            let v = f(t);
            let (ex, ey) = (v.x - s.x, v.y - s.y);
            if !(ex.is_finite() && ey.is_finite()) {
                return None;
            }
            if ex.abs() < 1e-4 && ey.abs() < 1e-4 {
                return Some(t);
            }
            let (dx, dy) = (f(Point::new(t.x + h, t.y)), f(Point::new(t.x, t.y + h)));
            let (a, c) = ((dx.x - v.x) / h, (dx.y - v.y) / h);
            let (b, d) = ((dy.x - v.x) / h, (dy.y - v.y) / h);
            let det = a * d - b * c;
            if !det.is_finite() || det.abs() < 1e-12 {
                return None;
            }
            t = Point::new(t.x - (d * ex - b * ey) / det, t.y - (a * ey - c * ex) / det);
        }
        let v = f(t);
        ((v.x - s.x).abs() < 1e-2 && (v.y - s.y).abs() < 1e-2).then_some(t)
    }

    /// Vignetting compensation gain at source position `src` (px).
    pub fn gain(&self, src: Point) -> f32 {
        let mut g = 1.0;
        if self.vig_stops != 0.0 {
            let hd = (self.w.hypot(self.h) / 2.0).max(1e-9);
            let r = (src.dist(self.centre()) / hd).min(1.5);
            g *= (self.vig_stops * r.powf(self.vig_power)).exp2();
        }
        if let Some(v) = self.lens_vignette() {
            g *= 1.0 + (embedded_vignette_gain(&v, src, self.w, self.h) - 1.0) * self.lens_vig;
        }
        if let Some(f) = self.field.as_deref()
            && f.amount != 0.0
        {
            g *= f.gain(src, self.w, self.h);
        }
        g as f32
    }

    /// Whether a source position lies on the image (within [`edges`](Self::edges)).
    fn inside(&self, s: Point) -> bool {
        let (lo, hx, hy) = self.edges();
        s.x >= lo && s.y >= lo && s.x <= hx && s.y <= hy
    }

    /// The source area that frames output pixels, `lo..=hx × lo..=hy`: the image with a half-pixel margin.
    fn edges(&self) -> (f64, f64, f64) {
        (-0.5, self.w + 0.5, self.h + 0.5)
    }

    /// The framing chain of output position `(x, y)` (`o2t`: output px → transformed px): its lens-corrected
    /// position and its green-plane source position.
    fn framing<T: Real>(&self, o2t: &Affine, x: T, y: T) -> ((T, T), (T, T)) {
        let (tx, ty) = o2t.apply_real(x, y);
        let (cx, cy) = self.to_corrected_real(tx, ty);
        ((cx, cy), self.corrected_to_source_real(cx, cy, 1))
    }

    /// The reference framing of output pixel `(x, y)`: its lens-corrected and green-plane source positions if
    /// the latter is [`inside`](Self::inside) the image, else `None` (the pixel is blank canvas).
    pub fn frame(&self, o2t: &Affine, x: usize, y: usize) -> Option<(Point, Point)> {
        let ((cx, cy), (gx, gy)) = self.framing(o2t, x as f64 + 0.5, y as f64 + 0.5);
        let g = Point::new(gx, gy);
        self.inside(g).then(|| (Point::new(cx, cy), g))
    }

    /// [`frame`](Self::frame) without the test for the image: where output pixel `(x, y)` falls on or past the
    /// source (a fill of the canvas past the photo's edge is placed there). `None` only when it is not finite.
    pub fn frame_past_edge(&self, o2t: &Affine, x: usize, y: usize) -> Option<(Point, Point)> {
        let ((cx, cy), (gx, gy)) = self.framing(o2t, x as f64 + 0.5, y as f64 + 0.5);
        [cx, cy, gx, gy].iter().all(|v| v.is_finite()).then(|| (Point::new(cx, cy), Point::new(gx, gy)))
    }

    /// Whether output pixel `(x, y)` shows the image ([`frame`](Self::frame) is `Some`).
    pub fn covers(&self, o2t: &Affine, x: usize, y: usize) -> bool {
        self.frame(o2t, x, y).is_some()
    }

    /// [`covers`](Self::covers) for every pixel of the output block `x0..x1 × y0..y1` at once, when that is
    /// certain: `Some(true)` if all are covered, `Some(false)` if none is, `None` if the block may straddle the
    /// image edge (or can't be bounded) and each pixel must be decided alone.
    ///
    /// Why the answer equals the per-pixel decision: the block's pixel centres `x + 0.5` are exact `f64` values in
    /// `[x0 + 0.5, x1 − 0.5]` (likewise y). [`framing`](Self::framing) evaluated with [`Interval`]s runs the very
    /// same operations as its `f64` evaluation in [`frame`](Self::frame), each rounded outward, so its result
    /// bounds the `f64` source position of every pixel of the block — the rounded values, not only the exact
    /// ones (see [`Interval`]). Divisions by a range that may contain zero, the homography's denominator clamp
    /// and overflow make the bounds undecided (NaN), and NaN fails every test below. So when the bounds lie
    /// within [`edges`](Self::edges) every pixel's position does, and when they lie beyond one edge every
    /// pixel's position does: the same `f64` comparisons [`inside`](Self::inside) makes, no margin needed.
    pub fn block_coverage(&self, o2t: &Affine, x0: usize, x1: usize, y0: usize, y1: usize) -> Option<bool> {
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let px = Interval::new(x0 as f64 + 0.5, (x1 - 1) as f64 + 0.5);
        let py = Interval::new(y0 as f64 + 0.5, (y1 - 1) as f64 + 0.5);
        let (_, (sx, sy)) = self.framing(o2t, px, py);
        let (lo, hx, hy) = self.edges();
        if sx.lo() >= lo && sy.lo() >= lo && sx.hi() <= hx && sy.hi() <= hy {
            Some(true)
        } else if sx.hi() < lo || sy.hi() < lo || sx.lo() > hx || sy.lo() > hy {
            Some(false)
        } else {
            None
        }
    }

    /// [`covers`](Self::covers) for every pixel of a `w × h` output. Blocks of 32 × [`COVER_ROWS`] pixels whose
    /// interval bounds place them clearly inside or outside the image are filled at once
    /// ([`block_coverage`](Self::block_coverage)); only blocks near the image edge evaluate each pixel. Same
    /// bits as evaluating every pixel.
    pub fn coverage(&self, o2t: &Affine, w: usize, h: usize) -> Coverage {
        let words = Coverage::row_words(w);
        let mut mask = vec![0u32; words * h];
        if words > 0 {
            lcc_raster::par_rows(&mut mask, words * COVER_ROWS, |band, rows| {
                let y0 = band * COVER_ROWS;
                let y1 = y0 + rows.len() / words;
                for word in 0..words {
                    let (x0, x1) = (word * 32, (word * 32 + 32).min(w));
                    let full = if x1 - x0 == 32 { u32::MAX } else { (1u32 << (x1 - x0)) - 1 };
                    let block = self.block_coverage(o2t, x0, x1, y0, y1);
                    for (y, row) in (y0..y1).zip(rows.chunks_exact_mut(words)) {
                        let Some(bits) = row.get_mut(word) else { continue };
                        *bits = match block {
                            Some(true) => full,
                            Some(false) => 0,
                            None => (x0..x1).filter(|&x| self.covers(o2t, x, y)).fold(0, |b, x| b | 1 << (x - x0)),
                        };
                    }
                }
            });
        }
        // the length is `row_words(w) × h` by construction
        Coverage::from_words(w, h, mask).unwrap_or_else(|| Coverage::full(w, h))
    }
}

/// Output rows per block of [`Warp::coverage`]; a block is one mask word (32 px) wide. 16 rows measured
/// ~20 % faster than 8 at 6000 × 4000 (fewer interval evaluations, few more edge pixels).
const COVER_ROWS: usize = 16;

/// DNG `WarpRectilinear` source position for corrected position `p` (px) and plane `ch`.
pub fn embedded_warp(wp: &EmbeddedWarp, p: Point, ch: usize, w: f64, h: f64) -> Point {
    let (x, y) = embedded_warp_real(wp, p.x, p.y, ch, w, h);
    Point::new(x, y)
}

/// [`embedded_warp`] for any [`Real`]: the frame (centre, radius) of the lens in the image's edge units around
/// `lcc_raw`'s one definition of the model ([`lcc_raw::opcodes::rectilinear_offsets`]).
fn embedded_warp_real<T: Real>(wp: &EmbeddedWarp, x: T, y: T, ch: usize, w: f64, h: f64) -> (T, T) {
    let (cx, cy) = (wp.center.x * w, wp.center.y * h);
    let m = (wp.radius * w.max(h)).max(1e-9);
    let (sx, sy) = lcc_raw::opcodes::rectilinear_offsets(&wp.planes[ch.min(2)], (x - cx) / m, (y - cy) / m);
    (sx * m + cx, sy * m + cy)
}

/// DNG `WarpRectilinear2` source position for corrected position `p` (px) and plane `ch`.
pub fn embedded_stage(st: &EmbeddedWarpStage, p: Point, ch: usize, w: f64, h: f64) -> Point {
    let (x, y) = embedded_stage_real(st, p.x, p.y, ch, w, h);
    Point::new(x, y)
}

/// [`embedded_stage`] for any [`Real`]: the frame (centre, radius) of the stage in the image's edge units around
/// `lcc_raw`'s one definition of the model ([`lcc_raw::opcodes::rectilinear2_offsets`], DNG specification 1.6.0.0,
/// "WarpRectilinear2"), so a degenerate set (a factor that is not finite, NaN valid radii) leaves a pixel alone here
/// exactly as it does in the raw appliers.
fn embedded_stage_real<T: Real>(st: &EmbeddedWarpStage, x: T, y: T, ch: usize, w: f64, h: f64) -> (T, T) {
    let (cx, cy) = (st.center.x * w, st.center.y * h);
    let m = (st.radius * w.max(h)).max(1e-9);
    let (sx, sy) = lcc_raw::opcodes::rectilinear2_offsets(&st.planes[ch.min(2)], st.reciprocal, (x - cx) / m, (y - cy) / m);
    (sx * m + cx, sy * m + cy)
}

/// DNG `FixVignetteRadial` gain at source position `p` (px).
pub fn embedded_vignette_gain(v: &EmbeddedVignette, p: Point, w: f64, h: f64) -> f64 {
    let (cx, cy) = (v.center.x * w, v.center.y * h);
    let m = (v.radius * w.max(h)).max(1e-9);
    let r2 = ((p.x - cx).powi(2) + (p.y - cy).powi(2)) / (m * m);
    lcc_raw::opcodes::vignette_gain(&v.k, r2)
}

/// Re-express embedded lens data (relative to a `w × h` image) for the image after orientation `o`.
pub fn reorient_lens(lens: &EmbeddedLens, o: Orientation, w: f64, h: f64) -> EmbeddedLens {
    if o == Orientation::Normal {
        return *lens;
    }
    let (ow, oh) = if o.swaps_axes() { (h, w) } else { (w, h) };
    let long_ratio = w.max(h) / ow.max(oh); // 1 (rotations keep the long edge)
    let map_pt = |c: Point| {
        let (x, y) = o.map(c.x * w, c.y * h, w, h);
        Point::new(x / ow, y / oh)
    };
    let warp = lens.warp.map(|wp| {
        let c = Point::new(wp.center.x * w, wp.center.y * h);
        let c2 = o.map(c.x, c.y, w, h);
        let planes = wp.planes.map(|[a, b, cc, d, kt0, kt1]| {
            // tangential coefficients form the vector (kt1, kt0), which rotates/reflects with the image
            let e = o.map(c.x + kt1, c.y + kt0, w, h);
            [a, b, cc, d, e.1 - c2.1, e.0 - c2.0]
        });
        EmbeddedWarp { planes, center: map_pt(wp.center), radius: wp.radius * long_ratio }
    });
    let vignette = lens.vignette.map(|v| EmbeddedVignette { k: v.k, center: map_pt(v.center), radius: v.radius * long_ratio });
    let stages = lens.stages.map(|st| {
        st.map(|st| {
            let c = Point::new(st.center.x * w, st.center.y * h);
            let c2 = o.map(c.x, c.y, w, h);
            let planes = st.planes.map(|mut k| {
                // same rotation of the tangential vector as for `WarpRectilinear`
                let e = o.map(c.x + k[16], c.y + k[15], w, h);
                (k[15], k[16]) = (e.1 - c2.1, e.0 - c2.0);
                k
            });
            EmbeddedWarpStage { planes, center: map_pt(st.center), radius: st.radius * long_ratio, reciprocal: st.reciprocal }
        })
    });
    EmbeddedLens { warp, vignette, stages, on_by_default: lens.on_by_default }
}

/// Re-express lens data computed for a `from` frame (`[w, h]` px) for a `to` frame (`[w, h]` px) of the same pixels
/// whose top-left corner sits at `origin` px in `from` (a smaller image area of the same sensor: `from` the camera's
/// normal frame, `to` a 5:4 or DX crop of it). Every sensor position gets exactly the correction it had: the centres
/// move with the frame, each radius becomes `to`'s standard one (half its diagonal, as a correction computed for it
/// would have) and the coefficients are rescaled for it, `s` = new radius / old radius:
///
/// - `WarpRectilinear` (`r_src = r · Σ kᵢ r²ⁱ` + tangential terms): `kᵢ · s²ⁱ`, tangential `kt · s`;
/// - `WarpRectilinear2` (`f(r) = Σ krₚ rᵖ` on `r` clamped to the valid radii): `krₚ · sᵖ`, tangential `kt · s`, valid
///   radii `/ s`;
/// - `FixVignetteRadial` (`1 + Σ kᵢ r^(2i+2)`): `kᵢ · s^(2i+2)`.
///
/// Exact (no refit): `f'(r') = f(s · r')` term by term.
pub fn reframe_lens(lens: &EmbeddedLens, from: [f64; 2], to: [f64; 2], origin: [f64; 2]) -> EmbeddedLens {
    let ([fw, fh], [tw, th]) = (from, to);
    let to_radius = tw.hypot(th) / 2.0 / tw.max(th).max(1e-9);
    // a centre (relative to `from`) relative to `to`, and the scale from a radius (relative to `from`) to `to`'s
    let centre = |c: Point| Point::new((c.x * fw - origin[0]) / tw.max(1e-9), (c.y * fh - origin[1]) / th.max(1e-9));
    let scale = |radius: f64| (to_radius * tw.max(th)) / (radius * fw.max(fh)).max(1e-9);
    // the rescales are `lcc_raw`'s, the same ones `Opcode::cropped` writes a merged DNG's lens with
    let warp = lens.warp.map(|wp| {
        let s = scale(wp.radius);
        let planes = wp.planes.map(|mut k| {
            lcc_raw::opcodes::rescale_rectilinear(&mut k, s);
            k
        });
        EmbeddedWarp { planes, center: centre(wp.center), radius: to_radius }
    });
    let vignette = lens.vignette.map(|v| {
        let s = scale(v.radius);
        let mut k = v.k;
        lcc_raw::opcodes::rescale_vignette(&mut k, s);
        EmbeddedVignette { k, center: centre(v.center), radius: to_radius }
    });
    let stages = lens.stages.map(|st| {
        st.map(|st| {
            let s = scale(st.radius);
            let planes = st.planes.map(|mut k| {
                lcc_raw::opcodes::rescale_rectilinear2(&mut k, s);
                k
            });
            EmbeddedWarpStage { planes, center: centre(st.center), radius: to_radius, reciprocal: st.reciprocal }
        })
    });
    EmbeddedLens { warp, vignette, stages, on_by_default: lens.on_by_default }
}

// ------------------------------------------------------------------------------------------ lateral CA

/// Estimate lateral chromatic aberration: the radial magnification of the red and blue planes relative to green
/// (`[α_R, α_B]`, dimensionless; red edges sit at `r·(1 + α_R)`). Strong, radially oriented green edges are
/// located in each plane with sub-pixel 1-D matching of normalized edge profiles; a weighted, outlier-trimmed
/// least-squares fit of displacement = α·r gives the scale. Results are cached per image.
pub fn estimate_lateral_ca(img: &Rgb32f) -> [f64; 2] {
    static CACHE: Mutex<Vec<(u64, [f64; 2])>> = Mutex::new(Vec::new());
    let key = fingerprint(img);
    if let Ok(c) = CACHE.lock()
        && let Some((_, v)) = c.iter().find(|(k, _)| *k == key)
    {
        return *v;
    }
    let v = estimate_lateral_ca_uncached(img);
    if let Ok(mut c) = CACHE.lock() {
        c.push((key, v));
        if c.len() > 16 {
            c.remove(0);
        }
    }
    v
}

/// Cheap content fingerprint of an image (dimensions + 512 sampled pixels), for analysis caches.
pub(crate) fn fingerprint(img: &Rgb32f) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ ((img.width as u64) << 32 | img.height as u64);
    let n = img.data.len();
    for i in 0..512usize {
        // (an empty image has no pixels to sample: its dimensions are the fingerprint)
        let Some(p) = img.data.get((i.wrapping_mul(2_654_435_761) ^ i) % n.max(1)) else { break };
        for c in *p {
            h ^= c.to_bits() as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Long edge (px) the lateral CA is estimated at. A bigger picture is shrunk to it first (box filter), so the
/// estimate is the same whatever the size the render holds: the displacement the estimator can measure is bounded
/// in pixels ([`CA_MAX_SHIFT`]), and the shift a given CA makes grows with the picture (`α · r`), so on the full-size
/// frame a corner fringe of 3 px or more was beyond it and read as none, while the 2560 px preview of the same photo
/// measured it: a preview that corrected what the export left. A picture smaller than this is analysed as it is.
pub const CA_ANALYSIS_LONG: usize = 1024;
/// The smallest side (px) the estimator works on; a smaller picture has no estimate. (It also keeps the borders below
/// off each other: the scan runs from [`CA_BORDER`] px in.)
const CA_MIN_SIDE: usize = 32;
/// Margin (px, at the analysis size) the edge scan stays off the frame by.
const CA_BORDER: usize = 6;
/// Profile half length (px), samples per px of the displacement search, and the largest displacement (px) it accepts.
const CA_HALF: i32 = 4;
const CA_SUB: i32 = 20;
const CA_MAX_SHIFT: i32 = 3;
/// A match is accepted when the normalized sum of squared differences of the two profiles is below this share of
/// its sample count (`2n (1 − corr)`: a correlation of 0.85).
const CA_MATCH_SSD: f32 = 0.3;
/// The fewest accepted observations a fit is made from.
const CA_MIN_OBSERVATIONS: usize = 12;

fn estimate_lateral_ca_uncached(img: &Rgb32f) -> [f64; 2] {
    if img.width.max(img.height) > CA_ANALYSIS_LONG {
        return estimate_lateral_ca_at(&lcc_raster::resample::fit(img, CA_ANALYSIS_LONG, CA_ANALYSIS_LONG, lcc_raster::resample::Filter::Box));
    }
    estimate_lateral_ca_at(img)
}

/// Zero-mean, unit-variance copy of a profile in place; `false` (profile left as it was) when it has no contrast.
fn znorm(v: &mut [f32]) -> bool {
    let n = v.len() as f32;
    let m = v.iter().sum::<f32>() / n;
    let sd = (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / n).sqrt();
    if sd.is_nan() || sd < 1e-5 {
        return false;
    }
    v.iter_mut().for_each(|x| *x = (*x - m) / sd);
    true
}

/// How far (px, along the profile) a plane's edge profile `fine` sits from the green one `reference`.
///
/// `reference` is the green profile at `2 · CA_HALF + 1` integer positions about the edge point, normalized
/// ([`znorm`]); `fine` the other plane's samples every `1 / CA_SUB` px over `±(CA_HALF + CA_MAX_SHIFT)` px about it.
/// The displacement `d / CA_SUB` whose window of `fine` best matches `reference`, when the match is good
/// ([`CA_MATCH_SSD`]) and the displacement is inside the search (a best match on its edge, [`CA_MAX_SHIFT`] px, may
/// be a better one outside it: rejected, not clipped).
fn best_displacement(reference: &[f32], fine: &[f32]) -> Option<f64> {
    let reach = CA_HALF + CA_MAX_SHIFT;
    if reference.len() != (2 * CA_HALF + 1) as usize || fine.len() != (2 * reach * CA_SUB + 1) as usize {
        return None;
    }
    let mut best = (f32::MAX, 0i32);
    for d in -CA_MAX_SHIFT * CA_SUB..=CA_MAX_SHIFT * CA_SUB {
        let mut prof: Vec<f32> = (-CA_HALF..=CA_HALF).filter_map(|t| fine.get(((t + reach) * CA_SUB + d) as usize).copied()).collect();
        if prof.len() != reference.len() || !znorm(&mut prof) {
            continue;
        }
        let ssd: f32 = prof.iter().zip(reference).map(|(a, b)| (a - b) * (a - b)).sum();
        if ssd < best.0 {
            best = (ssd, d);
        }
    }
    let n = (2 * CA_HALF + 1) as f32;
    (best.0 < CA_MATCH_SSD * n && best.1.abs() < CA_MAX_SHIFT * CA_SUB).then_some(best.1 as f64 / CA_SUB as f64)
}

/// The radial scale `α` of displacement = α · r from observations `(r, displacement, weight)`: a weighted least
/// squares through the origin, refit twice without the residuals beyond 2.5 median deviations. `0` (no correction)
/// from fewer than [`CA_MIN_OBSERVATIONS`] observations, and when the trimming would leave under 8.
fn fit_scale(o: &[(f64, f64, f64)]) -> f64 {
    if o.len() < CA_MIN_OBSERVATIONS {
        return 0.0;
    }
    let solve = |o: &[&(f64, f64, f64)]| {
        let (num, den) = o.iter().fold((0.0, 0.0), |(n, d), (r, dd, wt)| (n + wt * dd * r, d + wt * r * r));
        if den > 0.0 { num / den } else { 0.0 }
    };
    let all: Vec<&(f64, f64, f64)> = o.iter().collect();
    let mut a = solve(&all);
    for _ in 0..2 {
        let mut res: Vec<f64> = o.iter().map(|(r, d, _)| (d - a * r).abs()).collect();
        res.sort_by(f64::total_cmp);
        let mad = res.get(res.len() / 2).copied().unwrap_or(0.0).max(0.05);
        let keep: Vec<&(f64, f64, f64)> = o.iter().filter(|(r, d, _)| (d - a * r).abs() <= 2.5 * mad).collect();
        if keep.len() < 8 {
            break;
        }
        a = solve(&keep);
    }
    a
}

/// [`estimate_lateral_ca`] on `img` as it is (at most [`CA_ANALYSIS_LONG`] on its long edge, for the numbers in px).
fn estimate_lateral_ca_at(img: &Rgb32f) -> [f64; 2] {
    let (w, h) = (img.width, img.height);
    // (a smaller picture has no estimate; the scan below needs a border's worth of rows and columns either side)
    if w < CA_MIN_SIDE || h < CA_MIN_SIDE {
        return [0.0; 2];
    }
    let plane = |c: usize| -> Plane { img.map(|p| p[c]) };
    let planes = [plane(0), plane(1), plane(2)];
    let g = &planes[1];
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let hd = (w as f64).hypot(h as f64) / 2.0;
    // candidate edge points, best per grid cell (spread over the frame)
    const CELLS: usize = 24;
    const PER_CELL: usize = 12;
    let mut cells: Vec<Vec<(f32, usize, usize)>> = vec![Vec::new(); CELLS * CELLS];
    let at = |x: usize, y: usize| g.data.get(y * w + x).copied().unwrap_or(0.0);
    for y in (CA_BORDER..h - CA_BORDER).step_by(2) {
        for x in (CA_BORDER..w - CA_BORDER).step_by(2) {
            let gx = at(x + 1, y) - at(x - 1, y);
            let gy = at(x, y + 1) - at(x, y - 1);
            let mag = gx.hypot(gy);
            let mean = (at(x + 1, y) + at(x - 1, y) + at(x, y + 1) + at(x, y - 1)) * 0.25 + 0.02;
            let rel = mag / mean;
            if rel < 0.2 {
                continue;
            }
            // (the pixel's centre, in the same coordinates as the frame's centre)
            let (vx, vy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
            let rr = vx.hypot(vy);
            if rr < 0.2 * hd {
                continue;
            }
            let cos = ((gx as f64 * vx + gy as f64 * vy) / (mag as f64 * rr)).abs();
            if cos < 0.85 {
                continue;
            }
            let cell = (y * CELLS / h) * CELLS + x * CELLS / w;
            let v = &mut cells[cell];
            if v.len() < PER_CELL {
                v.push((rel, x, y));
            } else if let Some(min) = v.iter_mut().min_by(|a, b| a.0.total_cmp(&b.0))
                && min.0 < rel
            {
                *min = (rel, x, y);
            }
        }
    }
    let pts: Vec<(f32, usize, usize)> = cells.into_iter().flatten().collect();
    // sub-pixel displacement of R and B against G along the radial direction
    let mut obs: [Vec<(f64, f64, f64)>; 2] = [Vec::new(), Vec::new()];
    for &(wt, x, y) in &pts {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let (vx, vy) = (px - cx, py - cy);
        let rr = vx.hypot(vy);
        let (ux, uy) = (vx / rr, vy / rr);
        let mut gp: Vec<f32> = (-CA_HALF..=CA_HALF).map(|t| crate::geometry::bilinear_plane(g, px + ux * t as f64, py + uy * t as f64)).collect();
        if !znorm(&mut gp) {
            continue;
        }
        for (k, ch) in [0usize, 2].into_iter().enumerate() {
            let reach = CA_HALF + CA_MAX_SHIFT;
            let fine: Vec<f32> = (-reach * CA_SUB..=reach * CA_SUB)
                .map(|i| {
                    let t = i as f64 / CA_SUB as f64;
                    crate::geometry::bilinear_plane(&planes[ch], px + ux * t, py + uy * t)
                })
                .collect();
            if let Some(d) = best_displacement(&gp, &fine) {
                obs[k].push((rr, d, wt as f64));
            }
        }
    }
    [fit_scale(&obs[0]), fit_scale(&obs[1])]
}

// ------------------------------------------------------------------------------------------ defringe

/// OkLab hue (degrees) spanned by the purple hue slider (0..100) and the green one.
const PURPLE_HUES: (f32, f32) = (240.0, 360.0);
const GREEN_HUES: (f32, f32) = (90.0, 210.0);

/// Defringe acts where the lightness range around a pixel (OkLab L, max − min over the filter's window) rises through this
/// smoothstep: from no edge to a full one. The GPU kernel reads these numbers from the prelude
/// (`lcc_gpu`'s `constants()`), so the two cannot differ.
pub const DEFRINGE_EDGE: [f32; 2] = [0.08, 0.25];
/// ... and where the pixel's OkLab chroma rises through this one: a near-grey pixel has no fringe colour to take out.
pub const DEFRINGE_CHROMA: [f32; 2] = [0.015, 0.05];
/// The soft shoulder (degrees of OkLab hue) outside a hue range in which its weight falls from 1 to 0.
pub const DEFRINGE_HUE_FEATHER: f32 = 8.0;

use lcc_raster::smoothstep;

/// Membership of hue `h` (deg) in `[lo, hi]` (deg) with soft shoulders.
fn hue_weight(h: f32, lo: f32, hi: f32) -> f32 {
    let feather = DEFRINGE_HUE_FEATHER;
    let mid = (lo + hi) / 2.0;
    let half = (hi - lo) / 2.0;
    let mut d = (h - mid).abs() % 360.0;
    if d > 180.0 {
        d = 360.0 - d;
    }
    1.0 - smoothstep(half, half + feather, d)
}

/// Long edge (px) at which defringe widths are specified: fringes are 1–7 px wide on a ~4000 px image.
pub const DEFRINGE_REF_LONG: f64 = 4000.0;

/// Defringe's resolved parameters (the CPU stage and the GPU kernels both read these).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DefringeParams {
    /// Radius (output px) of the lightness min / max filters that find edges.
    pub radius: usize,
    /// Purple and green OkLab hue ranges (degrees, lo ≤ hi) and strengths (0..1).
    pub purple: (f32, f32),
    pub green: (f32, f32),
    pub purple_strength: f32,
    pub green_strength: f32,
}

/// Defringe's parameters for `s` at `scale` output pixels per reference pixel on a `w × h`
/// image, or `None` when it does nothing.
pub fn defringe_params(s: &DevelopSettings, scale: f64, w: usize, h: usize) -> Option<DefringeParams> {
    let o = &s.optics;
    if !s.section_enabled("optics") || (o.defringe_purple_amount <= 0.0 && o.defringe_green_amount <= 0.0) {
        return None;
    }
    // as far as the sliders go (0–20): an amount from a damaged catalog or sidecar made the
    // radius overflow
    let max_amt = o.defringe_purple_amount.max(o.defringe_green_amount).min(20.0);
    // fringe width in source px grows with the amount (1..7 px), in output px at least one (and
    // never wider than the picture)
    let radius = ((1.0 + max_amt * 0.3) * scale).round();
    let radius = if radius.is_finite() { radius.clamp(1.0, w.max(h).max(1) as f64) as usize } else { 1 };
    let range = |lo: f64, hi: f64, span: (f32, f32)| {
        let a = span.0 + (span.1 - span.0) * (lo / 100.0) as f32;
        let b = span.0 + (span.1 - span.0) * (hi / 100.0) as f32;
        (a.min(b), a.max(b))
    };
    Some(DefringeParams {
        radius,
        purple: range(o.defringe_purple_hue_lo, o.defringe_purple_hue_hi, PURPLE_HUES),
        green: range(o.defringe_green_hue_lo, o.defringe_green_hue_hi, GREEN_HUES),
        purple_strength: (o.defringe_purple_amount / 8.0).min(1.0) as f32,
        green_strength: (o.defringe_green_amount / 8.0).min(1.0) as f32,
    })
}

/// How far (output pixels) Defringe reads around a pixel it changes: the radius of the min / max filter that gives the
/// edge contrast. A windowed render holds this much more around itself to match the whole render ([`crate::plan`]); 0
/// when it does nothing. `scale`: output pixels per reference pixel, as [`defringe`] takes it.
pub fn defringe_reach(s: &DevelopSettings, scale: f64) -> f64 {
    // (the radius is only held to the picture's size, which no window or frame is asked to be larger than here)
    defringe_params(s, scale, usize::MAX, usize::MAX).map_or(0.0, |p| p.radius as f64)
}

/// Defringe: desaturate purple / green colour fringes that sit next to high-contrast edges. `scale` is output
/// pixels per reference pixel (output long edge / [`DEFRINGE_REF_LONG`]) so the fringe width is the same
/// fraction of the image at any size.
pub fn defringe(img: &mut Rgb32f, s: &DevelopSettings, scale: f64) {
    let (w, h) = (img.width, img.height);
    let Some(DefringeParams { radius, purple: pr, green: gr, purple_strength: ps, green_strength: gs }) = defringe_params(s, scale, w, h) else {
        return;
    };
    // perceptual lightness and its local range (dilated contrast)
    // (rows in parallel, as the filters and the blend are; idea from upstream #5274)
    let lab = img.map(|p| oklab_from_2020(p.map(|c| c.max(0.0))));
    let l = lab.map(|p| p[0]);
    let (lo, hi) = (lcc_raster::morph::min_filter(&l, radius), lcc_raster::morph::max_filter(&l, radius));
    for_rows(&mut img.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let edge = smoothstep(DEFRINGE_EDGE[0], DEFRINGE_EDGE[1], hi.data[i] - lo.data[i]);
            if edge <= 0.0 {
                continue;
            }
            let [ll, a, b] = lab.data[i];
            let c = a.hypot(b);
            let chroma_w = smoothstep(DEFRINGE_CHROMA[0], DEFRINGE_CHROMA[1], c);
            if chroma_w <= 0.0 {
                continue;
            }
            let hue = b.atan2(a).to_degrees().rem_euclid(360.0);
            let k = (ps * hue_weight(hue, pr.0, pr.1)).max(gs * hue_weight(hue, gr.0, gr.1)) * edge * chroma_w;
            if k <= 0.0 {
                continue;
            }
            let f = 1.0 - k.min(1.0);
            *px = oklab_to_2020([ll, a * f, b * f]).map(|v| v.max(0.0));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty image (no pixel to sample) has a fingerprint, its dimensions' (indexing its first pixel panicked); two images
    /// differ in it by size and by what a sample of their pixels holds, and the same one gives the same.
    #[test]
    fn an_empty_image_has_a_fingerprint() {
        let (a, b, c) = (Rgb32f::new(0, 0), Rgb32f::new(0, 7), Rgb32f::new(7, 0));
        assert_eq!(fingerprint(&a), fingerprint(&Rgb32f::new(0, 0)));
        assert!(fingerprint(&a) != fingerprint(&b) && fingerprint(&b) != fingerprint(&c), "the dimensions are the fingerprint");
        let (x, y) = (Rgb32f::filled(16, 16, [0.2; 3]), Rgb32f::filled(16, 16, [0.3; 3]));
        assert_eq!(fingerprint(&x), fingerprint(&x.clone()));
        assert!(fingerprint(&x) != fingerprint(&y), "the pixels are");
        assert!(fingerprint(&x) != fingerprint(&Rgb32f::filled(8, 32, [0.2; 3])), "and so is the shape of the same count");
    }

    /// splitmix64: deterministic pseudo-random numbers for the warp tests.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        /// Uniform in `lo..hi`.
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * ((self.next() >> 11) as f64 / (1u64 << 53) as f64)
        }
        /// `range(lo, hi)` or, one time in four, exactly 0 (to take the "no correction" branches).
        fn maybe(&mut self, lo: f64, hi: f64) -> f64 {
            if self.next().is_multiple_of(4) { 0.0 } else { self.range(lo, hi) }
        }
    }

    /// A pseudo-random warp: perspective, manual distortion, CA and an embedded lens warp, each sometimes off.
    /// Sizes are Pythagorean (exact `hypot`), so results don't depend on the platform's libm.
    fn random_warp(r: &mut Rng) -> Warp {
        const SIZES: [(f64, f64); 6] = [(4000.0, 3000.0), (3000.0, 4000.0), (1200.0, 900.0), (1200.0, 500.0), (56.0, 33.0), (6000.0, 4500.0)];
        let (w, h) = SIZES[(r.next() % SIZES.len() as u64) as usize];
        let mut wp = Warp::identity(w, h);
        if !r.next().is_multiple_of(4) {
            let m = [
                1.0 + r.range(-0.2, 0.2),
                r.range(-0.2, 0.2),
                r.range(-0.1, 0.1),
                r.range(-0.2, 0.2),
                1.0 + r.range(-0.2, 0.2),
                r.range(-0.1, 0.1),
                r.range(-0.4, 0.4),
                r.range(-0.4, 0.4),
                1.0 + r.range(-0.1, 0.1),
            ];
            wp.persp_inv = Homography(m);
            wp.persp = wp.persp_inv.inverse().unwrap_or(Homography::IDENTITY);
        }
        wp.k1 = r.maybe(-0.2, 0.2);
        wp.ca = [r.maybe(-0.003, 0.003), r.maybe(-0.003, 0.003), r.maybe(-0.003, 0.003)];
        if !r.next().is_multiple_of(4) {
            let mut plane = || {
                [
                    1.0 + r.range(-0.05, 0.05),
                    r.range(-0.08, 0.08),
                    r.range(-0.05, 0.05),
                    r.range(-0.02, 0.02),
                    r.range(-0.003, 0.003),
                    r.range(-0.003, 0.003),
                ]
            };
            let planes = [plane(), plane(), plane()];
            let warp = EmbeddedWarp { planes, center: Point::new(r.range(0.4, 0.6), r.range(0.4, 0.6)), radius: r.range(0.5, 0.8) };
            wp.lens = Some(EmbeddedLens { warp: Some(warp), vignette: None, ..Default::default() });
            wp.lens_dist = r.maybe(0.0, 2.0);
        }
        wp
    }

    /// The interval evaluation of `framing` bounds the f64 evaluation of every point of the box.
    #[test]
    fn interval_framing_encloses_every_f64_result() {
        let mut r = Rng(7);
        let (mut decided, mut total) = (0, 0);
        for _ in 0..500 {
            let wp = random_warp(&mut r);
            let a = lcc_geom::Affine([
                r.range(0.5, 2.0),
                r.range(-0.2, 0.2),
                r.range(-0.2, 0.2),
                r.range(0.5, 2.0),
                r.range(-300.0, 300.0),
                r.range(-300.0, 300.0),
            ]);
            for _ in 0..20 {
                let (x0, y0) = (r.range(-0.2, 1.1) * wp.w, r.range(-0.2, 1.1) * wp.h);
                let (bw, bh) = (r.range(0.0, 40.0), r.range(0.0, 40.0));
                let (ix, iy) = (Interval::new(x0, x0 + bw), Interval::new(y0, y0 + bh));
                let (_, (sx, sy)) = wp.framing(&a, ix, iy);
                total += 1;
                if !(sx.is_decided() && sy.is_decided()) {
                    continue;
                }
                decided += 1;
                for i in 0..=6 {
                    for j in 0..=6 {
                        let (x, y) = if i == 6 && j == 6 {
                            (r.range(x0, x0 + bw), r.range(y0, y0 + bh))
                        } else {
                            (x0 + bw * i as f64 / 5.0, y0 + bh * j as f64 / 5.0)
                        };
                        let (x, y) = (x.clamp(ix.lo(), ix.hi()), y.clamp(iy.lo(), iy.hi()));
                        let (_, (fx, fy)) = wp.framing(&a, x, y);
                        assert!(
                            sx.lo() <= fx && fx <= sx.hi() && sy.lo() <= fy && fy <= sy.hi(),
                            "({x}, {y}) → ({fx}, {fy}) outside {sx:?} × {sy:?}"
                        );
                    }
                }
            }
        }
        assert!(decided * 10 > total * 9, "{decided}/{total} boxes bounded");
    }

    #[test]
    fn block_coverage_agrees_with_every_pixel() {
        let lens = EmbeddedLens {
            warp: Some(EmbeddedWarp {
                planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002], [1.0, -0.028, 0.01, 0.0, 0.001, -0.002], [1.0, -0.026, 0.01, 0.0, 0.001, -0.002]],
                center: Point::new(0.52, 0.48),
                radius: 0.6,
            }),
            vignette: None,
            ..Default::default()
        };
        let mut cases: Vec<DevelopSettings> = Vec::new();
        let mut s = DevelopSettings::default();
        s.optics.lens_profile = true;
        s.optics.ca_red = 30.0;
        s.geometry.horizontal = -15.0;
        cases.push(s.clone());
        s.orientation = Orientation::Rotate270;
        cases.push(s.clone());
        let mut s = DevelopSettings::default();
        s.optics.distortion = -60.0;
        s.optics.ca_blue = 50.0;
        s.geometry.vertical = 25.0;
        s.geometry.rotate = 7.0;
        cases.push(s.clone());
        s.optics.distortion = 80.0;
        s.geometry.horizontal = 30.0;
        s.orientation = Orientation::Rotate90;
        cases.push(s);
        for (i, s) in cases.iter().enumerate() {
            let f = crate::geometry::Frame::with_lens(900, 600, s, true, Some(&lens));
            let wp = f.warp.as_ref().expect("warp");
            let (w, h) = f.fit(700, 700);
            let o2t = f.out_to_oriented(w, h);
            let (mut decided, mut tiles, mut blank) = (0, 0, 0);
            for (tw, th) in [(32, 8), (7, 5), (64, 64)] {
                for y0 in (0..h).step_by(th) {
                    for x0 in (0..w).step_by(tw) {
                        let (x1, y1) = ((x0 + tw).min(w), (y0 + th).min(h));
                        tiles += 1;
                        let Some(all) = wp.block_coverage(&o2t, x0, x1, y0, y1) else { continue };
                        decided += 1;
                        for y in y0..y1 {
                            for x in x0..x1 {
                                assert_eq!(wp.covers(&o2t, x, y), all, "case {i}: pixel {x},{y} in block {x0}..{x1} × {y0}..{y1}");
                                blank += !all as usize;
                            }
                        }
                    }
                }
            }
            // most blocks are decided wholesale, including blank ones away from the edge
            assert!(decided * 10 > tiles * 8, "case {i}: {decided}/{tiles} blocks decided");
            // strong distortion leaves blank margins wide enough for whole blocks
            assert!(blank > 0 || i < 2, "case {i}: no blank block decided");
            assert_eq!(wp.block_coverage(&o2t, 5, 5, 0, 1), None, "empty block");
        }
    }

    /// A stage whose radial factor is degenerate (exactly 0 or a denormal with `reciprocalRadial`, a NaN coefficient: the
    /// pixel stays where it is, as in `lcc_raw`) is evaluated block-wise as it is pixel-wise: a block is decided only when
    /// every pixel in it agrees, and a block whose factor cannot be told finite is left to the pixels.
    #[test]
    fn block_coverage_with_degenerate_stages_agrees_with_every_pixel() {
        let c = Point::new(0.52, 0.48);
        let tangential = [(15, 0.002), (16, -0.001)];
        let mk = |kr: &[(usize, f64)], reciprocal| stage(&[kr, &tangential].concat(), c, 0.6, reciprocal);
        let ordinary = mk(&[(0, 1.0), (1, -0.04), (2, 0.02)], false);
        let degenerate = [
            ("zero factor", mk(&[], true)),
            ("denormal factor", mk(&[(0, f64::MIN_POSITIVE / 4.0)], true)),
            ("NaN coefficient", mk(&[(0, 1.0), (1, f64::NAN)], false)),
        ];
        let mut s = DevelopSettings::default();
        s.optics.lens_profile = true;
        s.geometry.horizontal = -10.0;
        for (name, bad) in degenerate {
            for stages in [[bad, ordinary], [ordinary, bad]] {
                let mut lens = EmbeddedLens::default();
                for (slot, st) in lens.stages.iter_mut().zip(stages) {
                    *slot = Some(st);
                }
                let f = crate::geometry::Frame::with_lens(900, 600, &s, true, Some(&lens));
                let wp = f.warp.as_ref().expect("warp");
                let (w, h) = f.fit(400, 400);
                let o2t = f.out_to_oriented(w, h);
                // (a block whose factor cannot be told finite is undecided, so there may be little or nothing to compare)
                for (tw, th) in [(32, 8), (7, 5)] {
                    for y0 in (0..h).step_by(th) {
                        for x0 in (0..w).step_by(tw) {
                            let (x1, y1) = ((x0 + tw).min(w), (y0 + th).min(h));
                            let Some(all) = wp.block_coverage(&o2t, x0, x1, y0, y1) else { continue };
                            for y in y0..y1 {
                                for x in x0..x1 {
                                    assert_eq!(wp.covers(&o2t, x, y), all, "{name}: pixel {x},{y} in block {x0}..{x1} × {y0}..{y1}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn warp_identity_and_distortion_direction() {
        let s = DevelopSettings::default();
        let wp = Warp::from_settings(300.0, 200.0, &s, None);
        assert!(wp.is_identity());
        let mut s = s;
        s.optics.distortion = 50.0; // corrects barrel: corners sample from further in
        let wp = Warp::from_settings(300.0, 200.0, &s, None);
        let q = wp.to_source(Point::new(0.0, 0.0), 1);
        assert!(q.x > 0.0 && q.y > 0.0);
        let c = wp.to_source(Point::new(150.0, 100.0), 1);
        assert!(c.dist(Point::new(150.0, 100.0)) < 1e-9);
    }

    /// The manual vignetting slider (the test the cleanup of 48a277e97 deleted): the centre is untouched, the corners are
    /// brightened (+100 is 1.5 stops at the corners, 2.8×) more than the middle of the way out, and a negative amount darkens
    /// them; the midpoint moves where the lift starts.
    #[test]
    fn manual_vignette_brightens_corners() {
        let gain_at = |amount: f64, midpoint: f64, at: Point| {
            let mut s = DevelopSettings::default();
            s.optics.vignetting = amount;
            s.optics.vignetting_midpoint = midpoint;
            Warp::from_settings(300.0, 200.0, &s, None).gain(at)
        };
        let (centre, halfway, corner) = (Point::new(150.0, 100.0), Point::new(75.0, 50.0), Point::new(0.0, 0.0));
        assert!((gain_at(100.0, 50.0, centre) - 1.0).abs() < 1e-6, "the centre is not lifted");
        let (h, c) = (gain_at(100.0, 50.0, halfway), gain_at(100.0, 50.0, corner));
        assert!(c > 2.5 && c < 3.2, "+100 lifts the corners about 1.5 stops: {c}");
        assert!(h > 1.0 && h < c, "half-way out is lifted less than the corner: {h} vs {c}");
        let dark = gain_at(-100.0, 50.0, corner);
        assert!(dark < 0.5 && dark > 0.2, "-100 darkens the corners: {dark}");
        // a higher midpoint keeps the lift to the edge: less at half-way out
        assert!(gain_at(100.0, 90.0, halfway) < h, "midpoint 90 vs 50 at half-way out");
        assert!(gain_at(0.0, 50.0, corner) == 1.0, "no amount, no gain");
    }

    #[test]
    fn reorient_keeps_centre_mapping() {
        let lens = EmbeddedLens {
            warp: Some(EmbeddedWarp { planes: [[1.0, 0.01, 0.0, 0.0, 0.001, 0.002]; 3], center: Point::new(0.4, 0.5), radius: 0.6 }),
            vignette: Some(EmbeddedVignette { k: [0.2, 0.0, 0.0, 0.0, 0.0], center: Point::new(0.4, 0.5), radius: 0.6 }),
            ..Default::default()
        };
        let r = reorient_lens(&lens, Orientation::Rotate90, 300.0, 200.0);
        // rotate 90° cw: (x, y) → (h − y, x)
        let c = r.warp.unwrap().center;
        assert!((c.x - 0.5).abs() < 1e-9 && (c.y - 0.4).abs() < 1e-9, "{c:?}");
        // a point's warped position transforms like the point itself
        let p = Point::new(50.0, 30.0);
        let s0 = embedded_warp(&lens.warp.unwrap(), p, 0, 300.0, 200.0);
        let m = |q: Point| {
            let (x, y) = Orientation::Rotate90.map(q.x, q.y, 300.0, 200.0);
            Point::new(x, y)
        };
        let s1 = embedded_warp(&r.warp.unwrap(), m(p), 0, 200.0, 300.0);
        assert!(s1.dist(m(s0)) < 1e-6, "{s1:?} vs {:?}", m(s0));
    }

    /// A `WarpRectilinear2` stage with the same coefficients on every plane.
    fn stage(kr: &[(usize, f64)], center: Point, radius: f64, reciprocal: bool) -> EmbeddedWarpStage {
        let mut k = [0.0; 19];
        for &(i, v) in kr {
            k[i] = v;
        }
        k[18] = 1.0;
        EmbeddedWarpStage { planes: [k; 3], center, radius, reciprocal }
    }

    fn chain(stages: &[EmbeddedWarpStage]) -> Warp {
        let mut wp = Warp::identity(300.0, 200.0);
        let mut lens = EmbeddedLens::default();
        for (slot, st) in lens.stages.iter_mut().zip(stages) {
            *slot = Some(*st);
        }
        wp.lens = Some(lens);
        wp.lens_dist = 1.0;
        wp
    }

    #[test]
    fn warp_rectilinear2_stages_identity_chain_order_and_reciprocal() {
        let c = Point::new(0.5, 0.5);
        let p = Point::new(40.0, 25.0);
        // identity coefficients (kr0 = 1), plain and reciprocal, leave positions alone and don't move pixels
        for reciprocal in [false, true] {
            let wp = chain(&[stage(&[(0, 1.0)], c, 0.6, reciprocal)]);
            assert!(wp.moves_pixels() && !wp.per_channel());
            assert!(wp.corrected_to_source(p, 1).dist(p) < 1e-9);
        }
        // the radial factor at r is f(r); with kr0 = 1, kr1 = 0.5: s = d·(1 + 0.5 r) (and d / (1 + 0.5 r) reciprocal)
        let m = 0.6 * 300.0;
        let d = Point::new((p.x - 150.0) / m, (p.y - 100.0) / m);
        let r = d.x.hypot(d.y);
        let fwd = chain(&[stage(&[(0, 1.0), (1, 0.5)], c, 0.6, false)]).corrected_to_source(p, 0);
        assert!((fwd.x - (150.0 + m * d.x * (1.0 + 0.5 * r))).abs() < 1e-9);
        let rec = chain(&[stage(&[(0, 1.0), (1, 0.5)], c, 0.6, true)]).corrected_to_source(p, 0);
        assert!((rec.y - (100.0 + m * d.y / (1.0 + 0.5 * r))).abs() < 1e-9);
        // list order: [A, B] maps an output position through B first, then A
        let a = stage(&[(0, 1.0), (2, -0.3)], c, 0.6, false);
        let b = stage(&[(0, 1.1), (1, 0.2)], Point::new(0.45, 0.5), 0.6, false);
        let ab = chain(&[a, b]);
        let by_hand = chain(&[a]).corrected_to_source(chain(&[b]).corrected_to_source(p, 1), 1);
        assert!(ab.corrected_to_source(p, 1).dist(by_hand) < 1e-9);
        assert!(ab.corrected_to_source(p, 1).dist(chain(&[b, a]).corrected_to_source(p, 1)) > 1e-3, "order matters");
        // strength scales the correction; a lens without a chain or warp does not move pixels
        let mut half = ab.clone();
        half.lens_dist = 0.5;
        let (full, mid) = (ab.corrected_to_source(p, 1), half.corrected_to_source(p, 1));
        assert!(mid.dist(Point::new((p.x + full.x) / 2.0, (p.y + full.y) / 2.0)) < 1e-9);
        assert!(ab.needs_f64() && !chain(&[]).moves_pixels() && !Warp::identity(3.0, 3.0).needs_f64());
        // planes that differ (lateral CA) are sampled separately
        let mut st = stage(&[(0, 1.0)], c, 0.6, false);
        st.planes[0][0] = 1.01;
        assert!(chain(&[st]).per_channel());
    }

    /// `moves_pixels`, `needs_f64`, `per_channel` and `has_gain` say what the map really does, for every combination
    /// of embedded lens parts (warp, `WarpRectilinear2` chain with equal or different planes, vignette) and strengths
    /// (a part acts only when its strength is not 0 and the lens carries it). They are one rule written once
    /// (`lens_warp`, `lens_stages`, `lens_vignette`); this ties each predicate to behaviour so a new lens part cannot
    /// reach the map without them (or the other way round).
    #[test]
    fn the_lens_predicates_match_what_the_map_does() {
        let c = Point::new(0.5, 0.5);
        let probes = [Point::new(30.0, 20.0), Point::new(260.0, 40.0), Point::new(150.0, 100.0), Point::new(10.0, 190.0)];
        let warp_of = |different_planes: bool| {
            let mut planes = [[1.0, -0.05, 0.0, 0.0, 0.0, 0.0]; 3];
            if different_planes {
                planes[2][1] = -0.04;
            }
            EmbeddedWarp { planes, center: c, radius: 0.6 }
        };
        let stage_of = |different_planes: bool| {
            let mut st = stage(&[(0, 1.0), (1, 0.1)], c, 0.6, false);
            if different_planes {
                st.planes[0][0] = 1.01;
            }
            st
        };
        let vignette = EmbeddedVignette { k: [0.3, 0.0, 0.0, 0.0, 0.0], center: c, radius: 0.6 };
        let (mut seen, mut cases) = ([0usize; 4], 0usize);
        for warp in [None, Some(false), Some(true)] {
            for stages in [None, Some(false), Some(true)] {
                for with_vignette in [false, true] {
                    for (dist, vig) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                        let mut lens = EmbeddedLens { warp: warp.map(warp_of), vignette: with_vignette.then_some(vignette), ..Default::default() };
                        if let Some(d) = stages {
                            lens.stages[0] = Some(stage_of(d));
                        }
                        let mut wp = Warp::identity(300.0, 200.0);
                        wp.lens = Some(lens);
                        (wp.lens_dist, wp.lens_vig) = (dist, vig);
                        cases += 1;
                        let what = format!("warp {warp:?}, stages {stages:?}, vignette {with_vignette}, strengths {dist}/{vig}");
                        let moves = probes.iter().any(|&p| wp.corrected_to_source(p, 1).dist(p) > 1e-9);
                        let differs = probes.iter().any(|&p| wp.corrected_to_source(p, 0).dist(wp.corrected_to_source(p, 2)) > 1e-9);
                        let gains = probes.iter().any(|&p| (wp.gain(p) - 1.0).abs() > 1e-6);
                        assert_eq!(wp.moves_pixels(), moves, "moves_pixels: {what}");
                        assert_eq!(wp.per_channel(), differs, "per_channel: {what}");
                        assert_eq!(wp.has_gain(), gains, "has_gain: {what}");
                        assert_eq!(wp.needs_f64(), dist != 0.0 && stages.is_some(), "needs_f64: {what}");
                        for (n, b) in seen.iter_mut().zip([moves, differs, gains, wp.needs_f64()]) {
                            *n += usize::from(b);
                        }
                    }
                }
            }
        }
        assert!(seen.iter().all(|&n| n > 0 && n < cases), "every predicate is both true and false somewhere: {seen:?}");
        // a lens that carries nothing, at full strength, does nothing
        let mut empty = Warp::identity(300.0, 200.0);
        (empty.lens, empty.lens_dist, empty.lens_vig) = (Some(EmbeddedLens::default()), 1.0, 1.0);
        assert!(empty.is_identity() && !empty.needs_f64());
    }

    #[test]
    fn warp_rectilinear2_valid_radius_clamps_the_polynomial() {
        let c = Point::new(0.5, 0.5);
        let mut st = stage(&[(0, 1.0), (1, 1.0)], c, 0.5, false);
        st.planes.iter_mut().for_each(|k| (k[17], k[18]) = (0.2, 0.4));
        let wp = chain(&[st]);
        let m = 0.5 * 300.0;
        // far out (r > 0.4): f stays f(0.4) = 1.4
        let p = Point::new(10.0, 100.0);
        let d = (p.x - 150.0) / m;
        assert!(d.abs() > 0.4);
        assert!((wp.corrected_to_source(p, 0).x - (150.0 + m * d * 1.4)).abs() < 1e-9);
        // near the centre (r < 0.2): f stays f(0.2) = 1.2
        let p = Point::new(150.0 + 0.1 * m, 100.0);
        assert!((wp.corrected_to_source(p, 0).x - (150.0 + 0.1 * m * 1.2)).abs() < 1e-9);
    }

    #[test]
    fn warp_rectilinear2_interval_framing_encloses_every_f64_result() {
        let mut r = Rng(11);
        for _ in 0..200 {
            let mut stages = Vec::new();
            for _ in 0..2 {
                let mut st = stage(&[], Point::new(r.range(0.4, 0.6), r.range(0.4, 0.6)), r.range(0.5, 0.8), r.next().is_multiple_of(3));
                for k in st.planes.iter_mut() {
                    k[0] = 1.0 + r.range(-0.05, 0.05);
                    for v in k[1..15].iter_mut() {
                        *v = r.maybe(-0.5, 0.5);
                    }
                    (k[15], k[16]) = (r.range(-0.003, 0.003), r.range(-0.003, 0.003));
                    (k[17], k[18]) = (r.maybe(0.0, 0.3), r.range(0.5, 1.0));
                }
                stages.push(st);
            }
            let wp = chain(&stages);
            let a = lcc_geom::Affine([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            for _ in 0..20 {
                let (x0, y0) = (r.range(0.0, 1.0) * wp.w, r.range(0.0, 1.0) * wp.h);
                let (bw, bh) = (r.range(0.0, 20.0), r.range(0.0, 20.0));
                let (ix, iy) = (Interval::new(x0, x0 + bw), Interval::new(y0, y0 + bh));
                let (_, (sx, sy)) = wp.framing(&a, ix, iy);
                if !(sx.is_decided() && sy.is_decided()) {
                    continue;
                }
                for i in 0..=4 {
                    for j in 0..=4 {
                        let (x, y) = ((x0 + bw * i as f64 / 4.0).clamp(ix.lo(), ix.hi()), (y0 + bh * j as f64 / 4.0).clamp(iy.lo(), iy.hi()));
                        let (_, (fx, fy)) = wp.framing(&a, x, y);
                        assert!(
                            sx.lo() <= fx && fx <= sx.hi() && sy.lo() <= fy && fy <= sy.hi(),
                            "({x}, {y}) → ({fx}, {fy}) outside {sx:?} × {sy:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reorient_rotates_a_warp_rectilinear2_stage_like_the_point() {
        let mut st = stage(&[(0, 1.0), (1, 0.05), (2, -0.1)], Point::new(0.4, 0.5), 0.6, false);
        st.planes.iter_mut().for_each(|k| (k[15], k[16]) = (0.001, 0.002));
        let mut lens = EmbeddedLens::default();
        lens.stages[0] = Some(st);
        let p = Point::new(50.0, 30.0);
        let m = |q: Point| {
            let (x, y) = Orientation::Rotate90.map(q.x, q.y, 300.0, 200.0);
            Point::new(x, y)
        };
        let r = reorient_lens(&lens, Orientation::Rotate90, 300.0, 200.0);
        let s0 = embedded_stage(&st, p, 0, 300.0, 200.0);
        let s1 = embedded_stage(&r.stages[0].unwrap(), m(p), 0, 200.0, 300.0);
        assert!(s1.dist(m(s0)) < 1e-6, "{s1:?} vs {:?}", m(s0));
        assert_eq!(reorient_lens(&lens, Orientation::Normal, 300.0, 200.0), lens);
    }

    // ---- lateral CA estimation

    /// The green profile `reference` (normalized, `2 · CA_HALF + 1` samples) of a soft edge and the other plane's `fine`
    /// samples (every `1 / CA_SUB` px over `±(CA_HALF + CA_MAX_SHIFT)` px) of `shape(position)`.
    fn profiles(shape: impl Fn(f64) -> f64, reference_shape: impl Fn(f64) -> f64) -> (Vec<f32>, Vec<f32>) {
        let mut reference: Vec<f32> = (-CA_HALF..=CA_HALF).map(|t| reference_shape(t as f64) as f32).collect();
        assert!(znorm(&mut reference));
        let reach = CA_HALF + CA_MAX_SHIFT;
        let fine = (-reach * CA_SUB..=reach * CA_SUB).map(|i| shape(i as f64 / CA_SUB as f64) as f32).collect();
        (reference, fine)
    }

    fn soft_step(t: f64) -> f64 {
        1.0 / (1.0 + (-t / 0.8).exp())
    }

    /// The displacement search finds an edge shifted by `s` px, in sign and size (a positive shift: the plane's edge sits
    /// further out along the profile), exactly at the search's resolution.
    #[test]
    fn the_displacement_search_recovers_a_shifted_edge() {
        for s in [0.0, 0.05, 1.0, -1.7, 2.45, -2.45] {
            let (reference, fine) = profiles(|t| soft_step(t - s), soft_step);
            let got = best_displacement(&reference, &fine).expect("a clean match");
            assert!((got - s).abs() < 1e-9, "shift {s}: found {got}");
        }
    }

    /// The search's reach: a displacement of `CA_MAX_SHIFT` px is rejected (the best match is on the edge of the search,
    /// where a better one may lie outside it), one step inside it is accepted. Both signs.
    #[test]
    fn the_displacement_search_rejects_a_shift_at_its_limit() {
        let step = 1.0 / CA_SUB as f64;
        for sign in [1.0, -1.0] {
            let limit = sign * f64::from(CA_MAX_SHIFT);
            let (reference, fine) = profiles(|t| soft_step(t - limit), soft_step);
            assert_eq!(best_displacement(&reference, &fine), None, "a shift of {limit} px");
            let (reference, fine) = profiles(|t| soft_step(t - (limit - sign * step)), soft_step);
            let got = best_displacement(&reference, &fine).expect("one step inside the limit");
            assert!((got - (limit - sign * step)).abs() < 1e-9, "{got}");
        }
    }

    /// The match gate: a plane whose profile is not the green one's (here a thin line where green has an edge: the colour
    /// is not the same structure) is not measured, however it is shifted, instead of being taken as the nearest shift.
    #[test]
    fn the_displacement_search_gives_no_displacement_for_a_profile_that_does_not_match() {
        for s in [0.0, 0.7, -1.3] {
            let (reference, fine) = profiles(|t| (-(t - s) * (t - s) / (2.0 * 0.5 * 0.5)).exp(), soft_step);
            assert_eq!(best_displacement(&reference, &fine), None, "thin line at {s}");
        }
        // an edge with the same shape but the other way round is not a match either (anti-correlated)
        let (reference, fine) = profiles(|t| 1.0 - soft_step(t), soft_step);
        assert_eq!(best_displacement(&reference, &fine), None);
        // a flat plane has no profile to measure
        let (reference, fine) = profiles(|_| 0.4, soft_step);
        assert_eq!(best_displacement(&reference, &fine), None);
        // and wrong-sized inputs are none, not a panic
        assert_eq!(best_displacement(&reference[..3], &fine), None);
        assert_eq!(best_displacement(&reference, &fine[..10]), None);
    }

    /// The fit takes `n` observations of displacement = `a · r` (with a little spread in r) and gives `a` back from
    /// [`CA_MIN_OBSERVATIONS`] of them, nothing from one fewer.
    #[test]
    fn the_fit_needs_a_dozen_observations() {
        let a = 0.0017;
        let obs = |n: usize| -> Vec<(f64, f64, f64)> { (0..n).map(|i| (150.0 + 20.0 * i as f64, a * (150.0 + 20.0 * i as f64), 1.0)).collect() };
        assert_eq!(fit_scale(&obs(CA_MIN_OBSERVATIONS - 1)), 0.0, "one fewer than the minimum");
        assert_eq!(fit_scale(&[]), 0.0);
        assert_eq!(fit_scale(&obs(1)), 0.0, "a single point is not a fit");
        let got = fit_scale(&obs(CA_MIN_OBSERVATIONS));
        assert!((got - a).abs() < 1e-12, "{got}");
        assert!((fit_scale(&obs(CA_MIN_OBSERVATIONS + 1)) - a).abs() < 1e-12);
    }

    /// Outliers (a wrongly matched edge, a moving object) do not pull the fit: 24 observations on `a · r` with 5 wild ones
    /// give `a` back to a hair; the same observations with no trimming would not. Opposite signs of `a` too.
    #[test]
    fn the_fit_trims_outliers() {
        for a in [0.0017, -0.0021] {
            let mut obs: Vec<(f64, f64, f64)> = (0..24).map(|i| (150.0 + 15.0 * i as f64, a * (150.0 + 15.0 * i as f64), 1.0)).collect();
            for (i, d) in [(3, 2.9), (9, -2.9), (14, 2.5), (18, -2.7), (21, 2.8)] {
                obs[i].1 += d;
            }
            let got = fit_scale(&obs);
            assert!((got - a).abs() < 0.00005, "a {a}: fit {got}");
        }
    }

    /// Trimming never leaves fewer than 8 observations: with 12 of which 5 are wild (7 agree), dropping them would leave 7,
    /// so the fit stays the plain least squares of all twelve rather than a fit of seven.
    #[test]
    fn the_fit_does_not_trim_down_to_fewer_than_eight() {
        let a = 0.002;
        let mut obs: Vec<(f64, f64, f64)> = (0..12).map(|i| (200.0 + 25.0 * i as f64, a * (200.0 + 25.0 * i as f64), 1.0)).collect();
        for (i, off) in [(1, 6.0), (3, -6.0), (5, 6.0), (8, -6.0), (10, 6.0)] {
            obs[i].1 += off;
        }
        let plain = obs.iter().map(|(r, d, _)| d * r).sum::<f64>() / obs.iter().map(|(r, _, _)| r * r).sum::<f64>();
        assert!((plain - a).abs() > 0.0005, "the outliers do pull the plain fit ({plain})");
        let got = fit_scale(&obs);
        assert!((got - plain).abs() < 1e-12, "fit {got}, plain {plain}");
        // eight agreeing among 12 can be trimmed to: 4 wild ones (balanced, so the first fit is not off) go
        let mut obs8: Vec<(f64, f64, f64)> = (0..12).map(|i| (200.0 + 25.0 * i as f64, a * (200.0 + 25.0 * i as f64), 1.0)).collect();
        for (i, off) in [(1, 6.0), (3, -6.0), (5, 6.0), (8, -6.0)] {
            obs8[i].1 += off;
        }
        assert!((fit_scale(&obs8) - a).abs() < 1e-9, "{}", fit_scale(&obs8));
    }

    /// The estimator recovers the CA of a disc grid whose red plane is magnified by 0.004 and blue by −0.003 (red edges
    /// at `r (1 + α_R)`), and finds none in a grid without any (the test the cleanup of 48a277e97 deleted).
    #[test]
    fn ca_estimate_recovers_scale() {
        let img = crate::tests_geometry::ca_grid(600, 400, 0.004, -0.003);
        let [r, b] = estimate_lateral_ca_uncached(&img);
        assert!((r - 0.004).abs() < 0.0008, "red {r}");
        assert!((b + 0.003).abs() < 0.0008, "blue {b}");
        let clean = crate::tests_geometry::ca_grid(600, 400, 0.0, 0.0);
        let [r, b] = estimate_lateral_ca_uncached(&clean);
        assert!(r.abs() < 0.0005 && b.abs() < 0.0005, "{r} {b}");
    }

    /// The estimate does not depend on the size the render holds the photo at: the same scene drawn at 1200, 2400 and
    /// 4800 px on its long edge (a preview, the photo's full size, and above) gives the same CA. The estimator's
    /// numbers are in pixels, and a fringe of `α · r` px grows with the picture: at 2400 px a corner fringe of 0.004 is
    /// 5.8 px, beyond what it can measure, so the full-size render left uncorrected what the preview corrected.
    #[test]
    fn the_ca_estimate_is_the_same_at_every_size_of_the_photo() {
        let truth = [0.004, -0.003];
        let mut estimates = Vec::new();
        for w in [1200usize, 2400, 4800] {
            let img = crate::tests_geometry::ca_grid(w, w * 2 / 3, truth[0], truth[1]);
            let est = estimate_lateral_ca_uncached(&img);
            assert!((est[0] - truth[0]).abs() < 0.0008 && (est[1] - truth[1]).abs() < 0.0008, "{w} px: {est:?}");
            estimates.push(est);
        }
        for e in &estimates {
            assert!((e[0] - estimates[0][0]).abs() < 0.0004 && (e[1] - estimates[0][1]).abs() < 0.0004, "{estimates:?}");
        }
        // a fringe the manual slider can reach (±0.003) at the full size of a big sensor is measured too
        let big = crate::tests_geometry::ca_grid(6000, 4000, 0.003, -0.003);
        let est = estimate_lateral_ca_uncached(&big);
        assert!((est[0] - 0.003).abs() < 0.0008 && (est[1] + 0.003).abs() < 0.0008, "6000 px: {est:?}");
    }

    /// Hostile sizes: a picture under [`CA_MIN_SIDE`] on a side (down to nothing at all) has no estimate and no panic (the
    /// scan from the border would run `(6..h − 6)` past its end), at the boundary and a thousand pixels the other way.
    #[test]
    fn the_ca_estimate_of_a_tiny_picture_is_none() {
        for (w, h) in [(0, 0), (1, 1), (5, 5), (6, 6), (12, 12), (31, 31), (31, 1000), (1000, 31), (3, 4000), (4000, 5)] {
            let img = Rgb32f::from_fn(w, h, |x, y| [(x % 7) as f32 / 7.0, (y % 5) as f32 / 5.0, ((x + y) % 3) as f32 / 3.0]);
            assert_eq!(estimate_lateral_ca_uncached(&img), [0.0; 2], "{w}×{h}");
            assert_eq!(estimate_lateral_ca(&img), [0.0; 2], "{w}×{h} (cached path)");
        }
        // the boundary itself: 32 px on each side is analysed (no panic; a flat picture has nothing to measure)
        let flat = Rgb32f::filled(CA_MIN_SIDE, CA_MIN_SIDE, [0.4; 3]);
        assert_eq!(estimate_lateral_ca_uncached(&flat), [0.0; 2]);
        let busy = Rgb32f::from_fn(CA_MIN_SIDE, CA_MIN_SIDE, |x, y| [((x * 7 + y * 3) % 11) as f32 / 11.0; 3]);
        assert!(estimate_lateral_ca_uncached(&busy).iter().all(|v| v.is_finite()));
    }

    /// A bright | dark edge in OkLab lightness (`l_hi` left of x = 20, `l_lo` right of it) with one fringe pixel on it
    /// of OkLab chroma `chroma` and hue `hue` degrees, defringed at purple / green amounts of `purple` / `green`
    /// (strength 1 from 8 on) and 1:1 scale (a 4 px radius at amount 10). The fringe pixel's chroma after, over its
    /// chroma before.
    fn fringe_kept(l_hi: f32, l_lo: f32, chroma: f32, hue: f32, purple: f64, green: f64) -> f32 {
        let grey = |l: f32| oklab_to_2020([l, 0.0, 0.0]);
        let (a, b) = (chroma * hue.to_radians().cos(), chroma * hue.to_radians().sin());
        let fringe = oklab_to_2020([(l_hi + l_lo) / 2.0, a, b]);
        let mut img = Rgb32f::from_fn(40, 20, |x, _| if x < 20 { grey(l_hi) } else { grey(l_lo) });
        for y in 0..20 {
            img.set(20, y, fringe);
        }
        let chroma_of = |p: [f32; 3]| {
            let l = oklab_from_2020(p);
            l[1].hypot(l[2])
        };
        let before = chroma_of(fringe);
        let mut s = DevelopSettings::default();
        (s.optics.defringe_purple_amount, s.optics.defringe_green_amount) = (purple, green);
        defringe(&mut img, &s, 1.0);
        chroma_of(img.get(20, 10)) / before
    }

    /// Defringe takes the colour out of a purple fringe at a high-contrast edge, and only there: the same pixel on a
    /// flat area is left alone (the test the cleanup of 48a277e97 deleted, with its numbers as ranges).
    #[test]
    fn defringe_removes_purple_at_edges_only() {
        let at_edge = fringe_kept(0.9, 0.2, 0.08, 300.0, 10.0, 0.0);
        assert!(at_edge < 0.3, "a purple fringe on a bright | dark edge keeps {at_edge} of its chroma");
        let flat = fringe_kept(0.5, 0.5, 0.08, 300.0, 10.0, 0.0);
        assert!((flat - 1.0).abs() < 1e-3, "the same purple on a flat area keeps {flat}");
        // nothing at all when no amount is set
        assert!((fringe_kept(0.9, 0.2, 0.08, 300.0, 0.0, 0.0) - 1.0).abs() < 1e-3);
    }

    /// The edge gate: the lightness range around the pixel (here 2 × 0.08 .. 0.25 of OkLab L) takes the effect from
    /// nothing at 0.08 to all of it at 0.25, by a smoothstep, so the half-way contrast takes half of the chroma.
    /// At, below and above each end; a gate moved or widened shows at one of them.
    #[test]
    fn defringes_edge_gate_runs_from_008_to_025() {
        let kept = |contrast: f32| fringe_kept(0.5 + contrast / 2.0, 0.5 - contrast / 2.0, 0.08, 300.0, 10.0, 0.0);
        assert!((kept(0.05) - 1.0).abs() < 1e-3, "below the gate: {}", kept(0.05));
        assert!((kept(0.08) - 1.0).abs() < 2e-3, "at its low end: {}", kept(0.08));
        assert!((kept(0.165) - 0.5).abs() < 0.03, "half-way: {}", kept(0.165));
        assert!(kept(0.25) < 0.02, "at its high end: {}", kept(0.25));
        assert!(kept(0.4) < 0.02, "above it: {}", kept(0.4));
        // and it only grows with the contrast
        let steps: Vec<f32> = [0.1f32, 0.13, 0.17, 0.21, 0.24].iter().map(|c| kept(*c)).collect();
        assert!(steps.windows(2).all(|w| w[1] < w[0]), "{steps:?}");
    }

    /// The chroma gate: a pixel with less than 0.015 of OkLab chroma has no fringe colour to take out and is left alone,
    /// one with 0.05 or more is taken out whole, half-way between by a smoothstep.
    #[test]
    fn defringes_chroma_gate_runs_from_0015_to_005() {
        let kept = |chroma: f32| fringe_kept(0.9, 0.2, chroma, 300.0, 10.0, 0.0);
        assert!((kept(0.008) - 1.0).abs() < 1e-3, "below the gate: {}", kept(0.008));
        assert!((kept(0.015) - 1.0).abs() < 2e-3, "at its low end: {}", kept(0.015));
        assert!((kept(0.0325) - 0.5).abs() < 0.03, "half-way: {}", kept(0.0325));
        assert!(kept(0.05) < 0.02, "at its high end: {}", kept(0.05));
        assert!(kept(0.12) < 0.02, "above it: {}", kept(0.12));
    }

    /// The hue range has 8° shoulders: the default purple range (sliders 30..70 = OkLab 276°..324°) takes its whole
    /// effect inside, half of it 4° past its edge, none 8° past it. The green range acts on greens only, each family
    /// by its own amount.
    #[test]
    fn defringes_hue_range_has_eight_degree_shoulders() {
        let purple = |hue: f32| fringe_kept(0.9, 0.2, 0.08, hue, 10.0, 0.0);
        assert!(purple(300.0) < 0.02 && purple(324.0) < 0.02 && purple(276.0) < 0.02, "inside the range");
        assert!((purple(328.0) - 0.5).abs() < 0.03, "4° past the high end: {}", purple(328.0));
        assert!((purple(272.0) - 0.5).abs() < 0.03, "4° before the low end: {}", purple(272.0));
        assert!((purple(332.0) - 1.0).abs() < 1e-3, "8° past it: {}", purple(332.0));
        assert!((purple(340.0) - 1.0).abs() < 1e-3, "16° past it: {}", purple(340.0));
        assert!((purple(150.0) - 1.0).abs() < 1e-3, "a green is not a purple fringe: {}", purple(150.0));
        // green (sliders 40..60 = 138°..162°) with only a green amount
        let green = |hue: f32| fringe_kept(0.9, 0.2, 0.08, hue, 0.0, 10.0);
        assert!(green(150.0) < 0.02, "a green fringe: {}", green(150.0));
        assert!((green(166.0) - 0.5).abs() < 0.03, "4° past the green range: {}", green(166.0));
        assert!((green(300.0) - 1.0).abs() < 1e-3, "a purple is not a green fringe: {}", green(300.0));
        // the amount scales the effect: strength is amount / 8 up to 1
        let half = fringe_kept(0.9, 0.2, 0.08, 300.0, 4.0, 0.0);
        assert!((half - 0.5).abs() < 0.03, "amount 4 takes half of it: {half}");
    }

    /// Found by fuzzing catalog snapshots: a defringe amount far past the sliders' 20 (from a
    /// damaged catalog or sidecar) made the filter's radius overflow (`x + r`), which panics.
    /// It acts as the sliders' end.
    #[test]
    fn defringe_amounts_past_the_sliders_act_as_their_end() {
        let purple = [0.25f32, 0.05, 0.45];
        let scene = Rgb32f::from_fn(40, 20, |x, _| {
            if x < 20 {
                [0.9; 3]
            } else if x == 20 {
                purple
            } else {
                [0.02; 3]
            }
        });
        let at = |amount: f64, scale: f64| {
            let mut s = DevelopSettings::default();
            s.optics.defringe_purple_amount = amount;
            s.optics.defringe_green_amount = amount / 2.0;
            let mut img = scene.clone();
            defringe(&mut img, &s, scale);
            img
        };
        assert_eq!(at(1e300, 1.0).data, at(20.0, 1.0).data);
        assert_eq!(at(f64::MAX, 1e300).data.len(), 800, "a huge scale too");
    }

    /// `reframe_lens` gives every position of a smaller frame the correction it had in the frame it was computed
    /// for: warp (radial and tangential), `WarpRectilinear2` stages (with their valid radii) and vignette, exactly.
    #[test]
    fn reframing_keeps_every_positions_correction() {
        let (from, to, origin) = ([8256.0, 5504.0], [6880.0, 5504.0], [688.0, 0.0]);
        let planes = |d: f64| [1.0 - d, 0.02 + d, -0.01, 0.003, 0.0004, -0.0002];
        let warp = EmbeddedWarp { planes: [planes(0.001), planes(0.0), planes(-0.001)], center: Point::new(0.49, 0.52), radius: 0.6 };
        let mut k = [0.0; 19];
        for (i, v) in k.iter_mut().take(15).enumerate() {
            *v = if i == 0 { 1.0 } else { 0.01 / (i as f64 * i as f64) };
        }
        (k[15], k[16], k[17], k[18]) = (0.0003, -0.0001, 0.05, 0.9);
        let stage = EmbeddedWarpStage { planes: [k; 3], center: Point::new(0.5, 0.5), radius: 0.6, reciprocal: false };
        let vignette = EmbeddedVignette { k: [-0.6, 0.2, -0.05, 0.01, 0.0], center: Point::new(0.51, 0.49), radius: 0.6 };
        let lens = EmbeddedLens { warp: Some(warp), vignette: Some(vignette), stages: [Some(stage), None, None], on_by_default: false };
        let re = reframe_lens(&lens, from, to, origin);
        let (rw, rst, rv) = (re.warp.unwrap(), re.stages[0].unwrap(), re.vignette.unwrap());
        for j in 0..=8 {
            for i in 0..=8 {
                let p = Point::new(to[0] * i as f64 / 8.0, to[1] * j as f64 / 8.0);
                let q = Point::new(p.x + origin[0], p.y + origin[1]);
                let g = embedded_vignette_gain(&rv, p, to[0], to[1]) / embedded_vignette_gain(&vignette, q, from[0], from[1]);
                assert!((g - 1.0).abs() < 1e-12, "vignette at {p:?}: {g}");
                for ch in 0..3 {
                    let (a, b) = (embedded_warp(&rw, p, ch, to[0], to[1]), embedded_warp(&warp, q, ch, from[0], from[1]));
                    assert!((a.x + origin[0] - b.x).abs() < 1e-7 && (a.y + origin[1] - b.y).abs() < 1e-7, "warp {ch} at {p:?}");
                    let (a, b) = (embedded_stage(&rst, p, ch, to[0], to[1]), embedded_stage(&stage, q, ch, from[0], from[1]));
                    assert!((a.x + origin[0] - b.x).abs() < 1e-7 && (a.y + origin[1] - b.y).abs() < 1e-7, "stage {ch} at {p:?}");
                }
            }
        }
        // the new radius is the frame's standard one
        assert!((rv.radius - to[0].hypot(to[1]) / 2.0 / to[0]).abs() < 1e-15);
    }

    /// `reframe_lens` keeps the lens database's half-diagonal radius where the DNG readers' frame (`lcc_raw`'s
    /// `OpticalFrame`) uses the farthest corner, and that is only a convention: the same lens written with any other
    /// radius and the coefficients rescaled for it (the shared `rescale_*` helpers) takes every position to the same source.
    #[test]
    fn a_reframed_lens_is_the_same_lens_in_any_radius_convention() {
        use lcc_raw::opcodes::{rescale_rectilinear, rescale_rectilinear2, rescale_vignette};
        let (from, to, origin) = ([8256.0, 5504.0], [6880.0, 5504.0], [688.0, 0.0]);
        let warp = EmbeddedWarp { planes: [[1.0, 0.02, -0.01, 0.003, 0.0004, -0.0002]; 3], center: Point::new(0.49, 0.52), radius: 0.6 };
        let mut k = [0.0; 19];
        (k[0], k[1], k[2], k[15], k[16], k[18]) = (1.0, 0.03, -0.01, 0.0003, -0.0001, 0.9);
        let stage = EmbeddedWarpStage { planes: [k; 3], center: Point::new(0.5, 0.5), radius: 0.6, reciprocal: false };
        let vignette = EmbeddedVignette { k: [-0.6, 0.2, -0.05, 0.01, 0.0], center: Point::new(0.51, 0.49), radius: 0.6 };
        let lens = EmbeddedLens { warp: Some(warp), vignette: Some(vignette), stages: [Some(stage), None, None], on_by_default: false };
        let re = reframe_lens(&lens, from, to, origin);
        let (rw, rst, rv) = (re.warp.unwrap(), re.stages[0].unwrap(), re.vignette.unwrap());
        // another radius, `s` times the one reframe_lens chose
        let s = 1.37;
        let (mut w2, mut st2, mut v2) = (rw, rst, rv);
        w2.planes.iter_mut().for_each(|k| rescale_rectilinear(k, s));
        st2.planes.iter_mut().for_each(|k| rescale_rectilinear2(k, s));
        rescale_vignette(&mut v2.k, s);
        (w2.radius, st2.radius, v2.radius) = (rw.radius * s, rst.radius * s, rv.radius * s);
        for j in 0..=6 {
            for i in 0..=6 {
                let p = Point::new(to[0] * i as f64 / 6.0, to[1] * j as f64 / 6.0);
                let g = embedded_vignette_gain(&v2, p, to[0], to[1]) / embedded_vignette_gain(&rv, p, to[0], to[1]);
                assert!((g - 1.0).abs() < 1e-12, "vignette at {p:?}: {g}");
                for ch in 0..3 {
                    let (a, b) = (embedded_warp(&w2, p, ch, to[0], to[1]), embedded_warp(&rw, p, ch, to[0], to[1]));
                    assert!(a.dist(b) < 1e-7, "warp {ch} at {p:?}: {a:?} vs {b:?}");
                    let (a, b) = (embedded_stage(&st2, p, ch, to[0], to[1]), embedded_stage(&rst, p, ch, to[0], to[1]));
                    assert!(a.dist(b) < 1e-7, "stage {ch} at {p:?}: {a:?} vs {b:?}");
                }
            }
        }
    }
}
