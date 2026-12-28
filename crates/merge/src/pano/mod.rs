//! Panorama stitching.
//!
//! 1. Features ([`crate::features`]) on each frame at ≤ 1000 px, pairwise matching and RANSAC
//!    homographies, largest connected set ([`camera`]).
//! 2. Camera rotations + focal lengths: initialised from the homographies, bundle-adjusted,
//!    straightened ([`camera`]).
//! 3. Projection: spherical, cylindrical or perspective (rectilinear), or chosen automatically
//!    from the field of view ([`choose_projection`]).
//! 4. Exposure compensation: EXIF exposure, then a gain and a black offset per image solved from
//!    every overlap ([`compensate_exposure`]): Brown & Lowe's gain compensation extended to an
//!    offset, so the veiling flare of frames facing the sun (light added, not multiplied) is taken
//!    out too instead of leaving their shadows lifted next to the other frames'.
//! 5. Seams: each canvas pixel belongs to the image whose centre-weighted feather weight is
//!    highest there (Voronoi-like seams away from image borders); what one gain and offset per frame
//!    leave there (the sky's gradient, flare growing towards the sun) is leveled on a coarse grid
//!    ([`level`]); multi-band blending in log space ([`blend`]).
//! 6. Boundary warp, auto crop, fill edges ([`finish`]).

pub mod blend;
pub mod camera;
pub mod finish;
mod level;
pub mod project;
mod vignette;

use lcc_raster::{Plane, Rgb32f};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub use project::Projection;

use crate::frame::{ColourKind, Frame, FrameColor, consensus_multipliers};
use crate::linalg;
use crate::{MergeError, Progress, Result, check};
use blend::{Blender, Buf, push_pull};
use camera::Camera;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PanoOptions {
    pub projection: Projection,
    /// 0..100.
    pub boundary_warp: f64,
    pub auto_crop: bool,
    pub fill_edges: bool,
    /// Output size limit (megapixels); the panorama is scaled down to fit. At most
    /// [`MAX_MEGAPIXELS`] (the default: the photos' own resolution).
    pub max_megapixels: f64,
}

impl Default for PanoOptions {
    fn default() -> Self {
        PanoOptions { projection: Projection::Auto, boundary_warp: 0.0, auto_crop: false, fill_edges: false, max_megapixels: MAX_MEGAPIXELS }
    }
}

/// The largest panorama, in megapixels (Lightroom's limit too); a bigger one is scaled down.
pub const MAX_MEGAPIXELS: f64 = 512.0;

/// The camera's white in `f`'s units, scaled to luminance 1: what a flare offset adds in proportion to
/// ([`Frame::camera_neutral`]; grey for linear colour or an unknown white).
fn flare_white(f: &Frame) -> [f32; 3] {
    let n = f.camera_neutral().unwrap_or([1.0; 3]).map(|v| v as f32);
    let l = crate::align::luma(n);
    if l > 0.0 && n.iter().all(|v| v.is_finite() && *v > 0.0) { n.map(|v| v / l) } else { [1.0; 3] }
}

/// The merge error for a canvas-sized buffer that couldn't be reserved.
fn out_of_memory(e: lcc_raster::AllocError) -> MergeError {
    MergeError::Output(format!("{e}; lower the panorama size or select fewer photos"))
}

/// Most frames one stitch accepts: pair matching compares every pair of frames (n(n−1)/2 runs), so an
/// unbounded frame count is quadratic CPU as well as quadratic memory while the frames load. A panorama
/// with more than [`MAX_FRAMES`] shots is refused with an error, not attempted.
pub const MAX_FRAMES: usize = 256;

/// The longest edge of a panorama, in pixels (Lightroom's limit too); a longer one is scaled down.
pub const MAX_EDGE: f64 = 65_000.0;

/// The stitched panorama.
#[derive(Clone, Debug)]
pub struct PanoResult {
    /// Scene-linear pixels (same units as the frames, after exposure compensation).
    pub image: Rgb32f,
    /// Coverage (1 = image data, 0 = empty canvas).
    pub alpha: Plane,
    /// Auto-crop rectangle (normalised x, y, w, h), when requested.
    pub crop: Option<[f64; 4]>,
    /// The projection used (never `Auto`).
    pub projection: Projection,
    /// Indices (into the inputs) of the frames in the panorama; the others didn't connect.
    pub used: Vec<usize>,
    /// Cameras of the inputs (`None` = not used), in their full-resolution pixels, straightened.
    pub cameras: Vec<Option<Camera>>,
    /// Per-input exposure gains applied.
    pub gains: Vec<f64>,
    /// The residual vignetting divided out of every frame: `ln V = c₁r² + c₂r⁴ + c₃r⁶` for the radius
    /// `r` from a frame's centre (1 at its corners); `None` when the overlaps didn't give one.
    pub vignette: Option<[f64; 3]>,
    /// Per-input black offsets subtracted after the gain (veiling flare, in output units; 0 for the
    /// frame with the least).
    pub offsets: Vec<f64>,
    /// Bundle adjustment RMS reprojection error (pixels) before/after.
    pub rms_before: f64,
    pub rms: f64,
    /// Horizontal and vertical field of view (degrees).
    pub fov: (f64, f64),
    /// The panorama's size at the photos' own resolution (megapixels), before any limit.
    pub native_megapixels: f64,
    /// Output focal length and the surface coordinates of the canvas's top-left corner: canvas
    /// pixel (x, y) (before boundary warp) shows surface point (x + 0.5 + origin.0, y + 0.5 + origin.1).
    pub focal: f64,
    pub origin: (f64, f64),
    pub color: FrameColor,
    pub metadata: lcc_meta::Metadata,
    pub raw: bool,
    pub baseline_exposure: f64,
}

/// Field of view (degrees) of the cameras' union, measured in the spherical projection.
fn fov(frames: &[Frame], cams: &[Option<Camera>]) -> (f64, f64) {
    let (mut tmin, mut tmax, mut pmin, mut pmax) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for (f, c) in frames.iter().zip(cams) {
        let Some(c) = c else { continue };
        if let Some((t0, p0, t1, p1)) = surface_box(f.width(), f.height(), c, Projection::Spherical, 1.0, 16) {
            tmin = tmin.min(t0);
            tmax = tmax.max(t1);
            pmin = pmin.min(p0);
            pmax = pmax.max(p1);
        }
    }
    ((tmax - tmin).to_degrees(), (pmax - pmin).to_degrees())
}

/// Whether the zenith or the nadir (world −y, +y) is inside the `w × h` image of camera `c`.
fn poles_seen(w: usize, h: usize, c: &Camera) -> [bool; 2] {
    [-1.0, 1.0].map(|y| c.project([0.0, y, 0.0]).is_some_and(|(px, py)| px >= 0.0 && py >= 0.0 && px <= w as f64 && py <= h as f64))
}

/// The bounding box of the `w × h` image of camera `c` on the surface of `proj` (output focal `f`): of `per_edge` points
/// along each edge and, on a sphere, the poles inside the image, whose latitude no border point shows and where every
/// longitude meets. (A cylinder has its poles at infinity.) `None` when a border point has no place on the surface.
fn surface_box(w: usize, h: usize, c: &Camera, proj: Projection, f: f64, per_edge: usize) -> Option<(f64, f64, f64, f64)> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in border(w, h, per_edge) {
        let (u, v) = proj.forward(c.ray(x, y), f)?;
        x0 = x0.min(u);
        y0 = y0.min(v);
        x1 = x1.max(u);
        y1 = y1.max(v);
    }
    if matches!(proj, Projection::Spherical | Projection::Auto) {
        for (seen, side) in poles_seen(w, h, c).into_iter().zip([-1.0, 1.0]) {
            if seen {
                let (t, p) = (std::f64::consts::PI * f, side * std::f64::consts::FRAC_PI_2 * f);
                (x0, x1, y0, y1) = (x0.min(-t), x1.max(t), y0.min(p), y1.max(p));
            }
        }
    }
    Some((x0, y0, x1, y1))
}

/// Points along an image's border.
fn border(w: usize, h: usize, per_edge: usize) -> Vec<(f64, f64)> {
    let (w, h) = (w as f64, h as f64);
    let mut v = Vec::new();
    for k in 0..=per_edge {
        let t = k as f64 / per_edge as f64;
        v.extend([(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h)]);
    }
    v
}

/// Surface bounding box of every used image in `proj` (output focal `f`).
fn bounds(frames: &[Frame], cams: &[Option<Camera>], proj: Projection, f: f64) -> Option<(f64, f64, f64, f64)> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (fr, c) in frames.iter().zip(cams) {
        let Some(c) = c else { continue };
        let (u0, v0, u1, v1) = surface_box(fr.width(), fr.height(), c, proj, f, 24)?;
        x0 = x0.min(u0);
        y0 = y0.min(v0);
        x1 = x1.max(u1);
        y1 = y1.max(v1);
    }
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// A rectilinear canvas over this many times the photos' own pixels is mostly stretched corners.
const MAX_PERSPECTIVE_GROWTH: f64 = 12.0;

/// Whether a perspective canvas with these bounds is too large for photos of `area` pixels together.
fn perspective_too_wide((x0, y0, x1, y1): (f64, f64, f64, f64), area: f64) -> bool {
    (x1 - x0) * (y1 - y0) > MAX_PERSPECTIVE_GROWTH * area
}

/// Auto projection: perspective when the field of view is moderate and the rectilinear canvas
/// stays compact; cylindrical for wide but not tall panoramas; spherical otherwise.
pub fn choose_projection(frames: &[Frame], cams: &[Option<Camera>]) -> Projection {
    // only a sphere holds a pole
    if frames.iter().zip(cams).any(|(f, c)| c.as_ref().is_some_and(|c| poles_seen(f.width(), f.height(), c).contains(&true))) {
        return Projection::Spherical;
    }
    let (h, v) = fov(frames, cams);
    let area: f64 = frames.iter().zip(cams).filter(|(_, c)| c.is_some()).map(|(f, _)| (f.width() * f.height()) as f64).sum();
    let fmed = median(cams.iter().flatten().map(|c| c.f).collect());
    if h < 110.0
        && v < 110.0
        && let Some((x0, y0, x1, y1)) = bounds(frames, cams, Projection::Perspective, fmed)
        && (x1 - x0) * (y1 - y0) < 2.5 * area
    {
        return Projection::Perspective;
    }
    if v < 90.0 { Projection::Cylindrical } else { Projection::Spherical }
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 1.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// The output canvas at some scale: its size, and the blend pyramid's levels and padded size.
#[derive(Clone, Copy)]
struct Canvas {
    cw: usize,
    ch: usize,
    levels: usize,
    /// `2^levels`: tile origins and sizes are multiples of it.
    unit: usize,
    pw: usize,
    ph: usize,
    /// `pw × ph`.
    pixels: usize,
}

impl Canvas {
    /// The canvas of surface bounds `width × height` (at scale 1) at `scale`; `None` when the size can't be said.
    fn new(width: f64, height: f64, scale: f64) -> Option<Canvas> {
        let width = (width * scale).ceil();
        let height = (height * scale).ceil();
        if !width.is_finite() || !height.is_finite() || width < 0.0 || height < 0.0 {
            return None;
        }
        let cw = (width as usize).checked_add(1)?;
        let ch = (height as usize).checked_add(1)?;
        let levels = ((cw.min(ch) as f64).log2() - 3.0).floor().clamp(1.0, 7.0) as usize;
        let unit = 1usize.checked_shl(u32::try_from(levels).ok()?)?;
        let pw = cw.div_ceil(unit).checked_mul(unit)?;
        let ph = ch.div_ceil(unit).checked_mul(unit)?;
        Some(Canvas { cw, ch, levels, unit, pw, ph, pixels: pw.checked_mul(ph)? })
    }

    /// Whether the picture is at most `max_px` pixels and [`MAX_EDGE`] long, and the padded canvas at most
    /// `max_padded` pixels.
    fn fits(&self, max_px: f64, max_padded: usize) -> bool {
        self.cw as f64 * self.ch as f64 <= max_px && self.cw.max(self.ch) as f64 <= MAX_EDGE && self.pixels <= max_padded
    }
}

/// The part of `canvas` a frame's tile takes, `(x0, y0, width, height)`, from its surface bounds (relative to the
/// canvas origin, at scale 1) at `scale`; `None` when nothing of it is on the canvas.
fn tile_box((x0, y0, x1, y1): (f64, f64, f64, f64), scale: f64, canvas: &Canvas) -> Option<(usize, usize, usize, usize)> {
    let (unit, pad) = (canvas.unit, 2.0 * canvas.unit as f64);
    let tx0 = (((x0 * scale - pad).max(0.0) as usize) / unit) * unit;
    let ty0 = (((y0 * scale - pad).max(0.0) as usize) / unit) * unit;
    let tx1 = (((x1 * scale + pad).max(0.0) as usize).min(canvas.pw)).div_ceil(unit) * unit;
    let ty1 = (((y1 * scale + pad).max(0.0) as usize).min(canvas.ph)).div_ceil(unit) * unit;
    let (w, h) = (tx1.min(canvas.pw).saturating_sub(tx0), ty1.min(canvas.ph).saturating_sub(ty0));
    (w > 0 && h > 0).then_some((tx0, ty0, w, h))
}

/// One image resampled onto its canvas tile.
struct Tile {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    rgb: Vec<[f32; 3]>,
    /// Feather weight (0 = outside the image).
    wgt: Vec<f32>,
    /// Squared radius from the frame's centre, normalised to 1 at its corners, × 65535 ([`vignette`]).
    r2: Vec<u16>,
}

/// Register the frames: cameras for the connected set.
pub fn register(frames: &[Frame], progress: &Progress) -> Result<(Vec<Option<Camera>>, f64, f64)> {
    let n = frames.len();
    let work: Vec<(crate::features::Features, f64)> = frames
        .par_iter()
        .map(|f| {
            let med = crate::align::median_luma(&f.image, f.clip);
            let (p, s) = crate::align::work_image(&f.image, 0.18 / med.max(1e-6), 1000);
            (crate::features::detect(&p, 1200), s)
        })
        .collect();
    check(progress, 0.2, "Matching")?;
    let (feats, scales): (Vec<_>, Vec<f64>) = work.into_iter().unzip();
    let pairs = camera::match_pairs(&feats, &scales);
    let ids = camera::largest_component(n, &pairs);
    if ids.len() < 2 {
        return Err(MergeError::NoOverlap("the photos don't overlap enough to be stitched".into()));
    }
    check(progress, 0.3, "Aligning")?;
    // focal length: EXIF 35 mm equivalent, else the homographies, else ~50° horizontal
    let sizes: Vec<(usize, usize)> = frames.iter().map(|f| (f.width(), f.height())).collect();
    let mut fs = Vec::new();
    for p in &pairs {
        if !(ids.contains(&p.i) && ids.contains(&p.j)) {
            continue;
        }
        let ci = (sizes[p.i].0 as f64 / 2.0, sizes[p.i].1 as f64 / 2.0);
        let cj = (sizes[p.j].0 as f64 / 2.0, sizes[p.j].1 as f64 / 2.0);
        let hc = camera::centred(&p.h, ci, cj);
        if let (Some(a), Some(b)) = camera::focals_from_homography(&hc) {
            fs.push((a * b).sqrt());
        }
    }
    let long = sizes[ids[0]].0.max(sizes[ids[0]].1) as f64;
    let exif_f = exif_focal(&frames[ids[0]]);
    let hom_f = (!fs.is_empty()).then(|| median(fs)).filter(|f| *f > 0.1 * long && *f < 20.0 * long);
    let f0 = exif_f.or(hom_f).unwrap_or(long * 1.07);
    let cams = camera::initial_cameras(&ids, &sizes, &pairs, f0);
    let anchor = ids.iter().copied().find(|&i| cams[i].is_some()).unwrap_or(ids[0]);
    check(progress, 0.35, "Aligning")?;
    let adj = camera::bundle_adjust(&cams, &pairs, anchor, 60);
    let mut cams = adj.cameras;
    camera::straighten(&mut cams);
    Ok((cams, adj.rms_before, adj.rms))
}

/// A frame's focal length in pixels, from EXIF's 35 mm equivalent. A value that isn't finite or
/// is outside 0.1 to 20 long edges (the bounds the homography estimate gets) is no focal length at all.
fn exif_focal(frame: &Frame) -> Option<f64> {
    let long = frame.width().max(frame.height()) as f64;
    frame
        .metadata
        .focal_length_35mm
        .filter(|v| *v > 1.0)
        .map(|f35| f35 / 36.0 * long)
        .filter(|f| f.is_finite() && *f > 0.1 * long && *f < 20.0 * long)
}

/// The shortest long edge a panorama is shrunk to for memory (pixels).
const MIN_FITTED_EDGE: usize = 64;

/// Memory a stitch holds for each pixel of a photo's tile on the canvas (bytes): its colour, weight and radius.
pub const TILE_BYTES_PER_PIXEL: usize = size_of::<[f32; 3]>() + size_of::<f32>() + size_of::<u16>();

/// The most a stitch may allocate for its output, in pixels.
#[derive(Clone, Copy, Debug)]
pub struct OutputLimits {
    /// The canvas, padded for the blend.
    pub pixels: usize,
    /// The photos' tiles on the canvas together ([`TILE_BYTES_PER_PIXEL`] each): more than the canvas by as much as
    /// the photos overlap.
    pub tile_pixels: usize,
}

impl OutputLimits {
    pub const NONE: OutputLimits = OutputLimits { pixels: usize::MAX, tile_pixels: usize::MAX };
}

/// Stitch `frames` (linear) into a panorama.
pub fn stitch(frames: Vec<Frame>, opts: &PanoOptions, progress: &Progress) -> Result<PanoResult> {
    stitch_within_limits(frames, opts, OutputLimits::NONE, progress)
}

/// Stitch a panorama scaled so that its output fits within `limits`.
///
/// Each frame's lens corrections ([`Frame::lens`]) are applied first, then its orientation. The scale accounts for the
/// output border and tile padding after projection geometry is known. A final limit check runs before tile or blend
/// buffers are allocated.
pub fn stitch_within_limits(mut frames: Vec<Frame>, opts: &PanoOptions, limits: OutputLimits, progress: &Progress) -> Result<PanoResult> {
    let n = frames.len();
    if n < 2 {
        return Err(MergeError::TooFew(n, 2));
    }
    if n > MAX_FRAMES {
        return Err(MergeError::TooMany(n, MAX_FRAMES));
    }
    // the stitched picture cannot carry them: they describe each photo's own pixels, before it is turned
    for f in &mut frames {
        f.apply_lens().map_err(out_of_memory)?;
        f.orient();
    }
    check(progress, 0.01, "Finding features")?;
    let (cams, rms_before, rms) = register(&frames, progress)?;
    let used: Vec<usize> = (0..n).filter(|&i| cams[i].is_some()).collect();
    // what goes into the picture: all of one colour, nothing of any of them left unread, exposures that can be true
    let kinds: Vec<ColourKind> = used.iter().map(|&i| ColourKind::of(&frames[i])).collect();
    ColourKind::require_one(&kinds)?;
    for &i in &used {
        frames[i].require_opcodes_read()?;
    }
    let evs = || used.iter().filter_map(|&i| frames[i].exposure.filter(|e| e.is_finite()));
    if let (Some(lo), Some(hi)) = (evs().min_by(f64::total_cmp), evs().max_by(f64::total_cmp)) {
        crate::hdr::require_exposure_span(lo, hi)?;
    }
    let fov = fov(&frames, &cams);
    let projection = match opts.projection {
        Projection::Auto => choose_projection(&frames, &cams),
        p => p,
    };
    let fmed = median(used.iter().filter_map(|&i| cams[i].map(|c| c.f)).collect());
    let Some((bx0, by0, bx1, by1)) = bounds(&frames, &cams, projection, fmed) else {
        return Err(MergeError::NoOverlap(format!("the field of view ({:.0}°) is too wide for a perspective projection", fov.0)));
    };
    let area: f64 = used.iter().map(|&i| (frames[i].width() * frames[i].height()) as f64).sum();
    if projection == Projection::Perspective && perspective_too_wide((bx0, by0, bx1, by1), area) {
        return Err(MergeError::NoOverlap(format!("the field of view ({:.0}°) is too wide for a perspective projection", fov.0)));
    }
    // output scale: native resolution, limited to max_megapixels and the longest edge
    let max_px = if opts.max_megapixels.is_nan() { MAX_MEGAPIXELS } else { opts.max_megapixels.clamp(0.1, MAX_MEGAPIXELS) } * 1e6;
    let surface = (bx1 - bx0) * (by1 - by0);
    // Bundle adjustment fits the focal length freely, and a few wide frames can settle it below the
    // lens's: the canvas, sized from it, then holds fewer pixels than the photos do. The lens's own
    // focal length, where EXIF gives it, sets the native scale instead: a canvas pixel at the centre
    // of a frame is then one pixel of the photo, and nothing is upsampled past that.
    let lens = used.iter().filter_map(|&i| exif_focal(&frames[i])).fold(0.0, f64::max);
    let native = if fmed > 0.0 && (lens / fmed).is_finite() { (lens / fmed).max(1.0) } else { 1.0 };
    let mut s = (max_px / surface).sqrt().min(MAX_EDGE / (bx1 - bx0).max(by1 - by0)).min(native);
    let overflow = || MergeError::NoOverlap("the panorama output dimensions overflow".into());
    let at = |scale: f64| Canvas::new(bx1 - bx0, by1 - by0, scale);
    let mut canvas = at(s).ok_or_else(overflow)?;
    // how many tile pixels the photos take on the canvas at a scale: surface coordinates grow with it
    let boxes: Vec<(f64, f64, f64, f64)> =
        used.iter().filter_map(|&i| surface_box(frames[i].width(), frames[i].height(), &cams[i]?, projection, fmed, 32)).collect();
    let tile_pixels = |scale: f64, c: &Canvas| -> usize {
        boxes
            .iter()
            .filter_map(|&(x0, y0, x1, y1)| {
                let (_, _, w, h) = tile_box((x0 - bx0, y0 - by0, x1 - bx0, y1 - by0), scale, c)?;
                Some(w.saturating_mul(h))
            })
            .fold(0, usize::saturating_add)
    };
    let fits = |scale: f64, c: &Canvas| c.fits(max_px, limits.pixels) && tile_pixels(scale, c) <= limits.tile_pixels;
    if !fits(s, &canvas) {
        // Find the largest scale whose canvas, including its +1 border and (for the caller's memory limit) multiband
        // tile padding, fits. The final check below remains a guard against regressions.
        let (mut low, mut high) = (0.0, s);
        for _ in 0..64 {
            let candidate = low + (high - low) * 0.5;
            if at(candidate).is_some_and(|c| fits(candidate, &c)) {
                low = candidate;
            } else {
                high = candidate;
            }
        }
        s = low;
        canvas = at(s).ok_or_else(overflow)?;
        // a few pixels across is no panorama: the memory given is too little for these photos
        if canvas.cw.max(canvas.ch) < MIN_FITTED_EDGE {
            return Err(MergeError::NoOverlap("there is not enough memory to make a panorama of these photos; select fewer photos".into()));
        }
    }
    let Canvas { cw, ch, levels, pw, ph, pixels: output_pixels, .. } = canvas;
    let f_out = fmed * s;
    let (ox, oy) = (bx0 * s, by0 * s);
    let tiled = tile_pixels(s, &canvas);
    if output_pixels > limits.pixels || tiled > limits.tile_pixels {
        return Err(MergeError::NoOverlap(format!(
            "the projected panorama needs {output_pixels} output pixels and {tiled} pixels of its photos on them, above the Photo Merge memory limit of {} and {}; lower the panorama size or select fewer photos",
            limits.pixels, limits.tile_pixels
        )));
    }
    check(progress, 0.45, "Projecting")?;

    // exposure from EXIF relative to the first used frame
    let exposure = |i: usize| frames[i].exposure.filter(|e| used.contains(&i) && e.is_finite());
    let ev0 = exposure(used[0]);
    let mut gains: Vec<f64> = (0..n)
        .map(|i| match (exposure(i), ev0) {
            (Some(e), Some(e0)) => 2f64.powf(e0 - e),
            _ => 1.0,
        })
        .collect();

    let tiles: Vec<Option<Tile>> = (0..n)
        .into_par_iter()
        .map(|i| {
            let Some(c) = cams[i] else { return Ok(None) };
            let fr = &frames[i];
            let Some((x0, y0, x1, y1)) = surface_box(fr.width(), fr.height(), &c, projection, f_out, 32) else { return Ok(None) };
            let Some((tx0, ty0, tw, th)) = tile_box((x0 - ox, y0 - oy, x1 - ox, y1 - oy), 1.0, &canvas) else { return Ok(None) };
            let (fw, fh) = (fr.width() as f64, fr.height() as f64);
            let len = tw.saturating_mul(th);
            let mut rgb = lcc_raster::try_vec(len, [0f32; 3], tw, th)?;
            let mut wgt = lcc_raster::try_vec(len, 0f32, tw, th)?;
            let mut r2 = lcc_raster::try_vec(len, 0u16, tw, th)?;
            let diag2 = fw * fw + fh * fh;
            rgb.par_chunks_mut(tw).zip(wgt.par_chunks_mut(tw)).zip(r2.par_chunks_mut(tw)).enumerate().for_each(|(ty, ((row, wrow), rrow))| {
                let v = (ty0 + ty) as f64 + 0.5 + oy;
                for tx in 0..tw {
                    let u = (tx0 + tx) as f64 + 0.5 + ox;
                    let d = projection.inverse(u, v, f_out);
                    let Some((px, py)) = c.project(d) else { continue };
                    if px < 0.0 || py < 0.0 || px > fw || py > fh {
                        continue;
                    }
                    let wx = 1.0 - (2.0 * px / fw - 1.0).abs();
                    let wy = 1.0 - (2.0 * py / fh - 1.0).abs();
                    let w = (wx * wy).max(1e-6) as f32;
                    row[tx] = fr.image.sample_lanczos3(px as f32, py as f32);
                    wrow[tx] = w;
                    let (dx, dy) = (2.0 * px - fw, 2.0 * py - fh);
                    rrow[tx] = ((dx * dx + dy * dy) / diag2 * u16::MAX as f64).round().clamp(0.0, u16::MAX as f64) as u16;
                }
            });
            Ok(Some(Tile { x0: tx0, y0: ty0, w: tw, h: th, rgb, wgt, r2 }))
        })
        .collect::<std::result::Result<_, lcc_raster::AllocError>>()
        .map_err(out_of_memory)?;
    check(progress, 0.6, "Exposure compensation")?;
    // the vignetting the frames' own correction left (shared by all, fitted from the overlaps), divided out first
    let mut tiles = tiles;
    let clips: Vec<f32> = frames.iter().map(|f| f.clip).collect();
    let vignette = vignette::estimate(&tiles, &clips);
    if let Some(c) = &vignette {
        vignette::correct(&mut tiles, c);
    }
    let offsets = compensate_exposure(&tiles, &mut gains, &frames, vignette.as_ref());
    // the tiles hold every pixel the blend needs: the frames' own go now, before the blend
    // takes its memory (12 bytes a pixel of every photo: 3 GB for five 51 MP frames)
    for f in &mut frames {
        f.image = Rgb32f::new(0, 0);
    }

    // seams: label = max feather weight
    // canvas-sized buffers (up to 512 MP) are reserved fallibly: a canvas the machine can't hold
    // fails the merge with an error instead of aborting the process
    let mut best = lcc_raster::try_vec(output_pixels, 0f32, pw, ph).map_err(out_of_memory)?;
    let mut label = lcc_raster::try_vec(output_pixels, u16::MAX, pw, ph).map_err(out_of_memory)?;
    // (each tile's rows in parallel: rows don't share canvas pixels; idea from upstream #5278)
    for (i, t) in tiles.iter().enumerate() {
        let Some(t) = t.as_ref().filter(|_| pw > 0) else { continue };
        let Some(rows) = (t.y0 * pw).checked_add(t.h * pw).map(|end| t.y0 * pw..end) else { continue };
        let (Some(best), Some(label)) = (best.get_mut(rows.clone()), label.get_mut(rows)) else { continue };
        best.par_chunks_mut(pw).zip(label.par_chunks_mut(pw)).enumerate().for_each(|(ty, (best, label))| {
            let weights = t.wgt.get(ty * t.w..(ty + 1) * t.w).unwrap_or_default();
            let (best, label) = (best.iter_mut().skip(t.x0), label.iter_mut().skip(t.x0));
            for ((&w, b), l) in weights.iter().zip(best).zip(label) {
                if w > *b {
                    *b = w;
                    *l = i as u16;
                }
            }
        });
    }
    check(progress, 0.7, "Blending")?;
    // each frame as the blend takes it: gain, then the flare offset in the camera's white (flare is the light's colour,
    // not grey in camera RGB: equal R, G and B pushed a channel of dark pixels to zero, a pink seam), never more than
    // half a pixel's value
    let neutral: Vec<[f32; 3]> = frames.iter().map(flare_white).collect();
    let compensate = |i: usize, p: [f32; 3]| -> [f32; 3] {
        compensated(
            p,
            gains.get(i).copied().unwrap_or(1.0) as f32,
            offsets.get(i).copied().unwrap_or(0.0) as f32,
            neutral.get(i).copied().unwrap_or([1.0; 3]),
        )
    };
    // what one gain and offset per frame leave at the seams (the sky's gradient, flare that grows towards the sun)
    let leveling = level::level(&tiles, &label, pw, ph, compensate);
    let mut blender = Blender::try_new(pw, ph, levels).map_err(out_of_memory)?;
    for (i, t) in tiles.into_iter().enumerate() {
        let Some(t) = t else { continue };
        let mut vals = Buf::try_new(t.w, t.h, 3).map_err(out_of_memory)?;
        let mut mask = Buf::try_new(t.w, t.h, 1).map_err(out_of_memory)?;
        if t.w > 0 {
            vals.data.par_chunks_mut(t.w * 3).zip(mask.data.par_chunks_mut(t.w)).enumerate().for_each(|(ty, (vals, mask))| {
                for (tx, (v3, m)) in vals.as_chunks_mut::<3>().0.iter_mut().zip(mask.iter_mut()).enumerate() {
                    let k = ty * t.w + tx;
                    if t.wgt.get(k).is_some_and(|&w| w > 0.0)
                        && let Some(&rgb) = t.rgb.get(k)
                    {
                        let v = compensate(i, rgb);
                        let u = leveling.at(i, t.x0 + tx, t.y0 + ty);
                        for c in 0..3 {
                            v3[c] = v[c].max(1e-6).ln() + u[c];
                        }
                    }
                    if label.get((t.y0 + ty) * pw + t.x0 + tx) == Some(&(i as u16)) {
                        *m = 1.0;
                    }
                }
            });
        }
        push_pull(&mut vals, &t.wgt).map_err(out_of_memory)?;
        blender.add(t.x0, t.y0, vals, mask);
        check(progress, 0.7 + 0.2 * (i + 1) as f32 / n as f32, "Blending")?;
    }
    let out = blender.finish();
    let mut image = Rgb32f::try_new(cw, ch).map_err(out_of_memory)?;
    let mut alpha = Plane::try_new(cw, ch).map_err(out_of_memory)?;
    if cw > 0 {
        image.data.par_chunks_mut(cw).zip(alpha.data.par_chunks_mut(cw)).enumerate().for_each(|(y, (row, alpha))| {
            for (x, (px, a)) in row.iter_mut().zip(alpha.iter_mut()).enumerate() {
                let k = y * pw + x;
                if label.get(k).is_some_and(|&l| l != u16::MAX)
                    && let Some(v) = out.data.get(k * 3..k * 3 + 3)
                {
                    *px = [v[0].exp(), v[1].exp(), v[2].exp()];
                    *a = 1.0;
                }
            }
        });
    }
    check(progress, 0.92, "Finishing")?;
    let (mut image, alpha) = finish::boundary_warp(image, alpha, opts.boundary_warp / 100.0).map_err(out_of_memory)?;
    // filled edges leave nothing to crop (the coverage still says where the photos were)
    let crop = if opts.auto_crop && !opts.fill_edges {
        finish::auto_crop(&alpha).map(|(x, y, w, h)| [x as f64 / cw as f64, y as f64 / ch as f64, w as f64 / cw as f64, h as f64 / ch as f64])
    } else {
        None
    };
    if opts.fill_edges {
        image = finish::fill_edges(image, &alpha).map_err(out_of_memory)?;
    }
    let r = &frames[used[0]];
    // the panorama's white balance is the median of the frames that are in it, not whichever frame came first
    let mut color = r.color.clone();
    if let Some(multipliers) = consensus_multipliers(used.iter().filter_map(|&i| frames.get(i))) {
        color.set_as_shot_multipliers(multipliers);
    }
    Ok(PanoResult {
        image,
        alpha,
        crop,
        projection,
        used,
        cameras: cams,
        gains,
        vignette,
        offsets,
        rms_before,
        rms,
        fov,
        native_megapixels: surface * native * native / 1e6,
        focal: f_out,
        origin: (ox, oy),
        color,
        metadata: r.metadata.clone(),
        raw: r.raw,
        baseline_exposure: r.baseline_exposure,
    })
}

/// A frame's pixel `p` with its gain `g` and flare offset `o` taken out: the offset in the colour of the camera's white
/// `n` (luminance 1), never more than half of any channel, so the darkest pixels keep their colour.
fn compensated(p: [f32; 3], g: f32, o: f32, n: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|c| {
        let v = p[c] * g;
        (v - o * n[c]).max(0.5 * v)
    })
}

/// Brightness bins each overlap's paired pixels are averaged into.
const EXPOSURE_BINS: usize = 8;

/// Where two tiles overlap on the canvas: `(x0, y0, x1, y1)`, the ends excluded.
fn overlap_rect(a: &Tile, b: &Tile) -> Option<(usize, usize, usize, usize)> {
    let (x0, y0) = (a.x0.max(b.x0), a.y0.max(b.y0));
    let (x1, y1) = ((a.x0 + a.w).min(b.x0 + b.w), (a.y0 + a.h).min(b.y0 + b.h));
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// A canvas pixel inside [`overlap_rect`] that both tiles cover: its index in each and the two values.
fn seen_by_both(a: &Tile, b: &Tile, x: usize, y: usize) -> Option<(usize, usize, [f32; 3], [f32; 3])> {
    let ka = (y - a.y0) * a.w + x - a.x0;
    let kb = (y - b.y0) * b.w + x - b.x0;
    let covered = *a.wgt.get(ka)? > 0.0 && *b.wgt.get(kb)? > 0.0;
    covered.then_some((ka, kb, *a.rgb.get(ka)?, *b.rgb.get(kb)?))
}

/// Whether no channel is within 5% of `clip` or past it: overlaps are compared below the frames' saturation.
fn unclipped(p: [f32; 3], clip: f32) -> bool {
    p.iter().all(|v| *v < clip * 0.95)
}

/// Exposure compensation: a gain `gᵢ` and a black offset `oᵢ` per image, `v' = gᵢ·v − oᵢ`.
///
/// In every overlap the pixels both images see (unclipped) are paired, sorted by brightness and
/// averaged in [`EXPOSURE_BINS`] bins of equal count: pairs of levels `(aₖ, bₖ)` from shadows to
/// highlights. Minimised, in units of the mean overlap level `M`:
/// Σ wₖ (gᵢ aₖ − oᵢ − gⱼ bₖ + oⱼ)² / σN² + Σ Wᵢ [ (gᵢ/g⁰ᵢ − 1)² / σg² + oᵢ² / σo² ]
/// (σN = 0.1; σg = 1 and σo = 0.2, weak priors that only fix the overall level and offset; `g⁰`
/// the EXIF-based gains). Brown & Lowe's gain compensation matched the overlaps' means only: a frame
/// facing the sun records the scene plus veiling flare, a pure gain lines up its midtones and leaves
/// its shadows lifted, a visible step at the seams. Offsets are then made relative to the frame
/// with the least (flare only ever adds light), so only the extra is taken out. Returns the offsets
/// (in output units); on failure the EXIF gains stay and every offset is 0. `vignette_c` is the correction the
/// tiles already carry ([`vignette::correct`]), so clipping is tested on the values the frames recorded.
fn compensate_exposure(tiles: &[Option<Tile>], gains: &mut [f64], frames: &[Frame], vignette_c: Option<&[f64; 3]>) -> Vec<f64> {
    let n = tiles.len();
    let none = vec![0f64; n];
    // (i, j, aₖ, bₖ, weight) for i < j
    let mut pairs: Vec<(usize, usize, f64, f64, f64)> = Vec::new();
    for i in 0..n {
        let Some(a) = &tiles[i] else { continue };
        for j in i + 1..n {
            let Some(b) = &tiles[j] else { continue };
            let Some((x0, y0, x1, y1)) = overlap_rect(a, b) else { continue };
            let mut v: Vec<(f64, f64)> = Vec::new();
            for y in (y0..y1).step_by(2) {
                for x in (x0..x1).step_by(2) {
                    let Some((ka, kb, pa, pb)) = seen_by_both(a, b, x, y) else { continue };
                    // clipped is judged on the values the frame recorded: the vignetting correction scaled them by `f`
                    let (fa, fb) = vignette_c.map_or((1.0, 1.0), |c| {
                        (vignette::factor(c, a.r2.get(ka).copied().unwrap_or(0)), vignette::factor(c, b.r2.get(kb).copied().unwrap_or(0)))
                    });
                    if unclipped(pa, frames[i].clip * fa) && unclipped(pb, frames[j].clip * fb) {
                        v.push((crate::align::luma64(pa), crate::align::luma64(pb)));
                    }
                }
            }
            if v.len() < 50 * EXPOSURE_BINS {
                continue;
            }
            v.sort_by(|p, q| (p.0 + p.1).total_cmp(&(q.0 + q.1)));
            let per = v.len() / EXPOSURE_BINS;
            for bin in v.chunks(per).take(EXPOSURE_BINS) {
                let k = bin.len() as f64;
                let (sa, sb) = bin.iter().fold((0.0, 0.0), |(x, y), p| (x + p.0, y + p.1));
                pairs.push((i, j, sa / k, sb / k, k));
            }
        }
    }
    if lcc_brand::env_is_set("PROFILE") {
        for &(i, j, a, b, w) in &pairs {
            eprintln!("[profile] overlap {i}-{j}: levels {a:.5} / {b:.5} ({w:.0} px)");
        }
    }
    let total: f64 = pairs.iter().map(|p| p.4).sum();
    let m = pairs.iter().map(|&(i, j, a, b, w)| w * (a * gains[i] + b * gains[j]) / 2.0).sum::<f64>() / total.max(1.0);
    if pairs.is_empty() || !(m > 0.0 && m.is_finite()) {
        return none;
    }
    // unknowns: g₀…gₙ₋₁, o₀…oₙ₋₁ (offsets in units of m)
    let (sn, sg, so) = (0.1f64, 1.0f64, 0.2f64);
    let dim = 2 * n;
    let g0: Vec<f64> = gains.to_vec();
    let mut ata = vec![0f64; dim * dim];
    let mut atb = vec![0f64; dim];
    let mut add = |coef: &[(usize, f64)], rhs: f64, w: f64| {
        for &(r, cr) in coef {
            for &(c, cc) in coef {
                ata[r * dim + c] += w * cr * cc;
            }
            atb[r] += w * cr * rhs;
        }
    };
    let mut seen = vec![0f64; n];
    for &(i, j, a, b, w) in &pairs {
        add(&[(i, a / m), (n + i, -1.0), (j, -b / m), (n + j, 1.0)], 0.0, w / (sn * sn));
        seen[i] += w;
        seen[j] += w;
    }
    for i in 0..n {
        // images in no overlap keep their EXIF gain and no offset
        let wp = if seen[i] > 0.0 { seen[i] } else { 1.0 };
        let g = if g0[i] > 0.0 { g0[i] } else { 1.0 };
        add(&[(i, 1.0 / (sg * g))], 1.0 / sg, wp);
        add(&[(n + i, 1.0 / so)], 0.0, wp);
    }
    let Some(x) = linalg::solve(ata, atb, dim) else { return none };
    let (g, o) = x.split_at(n);
    if !g.iter().zip(&seen).all(|(v, s)| v.is_finite() && (*v > 0.0 || *s == 0.0)) || !o.iter().all(|v| v.is_finite()) {
        return none;
    }
    gains.copy_from_slice(g);
    // relative to the frame with the least flare, in output units
    let least = o.iter().zip(&seen).filter(|(_, s)| **s > 0.0).map(|(v, _)| *v).fold(f64::INFINITY, f64::min);
    let least = if least.is_finite() { least } else { 0.0 };
    o.iter().zip(&seen).map(|(v, s)| if *s > 0.0 { ((v - least) * m).max(0.0) } else { 0.0 }).collect()
}

#[cfg(test)]
mod exposure_tests {
    use super::*;

    /// The flare offset is added in the camera's white: from the colour tags' neutral, else from the frame's
    /// multipliers (a raw with a matrix and no neutral), grey when neither says or for linear colour.
    #[test]
    fn flare_is_added_in_the_white_the_frame_has() {
        let linear = Frame::from_linear_rec2020(Rgb32f::new(2, 2), None);
        let camera = |neutral: Option<[f64; 3]>, wb: Option<[f32; 3]>| {
            let tags = lcc_raw::ColorData { as_shot_neutral: neutral, ..Default::default() };
            flare_white(&Frame { color: FrameColor::Camera(Box::new(tags)), wb_multipliers: wb, ..linear.clone() })
        };
        let white = |n: [f32; 3]| n.map(|v| v / (0.25 * n[0] + 0.6 * n[1] + 0.15 * n[2]));
        assert_eq!(camera(None, Some([2.0, 1.0, 4.0])), white([0.5, 1.0, 0.25]));
        assert_eq!(camera(Some([0.8, 1.0, 0.6]), Some([2.0, 1.0, 4.0])), white([0.8, 1.0, 0.6]));
        for unusable in [None, Some([0.0, 1.0, 1.0]), Some([f32::INFINITY, 1.0, 1.0])] {
            assert_eq!(camera(None, unusable), [1.0; 3], "{unusable:?}");
        }
        assert_eq!(flare_white(&Frame { wb_multipliers: Some([2.0, 1.0, 4.0]), ..linear }), [1.0; 3]);
    }

    fn tile(x0: usize, f: impl Fn(usize) -> f32) -> Tile {
        let (w, h) = (200usize, 100usize);
        Tile { x0, y0: 0, w, h, rgb: (0..w * h).map(|k| [f(x0 + k % w); 3]).collect(), wgt: vec![1.0; w * h], r2: vec![0; w * h] }
    }

    /// The second frame records the scene plus veiling flare (light added, not multiplied): the offset is found for it
    /// and none for the first, and taking both out lines up the shadows as well as the highlights.
    #[test]
    fn flare_is_an_offset_not_a_gain() {
        let scene = |x: usize| 0.002 + 0.3 * ((x as f32 * 0.07).sin() * 0.5 + 0.5).powi(3);
        let (a, b) = (tile(0, scene), tile(100, |x| 1.2 * scene(x) + 0.01));
        let mut frame = Frame::from_linear_rec2020(Rgb32f::new(1, 1), None);
        frame.clip = f32::INFINITY;
        let frames = vec![frame.clone(), frame];
        let mut gains = vec![1.0, 1.0];
        let offsets = compensate_exposure(&[Some(a), Some(b)], &mut gains, &frames, None);
        assert!(offsets[0].abs() < 1e-4 && (offsets[1] - 0.01 * gains[1]).abs() < 2e-3, "{offsets:?} {gains:?}");
        // where the flare is less than half the pixel (deeper in the shadows at most half is taken out, on purpose)
        for x in (100..200).filter(|&x| 0.01 < 0.5 * (1.2 * scene(x) + 0.01)) {
            let (pa, pb) = (scene(x) * gains[0] as f32, compensated([1.2 * scene(x) + 0.01; 3], gains[1] as f32, offsets[1] as f32, [1.0; 3])[0]);
            assert!((pa - pb).abs() < 0.1 * pa + 2e-3, "x {x}: {pa} {pb}");
        }
    }

    /// Frames whose edges the vignetting fit darkens (here by 0.8 everywhere, both frames at the same radius): the
    /// first clipped its highlights, the second didn't. Corrected, the clipped pixels sit at 0.8 of the clip level,
    /// under the test's 0.95: compared there they would pair a clipped frame with a bright one and pull the gains
    /// apart. Clipping is judged on the values the frame recorded, so the gains stay equal.
    #[test]
    fn clipping_is_judged_before_the_vignetting_correction() {
        let c = [1.25f64.ln(), 0.0, 0.0];
        let scene = |x: usize| 0.05 + 1.2 * ((x as f32 * 0.05).sin() * 0.5 + 0.5);
        let recorded = |clip: f32| move |x: usize| (1.25 * scene(x)).min(clip);
        let (mut a, mut b) = (tile(0, recorded(1.0)), tile(100, recorded(f32::INFINITY)));
        a.r2.fill(u16::MAX);
        b.r2.fill(u16::MAX);
        let mut tiles = [Some(a), Some(b)];
        vignette::correct(&mut tiles, &c);
        let mut frames = vec![Frame::from_linear_rec2020(Rgb32f::new(1, 1), None); 2];
        frames[0].clip = 1.0;
        frames[1].clip = f32::INFINITY;
        let mut gains = vec![1.0, 1.0];
        let offsets = compensate_exposure(&tiles, &mut gains, &frames, Some(&c));
        assert!((gains[0] / gains[1] - 1.0).abs() < 0.01, "{gains:?} {offsets:?}");
        assert!(offsets.iter().all(|o| o.abs() < 1e-3), "{gains:?} {offsets:?}");
    }

    /// An offset larger than a dark pixel never empties a channel (that left a pink line along a seam): it takes at
    /// most half, in the camera white's colour.
    #[test]
    fn a_large_offset_keeps_dark_pixels_coloured() {
        let p = compensated([0.004, 0.01, 0.006], 1.0, 0.05, [0.5, 1.0, 0.7]);
        assert_eq!(p, [0.002, 0.005, 0.003]);
        assert!(compensated([0.0; 3], 1.0, 0.05, [1.0; 3]).iter().all(|v| *v == 0.0));
    }

    /// A frame looking straight up (or down) has the pole inside it: no border point shows that latitude, and every
    /// longitude meets there.
    #[test]
    fn an_exif_focal_length_is_used_between_a_tenth_and_twenty_long_edges() {
        let focal = |f35: f64| {
            let mut f = Frame::from_linear_rec2020(Rgb32f::new(360, 240), None);
            f.metadata.focal_length_35mm = Some(f35);
            exif_focal(&f)
        };
        assert_eq!(focal(3.6), None);
        assert_eq!(focal(3.7), Some(37.0));
        assert_eq!(focal(719.0), Some(7190.0));
        assert_eq!(focal(720.0), None);
    }

    #[test]
    fn a_perspective_canvas_may_be_twelve_times_the_photos_and_no_more() {
        assert!(!perspective_too_wide((0.0, 0.0, 1200.0, 100.0), 10_000.0));
        assert!(perspective_too_wide((0.0, 0.0, 1200.01, 100.0), 10_000.0));
        assert!(!perspective_too_wide((-600.0, -50.0, 600.0, 50.0), 10_000.0));
    }

    #[test]
    fn a_frame_looking_at_a_pole_has_bounds_up_to_it() {
        use std::f64::consts::{FRAC_PI_2, PI};
        let frame = Frame::from_linear_rec2020(Rgb32f::new(40, 30), None);
        for turn in [FRAC_PI_2, -FRAC_PI_2] {
            let cam = Camera { f: 40.0, r: linalg::rodrigues([turn, 0.0, 0.0]), cx: 20.0, cy: 15.0 };
            let pole = cam.ray(20.0, 15.0)[1].signum() * FRAC_PI_2 * 100.0; // y points down
            let (x0, y0, x1, y1) = bounds(std::slice::from_ref(&frame), &[Some(cam)], Projection::Spherical, 100.0).unwrap();
            assert!((y0 - pole).abs() < 1e-6 || (y1 - pole).abs() < 1e-6, "{pole}: {y0} … {y1}");
            assert!((x0 + PI * 100.0).abs() < 1e-6 && (x1 - PI * 100.0).abs() < 1e-6, "{x0} … {x1}");
        }
    }
}
