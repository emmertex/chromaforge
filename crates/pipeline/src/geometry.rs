//! Output framing: user orientation, lens corrections and perspective ([`Warp`]), crop + straighten,
//! flips — and the mapping between output pixels and normalized coordinates (used by masks, spots and
//! on-canvas tools).
//!
//! Normalized coordinates of spots, red eye and the crop refer to the *transformed* image: the oriented source after
//! lens correction and perspective, at the source's size. Masks are on the photo before the warp
//! ([`Frame::masks_on_photo`], [`Frame::for_mask`], `lcc_develop::Mask::on_photo`), or on the transformed image for an
//! older one. Everything is sampled in one resample.

use lcc_develop::{DevelopSettings, EmbeddedLens};
use lcc_geom::{Affine, CropGeometry, Homography, Orientation, Point, Rect};
use lcc_raster::resample::{Filter, Pixel, resize, try_resize};
use lcc_raster::{AllocError, Coverage, Image, Plane, Rgb32f, par_rows};

use crate::optics::{Warp, reorient_lens};

/// The area-downscale filter an alpha plane takes in place of one that rings ([`Frame::alpha_filter`]).
pub const ALPHA_PREFILTER: Filter = Filter::Mitchell;

/// Linear value of areas outside the source after a warp (a light neutral, like an empty canvas).
pub const BLANK: [f32; 3] = [0.55, 0.55, 0.55];

/// The most pixels a render enlarged past its photo's own size can have: 512 megapixels,
/// Lightroom's ceiling too, and the same cap the export path applies (`MAX_ENLARGED_PIXELS` in
/// `crates/engine/src/export.rs` *is* this constant, so the two cannot drift; that path was already
/// bounded — this bounds the pipeline itself, so every caller of [`Frame::fit`] is covered). An output at or under the photo's own
/// pixel count is never held to the ceiling, so a full-size render of a photo larger than this is
/// unaffected. [`Frame::fit`] scales an over-ceiling output down to it instead of allocating it: a
/// request box far beyond the photo aborted the process on allocation, which `catch_unwind` cannot
/// catch (issue #3320).
pub const MAX_RENDER_PIXELS: f64 = 512e6;

/// How a frame's one resample reads the source ([`Frame::sample`], and the GPU's warp kernels follow it): chosen by the
/// photo's rendering process so existing edits keep the look they were made with ([`WarpFilter::of`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WarpFilter {
    /// Bilinear (processes V1 to V14): two pixels on each axis. A sample between pixels averages them, so a picture
    /// moved by a fraction of a pixel (every lens warp, perspective, a straightening, a crop on a fractional pixel) keeps
    /// about 80 % of its fine detail.
    #[default]
    Bilinear,
    /// Catmull-Rom held to the range of the four pixels that bracket the sample (V15): about 92 % of the fine detail, and no
    /// halo at a hard edge ([`Rgb32f::sample_catmull_rom_clamped`]).
    CatmullRomClamped,
}

impl WarpFilter {
    /// The filter a photo of `process` is resampled with.
    pub fn of(process: lcc_develop::Process) -> WarpFilter {
        if process >= lcc_develop::Process::V15 { WarpFilter::CatmullRomClamped } else { WarpFilter::Bilinear }
    }

    /// The source's value at continuous pixel coordinates (pixel centres at +0.5).
    #[inline]
    pub fn sample(self, img: &Rgb32f, x: f32, y: f32) -> [f32; 3] {
        match self {
            WarpFilter::Bilinear => img.sample_bilinear(x, y),
            WarpFilter::CatmullRomClamped => img.sample_catmull_rom_clamped(x, y),
        }
    }

    /// One channel of [`WarpFilter::sample`], where only that channel is wanted (the lens warp's red and blue positions).
    #[inline]
    pub fn sample_channel(self, img: &Rgb32f, x: f32, y: f32, ch: usize) -> f32 {
        match self {
            WarpFilter::Bilinear => img.sample_bilinear(x, y).get(ch).copied().unwrap_or(0.0),
            WarpFilter::CatmullRomClamped => img.sample_catmull_rom_clamped_channel(x, y, ch),
        }
    }
}

/// The geometric frame of a render.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Source (EXIF-oriented) dimensions in pixels.
    pub src_w: usize,
    pub src_h: usize,
    /// User orientation (Rotate Left/Right, Flip) on top of the source.
    pub orient: Orientation,
    /// Oriented dimensions.
    pub ow: f64,
    pub oh: f64,
    pub crop: CropGeometry,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Lens corrections / perspective (None = identity).
    pub warp: Option<Warp>,
    /// Set when this frame draws only a window of a larger output (see [`Frame::window`]).
    pub view: Option<ViewWindow>,
    /// Mask coordinates are on the photo before the warp ([`Frame::for_mask`],
    /// `lcc_develop::Mask::on_photo`); otherwise normalized coordinates of the transformed image.
    pub masks_on_photo: bool,
    /// Filter of the area downscale ahead of the bilinear resample ([`Frame::sample`]); see
    /// [`crate::Downscale`].
    pub downscale: Filter,
    /// The filter of the one resample ([`WarpFilter::of`] the photo's process). Masks and alpha planes follow the pixels'
    /// positions but always sample bilinearly ([`Frame::sample_alpha`]): a matte must not ring.
    pub filter: WarpFilter,
}

/// Where a windowed [`Frame`]'s pixels sit in the full output: its offset and the full output's
/// size, for effects defined by the whole frame (post-crop vignette).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewWindow {
    pub x: f64,
    pub y: f64,
    pub full_w: f64,
    pub full_h: f64,
}

impl Frame {
    pub fn new(src_w: usize, src_h: usize, s: &DevelopSettings, apply_crop: bool) -> Frame {
        Frame::with_lens(src_w, src_h, s, apply_crop, None)
    }

    /// Like [`Frame::new`], with the source's embedded lens corrections (relative to the EXIF-oriented source).
    pub fn with_lens(src_w: usize, src_h: usize, s: &DevelopSettings, apply_crop: bool, lens: Option<&EmbeddedLens>) -> Frame {
        let orient = s.orientation;
        let (ow, oh) = if orient.swaps_axes() { (src_h as f64, src_w as f64) } else { (src_w as f64, src_h as f64) };
        // a crop extended past the photo (issue #861) shows blank canvas there: sampled through a warp
        // (an identity one when nothing else warps), whose pixels past the source are blank, never the
        // photo's edge pixels drawn out
        let extend = Frame::extends_past_photo(s, apply_crop);
        // bounded: a crop from a sidecar or an agent can reach far past the photo (issue #2555)
        let crop = match (apply_crop, extend) {
            (false, _) => CropGeometry::default(),
            (true, false) => s.crop.geometry.bounded(ow, oh),
            (true, true) => s.crop.geometry.bounded_extended(ow, oh),
        };
        let lens = lens.map(|l| reorient_lens(l, orient, src_w as f64, src_h as f64));
        let mut warp = Warp::from_settings(ow, oh, s, lens.as_ref());
        let persp = perspective(s, ow, oh);
        if persp != Homography::IDENTITY
            && let Some(inv) = persp.inverse()
        {
            warp.persp = persp;
            warp.persp_inv = inv;
        }
        let mut f = Frame {
            src_w,
            src_h,
            orient,
            ow,
            oh,
            crop,
            // a flip is not part of the crop: the crop tool's uncropped view shows it too
            flip_h: s.crop.flip_h,
            flip_v: s.crop.flip_v,
            warp: (extend || !warp.is_identity()).then_some(warp),
            view: None,
            downscale: Filter::Mitchell,
            masks_on_photo: false,
            filter: WarpFilter::of(s.process.process()),
        };
        // (an extended crop keeps the canvas the lens correction shows past the photo, for the fill)
        if Frame::keeps_crop_inside_photo(s, apply_crop) {
            f.constrain_to_image(s.geometry.constrain_crop);
        }
        f
    }

    /// Whether the frame for `s` draws a crop extended past the photo (Extend Past the Edge, issue #861).
    pub(crate) fn extends_past_photo(s: &DevelopSettings, apply_crop: bool) -> bool {
        apply_crop && s.crop.extend
    }

    /// Whether the frame for `s` pulls its crop inside the warped photo ([`Frame::constrain_to_image`]): a crop
    /// that is cut to size does, an extended one never (it shows the canvas past the photo on purpose). One
    /// answer for every place that constrains: the frame's own, and the one after the estimated lateral CA
    /// ([`crate::frame_for`]) that used to skip this test and shrank an extended crop back inside.
    pub(crate) fn keeps_crop_inside_photo(s: &DevelopSettings, apply_crop: bool) -> bool {
        apply_crop && !Frame::extends_past_photo(s, apply_crop)
    }

    /// `crop` as the crop tool draws it on this frame's photo: shrunk about its centre as the
    /// render shrinks it (lens corrections always, perspective with Constrain Crop), so the box the
    /// tool shows is what the render crops.
    pub fn constrained_crop(&self, crop: CropGeometry, with_persp: bool) -> CropGeometry {
        let mut f = Frame { crop, view: None, ..self.clone() };
        f.constrain_to_image(with_persp);
        f.crop
    }

    /// Shrink the crop about its centre until it contains no area outside the warped source. Lens
    /// corrections (profile, embedded camera warp, manual distortion, lateral CA) always do this, as
    /// a corrected lens never shows the blank past the photo's edge (issue #245); perspective only
    /// with "Constrain Crop" (`with_persp`), so a keystone fix can keep its corners.
    pub(crate) fn constrain_to_image(&mut self, with_persp: bool) {
        let Some(full) = self.warp.as_ref().filter(|w| w.moves_pixels()) else { return };
        let optics;
        let wp = if with_persp || full.persp == Homography::IDENTITY {
            full
        } else {
            let mut o = full.clone();
            o.persp = Homography::IDENTITY;
            o.persp_inv = Homography::IDENTITY;
            optics = o;
            &optics
        };
        if !wp.moves_pixels() {
            return;
        }
        let planes: &[usize] = if wp.per_channel() { &[0, 1, 2] } else { &[1] };
        let a = self.crop.output_to_source(self.ow, self.oh, 1.0, 1.0);
        let (w, h) = (self.ow, self.oh);
        let fits = |t: f64| {
            (0..=48).all(|i| {
                let u = i as f64 / 48.0;
                [(u, 0.0), (u, 1.0), (0.0, u), (1.0, u)].iter().all(|&(x, y)| {
                    let p = Point::new(0.5 + t * (x - 0.5), 0.5 + t * (y - 0.5));
                    planes.iter().all(|&ch| {
                        let s = wp.to_source(a.apply(p), ch);
                        s.x >= -1e-6 * w && s.y >= -1e-6 * h && s.x <= w * (1.0 + 1e-6) && s.y <= h * (1.0 + 1e-6)
                    })
                })
            })
        };
        if fits(1.0) {
            return;
        }
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..30 {
            let m = (lo + hi) / 2.0;
            if fits(m) { lo = m } else { hi = m }
        }
        let t = lo.max(0.02);
        let r = self.crop.rect;
        self.crop.rect = Rect::from_center(r.center(), r.width() * t, r.height() * t);
    }

    /// Long edge, in pixels, of the whole output this frame draws (its own size unless it is a
    /// window of a larger one): what size-relative effects (noise reduction, edge refinement)
    /// must scale with, so a window matches the same pixels of the whole render.
    pub fn output_long(&self, w: usize, h: usize) -> usize {
        self.view.map_or(w.max(h), |v| v.full_w.max(v.full_h) as usize)
    }

    /// This frame narrowed to `win` of its `full_w × full_h` output: the same mapping, but the
    /// output is only that window (the crop rectangle shrinks to it; flips are as drawn).
    pub fn window(&self, full_w: usize, full_h: usize, win: crate::PixelWindow) -> Frame {
        let (fw, fh) = (full_w.max(1) as f64, full_h.max(1) as f64);
        let (x0, x1) = (win.x as f64 / fw, (win.x + win.w) as f64 / fw);
        let (y0, y1) = (win.y as f64 / fh, (win.y + win.h) as f64 / fh);
        // flips happen on the output before it maps onto the crop: undo them for the range
        let (x0, x1) = if self.flip_h { (1.0 - x1, 1.0 - x0) } else { (x0, x1) };
        let (y0, y1) = if self.flip_v { (1.0 - y1, 1.0 - y0) } else { (y0, y1) };
        let r = self.crop.rect;
        let (rw, rh) = (r.width(), r.height());
        let mut f = self.clone();
        f.crop.rect = Rect { x0: r.x0 + x0 * rw, y0: r.y0 + y0 * rh, x1: r.x0 + x1 * rw, y1: r.y0 + y1 * rh };
        f.view = Some(ViewWindow { x: win.x as f64, y: win.y as f64, full_w: fw, full_h: fh });
        f
    }

    /// Add automatically estimated lateral CA (`[α_R, α_B]`, see [`crate::optics::estimate_lateral_ca`]).
    pub fn add_lateral_ca(&mut self, ca: [f64; 2]) {
        if ca == [0.0; 2] {
            return;
        }
        let w = self.warp.get_or_insert_with(|| Warp::identity(self.ow, self.oh));
        w.ca[0] += ca[0];
        w.ca[2] += ca[1];
    }

    /// Apply a flat-field map's gain ([`crate::vignetting_calibration::field_for`]). It takes the place of the lens profile's (or
    /// the file's) vignetting, which would correct the same fall-off twice; the profile's distortion and lateral CA
    /// and manual vignetting stay. A gain moves no pixels, so the crop is unaffected.
    pub fn add_vignetting_calibration(&mut self, field: Option<std::sync::Arc<crate::vignetting_calibration::FieldGain>>) {
        let Some(field) = field else { return };
        let w = self.warp.get_or_insert_with(|| Warp::identity(self.ow, self.oh));
        w.field = Some(field);
        w.lens_vig = 0.0;
        if w.is_identity() {
            self.warp = None;
        }
    }

    /// Map a point of the transformed image (normalized) to the lens-corrected, pre-perspective image (normalized).
    pub fn transformed_to_corrected(&self, p: Point) -> Point {
        match &self.warp {
            Some(w) => {
                let q = w.to_corrected(Point::new(p.x * self.ow, p.y * self.oh));
                Point::new(q.x / self.ow, q.y / self.oh)
            }
            None => p,
        }
    }

    /// Inverse of [`Frame::transformed_to_corrected`].
    pub fn corrected_to_transformed(&self, p: Point) -> Point {
        match &self.warp {
            Some(w) => {
                let q = w.from_corrected(Point::new(p.x * self.ow, p.y * self.oh));
                Point::new(q.x / self.ow, q.y / self.oh)
            }
            None => p,
        }
    }

    /// Aspect ratio (w/h) of the output. A crop narrower than a source pixel (or of no size, from
    /// an agent or a sidecar) counts each side as one pixel, so the aspect stays finite: 0/0 made
    /// it NaN, and the loupe laid the photo out at a NaN size.
    pub fn aspect(&self) -> f64 {
        let r = self.crop.rect_px(self.ow, self.oh);
        r.width().max(1.0) / r.height().max(1.0)
    }

    /// Size of the (cropped) output at the source's own resolution, in pixels.
    pub fn native_size(&self) -> (f64, f64) {
        let r = self.crop.rect_px(self.ow, self.oh);
        (r.width(), r.height())
    }

    /// The output size that fits in `max_w × max_h` at this frame's aspect: the box itself when it
    /// already matches up to rounding (an export size), otherwise the largest aspect-true size
    /// inside it. A result of more pixels than the ceiling ([`MAX_RENDER_PIXELS`], or this frame's
    /// own pixel count when larger) is scaled down to it, both sides by the same factor, so the
    /// aspect survives: every size the ceiling allows is returned exactly as before the ceiling
    /// existed, and a request box far beyond the photo comes back at the ceiling instead of being
    /// allocated, which aborted the process (issue #3320).
    pub fn fit(&self, max_w: usize, max_h: usize) -> (usize, usize) {
        let a = self.aspect();
        let (mw, mh) = (max_w.max(1) as f64, max_h.max(1) as f64);
        // a box that is already this aspect up to rounding (an export size) is the size: fitting
        // into it again rounds twice and can lose a pixel of the edge that was asked for
        let box_is_size = (mw - 0.5) / a <= mh + 0.5 && (mw + 0.5) / a >= mh - 0.5;
        let (w, h) = if box_is_size {
            (mw, mh)
        } else if mw / mh > a {
            (mh * a, mh)
        } else {
            (mw, mw / a)
        };
        // the sizing is all f64 (a `usize::MAX` box overflows the byte count in usize before the
        // allocation could even fail) and the cast happens only on the clamped result
        let ceiling = self.pixel_ceiling();
        let px = w * h;
        let (w, h) = if px > ceiling {
            let k = (ceiling / px).sqrt();
            // (at least one pixel a side, as the engine's resize does: for an aspect more extreme
            // than the ceiling itself the limit wins and the sides stay whole pixels)
            ((w * k).max(1.0), (h * k).max(1.0))
        } else {
            (w, h)
        };
        ((w.round() as usize).max(1), (h.round() as usize).max(1))
    }

    /// The most pixels this frame's render may have: [`MAX_RENDER_PIXELS`], or this frame's own
    /// (cropped) pixel count when that is larger — a render is never held below the photo's own
    /// size. The exemption is the photo's area at most: the crop rectangle comes from settings (a
    /// sidecar, a preset, `develop.merge`, `render --settings`), and a turned crop is deliberately
    /// left unclipped to 0..1 (`DevelopSettings::keep_in_range`, issue #1946), so it can name more
    /// pixels than the photo has and must not lift the ceiling with them. The comparison is by
    /// area, not per side, because a legitimate straightened crop can be wider than the photo
    /// itself while its corners still lie inside it — clamping a side would shrink a native render
    /// that fits.
    pub(crate) fn pixel_ceiling(&self) -> f64 {
        let (nw, nh) = self.native_size();
        (nw * nh).min(self.ow * self.oh).max(MAX_RENDER_PIXELS)
    }

    /// Output pixels per unit of the oriented image's long edge.
    pub fn px_per_long(&self, out_w: usize) -> f64 {
        let r = self.crop.rect_px(self.ow, self.oh);
        // (a crop of no width counts as one source pixel, as in `aspect`: dividing by 0 made every radius infinite)
        out_w as f64 / r.width().max(1.0) * self.ow.max(self.oh)
    }

    /// Affine from output pixel coordinates to oriented-image pixel coordinates.
    pub fn out_to_oriented(&self, out_w: usize, out_h: usize) -> Affine {
        let (w, h) = (out_w as f64, out_h as f64);
        let mut flip = Affine::IDENTITY;
        if self.flip_h {
            flip = Affine([-1.0, 0.0, 0.0, 1.0, w, 0.0]) * flip;
        }
        if self.flip_v {
            flip = Affine([1.0, 0.0, 0.0, -1.0, 0.0, h]) * flip;
        }
        self.crop.output_to_source(self.ow, self.oh, w, h) * flip
    }

    /// Map an output pixel to normalized oriented-image coordinates (0..1).
    pub fn out_to_norm(&self, out_w: usize, out_h: usize) -> Affine {
        Affine::scale(1.0 / self.ow, 1.0 / self.oh) * self.out_to_oriented(out_w, out_h)
    }

    /// A position read off a render of this frame, as a fraction (0..1) of that render → the same place as a fraction of
    /// the transformed image (the render without its flips: where spots, red eye and the crop live). `None` where that is
    /// not a place (a frame that gives no finite position). The one definition of "render fraction → spot coordinates":
    /// [`Frame::out_to_source`] goes on from here to the source, and dust and blemish positions are stored through it.
    pub fn out_to_transformed(&self, p: Point) -> Option<Point> {
        let q = self.out_to_norm(1, 1).apply(p);
        (q.x.is_finite() && q.y.is_finite()).then_some(q)
    }

    /// Normalized oriented coords → output pixel (inverse of `out_to_norm`).
    pub fn norm_to_out(&self, out_w: usize, out_h: usize) -> Affine {
        self.out_to_norm(out_w, out_h).inverse().unwrap_or(Affine::IDENTITY)
    }

    /// This frame for evaluating a mask whose coordinates are on the photo before the warp
    /// (`on_photo`, [`lcc_develop::Mask::on_photo`]) or on the corrected frame.
    pub fn for_mask(&self, on_photo: bool) -> std::borrow::Cow<'_, Frame> {
        if self.masks_on_photo == on_photo {
            std::borrow::Cow::Borrowed(self)
        } else {
            std::borrow::Cow::Owned(Frame { masks_on_photo: on_photo, ..self.clone() })
        }
    }

    /// The warp mask coordinates go through: the lens / perspective warp when masks are on the
    /// photo and it moves pixels, else none (mask coordinates are then normalized coordinates).
    pub fn mask_warp(&self) -> Option<&Warp> {
        self.photo_warp().filter(|_| self.masks_on_photo)
    }

    /// Output pixel → mask coordinates (see [`Frame::masks_on_photo`]).
    pub fn out_to_mask(&self, out_w: usize, out_h: usize) -> MaskMap {
        MaskMap {
            o2t: self.out_to_oriented(out_w, out_h),
            to_norm: self.out_to_norm(out_w, out_h),
            ow: self.ow,
            oh: self.oh,
            warp: self.mask_warp().cloned(),
        }
    }

    /// Mask coordinates → output pixel (the inverse of [`Frame::out_to_mask`]); `None` for a
    /// point the warp can't invert (far outside a strong one), which has no place in the output.
    pub fn mask_to_out(&self, out_w: usize, out_h: usize) -> impl Fn(Point) -> Option<Point> + use<> {
        let to_out = self.norm_to_out(out_w, out_h);
        let (warp, ow, oh) = (self.mask_warp().cloned(), self.ow, self.oh);
        move |n: Point| match &warp {
            Some(w) => w.from_source(Point::new(n.x * ow, n.y * oh)).map(|t| to_out.apply(Point::new(t.x / ow, t.y / oh))),
            None => Some(to_out.apply(n)),
        }
    }

    /// Where the rectangle `b` of the oriented photo (normalized `[x0, y0, x1, y1]`: where masks and stored analyses live)
    /// shows in a `w × h` render of this frame, as the bounds of its outline in output pixels (not rounded or clamped to
    /// the render). The flips, a lens or perspective correction, Upright and Transform bend and mirror the rectangle,
    /// so its sides are walked ([`RECT_WALK_STEPS`] steps each), not just its corners, which would under-cover the
    /// edges that bow out (a strong lens, a keystone). `None` when no point of the outline can be placed. The one
    /// definition of "the box a photo rectangle covers in the render"; callers decide what an outline that could not be
    /// placed completely ([`MappedRect::complete`]) means for them.
    pub fn photo_rect_in_output(&self, b: [f64; 4], w: usize, h: usize) -> Option<MappedRect> {
        let to_out = self.for_mask(true).mask_to_out(w, h);
        let (mut x0, mut x1, mut y0, mut y1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        let (mut placed, mut complete) = (false, true);
        for i in 0..=RECT_WALK_STEPS {
            let t = i as f64 / RECT_WALK_STEPS as f64;
            let (x, y) = (b[0] + (b[2] - b[0]) * t, b[1] + (b[3] - b[1]) * t);
            for p in [Point::new(x, b[1]), Point::new(x, b[3]), Point::new(b[0], y), Point::new(b[2], y)] {
                match to_out(p).filter(|q| q.x.is_finite() && q.y.is_finite()) {
                    Some(q) => {
                        (x0, x1) = (x0.min(q.x), x1.max(q.x));
                        (y0, y1) = (y0.min(q.y), y1.max(q.y));
                        placed = true;
                    }
                    None => complete = false,
                }
            }
        }
        placed.then_some(MappedRect { bounds: [x0, y0, x1, y1], complete })
    }

    /// Normalized coordinates of this frame's transformed image → mask coordinates.
    pub fn norm_to_mask(&self, n: Point) -> Point {
        match self.mask_warp() {
            Some(w) => {
                let s = w.to_source(Point::new(n.x * self.ow, n.y * self.oh), 1);
                Point::new(s.x / self.ow, s.y / self.oh)
            }
            None => n,
        }
    }

    /// Mask coordinates → normalized coordinates of this frame's transformed image.
    pub fn mask_to_norm(&self, n: Point) -> Point {
        mask_to_norm(self.mask_warp(), self.ow, self.oh, n)
    }

    /// A position of the oriented photo (normalized: the EXIF-oriented source with this frame's user orientation, before
    /// the warp; where masks and the stored segmentations live) → the same place on the EXIF-oriented source, normalized.
    /// The one place the user orientation is undone; [`Frame::source_to_photo`] is its inverse.
    pub fn photo_to_source(&self, p: Point) -> Point {
        photo_to_source(self.orient, p)
    }

    /// [`Frame::photo_to_source`] the other way: a position of the EXIF-oriented source (normalized) on the oriented photo.
    pub fn source_to_photo(&self, p: Point) -> Point {
        source_to_photo(self.orient, p)
    }

    /// What output pixel `(x, y)` of a render shows (`o2t` = [`Frame::out_to_oriented`] of that render): its
    /// position on the oriented photo in pixels (`ow × oh`, before the warp; the green plane under a lens that moves the
    /// colours apart) and the vignetting gain there. `None` on blank canvas past the photo's edge, unless `past_edge`
    /// (a fill of that canvas is placed there too: [`crate::genpatch::apply_edge_fill`]); `None` too where the warp
    /// gives no finite position (`past_edge` only; the other test is the edge).
    ///
    /// The one definition of "output pixel → warp → photo" every per-pixel reader of the source shares (the generated
    /// patches, the camera's local tone map, the segmentation mattes): they used to write the chain out by hand and
    /// differed in what they did past the edge.
    pub fn out_pixel_to_photo(&self, o2t: &Affine, x: usize, y: usize, past_edge: bool) -> Option<(Point, f32)> {
        match &self.warp {
            Some(wp) => {
                let (_, g) = if past_edge { wp.frame_past_edge(o2t, x, y)? } else { wp.frame(o2t, x, y)? };
                Some((g, if wp.has_gain() { wp.gain(g) } else { 1.0 }))
            }
            None => Some((o2t.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5)), 1.0)),
        }
    }

    /// The warp the photo's pixels go through (whether the masks are on the photo or not): the lens / perspective warp
    /// when it moves pixels, else none. [`Frame::mask_warp`] is this one for a frame whose masks are on the photo.
    fn photo_warp(&self) -> Option<&Warp> {
        self.warp.as_ref().filter(|w| w.moves_pixels())
    }

    /// A position of the transformed image (normalized: where spots, red eye and the crop live) → the same place on
    /// the EXIF-oriented source, normalized: through the lens and perspective warp, then back through the user
    /// orientation. [`Frame::source_to_transformed`] is its inverse.
    pub fn transformed_to_source(&self, p: Point) -> Point {
        let q = Point::new(p.x * self.ow, p.y * self.oh);
        let g = match self.photo_warp() {
            Some(w) => w.to_source(q, 1),
            None => q,
        };
        self.photo_to_source(Point::new(g.x / self.ow, g.y / self.oh))
    }

    /// The inverse of [`Frame::transformed_to_source`] (within a hundredth of a pixel). `None` where the warp cannot
    /// be inverted (far outside a strong one) or the position is not a number.
    pub fn source_to_transformed(&self, p: Point) -> Option<Point> {
        let n = self.source_to_photo(p);
        let t = match self.photo_warp() {
            Some(w) => {
                let t = w.from_source(Point::new(n.x * self.ow, n.y * self.oh))?;
                Point::new(t.x / self.ow, t.y / self.oh)
            }
            None => n,
        };
        (t.x.is_finite() && t.y.is_finite()).then_some(t)
    }

    /// Where a position of a `w × h` render of this frame (output pixels; pixel centres at `+ 0.5`) lies on the
    /// EXIF-oriented source, normalized: through the crop, the flips, the lens and perspective warp and the user
    /// orientation, whatever the position is (blank canvas past the photo's edge is mapped too). `None` for a position
    /// that is not a number. [`Frame::source_to_out`] is the inverse. A pixel's own reading of the source, with the
    /// blank canvas left out, is [`Frame::out_pixel_to_photo`].
    pub fn out_to_source(&self, w: usize, h: usize) -> impl Fn(Point) -> Option<Point> + use<> {
        let (f, to_norm) = (self.clone(), self.out_to_norm(w, h));
        move |p: Point| Some(f.transformed_to_source(to_norm.apply(p))).filter(|s| s.x.is_finite() && s.y.is_finite())
    }

    /// Where a position of the EXIF-oriented source (normalized) falls in a `w × h` render of this frame (output
    /// pixels): the inverse of [`Frame::out_to_source`] (within a hundredth of a pixel). `None` where the warp cannot be
    /// inverted or the position is not a number.
    pub fn source_to_out(&self, w: usize, h: usize) -> impl Fn(Point) -> Option<Point> + use<> {
        let (f, to_out) = (self.clone(), self.norm_to_out(w, h));
        move |p: Point| f.source_to_transformed(p).map(|t| to_out.apply(t)).filter(|q| q.x.is_finite() && q.y.is_finite())
    }

    /// Convert normalized oriented coordinates to "long-edge units" (isotropic), used by mask shapes.
    pub fn norm_to_long(&self, p: Point) -> Point {
        let l = self.ow.max(self.oh);
        Point::new(p.x * self.ow / l, p.y * self.oh / l)
    }

    /// How [`Frame::sample`] resamples a (EXIF-oriented) source of `src_w × src_h` into `w × h`.
    pub fn sample_plan(&self, src_w: usize, src_h: usize, w: usize, h: usize) -> SamplePlan {
        let (ow, oh) = if self.orient.swaps_axes() { (src_h, src_w) } else { (src_w, src_h) };
        let crop_px = self.crop.rect_px(self.ow, self.oh);
        let k = crop_px.width() / w as f64;
        let prefilter = (k > 1.25).then(|| (((ow as f64 / k).round() as usize).max(1), ((oh as f64 / k).round() as usize).max(1)));
        let (bw, bh) = prefilter.unwrap_or((ow, oh));
        let (sx, sy) = (bw as f64 / ow as f64, bh as f64 / oh as f64);
        let mode = if self.warp.is_some() {
            SampleMode::Warp(self.out_to_oriented(w, h))
        } else if self.crop.is_identity() && !self.flip_h && !self.flip_v && bw == w && bh == h {
            SampleMode::Copy
        } else {
            SampleMode::Affine(Affine::scale(sx, sy) * self.out_to_oriented(w, h))
        };
        SamplePlan { ow, oh, prefilter, sx, sy, mode }
    }

    /// Whether sampling a `w × h` output of a `src_w × src_h` source reads between the source's pixels, so that the
    /// frame's [`WarpFilter`] decides the values: a warp, a scale or a turn does, and so does a shift by a fraction of a
    /// pixel; a copy, a flip or a shift by whole pixels reads pixel centres and gives the pixels themselves, whatever the
    /// filter.
    pub fn moves_between_pixels(&self, src_w: usize, src_h: usize, w: usize, h: usize) -> bool {
        match self.sample_plan(src_w, src_h, w, h).mode {
            SampleMode::Copy => false,
            SampleMode::Warp(_) => true,
            SampleMode::Affine(xf) => {
                let [a, b, c, d, e, f] = xf.0;
                let unit = |v: f64| (v.abs() - 1.0).abs() < 1e-9;
                // (as `noise_steps`: output pixel x reads the source at ±(x + 0.5) + e, a pixel centre when that is whole)
                let whole = |s: f64, t: f64| {
                    let phase = (0.5 * s + t - 0.5).rem_euclid(1.0);
                    phase < 1e-6 || phase > 1.0 - 1e-6
                };
                !(unit(a) && unit(d) && b.abs() < 1e-9 && c.abs() < 1e-9 && whole(a, e) && whole(d, f))
            }
        }
    }

    /// The resamplings [`Self::sample`] takes a `src_w × src_h` source through to a `w × h` output, as the colour NR's
    /// noise model carries them ([`crate::sensor_noise`]): the orientation, the prefilter, then the sample (bilinear, or
    /// Catmull-Rom from process V15: [`WarpFilter`]).
    /// The sample is a [`Resample::Shift`](crate::sensor_noise::Resample::Shift) when the mapping only moves the picture
    /// (each output pixel then reads its source at the same fraction of a pixel; a flip does too), otherwise a phase
    /// spread over the pixel (a rotation, a scale, a lens warp, whose vignetting gain is not carried).
    pub fn noise_steps(&self, src_w: usize, src_h: usize, w: usize, h: usize) -> Vec<crate::sensor_noise::Resample> {
        use crate::sensor_noise::Resample;
        let plan = self.sample_plan(src_w, src_h, w, h);
        let mut steps = Vec::new();
        if self.orient != Orientation::Normal {
            steps.push(Resample::Orient(self.orient));
        }
        if let Some(to) = plan.prefilter {
            steps.push(Resample::Resize { from: (plan.ow, plan.oh), to, filter: self.downscale });
        }
        let cubic = self.filter == WarpFilter::CatmullRomClamped;
        match plan.mode {
            SampleMode::Copy => {}
            SampleMode::Affine(xf) => {
                let [a, b, c, d, e, f] = xf.0;
                let unit = |v: f64| (v.abs() - 1.0).abs() < 1e-9;
                if unit(a) && unit(d) && b.abs() < 1e-9 && c.abs() < 1e-9 {
                    // output pixel x (centre x + 0.5) reads the source at ±(x + 0.5) + e, whose bilinear phase is the
                    // fraction of that minus the half pixel
                    let phase = |s: f64, t: f64| ((0.5 * s + t - 0.5).rem_euclid(1.0)) as f32;
                    let (x, y) = (phase(a, e), phase(d, f));
                    steps.push(if cubic { Resample::ShiftCatmullRom { x, y } } else { Resample::Shift { x, y } });
                } else {
                    steps.push(if cubic { Resample::CatmullRom } else { Resample::Bilinear });
                }
            }
            SampleMode::Warp(_) => steps.push(if cubic { Resample::CatmullRom } else { Resample::Bilinear }),
        }
        steps
    }

    /// Which pixels of a `w × h` output of a `src_w × src_h` source [`Self::sample`] fills from the photo,
    /// when some fall past its edge (lens corrections, perspective) and get [`BLANK`]. `None` when every
    /// pixel shows the photo.
    pub fn coverage(&self, src_w: usize, src_h: usize, w: usize, h: usize) -> Option<Coverage> {
        let (SampleMode::Warp(o2t), Some(warp)) = (self.sample_plan(src_w, src_h, w, h).mode, self.warp.as_ref()) else {
            return None;
        };
        Some(warp.coverage(&o2t, w, h)).filter(|c| !c.is_full())
    }

    /// The source, oriented as this frame's user orientation says: borrowed when that is none (rotating
    /// or flipping makes a copy).
    fn oriented<'a, T: Pixel>(&self, src: &'a Image<T>) -> std::borrow::Cow<'a, Image<T>> {
        if self.orient == Orientation::Normal { std::borrow::Cow::Borrowed(src) } else { std::borrow::Cow::Owned(src.oriented(self.orient)) }
    }

    /// The prologue of every sampling of a `w × h` output ([`Self::sample`], [`Self::try_sample`],
    /// [`Self::sample_alpha`]): `src` oriented, the [`SamplePlan`], and the source prefiltered to the plan's
    /// size with `filter` when the plan shrinks it. `resize_to` is the resize (the failing one reserves its
    /// buffers with `try_reserve`). Kept in one place so a change to the orientation or the prefilter reaches
    /// colour and alpha alike.
    fn prepared<'a, T: Pixel>(
        &self,
        src: &'a Image<T>,
        w: usize,
        h: usize,
        filter: Filter,
        resize_to: impl Fn(&Image<T>, usize, usize, Filter) -> Result<Image<T>, AllocError>,
    ) -> Result<(SamplePlan, std::borrow::Cow<'a, Image<T>>), AllocError> {
        let o = self.oriented(src);
        let plan = self.sample_plan(src.width, src.height, w, h);
        let base = match plan.prefilter {
            Some((nw, nh)) => std::borrow::Cow::Owned(resize_to(&o, nw, nh, filter)?),
            None => o,
        };
        Ok((plan, base))
    }

    /// Sample the source into a `w × h` output buffer: orientation, crop, rotation, flips — one
    /// bilinear resample from a pre-filtered (area-downscaled) copy. The prefilter follows the whole
    /// crop-to-output ratio, so an even shrink never aliases; a strong keystone that compresses part of
    /// the picture more than that ratio is sampled bilinearly there (a quality limit, not a guarantee).
    pub fn sample(&self, src: &Rgb32f, w: usize, h: usize) -> Rgb32f {
        let prepared = self.prepared(src, w, h, self.downscale, |i, w, h, f| Ok(resize(i, w, h, f)));
        infallible(prepared.and_then(|(plan, base)| self.sample_base(base, plan, w, h, |w, h| Ok(Rgb32f::new(w, h)))))
    }

    /// [`Self::sample`] that returns an error instead of aborting when the prefiltered copy or the
    /// `w × h` output can't be had (past [`lcc_raster::MAX_IMAGE_BYTES`] or the allocator's reach):
    /// the buffers are reserved with `try_reserve` before anything is written.
    pub fn try_sample(&self, src: &Rgb32f, w: usize, h: usize) -> Result<Rgb32f, AllocError> {
        let (plan, base) = self.prepared(src, w, h, self.downscale, try_resize)?;
        self.sample_base(base, plan, w, h, Rgb32f::try_new)
    }

    /// [`Frame::sample`] of each of `windows` of this frame at its `full_w × full_h` output size: the
    /// same pixels, with the source oriented and prefiltered once for all of them rather than per window.
    pub fn sample_windows(&self, src: &Rgb32f, full_w: usize, full_h: usize, windows: &[crate::PixelWindow]) -> Vec<Rgb32f> {
        let o = self.oriented(src);
        let plans: Vec<(Frame, SamplePlan)> = windows
            .iter()
            .map(|t| {
                let frame = if (t.w, t.h) == (full_w, full_h) { self.clone() } else { self.window(full_w, full_h, *t) };
                let plan = frame.sample_plan(src.width, src.height, t.w, t.h);
                (frame, plan)
            })
            .collect();
        let mut bases: Vec<((usize, usize), Rgb32f)> = Vec::new();
        for (frame, plan) in &plans {
            if let Some(dims) = plan.prefilter
                && !bases.iter().any(|b| b.0 == dims)
            {
                bases.push((dims, resize(&o, dims.0, dims.1, frame.downscale)));
            }
        }
        plans
            .into_iter()
            .zip(windows)
            .map(|((frame, plan), t)| {
                let base = match plan.prefilter.and_then(|dims| bases.iter().find(|b| b.0 == dims)) {
                    Some(b) => std::borrow::Cow::Borrowed(&b.1),
                    None => std::borrow::Cow::Borrowed(&*o),
                };
                infallible(frame.sample_base(base, plan, t.w, t.h, |w, h| Ok(Rgb32f::new(w, h))))
            })
            .collect()
    }

    /// The sampling of [`Frame::sample`] from the oriented, prefiltered source `base`.
    /// `alloc` makes the `w × h` output buffer.
    fn sample_base(
        &self,
        base: std::borrow::Cow<'_, Rgb32f>,
        plan: SamplePlan,
        w: usize,
        h: usize,
        alloc: impl Fn(usize, usize) -> Result<Rgb32f, AllocError>,
    ) -> Result<Rgb32f, AllocError> {
        let filter = self.filter;
        let affine = |xf: Affine| -> Result<Rgb32f, AllocError> {
            let mut out = alloc(w, h)?;
            par_rows(&mut out.data, w, |y, row| {
                for (x, px) in row.iter_mut().enumerate() {
                    let p = xf.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    *px = filter.sample(&base, p.x as f32, p.y as f32);
                }
            });
            Ok(out)
        };
        match (plan.mode, self.warp.as_ref()) {
            (SampleMode::Copy, _) => Ok(base.into_owned()),
            (SampleMode::Warp(o2t), Some(warp)) => Ok(sample_warped(&base, self.filter, plan.sx, plan.sy, warp, o2t, alloc(w, h)?)),
            // `sample_plan` plans a warp only when there is one; without it the same mapping is affine
            (SampleMode::Warp(o2t), None) => affine(Affine::scale(plan.sx, plan.sy) * o2t),
            (SampleMode::Affine(xf), _) => affine(xf),
        }
    }

    /// [`Self::sample`] for an alpha plane of the same source (`src` the size of its pixels): the
    /// same orientation, prefilter size and mapping, without the lens's vignette gain or per-channel
    /// shifts (alpha follows green). What the mapping brings in from outside the source is 0.
    ///
    /// The prefilter is the pixels' own ([`Frame::downscale`]) except that it never rings: an alpha plane,
    /// a segmentation matte or a film-dust map is a coverage in 0..1, and Lanczos's negative lobes (the
    /// pixels' filter when sharpening judged in the loupe or exporting, [`crate::Downscale`]) put a halo
    /// of values past a soft edge that the clamp below cannot take out. [`ALPHA_PREFILTER`] is used
    /// in its place: the same prefilter size and the same mapping, so the edge sits where the pixels'
    /// edge does within the filters' difference (well under a pixel).
    pub fn sample_alpha(&self, src: &Plane, w: usize, h: usize) -> Plane {
        let filter = self.alpha_filter();
        // (the prefilter's allocation failure is not an error here: a failing resize aborts, as `sample`'s does)
        let prepared = self.prepared(src, w, h, filter, |i, w, h, f| Ok(resize(i, w, h, f)));
        let Ok((plan, base)) = prepared else { return Plane::new(w, h) };
        let mut out = match (plan.mode, self.warp.as_ref()) {
            (SampleMode::Copy, _) => base.into_owned(),
            (SampleMode::Warp(o2t), Some(warp)) => {
                let mut out = Plane::new(w, h);
                par_rows(&mut out.data, w, |y, row| {
                    for (x, px) in row.iter_mut().enumerate() {
                        *px = warp.frame(&o2t, x, y).map_or(0.0, |(_, g)| bilinear_plane(&base, g.x * plan.sx, g.y * plan.sy));
                    }
                });
                out
            }
            (SampleMode::Warp(o2t), None) => sample_alpha_affine(&base, Affine::scale(plan.sx, plan.sy) * o2t, w, h),
            (SampleMode::Affine(xf), _) => sample_alpha_affine(&base, xf, w, h),
        };
        // (even the least ringing filter overshoots a little past 0 and 1)
        for a in &mut out.data {
            *a = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
        }
        out
    }

    /// The prefilter of [`Frame::sample_alpha`]: the pixels' when it does not ring, [`ALPHA_PREFILTER`] when it does.
    pub fn alpha_filter(&self) -> Filter {
        match self.downscale {
            Filter::Lanczos3 => ALPHA_PREFILTER,
            other => other,
        }
    }

    /// The crop rectangle as a quad in normalized oriented coordinates (for overlays).
    pub fn crop_quad_norm(&self) -> [Point; 4] {
        let r = self.crop.rect_px(self.ow, self.oh);
        let back = Affine::rotate_about(-self.crop.angle.to_radians(), Point::new(self.ow / 2.0, self.oh / 2.0));
        r.corners().map(|p| {
            let q = back.apply(p);
            Point::new(q.x / self.ow, q.y / self.oh)
        })
    }
}

/// How a render resamples its source (see [`Frame::sample_plan`]).
#[derive(Clone, Debug)]
pub struct SamplePlan {
    /// Oriented source size.
    pub ow: usize,
    pub oh: usize,
    /// Size of the prefilter ([`Frame::downscale`]: area downscale before the bilinear resample), if any.
    pub prefilter: Option<(usize, usize)>,
    /// Oriented-source px → prefiltered px.
    pub sx: f64,
    pub sy: f64,
    pub mode: SampleMode,
}

#[derive(Clone, Debug)]
pub enum SampleMode {
    /// The (prefiltered) oriented source is the output.
    Copy,
    /// Bilinear through this affine (output px → prefiltered px).
    Affine(Affine),
    /// Through the warp; the affine maps output px → transformed px.
    Warp(Affine),
}

/// The perspective homography of the settings (Upright, then the manual Transform sliders), lens-corrected →
/// transformed, in centred coordinates.
pub fn perspective(s: &DevelopSettings, ow: f64, oh: f64) -> Homography {
    if !s.section_enabled("geometry") {
        return Homography::IDENTITY;
    }
    crate::transform::manual(&s.geometry).mul(&crate::upright::homography(&s.geometry, ow, oh))
}

/// The image of a [`Frame::sample_base`] whose allocator never fails ([`Rgb32f::new`]).
fn infallible(r: Result<Rgb32f, AllocError>) -> Rgb32f {
    r.unwrap_or_else(|_| Rgb32f::new(0, 0))
}

/// One resample through the warp: `o2t` maps output px → transformed px, the warp maps those to source px
/// (scaled by `sx, sy` into `base`). `out` is the `w × h` output buffer.
fn sample_warped(base: &Rgb32f, filter: WarpFilter, sx: f64, sy: f64, wp: &Warp, o2t: Affine, mut out: Rgb32f) -> Rgb32f {
    let w = out.width;
    let per_channel = wp.per_channel();
    let gain = wp.has_gain();
    par_rows(&mut out.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let Some((c, g)) = wp.frame(&o2t, x, y) else {
                *px = BLANK;
                continue;
            };
            let mut v = filter.sample(base, (g.x * sx) as f32, (g.y * sy) as f32);
            if per_channel {
                for ch in [0usize, 2] {
                    let q = wp.corrected_to_source(c, ch);
                    v[ch] = filter.sample_channel(base, (q.x * sx) as f32, (q.y * sy) as f32, ch);
                }
            }
            if gain {
                let k = wp.gain(g);
                v = v.map(|c| c * k);
            }
            *px = v;
        }
    });
    out
}

fn sample_alpha_affine(base: &Plane, xf: Affine, w: usize, h: usize) -> Plane {
    let mut out = Plane::new(w, h);
    par_rows(&mut out.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let p = xf.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            *px = alpha_at(base, p.x, p.y);
        }
    });
    out
}

/// Bilinear alpha at pixel coordinates `(x, y)` of `a`; 0 off the image, which (as for a warp,
/// `Warp::edges`) has a half-pixel margin, where its edge pixels extend.
fn alpha_at(a: &Plane, x: f64, y: f64) -> f32 {
    const MARGIN: f64 = 0.5;
    let (w, h) = (a.width as f64, a.height as f64);
    if !(x >= -MARGIN && y >= -MARGIN && x <= w + MARGIN && y <= h + MARGIN) {
        return 0.0;
    }
    bilinear_plane(a, x, y)
}

/// Bilinear sample of `a` at pixel coordinates `(x, y)`, reading the edge pixel past the edge (as
/// `Rgb32f::sample_bilinear` does); 0 for an empty plane or a coordinate that is not finite.
pub(crate) fn bilinear_plane(a: &Plane, x: f64, y: f64) -> f32 {
    if a.data.is_empty() || !x.is_finite() || !y.is_finite() {
        return 0.0;
    }
    let (w, h) = (a.width as f64, a.height as f64);
    let (fx, fy) = (x.clamp(-1.0, w + 1.0) - 0.5, y.clamp(-1.0, h + 1.0) - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
    let at = |xi: f64, yi: f64| a.get_clamped(xi as isize, yi as isize);
    let top = at(x0, y0) + (at(x0 + 1.0, y0) - at(x0, y0)) * tx;
    let bot = at(x0, y0 + 1.0) + (at(x0 + 1.0, y0 + 1.0) - at(x0, y0 + 1.0)) * tx;
    top + (bot - top) * ty
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #2555: a turned crop rect of 0..1000 (from a sidecar or an agent) made the native size
    /// of a 6000 × 4000 photo ~2.4·10¹³ pixels, which a full-size export allocated.
    #[test]
    fn a_crop_far_past_the_photo_keeps_the_native_size_near_the_source() {
        let mut s = DevelopSettings::default();
        s.crop.geometry = lcc_geom::CropGeometry { rect: lcc_geom::Rect::new(0.0, 0.0, 1000.0, 1000.0), angle: 5.0 };
        let (w, h) = crate::native_output_size(6000, 4000, &s, None);
        assert!(w <= 12_000.0 && h <= 8_000.0, "{w} x {h}");
        // an untouched photo is its own size
        assert_eq!(crate::native_output_size(6000, 4000, &DevelopSettings::default(), None), (6000.0, 4000.0));
    }

    #[test]
    fn default_frame_is_identity() {
        let s = DevelopSettings::default();
        let f = Frame::new(300, 200, &s, true);
        assert_eq!(f.fit(3000, 3000), (3000, 2000));
        let m = f.out_to_norm(300, 200);
        let p = m.apply(Point::new(150.0, 100.0));
        assert!((p.x - 0.5).abs() < 1e-9 && (p.y - 0.5).abs() < 1e-9);
        assert!((f.px_per_long(300) - 300.0).abs() < 1e-9);
    }

    #[test]
    fn rotation_swaps_aspect() {
        let s = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
        let f = Frame::new(300, 200, &s, true);
        assert_eq!(f.fit(1000, 1000), (667, 1000));
    }

    #[test]
    fn crop_changes_aspect_and_mapping() {
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = Rect::new(0.5, 0.0, 1.0, 1.0);
        let f = Frame::new(400, 200, &s, true);
        assert_eq!(f.fit(1000, 1000), (1000, 1000));
        let p = f.out_to_norm(100, 100).apply(Point::new(0.0, 0.0));
        assert!((p.x - 0.5).abs() < 1e-9 && p.y.abs() < 1e-9);
        let back = f.norm_to_out(100, 100).apply(Point::new(0.75, 0.5));
        assert!((back.x - 50.0).abs() < 1e-6 && (back.y - 50.0).abs() < 1e-6);
    }

    /// A crop of no size (or under a pixel wide) gave a NaN or infinite aspect; each side now
    /// counts as at least one source pixel.
    #[test]
    fn degenerate_crops_have_a_finite_aspect() {
        let mut s = DevelopSettings::default();
        for (rect, want) in [
            (Rect::new(0.5, 0.5, 0.5, 0.5), 1.0),
            (Rect::new(0.0, 0.0, 1e-9, 1.0), 1.0 / 200.0),
            (Rect::new(0.0, 0.5, 1.0, 0.5), 400.0),
            (Rect::new(0.25, 0.0, 0.75, 1.0), 1.0),
        ] {
            s.crop.geometry.rect = rect;
            let f = Frame::new(400, 200, &s, true);
            assert!((f.aspect() - want).abs() < 1e-9, "{rect:?}: {}", f.aspect());
            let (w, h) = f.fit(1000, 1000);
            assert!((1..=1000).contains(&w) && (1..=1000).contains(&h), "{rect:?}: {w}×{h}");
        }
    }

    /// A crop of no width (from an agent or a sidecar) gives a finite scale: `px_per_long` divided by the crop's width,
    /// 0, and every radius a render sizes from it was infinite. Ordinary crops are as before.
    #[test]
    fn a_crop_of_no_width_has_a_finite_scale() {
        let mut s = DevelopSettings::default();
        let plain = Frame::new(400, 200, &s, true);
        assert!((plain.px_per_long(400) - 400.0).abs() < 1e-9);
        for rect in [Rect::new(0.5, 0.0, 0.5, 1.0), Rect::new(0.0, 0.0, 1e-9, 1.0), Rect::new(0.25, 0.0, 0.75, 1.0)] {
            s.crop.geometry.rect = rect;
            let f = Frame::new(400, 200, &s, true);
            let k = f.px_per_long(100);
            assert!(k.is_finite() && k > 0.0, "{rect:?}: {k}");
        }
        // the half-width crop: 100 output px over 200 source px of a 400 px long edge
        assert!((Frame::new(400, 200, &s, true).px_per_long(100) - 200.0).abs() < 1e-9);
    }

    #[test]
    fn flip_mirrors() {
        let mut s = DevelopSettings::default();
        s.crop.flip_h = true;
        let src = Rgb32f::from_fn(4, 1, |x, _| [x as f32, 0.0, 0.0]);
        let f = Frame::new(4, 1, &s, true);
        let out = f.sample(&src, 4, 1);
        assert!((out.get(0, 0)[0] - 3.0).abs() < 1e-5);
        assert!((out.get(3, 0)[0] - 0.0).abs() < 1e-5);
    }

    /// The crop tool shows the crop Constrain Crop applies: the box `constrained_crop` gives on the
    /// uncropped frame is the one the render's frame crops to (no white wedges after Upright).
    #[test]
    fn the_crop_tool_shows_the_constrained_crop() {
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 40.0;
        s.geometry.constrain_crop = true;
        let render = Frame::new(600, 400, &s, true);
        let tool = Frame::new(600, 400, &s, false);
        let shown = tool.constrained_crop(s.crop.geometry, true);
        assert_eq!(shown, render.crop);
        assert!(shown.rect.width() < 1.0 - 1e-3, "the warp pulls the box in: {shown:?}");
        // without a warp, nothing changes
        let plain = DevelopSettings::default();
        assert_eq!(Frame::new(600, 400, &plain, false).constrained_crop(plain.crop.geometry, true), plain.crop.geometry);
    }

    /// The crop tool's uncropped frame keeps the flips: Flip H / Flip V show while cropping, and
    /// screen points map back through the mirror (the crop box is drawn and dragged right).
    #[test]
    fn uncropped_frame_keeps_the_flips() {
        let mut s = DevelopSettings::default();
        s.crop.flip_h = true;
        s.crop.flip_v = true;
        s.crop.geometry.rect = Rect::new(0.1, 0.2, 0.6, 0.9);
        let src = Rgb32f::from_fn(4, 2, |x, y| [x as f32, y as f32, 0.0]);
        let f = Frame::new(4, 2, &s, false);
        let out = f.sample(&src, 4, 2);
        assert!((out.get(0, 0)[0] - 3.0).abs() < 1e-5 && (out.get(0, 0)[1] - 1.0).abs() < 1e-5, "{:?}", out.get(0, 0));
        assert!((out.get(3, 1)[0] - 0.0).abs() < 1e-5 && (out.get(3, 1)[1] - 0.0).abs() < 1e-5, "{:?}", out.get(3, 1));
        // the whole image, mirrored: output top-left is the image's bottom-right
        let p = f.out_to_norm(400, 200).apply(Point::new(0.0, 0.0));
        assert!((p.x - 1.0).abs() < 1e-9 && (p.y - 1.0).abs() < 1e-9, "{p:?}");
    }

    /// A box that is the frame's aspect up to rounding (an export size) is the size, not fitted again: fitting rounds
    /// twice and lost a pixel of an edge that was asked for. The window is half a pixel either way: a box a pixel off
    /// the aspect (two pixels of the long side off) is still the box, one past it is fitted.
    #[test]
    fn a_box_of_the_frames_aspect_up_to_rounding_is_the_size() {
        let f = Frame::new(6000, 4000, &DevelopSettings::default(), true); // 3:2
        // below the window: (2000 − ½) / 1.5 = 1333 > 1332 + ½ → fitted
        assert_eq!(f.fit(2000, 1332), (1998, 1332));
        // inside it, both ends: the box itself
        assert_eq!(f.fit(2000, 1333), (2000, 1333));
        assert_eq!(f.fit(2000, 1334), (2000, 1334), "a fit would give 1333 rows");
        // above it: (2000 + ½) / 1.5 = 1333.67 < 1335 − ½ → fitted
        assert_eq!(f.fit(2000, 1335), (2000, 1333));
        // a frame a hair narrower than 3:2 (a raw's default crop in floats): 1333 × 1.5 is just under 1999.5, and
        // fitting into the box would give 1999 columns for 2000 asked
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = Rect::new(0.0, 0.0, 1.0 - 1e-9, 1.0);
        let hair = Frame::new(6000, 4000, &s, true);
        assert_eq!(hair.fit(2000, 1333), (2000, 1333));
        // the window's ends are inclusive (on 3:1 they are exact in f64): 302 × 100 and 298 × 100 sit on them, and a pixel
        // more either way is a fit
        let wide = Frame::new(600, 200, &DevelopSettings::default(), true);
        assert_eq!(wide.fit(302, 100), (302, 100), "(302 − ½) / 3 = 100 + ½");
        assert_eq!(wide.fit(298, 100), (298, 100), "(298 + ½) / 3 = 100 − ½");
        assert_eq!(wide.fit(303, 100), (300, 100));
        assert_eq!(wide.fit(297, 100), (297, 99));
    }

    /// The crop is pulled in about its centre, but never below 2 % of its size: a warp that puts even the centre
    /// outside the photo (an Upright translation far off it) leaves a small crop, not a crop of no size.
    #[test]
    fn constrain_crop_never_shrinks_below_two_percent() {
        let mut s = DevelopSettings::default();
        s.geometry.upright = lcc_develop::Upright::Vertical;
        // lens-corrected → transformed, centred units of half the long edge: the centre lands 3 long edges away
        s.geometry.upright_transform = Some(Homography([1.0, 0.0, 6.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]));
        s.geometry.constrain_crop = true;
        let f = Frame::new(600, 400, &s, true);
        let w = f.crop.rect.width();
        assert!((w - 0.02).abs() < 1e-9, "the crop is {w} wide");
        assert!((f.crop.rect.height() - 0.02).abs() < 1e-9);
        // a warp that fits at a larger crop is not held to the floor: the keystone's crop is well above it
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 40.0;
        s.geometry.constrain_crop = true;
        let k = Frame::new(600, 400, &s, true).crop.rect.width();
        assert!(k > 0.2 && k < 0.98, "{k}");
    }

    /// A request box far beyond the photo comes back at the render pixel ceiling instead of the
    /// 2e10 px the caller asked for (which the render then allocated, aborting the process;
    /// issue #3320): 200000×100000 lands at exactly 512 megapixels.
    #[test]
    fn an_oversized_box_is_clamped_to_the_pixel_ceiling() {
        let s = DevelopSettings::default();
        let f = Frame::new(8, 4, &s, true); // 2:1, 32 px of its own
        let (w, h) = f.fit(200_000, 100_000);
        assert!((w as i64 - 32_000).abs() <= 1 && (h as i64 - 16_000).abs() <= 1, "{w}×{h}");
        assert!((w * h) as f64 <= MAX_RENDER_PIXELS * 1.001, "{} px", w * h);
        assert!(((w as f64) / (h as f64) - 2.0).abs() < 0.01, "the frame's 2:1 aspect: {w}×{h}");
    }

    /// A `usize::MAX` box used to overflow the byte count in usize before the allocation could
    /// even fail (debug builds panicked at the multiply). The sizing is all f64 now and the
    /// ceiling wins.
    #[test]
    fn a_usize_max_box_clamps_without_overflow() {
        let s = DevelopSettings::default();
        let f = Frame::new(8, 4, &s, true);
        let (w, h) = f.fit(usize::MAX, usize::MAX);
        assert!((1..=100_000).contains(&w) && (1..=100_000).contains(&h), "{w}×{h}");
        assert!((w * h) as f64 <= MAX_RENDER_PIXELS * 1.001, "{} px", w * h);
        assert!(((w as f64) / (h as f64) - 2.0).abs() < 0.01, "the frame's 2:1 aspect: {w}×{h}");
    }

    /// Every size the ceiling allows is returned exactly as before: a large-but-legal enlargement
    /// (2e8 px < 5.12e8) passes through untouched.
    #[test]
    fn a_legal_request_is_returned_unchanged() {
        let s = DevelopSettings::default();
        let f = Frame::new(8, 4, &s, true);
        assert_eq!(f.fit(20_000, 10_000), (20_000, 10_000));
        assert_eq!(f.fit(1000, 500), (1000, 500));
        assert_eq!(f.fit(3000, 3000), (3000, 1500));
        assert_eq!(f.fit(1, 1), (1, 1));
    }

    /// A photo with more than 512 megapixels of its own is never held below its own size (a Frame
    /// is pure math: building one allocates no pixels), and an enlargement past its own size stops
    /// at its own size, not the ceiling.
    #[test]
    fn a_frame_larger_than_the_ceiling_is_not_clamped_below_its_own_size() {
        let s = DevelopSettings::default();
        let f = Frame::new(400_000_000, 200_000_000, &s, true); // 8e16 px of its own
        assert_eq!(f.fit(400_000_000, 200_000_000), (400_000_000, 200_000_000));
        assert_eq!(f.fit(800_000_000, 400_000_000), (400_000_000, 200_000_000));
    }

    /// The crop rectangle comes from settings (a sidecar, a preset, `develop.merge`,
    /// `render --settings`), and a turned crop is deliberately left unclipped to 0..1
    /// (`DevelopSettings::keep_in_range`), so a hostile or typo'd one can name more pixels than the
    /// photo has. It must not lift the ceiling with them: the exemption stops at the photo's area,
    /// so the fit below lands at 512 megapixels, not at the ~2 gigapixels the crop names.
    #[test]
    fn an_out_of_bounds_crop_cannot_lift_the_ceiling_past_the_photo() {
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = Rect::new(-4_000.0, -4_000.0, 4_001.0, 4_001.0); // ~2e9 px "of its own"
        s.crop.geometry.angle = 5.0;
        let f = Frame::new(8, 4, &s, true);
        let (w, h) = f.fit(200_000, 100_000);
        // `Frame::new` bounds the turned crop to the photo first, so its aspect is the bounded
        // crop's, not the 2:1 of the photo; the fit keeps that aspect and lands on the ceiling
        let got = w as f64 / h as f64;
        assert!((got - f.aspect()).abs() / f.aspect() < 1e-3, "{w}×{h} vs aspect {}", f.aspect());
        assert!((w * h) as f64 >= MAX_RENDER_PIXELS * 0.99, "{} px: held below the ceiling", w * h);
        assert!((w * h) as f64 <= MAX_RENDER_PIXELS * 1.001, "{} px", w * h);
    }

    /// A straightened crop may be wider than the photo itself while its corners still lie inside
    /// it: 54000×13000 at 45° fits a 48000×48000 photo (702 megapixels of its own). The exemption
    /// is the photo's *area*, so this native render is returned as asked, not shrunk by a clamped
    /// side.
    #[test]
    fn a_straightened_crop_wider_than_the_photo_keeps_its_native_size() {
        let mut s = DevelopSettings::default();
        let (rw, rh) = (1.125, 13_000.0 / 48_000.0);
        s.crop.geometry.rect = Rect::new(0.5 - rw / 2.0, 0.5 - rh / 2.0, 0.5 + rw / 2.0, 0.5 + rh / 2.0);
        s.crop.geometry.angle = 45.0;
        let f = Frame::new(48_000, 48_000, &s, true);
        assert_eq!(f.fit(54_000, 13_000), (54_000, 13_000));
    }

    const ALL_ORIENTATIONS: [Orientation; 8] = [
        Orientation::Normal,
        Orientation::Rotate90,
        Orientation::Rotate180,
        Orientation::Rotate270,
        Orientation::FlipH,
        Orientation::Transverse,
        Orientation::FlipV,
        Orientation::Transpose,
    ];

    /// The settings every coordinate-chain test below runs under: each flip combination, each orientation, and each kind
    /// of warp (a lens's distortion, a Transform keystone with a turn, both with an angled crop).
    fn chain_cases() -> Vec<(String, DevelopSettings, bool)> {
        let warps: [(&str, fn(&mut DevelopSettings)); 4] = [
            ("no warp", |_| {}),
            ("lens distortion", |s| s.optics.distortion = 60.0),
            ("transform", |s| {
                s.geometry.vertical = 35.0;
                s.geometry.horizontal = -20.0;
                s.geometry.rotate = 5.0;
            }),
            ("both, cropped", |s| {
                s.optics.distortion = -50.0;
                s.geometry.vertical = 25.0;
                s.crop.geometry.rect = Rect::new(0.1, 0.15, 0.85, 0.9);
                s.crop.geometry.angle = 3.0;
            }),
        ];
        let mut out = Vec::new();
        for (wname, warp) in warps {
            for o in ALL_ORIENTATIONS {
                for (fh, fv) in [(false, false), (true, false), (false, true), (true, true)] {
                    let mut s = DevelopSettings { orientation: o, ..Default::default() };
                    s.crop.flip_h = fh;
                    s.crop.flip_v = fv;
                    warp(&mut s);
                    // (only the crop-carrying case is drawn cropped; the others are the whole photo)
                    let cropped = wname == "both, cropped";
                    out.push((format!("{wname}, {o:?}, flip h {fh} v {fv}"), s, cropped));
                }
            }
        }
        out
    }

    /// The user orientation is undone the way the raster's own `oriented` did it, for each of the eight, and
    /// `source_to_photo` undoes that (it replaced a hand-written copy in the red-eye detector).
    #[test]
    fn photo_to_source_undoes_every_orientation_the_way_the_raster_did() {
        let img = Rgb32f::from_fn(5, 3, |x, y| [x as f32, y as f32, 0.0]);
        for o in ALL_ORIENTATIONS {
            let f = Frame::new(5, 3, &DevelopSettings { orientation: o, ..Default::default() }, false);
            let r = img.oriented(o);
            for y in 0..r.height {
                for x in 0..r.width {
                    let n = Point::new((x as f64 + 0.5) / r.width as f64, (y as f64 + 0.5) / r.height as f64);
                    let s = f.photo_to_source(n);
                    let (sx, sy) = ((s.x * 5.0) as usize, (s.y * 3.0) as usize);
                    assert_eq!(r.get(x, y), img.get(sx, sy), "{o:?} at {x},{y}");
                    let back = f.source_to_photo(s);
                    assert!((back.x - n.x).abs() < 1e-12 && (back.y - n.y).abs() < 1e-12, "{o:?}");
                }
            }
        }
    }

    /// An output position maps to the source it reads and back to itself, under every flip, orientation and warp: the
    /// round trip is the identity within a hundredth of a pixel (the Newton inverse of the warp), and the mapping
    /// is the one the sampler draws with (a source whose pixels hold their own position shows, at each output pixel, the
    /// position `out_to_source` names for it).
    #[test]
    fn output_to_source_and_back_is_the_identity_and_names_what_the_sampler_reads() {
        let (sw, sh) = (240usize, 160usize);
        let src = Rgb32f::from_fn(sw, sh, |x, y| [(x as f32 + 0.5) / sw as f32, (y as f32 + 0.5) / sh as f32, 0.0]);
        let mut drawn = 0;
        for (name, s, cropped) in chain_cases() {
            let f = Frame::new(sw, sh, &s, cropped);
            let (nw, nh) = f.native_size();
            let (w, h) = ((nw.round() as usize).max(8), (nh.round() as usize).max(8));
            let (to_src, to_out) = (f.out_to_source(w, h), f.source_to_out(w, h));
            let out = f.sample(&src, w, h);
            for j in 1..12 {
                for i in 1..12 {
                    let p = Point::new(w as f64 * i as f64 / 12.0, h as f64 * j as f64 / 12.0);
                    let Some(q) = to_src(p) else { panic!("{name}: no source for {p:?}") };
                    let back = to_out(q).unwrap_or_else(|| panic!("{name}: {q:?} does not come back"));
                    assert!((back.x - p.x).hypot(back.y - p.y) < 0.01, "{name}: {p:?} -> {q:?} -> {back:?}");
                    // the pixel that holds p shows the source's own position there, when p is on the photo
                    let (px, py) = ((p.x - 0.5).round() as usize, (p.y - 0.5).round() as usize);
                    let c = Point::new(px as f64 + 0.5, py as f64 + 0.5);
                    let Some(s) = to_src(c) else { continue };
                    if (0.02..0.98).contains(&s.x) && (0.02..0.98).contains(&s.y) {
                        let v = out.get(px, py);
                        assert!(
                            (f64::from(v[0]) - s.x).abs() < 2e-3 && (f64::from(v[1]) - s.y).abs() < 2e-3,
                            "{name}: pixel {px},{py} shows {v:?}, the mapping says {s:?}"
                        );
                        drawn += 1;
                    }
                }
            }
        }
        // (the check above is not vacuous: most pixels of most cases are on the photo)
        assert!(drawn > 3000, "{drawn} pixels compared");
    }

    /// The per-pixel reader and the continuous mapping say the same thing, and blank canvas is `None` unless the
    /// caller asks for the canvas past the edge (a keystone leaves the corners of the output blank).
    #[test]
    fn a_pixels_reading_of_the_photo_is_the_continuous_mapping_and_blank_canvas_has_none() {
        let (sw, sh) = (240usize, 160usize);
        for (name, s, cropped) in chain_cases().into_iter().step_by(5) {
            let f = Frame::new(sw, sh, &s, cropped);
            let (nw, nh) = f.native_size();
            let (w, h) = ((nw.round() as usize).max(8), (nh.round() as usize).max(8));
            let (o2t, to_src) = (f.out_to_oriented(w, h), f.out_to_source(w, h));
            for (x, y) in [(w / 2, h / 2), (w / 5, h / 3), (w - 3, 2), (1, h - 2)] {
                let c = Point::new(x as f64 + 0.5, y as f64 + 0.5);
                let want = to_src(c).unwrap_or_else(|| panic!("{name}"));
                if let Some((g, gain)) = f.out_pixel_to_photo(&o2t, x, y, false) {
                    let got = f.photo_to_source(Point::new(g.x / f.ow, g.y / f.oh));
                    assert!((got.x - want.x).abs() < 1e-9 && (got.y - want.y).abs() < 1e-9, "{name}: {got:?} vs {want:?}");
                    assert_eq!(gain, 1.0, "{name}: a warp without vignetting has no gain");
                }
                // past the edge (and on it) the reader may only differ by saying `Some` where the plain one says `None`
                let past = f.out_pixel_to_photo(&o2t, x, y, true).expect("a finite position");
                let got = f.photo_to_source(Point::new(past.0.x / f.ow, past.0.y / f.oh));
                assert!((got.x - want.x).abs() < 1e-9 && (got.y - want.y).abs() < 1e-9, "{name}");
            }
        }
        // a keystone that leaves the corners blank: the corner pixel reads no photo, and the fill's reader places it anyway
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 60.0;
        s.geometry.rotate = 12.0;
        let f = Frame::new(sw, sh, &s, false);
        let o2t = f.out_to_oriented(sw, sh);
        let blank = [(0, 0), (sw - 1, 0), (0, sh - 1), (sw - 1, sh - 1)]
            .into_iter()
            .filter(|&(x, y)| f.out_pixel_to_photo(&o2t, x, y, false).is_none())
            .count();
        assert!(blank >= 2, "these settings leave blank corners: {blank}");
        assert!([(0, 0), (sw - 1, 0), (0, sh - 1), (sw - 1, sh - 1)].into_iter().all(|(x, y)| f.out_pixel_to_photo(&o2t, x, y, true).is_some()));
    }

    /// The box a rectangle of the photo covers in the render holds every pixel that shows it (the sides of a box bow out under
    /// a lens, a keystone and a turn: walked, not just the corners), is mirrored by the flips and is not a box for a rectangle
    /// that is not a number.
    #[test]
    fn a_photo_rectangle_maps_to_the_box_that_holds_what_shows_it() {
        let (w, h) = (400usize, 300usize);
        let rect = [0.05, 0.02, 0.95, 0.12];
        for (name, s, _) in chain_cases() {
            let f = Frame::new(w, h, &s, false);
            let (nw, nh) = f.native_size();
            let (ow, oh) = (nw.round() as usize, nh.round() as usize);
            let Some(m) = f.photo_rect_in_output(rect, ow, oh) else { continue };
            let [x0, y0, x1, y1] = m.bounds;
            let to_photo = f.for_mask(true).out_to_mask(ow, oh);
            for y in 0..oh {
                for x in 0..ow {
                    let n = to_photo.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    if m.complete && n.x >= rect[0] && n.x <= rect[2] && n.y >= rect[1] && n.y <= rect[3] {
                        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                        assert!(
                            px >= x0 - 1.0 && px <= x1 + 1.0 && py >= y0 - 1.0 && py <= y1 + 1.0,
                            "{name}: pixel ({x}, {y}) shows the rectangle, box {:?}",
                            m.bounds
                        );
                    }
                }
            }
        }
        // a strong lens bows the strip's middle out past its corners: the walked box is taller than the corners' box
        let mut s = DevelopSettings::default();
        s.optics.distortion = -100.0;
        let f = Frame::new(w, h, &s, false);
        let m = f.photo_rect_in_output(rect, w, h).expect("on the render");
        let to_out = f.for_mask(true).mask_to_out(w, h);
        let corners: Vec<Point> = [(0, 1), (2, 1), (0, 3), (2, 3)].iter().filter_map(|(i, j)| to_out(Point::new(rect[*i], rect[*j]))).collect();
        let corner_top = corners.iter().map(|p| p.y).fold(f64::MAX, f64::min);
        assert!(m.bounds[1] < corner_top - 0.5, "the top edge bows out: {} vs {}", m.bounds[1], corner_top);
        // the flips mirror it
        let plain = Frame::new(w, h, &DevelopSettings::default(), false).photo_rect_in_output(rect, w, h).unwrap().bounds;
        let mut flip = DevelopSettings::default();
        flip.crop.flip_h = true;
        flip.crop.flip_v = true;
        let mirrored = Frame::new(w, h, &flip, false).photo_rect_in_output(rect, w, h).unwrap().bounds;
        let (fw, fh) = (w as f64, h as f64);
        for (a, b) in [(plain[0], fw - mirrored[2]), (plain[2], fw - mirrored[0]), (plain[1], fh - mirrored[3]), (plain[3], fh - mirrored[1])] {
            assert!((a - b).abs() < 1e-6, "{plain:?} vs {mirrored:?}");
        }
        // not a number: no box
        assert!(f.photo_rect_in_output([f64::NAN; 4], w, h).is_none());
        // part of the outline that cannot be placed: a box of the rest, said to be incomplete
        assert!(f.photo_rect_in_output([0.1, 0.1, f64::NAN, 0.2], w, h).is_some_and(|m| !m.complete));
        assert!(f.photo_rect_in_output(rect, w, h).is_some_and(|m| m.complete));
    }

    /// A position of the transformed image (where spots and red eye are stored) maps to the source and back; flips do not
    /// enter it (they are on the output, not on the transformed image), the user orientation and the warp do.
    #[test]
    fn transformed_positions_map_to_the_source_and_back_and_ignore_the_flips() {
        for (name, s, _) in chain_cases() {
            let f = Frame::new(240, 160, &s, false);
            let mut unflipped = s.clone();
            unflipped.crop.flip_h = false;
            unflipped.crop.flip_v = false;
            let g = Frame::new(240, 160, &unflipped, false);
            for p in [Point::new(0.5, 0.5), Point::new(0.2, 0.3), Point::new(0.8, 0.7), Point::new(0.05, 0.9)] {
                let q = f.transformed_to_source(p);
                assert_eq!(q, g.transformed_to_source(p), "{name}: flips are on the output");
                let back = f.source_to_transformed(q).unwrap_or_else(|| panic!("{name}: {q:?} does not come back"));
                assert!((back.x * f.ow - p.x * f.ow).hypot(back.y * f.oh - p.y * f.oh) < 0.01, "{name}: {p:?} -> {q:?} -> {back:?}");
            }
        }
        // a quarter turn puts the transformed image's top-left at the stored image's bottom-left
        let s = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
        let p = Frame::new(400, 300, &s, false).transformed_to_source(Point::new(0.0, 0.0));
        assert!(p.x.abs() < 1e-9 && (p.y - 1.0).abs() < 1e-9, "{p:?}");
        // far outside a strong warp the inverse says so instead of guessing
        let mut s = DevelopSettings::default();
        s.optics.distortion = 100.0;
        s.geometry.vertical = -100.0;
        s.geometry.horizontal = -100.0;
        let f = Frame::new(240, 160, &s, false);
        assert!(f.source_to_transformed(Point::new(f64::NAN, 0.5)).is_none());
    }
}

/// [`Frame::photo_to_source`] for the user orientation `o` (a frame's [`Frame::orient`]).
pub fn photo_to_source(o: Orientation, p: Point) -> Point {
    let (x, y) = o.inverse().map(p.x, p.y, 1.0, 1.0);
    Point::new(x, y)
}

/// [`Frame::source_to_photo`] for the user orientation `o`.
pub fn source_to_photo(o: Orientation, p: Point) -> Point {
    let (x, y) = o.map(p.x, p.y, 1.0, 1.0);
    Point::new(x, y)
}

/// Mask coordinates `n` (on the photo before `warp`, normalized to `ow × oh`) → normalized
/// transformed coordinates. A point the warp can't invert (far outside a strong one) stays put.
fn mask_to_norm(warp: Option<&Warp>, ow: f64, oh: f64, n: Point) -> Point {
    match warp.and_then(|w| w.from_source(Point::new(n.x * ow, n.y * oh))) {
        Some(t) => Point::new(t.x / ow, t.y / oh),
        None => n,
    }
}

/// Steps along each side of a rectangle that [`Frame::photo_rect_in_output`] maps.
pub const RECT_WALK_STEPS: usize = 24;

/// A rectangle of the photo as it shows in a render ([`Frame::photo_rect_in_output`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MappedRect {
    /// `[x0, y0, x1, y1]`: the bounds of the mapped outline, in output pixels.
    pub bounds: [f64; 4],
    /// Every point of the outline could be placed; otherwise `bounds` hold only the points that could.
    pub complete: bool,
}

/// Output pixel → mask coordinates of a frame ([`Frame::out_to_mask`]).
#[derive(Clone, Debug)]
pub struct MaskMap {
    o2t: Affine,
    to_norm: Affine,
    ow: f64,
    oh: f64,
    warp: Option<Warp>,
}

impl MaskMap {
    /// The mask coordinates at output position `p` (px; pixel centres at `x + 0.5`).
    #[inline]
    pub fn apply(&self, p: Point) -> Point {
        match &self.warp {
            Some(w) => {
                let s = w.to_source(self.o2t.apply(p), 1);
                Point::new(s.x / self.ow, s.y / self.oh)
            }
            None => self.to_norm.apply(p),
        }
    }
}
