//! Crop ▸ Fill Edges (issue #861): filling the part of a crop extended past the photo.
//!
//! A crop with Extend Past the Edge ([`lcc_develop::Crop::extend`]) may reach past the photo, where the render shows
//! blank canvas. Fill Edges fills that canvas once, on demand, and keeps the result as a patch of the photo's own
//! (EXIF-oriented, as-shot, scene-linear) source, placed past its edges: the same `.lcpatch` file a generative fill
//! makes, in the photo's `genfill/<photo>/edge/` folder (apart from the spot generations, so the Remove panel's list of
//! results never offers it to a spot). [`lcc_develop::DevelopSettings::edge_fill`] refers to it, and renders composite
//! it first thing in the scene-linear stage ([`lcc_pipeline::genpatch::apply_edge_fill`]), so every adjustment applies
//! to it as to the photo and crops or rotations done later carry it along.
//!
//! * **Content-Aware** ([`EdgeFillKind::ContentAware`]): PatchMatch completion ([`lcc_inpaint`]) of the area past the
//!   photo from the photo itself, on this computer, at up to [`WORK_PIXELS`] (a larger area is filled at a lower
//!   resolution: the fill is softer than the photo, and the render adds the photo's grain to it).
//! * **Generative** ([`EdgeFillKind::Generative`]): the same area sent in one request, with the photo around it, to a
//!   generative fill service the user set up with their own key, or filled by the model on this computer. A service is
//!   sent to only after the person has seen the upload and pressed Send ([`crate::genfill_send`],
//!   `docs/generative-fill.md`).
//!
//! Either runs off the UI thread with an activity row and ✕ ([`Session::edge_fill_start`]); the result lands on the
//! photo in one undo step ([`Session::edge_fill_poll`]).

#[cfg(not(target_arch = "wasm32"))]
use crate::genfill_upload::Scrub;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::PhotoId;
use lcc_develop::{DevelopSettings, EdgeFill, EdgeFillKind, EmbeddedLens, GenFill};
use lcc_genfill::PatchLayer;
use lcc_genfill::patch::PatchInfo;
use lcc_geom::Point;
use lcc_pipeline::geometry::Frame;
use lcc_raster::Rgb32f;

#[cfg(not(target_arch = "wasm32"))]
use crate::genfill_send::EdgeSend;

/// The folder (in the photo's generative fill folder) edge fills are kept in.
pub const EDGE_DIR: &str = "edge";
/// The most pixels a content-aware edge fill works at (the area past the photo and the photo around it).
pub const WORK_PIXELS: f64 = 4.0e6;
/// What Fill Edges says when the crop doesn't reach past the photo.
pub const NOTHING_TO_FILL: &str = "the crop doesn't reach past the photo: turn on Extend Past the Edge and drag it out first";

/// The area (source px of an EXIF-oriented `src_w × src_h` source, `[x0, y0, x1, y1]`, past `0..w × 0..h` where it
/// reaches beyond the photo) an edge fill of a photo developed with `s` covers: what its crop shows, with a margin.
/// `None` when the crop doesn't extend or stays on the photo.
pub fn fill_area(s: &DevelopSettings, lens: Option<&EmbeddedLens>, src_w: usize, src_h: usize) -> Option<[f64; 4]> {
    if !s.crop.extend || src_w < 2 || src_h < 2 {
        return None;
    }
    let frame = Frame::with_lens(src_w, src_h, s, true, lens);
    let q = frame.crop_quad_norm();
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    // along each side (lens corrections bend them in the source)
    const STEPS: usize = 32;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        for k in 0..=STEPS {
            let t = k as f64 / STEPS as f64;
            let p = lcc_pipeline::genpatch::transformed_to_source(&frame, Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
            if p.x.is_finite() && p.y.is_finite() {
                (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
            }
        }
    }
    let (sw, sh) = (src_w as f64, src_h as f64);
    if !(x0 < -0.5 || y0 < -0.5 || x1 > sw + 0.5 || y1 > sh + 0.5) || !(x0 < x1 && y0 < y1) {
        return None;
    }
    // a margin, so a small nudge of the crop stays filled; a patch's rectangle stays in −1..2 of the source
    let pad = 0.02 * sw.max(sh) + 8.0;
    Some([(x0 - pad).max(-sw), (y0 - pad).max(-sh), (x1 + pad).min(2.0 * sw), (y1 + pad).min(2.0 * sh)])
}

/// How far (canvas px) into the photo a fill is blended, so no seam shows along the photo's edge.
const FEATHER: usize = 6;

/// The area past the photo and the photo around it, at `k` × the source's resolution.
pub(crate) struct Canvas {
    img: Rgb32f,
    /// Pixels past the photo.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    hole: Vec<bool>,
    /// The fill's weight: 1 past the photo, falling to 0 over [`FEATHER`] px into it.
    alpha: Vec<f32>,
    /// What is filled (made anew): where the weight is above 0.
    fill: Vec<bool>,
}

/// [`Canvas`] of `rect` (source px) of `src` at scale `k`.
fn canvas(src: &Rgb32f, rect: [f64; 4], k: f64) -> Result<Canvas, String> {
    let [x0, y0, x1, y1] = rect;
    let cw = ((x1 - x0) * k).ceil().max(1.0);
    let ch = ((y1 - y0) * k).ceil().max(1.0);
    if !(cw * ch <= lcc_genfill::patch::MAX_PIXELS as f64 && cw.max(ch) <= f64::from(lcc_genfill::patch::MAX_SIDE)) {
        return Err("the area to fill is too large".into());
    }
    let (cw, ch) = (cw as usize, ch as usize);
    let (sw, sh) = (src.width as f64, src.height as f64);
    // the photo at the working resolution (area-downscaled: no aliasing)
    let scaled;
    let base = if k < 0.999 {
        let (bw, bh) = (((sw * k).round() as usize).max(1), ((sh * k).round() as usize).max(1));
        scaled = lcc_raster::resample::try_resize(src, bw, bh, lcc_raster::resample::Filter::Mitchell).map_err(|e| e.to_string())?;
        &scaled
    } else {
        src
    };
    let (bx, by) = (base.width as f64 / sw.max(1.0), base.height as f64 / sh.max(1.0));
    let at = |x: usize, y: usize| (x0 + (x as f64 + 0.5) / k, y0 + (y as f64 + 0.5) / k);
    let on_photo = |(sx, sy): (f64, f64)| sx >= 0.0 && sy >= 0.0 && sx < sw && sy < sh;
    let hole: Vec<bool> = (0..cw * ch).map(|i| !on_photo(at(i % cw, i / cw))).collect();
    let img = Rgb32f::from_fn(cw, ch, |x, y| {
        let (sx, sy) = at(x, y);
        if on_photo((sx, sy)) { base.sample_bilinear((sx * bx) as f32, (sy * by) as f32) } else { [0.0; 3] }
    });
    if !hole.iter().any(|h| *h) {
        return Err(NOTHING_TO_FILL.into());
    }
    if hole.iter().all(|h| *h) {
        return Err("the crop shows none of the photo to fill from".into());
    }
    let mut alpha: Vec<f32> = hole.iter().map(|h| if *h { 1.0 } else { 0.0 }).collect();
    for d in 1..=FEATHER {
        let reach = lcc_inpaint::mask::dilate(cw, ch, &hole, d);
        let a = 1.0 - d as f32 / (FEATHER + 1) as f32;
        for (v, r) in alpha.iter_mut().zip(reach) {
            if r && *v == 0.0 {
                *v = a * a * (3.0 - 2.0 * a);
            }
        }
    }
    let fill = alpha.iter().map(|a| *a > 0.0).collect();
    Ok(Canvas { img, hole, alpha, fill })
}

/// The patch of a filled canvas: the fill past the photo (weight 1, blended into the photo's edge) and the photo
/// itself under it (weight 0).
fn patch(
    c: &Canvas,
    filled: Rgb32f,
    rect: [f64; 4],
    src_w: usize,
    src_h: usize,
    k: f64,
    provider: &str,
    neutral: lcc_genfill::Neutral,
) -> Result<PatchLayer, String> {
    let mut rgb = filled;
    for ((g, o), f) in rgb.data.iter_mut().zip(&c.img.data).zip(&c.fill) {
        if !f {
            *g = *o;
        }
    }
    let alpha = lcc_raster::Plane { width: c.img.width, height: c.img.height, data: c.alpha.clone() };
    let (sw, sh) = (src_w.max(1) as f64, src_h.max(1) as f64);
    let info = PatchInfo {
        rect: [rect[0] / sw, rect[1] / sh, rect[2] / sw, rect[3] / sh],
        source_w: u32::try_from(src_w).unwrap_or(u32::MAX),
        source_h: u32::try_from(src_h).unwrap_or(u32::MAX),
        scale: k.min(1.0),
        provider: provider.to_string(),
        neutral,
        ..Default::default()
    };
    PatchLayer::new(info, rgb, alpha).map_err(|e| e.to_string())
}

/// Content-aware fill of `c`'s hole (PatchMatch completion from the photo around it).
fn complete(c: &Canvas, seed: u64, cancel: &AtomicBool) -> Result<Rgb32f, String> {
    let (w, h) = (c.img.width, c.img.height);
    let flat: Vec<f32> = c.img.data.iter().flatten().copied().collect();
    let params = lcc_inpaint::patchmatch::CompleteParams { seed, ..Default::default() };
    let out = lcc_inpaint::patchmatch::complete_with(w, h, 3, &flat, &c.fill, &params, &|| cancel.load(Ordering::Relaxed))
        .map_err(|_| "cancelled".to_string())?
        .ok_or("there is too little of the photo to fill from")?;
    let data: Vec<[f32; 3]> = out.as_chunks::<3>().0.to_vec();
    if data.len() != w * h {
        return Err("the fill came out the wrong size".into());
    }
    Ok(Rgb32f { width: w, height: h, data })
}

/// What a Fill Edges job needs, taken from the session to its thread.
pub struct Work {
    pub kind: EdgeFillKind,
    pub settings: Arc<DevelopSettings>,
    pub source: crate::media::SourceRef,
    pub header: lcc_pipeline::SourceInfo,
    pub dir: std::path::PathBuf,
    pub id: String,
    /// A generative fill's send.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) send: Option<Box<EdgeSend>>,
}

/// Write `layer` as the edge fill `fill` and say where it lies.
fn keep(
    kind: EdgeFillKind,
    fill: GenFill,
    layer: &PatchLayer,
    dir: &std::path::Path,
    cache: &crate::genfill::PatchCache,
) -> Result<EdgeFill, String> {
    let path = dir.join(fill.file_name(0));
    crate::genfill::write_patch(&path, layer)?;
    cache.forget(&path);
    Ok(EdgeFill { kind, fill, rect: layer.info.rect })
}

/// Run a Fill Edges job (on any thread): content-aware from the full-size source, or the planned generative send.
pub(crate) fn run(w: Work, cancel: &AtomicBool, cache: &crate::genfill::PatchCache) -> Result<(EdgeFill, OnDisk), String> {
    match w.kind {
        EdgeFillKind::ContentAware => {
            let source = w.source.load_source()?;
            let src = &source.image;
            let info = source.info_or(w.header.clone());
            let rect = fill_area(&w.settings, info.lens.as_ref(), src.width, src.height).ok_or(NOTHING_TO_FILL)?;
            let seed = u64::from_str_radix(&w.id, 16).unwrap_or(1);
            let area = (rect[2] - rect[0]) * (rect[3] - rect[1]);
            let k = (WORK_PIXELS / area.max(1.0)).sqrt().min(1.0);
            let c = canvas(src, rect, k)?;
            let filled = complete(&c, seed, cancel)?;
            let layer = patch(&c, filled, rect, src.width, src.height, k, "contentAware", Default::default())?;
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let fill = GenFill { id: w.id, variants: 1, provider: "contentAware".into(), scale: layer.info.scale, ..Default::default() };
            Ok((keep(w.kind, fill, &layer, &w.dir, cache)?, None))
        }
        EdgeFillKind::Generative => {
            #[cfg(not(target_arch = "wasm32"))]
            {
                // (a reply to what was already sent is kept, whatever was cancelled meanwhile)
                let made = crate::genfill_send::post_edges(*w.send.ok_or("no generative fill service chosen")?, cancel)?;
                let fill = GenFill {
                    id: made.id,
                    variants: 1,
                    provider: made.provider,
                    prompt: made.prompt,
                    scale: made.layer.info.scale,
                    ..Default::default()
                };
                // (its record stays until the fill is on the photo)
                Ok((keep(w.kind, fill, &made.layer, &w.dir, cache)?, made.record))
            }
            #[cfg(target_arch = "wasm32")]
            Err("generative fill is not available in the web version".into())
        }
    }
}

/// What using a reply to [`edge_prepare`]'s upload needs, beside the canvas itself ([`EdgePrepared::reference`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct EdgeMeta {
    /// The canvas's size.
    canvas: (usize, usize),
    offset: (usize, usize),
    canvas_in: (usize, usize),
    pub(crate) turn: crate::genfill_upload::Turn,
    rect: [f64; 4],
    k: f64,
    src: (usize, usize),
    gain: f32,
}

/// What a generative edge fill uploads and needs to use the reply.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct EdgePrepared {
    canvas: Canvas,
    /// Canvas pixels that are not the photo's own.
    altered: Vec<bool>,
    /// Where the canvas lies in the picture sent, and that picture's size before the person's Rotate.
    offset: (usize, usize),
    canvas_in: (usize, usize),
    turn: crate::genfill_upload::Turn,
    rect: [f64; 4],
    /// Sent size ÷ native size.
    pub(crate) k: f64,
    src_w: usize,
    src_h: usize,
    neutral: lcc_genfill::Neutral,
    pub(crate) send: (usize, usize),
    /// The picture and mask as sent (`send` is their size).
    pub(crate) rgb: Vec<u8>,
    pub(crate) mask: Vec<u8>,
}

#[cfg(not(target_arch = "wasm32"))]
impl EdgePrepared {
    pub(crate) fn meta(&self) -> EdgeMeta {
        EdgeMeta {
            canvas: (self.canvas.img.width, self.canvas.img.height),
            offset: self.offset,
            canvas_in: self.canvas_in,
            turn: self.turn,
            rect: self.rect,
            k: self.k,
            src: (self.src_w, self.src_h),
            gain: self.neutral.gain,
        }
    }

    /// The canvas as bytes: its pixels, weights, holes, filled and altered pixels.
    pub(crate) fn reference(&self) -> Result<Vec<u8>, String> {
        let c = &self.canvas;
        let n = c.img.data.len();
        let mut out = Vec::new();
        out.try_reserve_exact(n.saturating_mul(19)).map_err(|_| "not enough memory to keep the area".to_string())?;
        out.extend(c.img.data.iter().flatten().flat_map(|v| v.to_le_bytes()));
        out.extend((0..n).flat_map(|i| c.alpha.get(i).copied().unwrap_or(0.0).to_le_bytes()));
        for bits in [&c.hole, &c.fill, &self.altered] {
            out.extend((0..n).map(|i| u8::from(bits.get(i) == Some(&true))));
        }
        Ok(out)
    }

    /// [`Self::reference`] read back. The record may be anyone's: every size is checked before it is used.
    pub(crate) fn restore(m: &EdgeMeta, reference: impl FnOnce(usize) -> Result<Vec<u8>, String>) -> Result<EdgePrepared, String> {
        const DAMAGED: &str = "its record is damaged";
        let (w, h) = m.canvas;
        let side = lcc_genfill::patch::MAX_SIDE as usize;
        let sized = |(a, b): (usize, usize)| a > 0 && b > 0 && a <= side && b <= side && (a as u64 * b as u64) <= lcc_genfill::patch::MAX_PIXELS;
        let placed = m.offset.0.checked_add(w).is_some_and(|x| x <= m.canvas_in.0) && m.offset.1.checked_add(h).is_some_and(|y| y <= m.canvas_in.1);
        let numbers = m.rect.iter().all(|v| v.is_finite()) && m.k > 0.0 && m.k <= 1.0 && m.gain.is_finite() && m.gain > 0.0;
        // (the photo's own size: nothing is reserved by it, and it may hold far more than one patch)
        let src = m.src.0 > 0 && m.src.1 > 0 && m.src.0 <= 1 << 17 && m.src.1 <= 1 << 17;
        if !(sized(m.canvas) && sized(m.canvas_in) && src && placed && numbers) {
            return Err(DAMAGED.into());
        }
        let n = w * h;
        let bytes = reference(n.checked_mul(19).ok_or(DAMAGED)?)?;
        let floats = |from: usize, count: usize| -> Vec<f32> {
            bytes.get(from..from + count * 4).unwrap_or_default().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
        };
        let bits = |from: usize| -> Vec<bool> { bytes.get(from..from + n).unwrap_or_default().iter().map(|v| *v != 0).collect() };
        let pixels = floats(0, n * 3);
        let img = Rgb32f { width: w, height: h, data: pixels.as_chunks::<3>().0.to_vec() };
        let alpha = floats(n * 12, n);
        let (hole, fill, altered) = (bits(n * 16), bits(n * 17), bits(n * 18));
        if img.data.len() != n || alpha.len() != n || altered.len() != n {
            return Err(DAMAGED.into());
        }
        Ok(EdgePrepared {
            canvas: Canvas { img, hole, alpha, fill },
            altered,
            offset: m.offset,
            canvas_in: m.canvas_in,
            turn: m.turn,
            rect: m.rect,
            k: m.k,
            src_w: m.src.0,
            src_h: m.src.1,
            neutral: lcc_genfill::Neutral { gain: m.gain },
            send: (0, 0),
            rgb: Vec::new(),
            mask: Vec::new(),
        })
    }
}

/// The size `rect` (source px) is sent at to `provider`, and the resolution that is (≤ 1).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn edge_send_size(provider: lcc_genfill::cloud::Provider, rect: [f64; 4]) -> ((usize, usize), f64) {
    let info = provider.info();
    let (aw, ah) = (rect[2] - rect[0], rect[3] - rect[1]);
    // one of the service's sizes nearest the area's shape, or the area up to its longest side in the shapes it takes
    let send = match info.sizes.iter().min_by(|a, b| {
        let ar = aw / ah.max(1e-9);
        let da = (f64::from(a.0) / f64::from(a.1) / ar).ln().abs();
        let db = (f64::from(b.0) / f64::from(b.1) / ar).ln().abs();
        da.total_cmp(&db)
    }) {
        Some(&(a, b)) => (a as usize, b as usize),
        None => {
            let k = (f64::from(info.max_side) / aw.max(ah).max(1.0)).min(1.0);
            crate::genfill::free_shape((aw * k).round() as usize, (ah * k).round() as usize, info.max_side as usize)
        }
    };
    // the canvas at a resolution it fits in what is sent; what it leaves over is blank (nothing is stretched)
    let k = (send.0 as f64 / aw.max(1.0)).min(send.1 as f64 / ah.max(1.0)).min(1.0);
    (send, k)
}

/// The upload of a generative fill of `rect` of `src`: the area past the photo with the photo around it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn edge_prepare(provider: lcc_genfill::cloud::Provider, src: &Rgb32f, rect: [f64; 4], scrub: &Scrub) -> Result<EdgePrepared, String> {
    let (send, k) = edge_send_size(provider, rect);
    let mut c = canvas(src, rect, k)?;
    let (w, h) = (c.img.width, c.img.height);
    let origin = (rect[0], rect[1]);
    let painted = c.fill.clone();
    let altered = scrub.apply(&mut c.img, origin, k, &|i| painted.get(i) == Some(&true), None)?;
    // the patch weighs nothing on photo pixels that are not the photo's own, or in a Generate spot's hole
    let holes = scrub.other_holes(None, origin, k, w, h);
    for (i, a) in c.alpha.iter_mut().enumerate() {
        if c.hole.get(i) == Some(&false) && (altered.get(i) == Some(&true) || holes.get(i) == Some(&true)) {
            *a = 0.0;
        }
    }
    // the hole sent as the photo's average colour (the encoding is measured on the photo's own pixels)
    let known: Vec<[f32; 3]> =
        c.img.data.iter().enumerate().filter(|(i, _)| c.hole.get(*i) == Some(&false) && altered.get(*i) == Some(&false)).map(|(_, p)| *p).collect();
    let known = Rgb32f { width: known.len(), height: 1, data: known };
    let mean = crate::genfill_upload::mean_of(&known, |_| true);
    let neutral = lcc_genfill::Neutral::for_crop(&known);
    // a send pixel is generated when any canvas pixel under it is filled (grown a little: no seam left)
    let grown = lcc_inpaint::mask::dilate(w, h, &c.fill, 2);
    let offset = (send.0.saturating_sub(w) / 2, send.1.saturating_sub(h) / 2);
    let on_canvas =
        |x: usize, y: usize| (x >= offset.0 && y >= offset.1 && x - offset.0 < w && y - offset.1 < h).then(|| (y - offset.1) * w + (x - offset.0));
    let flat = Rgb32f::from_fn(send.0, send.1, |x, y| match on_canvas(x, y) {
        Some(i) if c.hole.get(i) == Some(&false) => c.img.data.get(i).copied().unwrap_or(mean),
        _ => mean,
    });
    let mask =
        lcc_raster::Image::from_fn(send.0, send.1, |x, y| if on_canvas(x, y).is_some_and(|i| grown.get(i) == Some(&true)) { 255u8 } else { 0 });
    let turn = scrub.turn();
    let picture = turn.turn(flat);
    let rgb = neutral.encode(&picture);
    let mask = turn.turn(mask).data;
    let sent = (picture.width, picture.height);
    Ok(EdgePrepared {
        canvas: c,
        altered,
        offset,
        canvas_in: send,
        turn,
        rect,
        k,
        src_w: src.width,
        src_h: src.height,
        neutral,
        send: sent,
        rgb,
        mask,
    })
}

/// The patch of a reply to [`edge_prepare`]'s upload, matched to the photo along the edge.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn edge_finish(p: &EdgePrepared, img: &lcc_genfill::cloud::Image, provider: &str) -> Result<PatchLayer, String> {
    use lcc_raster::resample::{Filter, resize};
    let c = &p.canvas;
    let lin = p.turn.back(p.neutral.decode(img.width, img.height, &img.rgb).ok_or("the provider sent an unreadable image")?);
    let (sw, sh) = p.canvas_in;
    let full = if (lin.width, lin.height) == (sw, sh) { lin } else { resize(&lin, sw, sh, Filter::Mitchell) };
    let (w, h) = (c.img.width, c.img.height);
    let mut lin = Rgb32f::from_fn(w, h, |x, y| full.get_clamped((x + p.offset.0) as isize, (y + p.offset.1) as isize));
    let near = lcc_inpaint::mask::dilate(w, h, &c.fill, 16);
    let ring: Vec<bool> = near.iter().zip(&c.fill).enumerate().map(|(i, (n, f))| *n && !*f && p.altered.get(i) == Some(&false)).collect();
    let _ = lcc_genfill::matching::match_to_surroundings(&mut lin, &c.img, &c.fill, &ring);
    patch(c, lin, p.rect, p.src_w, p.src_h, p.k, provider, p.neutral)
}

pub struct Job {
    pub photo: PhotoId,
    pub kind: EdgeFillKind,
    /// Which opening of which library it is for.
    library: u64,
    /// The service it sends to; `None` when it is made on this computer.
    to: Option<String>,
    /// The generation on record it fetches, when it sends nothing.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fetching: Option<String>,
    /// The fill, and the record it was made from, which goes once the fill is on the photo.
    outcome: Mutex<Option<Result<(EdgeFill, OnDisk), String>>>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub fn running(&self) -> bool {
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner).is_none()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A request record to take off once its fill is on the photo: the photo's folder and the generation.
type OnDisk = Option<(std::path::PathBuf, String)>;

/// The session's Fill Edges state.
#[derive(Default)]
pub struct EdgeFillState {
    pub job: Option<Arc<Job>>,
}

impl EdgeFillState {
    pub fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.running())
    }
}

impl crate::Session {
    /// Where photo `id`'s edge fills are kept.
    pub fn edge_fill_dir(&self, id: PhotoId) -> std::path::PathBuf {
        self.genfill_dir(id).join(EDGE_DIR)
    }

    /// Fill the area of photo `id`'s crop past the photo ([`EdgeFillKind`]). `generative` is the service's id (empty
    /// for the default) and prompt; only the model on this computer is started this way, a service needs the person's
    /// press ([`crate::genfill_send`]). In the app it runs in the background
    /// ([`crate::genfill::GenfillState::background`]) and returns `None`; [`Session::edge_fill_poll`] puts the result on
    /// the photo. Elsewhere it waits and returns the fill, on the photo already.
    pub fn edge_fill_start(&mut self, id: PhotoId, kind: EdgeFillKind, generative: Option<(&str, &str)>) -> Result<Option<EdgeFill>, String> {
        if self.edge_fill.running() {
            return Err("an edge fill is already running; wait for it or cancel it".into());
        }
        let p = self.catalog.photo(id).ok_or("no such photo")?;
        if !p.develop.crop.extend {
            return Err(NOTHING_TO_FILL.into());
        }
        if p.width >= 2 && p.height >= 2 && fill_area(&p.develop, crate::media::render_lens(p), p.width as usize, p.height as usize).is_none() {
            return Err(NOTHING_TO_FILL.into());
        }
        if kind == EdgeFillKind::Generative {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let (pid, prompt) = generative.unwrap_or_default();
                return self.genfill_edges_local(id, pid, prompt);
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = generative;
                return Err("generative fill is not available in the web version".into());
            }
        }
        let work = self.edge_fill_work(
            id,
            kind,
            #[cfg(not(target_arch = "wasm32"))]
            None,
        )?;
        self.edge_fill_run(id, work, None)
    }

    /// Start a planned generative edge fill (`to`: the service it goes to, which bills it; `None` for this computer).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn edge_fill_send(&mut self, id: PhotoId, send: EdgeSend, to: Option<String>) -> Result<Option<EdgeFill>, String> {
        if self.edge_fill.running() {
            return Err("an edge fill is already running; wait for it or cancel it".into());
        }
        let work = self.edge_fill_work(id, EdgeFillKind::Generative, Some(Box::new(send)))?;
        self.edge_fill_run(id, work, to)
    }

    fn edge_fill_work(
        &mut self,
        id: PhotoId,
        kind: EdgeFillKind,
        #[cfg(not(target_arch = "wasm32"))] send: Option<Box<EdgeSend>>,
    ) -> Result<Work, String> {
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        Ok(Work {
            kind,
            settings: p.develop.clone(),
            source: self.media.source_ref_uncached(&p, crate::media::SourceLevel::Full),
            header: crate::media::source_info(&p),
            dir: self.edge_fill_dir(id),
            id: crate::genfill::new_id(id.0),
            #[cfg(not(target_arch = "wasm32"))]
            send,
        })
    }

    fn edge_fill_run(&mut self, id: PhotoId, work: Work, to: Option<String>) -> Result<Option<EdgeFill>, String> {
        use crate::activity::Cancel;
        let service = to.is_some();
        let kind = work.kind;
        let cancel = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_arch = "wasm32"))]
        let fetching = work.send.as_deref().and_then(EdgeSend::fetching_edges);
        #[cfg(target_arch = "wasm32")]
        let fetching: Option<String> = None;
        // (fetching a result on record loses nothing if the app quits: its own kind)
        let activity = if !service {
            "edgeFill"
        } else if fetching.is_some() {
            "genfillFetch"
        } else {
            "genfillEdges"
        };
        let library = self.library_generation;
        let job = Arc::new(Job { photo: id, kind, library, to, fetching, outcome: Mutex::new(None), cancel: cancel.clone() });
        let guard = self.activity.start(activity, "Filling edges", Cancel::Flag(cancel.clone()));
        let cache = self.genfill.cache.clone();
        let j = job.clone();
        let body = move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(work, &cancel, &cache)))
                .unwrap_or_else(|_| Err("the edge fill stopped unexpectedly".into()));
            // (a fill that was sent to a service is paid for and kept; the run says itself when it was stopped before
            // that. What was made on this computer is dropped)
            let r = if cancel.load(Ordering::Relaxed) && !service { Err("cancelled".to_string()) } else { r };
            *j.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        };
        self.edge_fill.job = Some(job);
        #[cfg(not(target_arch = "wasm32"))]
        if self.genfill.background {
            std::thread::Builder::new()
                .name("edge fill".into())
                .spawn(move || {
                    let _guard = guard;
                    body();
                })
                .map_err(|e| {
                    self.edge_fill.job = None;
                    format!("could not start the edge fill: {e}")
                })?;
            return Ok(None);
        }
        body();
        drop(guard);
        match self.edge_fill_poll() {
            Some(r) => r.map(Some),
            None => Err("the edge fill ended without a result".into()),
        }
    }

    /// Put a finished Fill Edges job's fill on its photo (one undo step) and report it. Cheap when nothing is
    /// running: the app calls it every frame.
    pub fn edge_fill_poll(&mut self) -> Option<Result<EdgeFill, String>> {
        let job = self.edge_fill.job.clone()?;
        let outcome = job.outcome.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        self.edge_fill.job = None;
        #[cfg(not(target_arch = "wasm32"))]
        if outcome.is_err()
            && !job.cancel.load(Ordering::Relaxed)
            && let Some(id) = &job.fetching
        {
            self.genfill_fetch_failed(id);
        }
        Some(outcome.and_then(|(fill, record)| {
            if job.library != self.library_generation {
                return Err("another catalog was opened, so the fill was not put on the photo; its file is in that catalog's folder".into());
            }
            let mut d = (*self.develop_of(job.photo).ok_or("the photo is gone")?).clone();
            // (it lands whatever happened meanwhile: the fill is kept with the crop's reach)
            d.crop.extend = true;
            d.edge_fill = Some(fill.clone());
            self.set_develop(job.photo, d, "Fill Edges").map_err(|e| e.to_string())?;
            // the fill is on the photo: its request's record has done its work
            #[cfg(not(target_arch = "wasm32"))]
            if let Some((photo_dir, id)) = &record {
                crate::genfill_records::remove(photo_dir, id);
            }
            #[cfg(target_arch = "wasm32")]
            let _ = record;
            Ok(fill)
        }))
    }

    /// Stop a running Fill Edges that `provider` makes: the yes it was sent on is gone (consent, the key).
    pub(crate) fn edge_fill_stop_sending(&mut self, provider: &str) {
        if self.edge_fill.job.as_ref().is_some_and(|j| j.to.as_deref() == Some(provider)) {
            self.edge_fill_cancel();
        }
    }

    /// Cancel a running Fill Edges that the model on this computer is making (one that sends to no service).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn edge_fill_stop_local(&mut self) {
        if self.edge_fill.job.as_ref().is_some_and(|j| j.to.is_none() && j.fetching.is_none() && j.kind == EdgeFillKind::Generative) {
            self.edge_fill_cancel();
        }
    }

    /// Cancel a running Fill Edges job; `false` when none is running.
    pub fn edge_fill_cancel(&mut self) -> bool {
        match &self.edge_fill.job {
            Some(j) if j.running() => {
                j.cancel();
                true
            }
            _ => false,
        }
    }
}

/// A Fill Edges going to `to` still running on `photo`: its cancel flag.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn running_for_test(s: &mut crate::Session, photo: PhotoId, to: Option<&str>) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let to = to.map(str::to_string);
    let kind = EdgeFillKind::Generative;
    s.edge_fill.job = Some(Arc::new(Job { photo, kind, library: 0, to, fetching: None, outcome: Mutex::new(None), cancel: cancel.clone() }));
    cancel
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extended(rect: [f64; 4]) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.crop.extend = true;
        s.crop.geometry.rect = lcc_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]);
        s
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_record_of_a_large_photo_is_restored_whatever_its_size() {
        let src = Rgb32f::from_fn(200, 100, |_, _| [0.3; 3]);
        let s = extended([-0.2, 0.0, 1.4, 1.0]);
        let scrub = crate::genfill_upload::Scrub::new(200, 100, &s, None, None, false).unwrap();
        let rect = fill_area(&s, None, 200, 100).unwrap();
        let prepared = edge_prepare(lcc_genfill::cloud::Provider::Bfl, &src, rect, &scrub).unwrap();
        let reference = prepared.reference().unwrap();
        let mut meta = prepared.meta();
        // (more pixels than one patch may hold: the photo is not a patch)
        meta.src = (12_000, 9_000);
        assert!(EdgePrepared::restore(&meta, |_| Ok(reference.clone())).is_ok());
        meta.src = (1 << 20, 9_000);
        assert!(EdgePrepared::restore(&meta, |_| Ok(reference.clone())).is_err());
    }

    #[test]
    fn the_fill_area_covers_the_crop_past_the_photo() {
        let a = fill_area(&extended([-0.25, 0.0, 1.0, 1.0]), None, 400, 300).unwrap();
        assert!(a[0] <= -100.0 && a[0] > -140.0, "{a:?}");
        assert!(a[2] >= 400.0 && a[3] >= 300.0);
        // a crop on the photo has nothing to fill
        assert_eq!(fill_area(&extended([0.1, 0.1, 0.9, 0.9]), None, 400, 300), None);
        let mut off = extended([-0.25, 0.0, 1.0, 1.0]);
        off.crop.extend = false;
        assert_eq!(fill_area(&off, None, 400, 300), None);
    }

    #[test]
    fn hostile_crops_give_no_area_or_one_in_bounds() {
        for r in [[f64::NAN, 0.0, 1.0, 1.0], [-1e300, -1e300, 1e300, 1e300], [f64::INFINITY, 0.0, 2.0, 1.0], [0.5, 0.5, 0.5, 0.5]] {
            let mut s = extended(r);
            s.crop.geometry.angle = 44.0;
            if let Some(a) = fill_area(&s, None, 400, 300) {
                assert!(a.iter().all(|v| v.is_finite()) && a[0] >= -400.0 && a[2] <= 800.0 && a[1] >= -300.0 && a[3] <= 600.0, "{a:?}");
            }
        }
        assert_eq!(fill_area(&extended([-0.5, 0.0, 1.0, 1.0]), None, 0, 0), None);
    }

    #[test]
    fn a_content_aware_fill_covers_the_canvas_and_keeps_the_photo() {
        let src = Rgb32f::from_fn(64, 48, |x, y| [0.2 + 0.3 * ((x / 4 + y / 4) % 2) as f32, 0.4, 0.1]);
        let rect = [-16.0, 0.0, 64.0, 48.0];
        let c = canvas(&src, rect, 1.0).unwrap();
        assert_eq!(c.hole.iter().filter(|h| **h).count(), 16 * 48);
        let filled = complete(&c, 1, &AtomicBool::new(false)).unwrap();
        let layer = patch(&c, filled, rect, 64, 48, 1.0, "contentAware", Default::default()).unwrap();
        // past the photo: filled with the photo's own colours, fully weighted
        for y in 0..48 {
            for x in 0..16 {
                let i = y * 80 + x;
                assert_eq!(layer.alpha.data[i], 1.0);
                assert!(layer.rgb.data[i].iter().all(|v| (0.05..0.65).contains(v)), "{:?}", layer.rgb.data[i]);
            }
        }
        // on the photo, past the blend at its edge: the photo itself, unweighted
        assert_eq!(layer.alpha.data[40], 0.0);
        assert_eq!(layer.rgb.data[40], src.data[24]);
        assert!((0.01..0.99).contains(&layer.alpha.data[18]), "blended at the edge: {}", layer.alpha.data[18]);
        assert!((layer.info.rect[0] + 0.25).abs() < 1e-9);
    }

    #[test]
    fn a_canvas_with_nothing_past_the_photo_is_refused() {
        let src = Rgb32f::from_fn(32, 32, |_, _| [0.5; 3]);
        assert!(canvas(&src, [0.0, 0.0, 32.0, 32.0], 1.0).is_err());
        assert!(canvas(&src, [-64.0, -64.0, -32.0, -32.0], 1.0).is_err());
        assert!(canvas(&src, [-1e9, -1e9, 1e9, 1e9], 1.0).is_err());
    }
}
