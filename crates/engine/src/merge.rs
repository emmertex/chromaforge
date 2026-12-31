//! Photo Merge (HDR, Panorama, HDR Panorama, Focus Stack) in the library.
//!
//! A merge is planned from the session ([`crate::Session::plan_merge`] → [`MergeJob`], which is
//! `Send` and self-contained), run anywhere (a worker thread in the app, inline for the CLI/MCP:
//! [`MergeJob::run`], with progress and cancellation), and finished on the session
//! ([`crate::Session::finish_merge`]): the DNG is written next to the first source photo
//! (`<name>-HDR.dng`, `-Pano.dng`, `-HDR-Pano.dng`, `-Focus.dng`), imported, added to the album the merge was started from, selected, and given Auto Settings /
//! the auto-crop rectangle when asked. A *preview* run works on ≤ 1024 px frames and returns a
//! rendered image (with the deghost overlay when asked) instead of a file.

use std::sync::Arc;

use lcc_catalog::{AlbumId, PhotoId, Source};
use lcc_develop::DevelopSettings;
use lcc_merge::pano::MAX_MEGAPIXELS;
use lcc_merge::{Deghost, FocusOptions, Frame, HdrOptions, PanoOptions, Projection};
use lcc_pipeline::{Quality, RenderRequest, SourceInfo};
use lcc_raster::{Rgb32f, Rgba8};
use lcc_raw::linear_source::{MergeMarker, MergeResult, photo_merge_software};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::files::MosaicRepair;
use crate::media::LoadOptions;
use crate::{EngineError, Result, Session};

/// Why `merge.hdrBatch` found nothing to merge.
pub const NO_BRACKET_SETS: &str =
    "no bracket sets among these photos: select stacks, or photos taken less than a second apart at different exposures";

/// Why an HDR panorama merge with `bracket = 0` (auto) could not start: the photos' EXIF does not show how many
/// exposures were shot at each position. The app's Photo Merge dialog recognises this text and tells the user where
/// its "Photos per bracket" option is.
pub const BRACKET_NOT_DETECTED: &str = "could not tell from the photos' EXIF how many exposures were shot at each position: \
     set the photos per bracket (the `bracket` option; in the Photo Merge dialog, \"Photos per bracket\") to the number of \
     exposures in each bracket, for example 3";

/// Long edge of the frames of a preview merge.
pub const PREVIEW_EDGE: usize = 1024;
/// Photos a preview decodes at once.
const PREVIEW_LOADS: usize = 4;
// a focus stack reads its small versions this many at a time: the estimate must count as many decoders
const _: () = assert!(lcc_merge::focus::PARALLEL_LOADS <= PREVIEW_LOADS);

/// HDR saturation maps, validity masks and alignment working copies above the retained RGB frames.
const HDR_WORKING_BYTES_PER_PIXEL: usize = 12;
/// The largest one-off decoder working set, per source pixel.
pub(crate) const DECODE_WORKING_BYTES_PER_PIXEL: usize = 16;
/// Preview frames retained between option changes (PR #2010).
const PREVIEW_CACHE_RESERVE_BYTES: usize = 512 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MergeKind {
    Hdr {
        hdr: HdrOptions,
    },
    Panorama {
        pano: PanoOptions,
    },
    /// Merge each bracket (`bracket` consecutive photos; 0 = detect from EXIF), then stitch.
    HdrPanorama {
        hdr: HdrOptions,
        pano: PanoOptions,
        bracket: usize,
    },
    /// Photos focused at different distances → one sharp throughout.
    FocusStack {
        focus: FocusOptions,
    },
    /// The frames of a Nikon pixel-shift series (4, 8, 16 or 32 shots) → one image with full colour at every pixel,
    /// merged on the raw mosaics ([`lcc_merge::pixelshift`]): registered (the frames' positions measured on the data and
    /// the image reconstructed from them, [`lcc_merge::pixelshift_registered`]) or plain (the camera's own pattern).
    PixelShift {
        #[serde(default = "registered_by_default")]
        registered: bool,
    },
}

fn registered_by_default() -> bool {
    true
}

impl MergeKind {
    fn suffix(&self) -> &'static str {
        match self {
            MergeKind::Hdr { .. } => "HDR",
            MergeKind::Panorama { .. } => "Pano",
            MergeKind::HdrPanorama { .. } => "HDR-Pano",
            MergeKind::FocusStack { .. } => "Focus",
            MergeKind::PixelShift { .. } => "PixelShift",
        }
    }
    fn min_photos(&self) -> usize {
        match self {
            MergeKind::HdrPanorama { .. } | MergeKind::PixelShift { .. } => 4,
            _ => 2,
        }
    }
}

/// Why a selection is not merged as a pixel-shift series. [`std::fmt::Display`] words it in English for the CLI and the
/// command layer; a front end matches on it to word it in the person's language.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum PixelShiftRefusal {
    /// A selected photo has no file the merge can read.
    #[error("{name}: Pixel Shift needs photo files")]
    NotFiles { name: String },
    /// A file could not be read.
    #[error("{name}: {reason}")]
    Unreadable { name: String, reason: String },
    /// A file is not a pixel-shift frame.
    #[error("{name}: {why}")]
    NotFrame { name: String, why: lcc_raw::pixel_shift::HeaderError },
    /// The files are not one complete series.
    #[error("Pixel Shift: {0}")]
    Series(lcc_raw::pixel_shift::SeriesError),
    /// A series with a shot count that has not been measured.
    #[error("Pixel Shift: {0}-shot series are not supported yet")]
    Unsupported(u16),
    /// A series from a body whose pixel shift has not been measured ([`lcc_merge::pixelshift::measured_camera`]).
    #[error("Pixel Shift: series from {camera} are not supported yet: only the Nikon Z 8 has been measured")]
    UnsupportedCamera { camera: String },
}

/// Where a merge writes its result before a free name is looked for: next to the first source, or in `output_dir`.
fn merge_target(first: &str, output_dir: Option<&str>) -> String {
    match (output_dir, std::path::Path::new(first).file_name()) {
        (Some(dir), Some(name)) => std::path::Path::new(dir).join(name).to_string_lossy().to_string(),
        _ => first.to_string(),
    }
}

/// What planning a pixel-shift merge found out about its series: the frames in series order (frame 01 first).
#[derive(Clone, Debug, PartialEq)]
pub struct PixelShiftPlan {
    /// Shots in the series.
    pub count: u16,
    pub frames: Vec<PixelShiftFrame>,
    /// What the catalog adds to frame 01's file metadata ([`pixel_shift_metadata`]): the union of the frames' keywords,
    /// and frame 01's descriptive fields as they stand in the catalog.
    pub metadata: lcc_meta::Metadata,
    /// The registered merge would not fit in the memory the merge may use: the series is merged plainly, and says why.
    pub memory_limited: bool,
}

/// The descriptive metadata a pixel-shift merge takes from the catalog, for `ids` in series order (frame 01 first).
///
/// - Keywords: those of every frame (the catalog's, hierarchy kept, each once whatever its case), written as a sidecar
///   writes them ([`lcc_catalog::keywords::to_file`]).
/// - From frame 01 as the catalog has it: creator, copyright and rights, title, headline, caption, IPTC descriptive
///   fields, location and GPS.
/// - Not taken: rating, colour label, flag, edit settings. Camera, lens, exposure and capture time come from frame 01's
///   file, not from here.
pub(crate) fn pixel_shift_metadata(catalog: &lcc_catalog::Catalog, ids: &[PhotoId]) -> lcc_meta::Metadata {
    let text = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    let mut keywords: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for photo in ids.iter().filter_map(|id| catalog.photo(*id)) {
        for k in &photo.meta.keywords {
            if seen.insert(k.trim().to_lowercase()) {
                keywords.push(k.clone());
            }
        }
    }
    let files = lcc_catalog::keywords::to_file(&keywords);
    let mut out = lcc_meta::Metadata { keywords: files.flat, hierarchical_keywords: files.hierarchical, ..Default::default() };
    if let Some(first) = ids.first().and_then(|id| catalog.photo(*id)) {
        let m = &first.meta;
        out.copyright = text(&m.copyright);
        out.copyright_marked = m.copyright_status.marked();
        out.usage_terms = text(&m.usage_terms);
        out.copyright_url = text(&m.copyright_url);
        out.artist = text(&m.creator);
        out.contact = m.contact.clone();
        out.title = text(&m.title);
        out.headline = text(&m.headline);
        out.caption = text(&m.caption);
        out.description_writer = text(&m.description_writer);
        out.category = text(&m.category);
        out.supplemental_categories = m.supplemental_categories.clone();
        out.subject_code = m.subject_code.clone();
        out.alt_text = text(&m.alt_text);
        out.extended_description = text(&m.extended_description);
        m.write_location(&mut out);
    }
    out
}

/// One frame of a planned pixel-shift merge.
#[derive(Clone, Debug, PartialEq)]
pub struct PixelShiftFrame {
    /// Number in the series, 1-based.
    pub index: u16,
    pub file_name: String,
    /// Capture time as the catalog has it (ISO 8601, local).
    pub captured: String,
    pub counter: u32,
}

/// Compression of the merged DNG (measured on a 16-shot series of 16512 × 11008: see `docs/pixel-shift.md`).
/// The reason a pixel-shift merge was not registered, in plain words (English), from its code.
pub use crate::merge_pixel_shift::reason_message as fallback_message;

pub(crate) const PIXEL_SHIFT_PACKING: lcc_merge::pixelshift::DngPacking = lcc_merge::pixelshift::DngPacking::LosslessJpeg;

/// Options that apply after the merge.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MergeFinish {
    pub auto_settings: bool,
    /// Stack the result on top of its sources (collapsed); the result's caption also lists them.
    pub stack: bool,
    /// Preview only: tint deghosted areas red.
    pub show_overlay: bool,
    /// HDR only: also write the aligned frames as a layered PSD/PSB ([`crate::merge_layers`]).
    pub layers: Option<crate::merge_layers::LayerOutput>,
    /// Write the result into this folder instead of next to the first source (the file name is the same).
    pub output_dir: Option<String>,
}

/// The decoded photos of recent merge previews, so a preview whose options change (another projection, a deghost
/// amount) reads and decodes nothing again. Keyed by file (path, size, modification time), preview size and
/// orientation; at most [`FRAME_CACHE_BYTES`], the least recently used out first. Full-size merges don't use it.
#[derive(Clone, Default)]
pub struct FrameCache(Arc<std::sync::Mutex<Vec<(FrameKey, Frame)>>>);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrameKey {
    path: String,
    len: u64,
    modified: Option<std::time::SystemTime>,
    edge: usize,
    orient: bool,
    /// What the frame's mosaic was repaired and read with, and by which body corrections ([`MosaicRepair`]): a changed
    /// setting, decoder or body map is another picture.
    repair: MosaicRepair,
}

/// Memory the decoded preview photos may take (a 1024 px frame is about 9 MB).
const FRAME_CACHE_BYTES: usize = 512 << 20;

impl FrameCache {
    /// The key of `path` as it is on disk now; `None` when the file can't be looked at (no caching then).
    pub(crate) fn key(path: &str, edge: usize, orient: bool, repair: MosaicRepair) -> Option<FrameKey> {
        let m = std::fs::metadata(path).ok()?;
        Some(FrameKey { path: path.to_string(), len: m.len(), modified: m.modified().ok(), edge, orient, repair })
    }

    fn get(&self, key: &FrameKey) -> Option<Frame> {
        let mut v = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let i = v.iter().position(|(k, _)| k == key)?;
        let e = v.remove(i);
        let f = e.1.clone();
        v.push(e);
        Some(f)
    }

    fn put(&self, key: FrameKey, frame: &Frame) {
        let bytes = |f: &Frame| f.image.data.len() * std::mem::size_of::<[f32; 3]>();
        let mut v = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        v.retain(|(k, _)| *k != key);
        v.push((key, frame.clone()));
        while v.len() > 1 && v.iter().map(|(_, f)| bytes(f)).sum::<usize>() > FRAME_CACHE_BYTES {
            v.remove(0);
        }
    }

    /// Photos held.
    pub fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Reads a source photo's bytes (by catalog path).
pub type ByteReader = Arc<dyn Fn(&str) -> std::result::Result<Vec<u8>, String> + Send + Sync>;

/// A planned merge, detached from the session.
#[derive(Clone)]
pub struct MergeJob {
    pub kind: MergeKind,
    pub finish: MergeFinish,
    pub sources: Vec<(PhotoId, String)>,
    /// A pixel-shift merge: the series the sources were found to be (`sources` are in series order).
    pub pixel_shift: Option<PixelShiftPlan>,
    /// `Some(edge)`: preview at that frame size; `None`: the full-resolution merge.
    pub preview: Option<usize>,
    /// A full-size panorama whose photos would not fit in memory at their own size: the size they are read at
    /// instead ([`Session::plan_merge`] fits it; `None`: their own size).
    pub work_scale: Option<WorkScale>,
    /// The regular album the library showed when the merge was planned: the result joins it, as
    /// Lightroom Classic adds a merge to the collection it was started from (upstream #3745).
    pub album: Option<AlbumId>,
    pub read: ByteReader,
    /// Previews: the session's decoded photos ([`FrameCache`]).
    pub frames: Option<FrameCache>,
    /// How each source's mosaic is repaired before anything reads it (its photo's pixel-repair and outlier settings
    /// and decoder, by path), as its plain development does ([`crate::files::MosaicRepair`]). A source not listed gets
    /// [`MergeJob::default_repair`].
    pub repair: Arc<std::collections::HashMap<String, MosaicRepair>>,
}

/// How much smaller a full-size merge reads its photos so it fits in memory ([`MergeJob::work_scale`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkScale {
    /// The longest edge each photo is read at.
    pub edge: usize,
    /// How many times fewer pixels the photos have so (at least 1).
    pub area: f64,
}

/// What a merge produced.
pub struct MergeOutput {
    /// The DNG (also for previews, at preview size).
    pub dng: Vec<u8>,
    pub preview: Option<Rgba8>,
    /// Auto-crop rectangle (normalised x, y, w, h) for panoramas.
    pub crop: Option<[f64; 4]>,
    /// Statistics for the caller (exposures, alignment, projection, …).
    pub info: Value,
    /// The layered PSD/PSB when [`MergeFinish::layers`] asked for one (full-size runs only).
    pub(crate) layers: Option<crate::cmd::edit_in::LayeredDocument>,
}

pub type ProgressFn<'a> = dyn Fn(f32, &str) -> bool + Sync + 'a;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl MergeJob {
    fn load(&self, orient: bool, progress: &ProgressFn, span: (f32, f32)) -> std::result::Result<Vec<Frame>, String> {
        self.load_sources(&self.sources, orient, progress, span)
    }

    /// How a source is repaired when no photo's settings say ([`Self::repair`]): the repair of a raw nobody has edited,
    /// [`MosaicRepair::default`] (pixel repair and the outlier pass on, as a new raw's develop settings have them). Every
    /// source a command plans has its photo's own, so this is for a job built by hand.
    pub fn default_repair() -> MosaicRepair {
        MosaicRepair::default()
    }

    /// How the mosaic of the source at `path` is repaired before anything reads it, and which decoder reads it.
    pub(crate) fn repair_of(&self, path: &str) -> MosaicRepair {
        self.repair.get(path).copied().unwrap_or_else(Self::default_repair)
    }

    /// The hook that repairs the mosaic of the source at `path` as its photo's plain development does, with nothing
    /// learnt into the camera body's map ([`crate::files::repair_for_merge`]). Every loader of a merge's raw frames
    /// repairs through it (or through the same function): a defective photosite left in every frame is a block of
    /// identical outliers in the merged picture.
    pub(crate) fn prepare<'a>(&'a self, path: &'a str) -> impl Fn(&mut lcc_raw::RawImage, &[u8]) + Sync + 'a {
        let repair = self.repair_of(path);
        move |raw, bytes| crate::files::repair_for_merge(raw, bytes, path, &repair)
    }

    /// The hook that decodes the raw at `path` with its camera's decoder ([`crate::raw_decoder::decode_with`] of the
    /// reader in [`Self::repair_of`], the one the preview cache's key names), as the photo's plain development and the
    /// denoiser do. Every loader of a merge's raw frames decodes through it.
    pub(crate) fn decode<'a>(&'a self, path: &'a str) -> impl Fn(&[u8]) -> lcc_raw::Result<lcc_raw::RawImage> + Sync + 'a {
        let reader = self.repair_of(path).reader;
        move |bytes| crate::raw_decoder::decode_with(bytes, &reader)
    }

    /// One photo as a merge frame, from the preview cache when it holds it.
    pub(crate) fn load_one(&self, path: &str, orient: bool) -> std::result::Result<Frame, String> {
        let key = self.frames.as_ref().and(self.preview).and_then(|edge| FrameCache::key(path, edge, orient, self.repair_of(path)));
        if let (Some(cache), Some(k)) = (&self.frames, &key)
            && let Some(f) = cache.get(k)
        {
            return Ok(f);
        }
        let bytes = (self.read)(path)?;
        // a raw without colour matrices of its own starts from the colour it has when opened alone (#965)
        let f = lcc_merge::load_frame_prepared(
            &bytes,
            self.preview.or(self.work_scale.map(|w| w.edge)),
            orient,
            &crate::camera_preview::starting_colour_tags,
            &self.decode(path),
            &self.prepare(path),
        )
        .map_err(|e| format!("{path}: {e}"))?;
        if let (Some(cache), Some(k)) = (&self.frames, key) {
            cache.put(k, &f);
        }
        Ok(f)
    }

    fn load_sources(
        &self,
        sources: &[(PhotoId, String)],
        orient: bool,
        progress: &ProgressFn,
        span: (f32, f32),
    ) -> std::result::Result<Vec<Frame>, String> {
        self.load_sources_as(sources, orient, progress, span, |f| f)
    }

    /// [`Self::load_sources`], each frame passed through `hold` as soon as it is decoded (an HDR bracket keeps its
    /// frames as half floats, so only one is ever at full precision).
    fn load_sources_as<T: Send>(
        &self,
        sources: &[(PhotoId, String)],
        orient: bool,
        progress: &ProgressFn,
        span: (f32, f32),
        hold: impl Fn(Frame) -> T + Sync,
    ) -> std::result::Result<Vec<T>, String> {
        use rayon::prelude::*;
        let done = std::sync::atomic::AtomicUsize::new(0);
        let n = sources.len();
        let one = |(_, path): &(PhotoId, String)| {
            let f = self.load_one(path, orient).map(&hold);
            let k = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            progress(span.0 + (span.1 - span.0) * k as f32 / n.max(1) as f32, "Reading photos");
            f
        };
        // Full-size photos are decoded one at a time (the demosaic is parallel inside): decoding several 60 MP raws at
        // once multiplied the decoders' scratch memory, and a 7-frame bracket ran out of memory. Previews a few at a
        // time: a raw that can't be binned (JPEG XL, linear DNG) still decodes at full size, and a panorama preview of
        // a dozen 48 MP photos all at once reached 40 GB.
        if self.preview.is_none() {
            return sources.iter().map(one).collect();
        }
        let mut frames = Vec::with_capacity(n);
        for chunk in sources.chunks(PREVIEW_LOADS) {
            frames.extend(chunk.par_iter().map(one).collect::<std::result::Result<Vec<_>, _>>()?);
        }
        Ok(frames)
    }

    /// Run the merge. `progress(fraction, stage)` returns false to cancel.
    pub fn run(&self, progress: &ProgressFn) -> std::result::Result<MergeOutput, String> {
        if self.sources.len() < self.kind.min_photos() {
            return Err(format!("select at least {} photos", self.kind.min_photos()));
        }
        if !progress(0.0, "Reading photos") {
            return Err("cancelled".into());
        }
        let sub = |a: f32, b: f32| move |f: f32, s: &str| progress(a + (b - a) * f, s);
        // the reference frame's lens corrections (HDR); panoramas carry none
        let mut lens = Vec::new();
        // the reference photo's unread opcodes and where it is, for the refusal when the DNG is written
        let mut unread_opcodes = 0;
        let mut reference_path = None;
        let mut layers = None;
        // what the file says it is (`linear_source`): the result, whether every photo was a Bayer raw, its size against theirs
        let (mut result, mut bayer, mut scale) = (MergeResult::Hdr, true, 1.0f32);
        let (image, color, orientation, metadata, baseline, samples, crop, mut info, ghost) = match &self.kind {
            MergeKind::Hdr { hdr } => {
                let frames = self.load_sources_as(&self.sources, false, progress, (0.0, 0.3), lcc_merge::HdrFrame::new)?;
                bayer = frames.iter().all(|f| f.frame.bayer);
                let want_layers = self.finish.layers.as_ref().filter(|_| self.preview.is_none());
                let mut r = if let Some(lo) = want_layers {
                    let p = sub(0.3, 0.6);
                    let (r, aligned) = lcc_merge::merge_hdr_frames_aligned(frames, hdr, &p).map_err(err)?;
                    let names: Vec<String> = self
                        .sources
                        .iter()
                        .map(|(_, path)| {
                            std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.clone())
                        })
                        .collect();
                    let lp = |f: f32| progress(0.6 + 0.3 * f, "Writing layers");
                    layers = Some(crate::merge_layers::write(&r, aligned, &names, lo, &lp)?);
                    r
                } else {
                    let p = sub(0.3, 0.9);
                    lcc_merge::merge_hdr_frames(frames, hdr, &p).map_err(err)?
                };
                lens = std::mem::take(&mut r.lens);
                unread_opcodes = r.unread_opcodes;
                reference_path = self.sources.get(r.reference).map(|s| s.1.as_str());
                let info = json!({
                    "reference": self.sources[r.reference].0.0,
                    "ev": r.ev, "evExif": r.ev_exif,
                    "alignment": r.alignments.iter().zip(&r.local_shift).map(|(a, l)| json!({"model": a.model, "inliers": a.inliers, "rmsPx": a.rms, "localPx": l})).collect::<Vec<_>>(),
                });
                let ghost = (!r.ghost.data.is_empty()).then(|| r.ghost.oriented(r.orientation));
                (r.radiance, r.color, r.orientation, r.metadata, r.baseline_exposure, lcc_merge::DngSamples::Half, None, info, ghost)
            }
            MergeKind::Panorama { pano } => {
                require_stitchable(self.sources.len())?;
                // unturned: the stitch applies each photo's lens corrections before it turns it
                let frames = self.load(false, progress, (0.0, 0.25))?;
                (result, bayer) = (MergeResult::Panorama, frames.iter().all(|f| f.bayer));
                let p = sub(0.25, 0.9);
                let input_pixels = frame_pixel_count(&frames)?;
                let available = merge_memory_bytes(crate::memory::total_ram(), crate::memory::budget());
                let fit = fit_in_memory(pano, input_pixels as f64, crate::memory::total_ram());
                let output_limit = panorama_output_limits(available, input_pixels)?;
                let r = lcc_merge::pano::stitch_within_limits(frames, &fit, output_limit, &p).map_err(err)?;
                scale = pano_scale(&r, self.work_scale);
                let info = pano_info(&r, &self.sources, pano, &fit, self.work_scale);
                (r.image, r.color, lcc_geom::Orientation::Normal, r.metadata, r.baseline_exposure, lcc_merge::DngSamples::U16, r.crop, info, None)
            }
            MergeKind::HdrPanorama { hdr, pano, bracket } => {
                let n = self.sources.len();
                let b = if *bracket >= 2 {
                    *bracket
                } else {
                    // the bracket size from the photos' EXIF exposures (read without decoding them)
                    let shots: Vec<BracketExposure> = self
                        .sources
                        .iter()
                        .map(|(_, path)| (self.read)(path).map(|bytes| BracketExposure::of(&lcc_meta::extract(&bytes))).unwrap_or_default())
                        .collect();
                    detect_bracket(&shots).ok_or(BRACKET_NOT_DETECTED)?
                };
                if !n.is_multiple_of(b) || n / b < 2 {
                    return Err(format!("{n} photos don't form brackets of {b} for at least two positions"));
                }
                let groups = n / b;
                require_stitchable(groups)?;
                let mut merged = Vec::new();
                // one bracket at a time: only its photos are held at full size, never all of them
                for (g, set) in self.sources.chunks(b).enumerate() {
                    let at = |t: f32| 0.6 * (g as f32 + t) / groups as f32;
                    let set = self.load_sources_as(set, false, progress, (at(0.0), at(0.5)), lcc_merge::HdrFrame::new)?;
                    bayer &= set.iter().all(|f| f.frame.bayer);
                    let p = sub(at(0.5), at(1.0));
                    let r = lcc_merge::merge_hdr_frames(set, hdr, &p).map_err(err)?;
                    merged.push(Frame {
                        image: r.radiance,
                        clip: f32::INFINITY,
                        // the radiance is in the reference photo's units
                        exposure: r.exposure,
                        raw: r.raw,
                        color: r.color,
                        orientation: r.orientation,
                        metadata: r.metadata,
                        baseline_exposure: r.baseline_exposure,
                        lens: r.lens,
                        unread_opcodes: r.unread_opcodes,
                        wb_multipliers: r.wb_multipliers,
                        display_referred: false,
                        bayer,
                    });
                }
                let p = sub(0.6, 0.9);
                let input_pixels = frame_pixel_count(&merged)?;
                let available = merge_memory_bytes(crate::memory::total_ram(), crate::memory::budget());
                let fit = fit_in_memory(pano, input_pixels as f64, crate::memory::total_ram());
                let output_limit = panorama_output_limits(available, input_pixels)?;
                let r = lcc_merge::pano::stitch_within_limits(merged, &fit, output_limit, &p).map_err(err)?;
                (result, scale) = (MergeResult::HdrPanorama, pano_scale(&r, self.work_scale));
                let mut info = pano_info(&r, &self.sources, pano, &fit, self.work_scale);
                info["bracket"] = json!(b);
                (r.image, r.color, lcc_geom::Orientation::Normal, r.metadata, r.baseline_exposure, lcc_merge::DngSamples::Half, r.crop, info, None)
            }
            MergeKind::FocusStack { focus } => {
                use lcc_merge::MergeError;
                use lcc_merge::focus::Load;
                // frames are read twice (small to align, then full size) and never all held at once,
                // except a preview's: its small versions are what it stacks
                let small = Some(self.preview.map_or(lcc_merge::align::WORK_EDGE, |e| e.min(lcc_merge::align::WORK_EDGE)));
                let kept: std::sync::Mutex<std::collections::HashMap<usize, Frame>> = Default::default();
                let reuse = small == self.preview;
                let no_colour = |_: &mut lcc_raw::RawImage, _: &[u8]| None;
                let all_bayer = std::sync::atomic::AtomicBool::new(true);
                let load = |i: usize, what: Load| {
                    if what == Load::Stack
                        && let Some(f) = kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&i)
                    {
                        return Ok(f);
                    }
                    let path = self.sources.get(i).map(|s| s.1.as_str()).unwrap_or_default();
                    let bytes = (self.read)(path).map_err(MergeError::Decode)?;
                    // only the reference's colour is the result's
                    let colour: &lcc_merge::RawColour =
                        if what == Load::Reference { &crate::camera_preview::starting_colour_tags } else { &no_colour };
                    let f = lcc_merge::load_frame_prepared(
                        &bytes,
                        if what == Load::Align { small } else { self.preview },
                        false,
                        colour,
                        &self.decode(path),
                        &self.prepare(path),
                    )
                    .map_err(|e| match e {
                        MergeError::Decode(m) => MergeError::Decode(format!("{path}: {m}")),
                        e => e,
                    })?;
                    all_bayer.fetch_and(f.bayer, std::sync::atomic::Ordering::Relaxed);
                    if reuse && what == Load::Align {
                        kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(i, f.clone());
                    }
                    Ok(f)
                };
                let p = sub(0.0, 0.9);
                let mut r = lcc_merge::stack_focus(self.sources.len(), &load, focus, &p).map_err(err)?;
                (result, bayer) = (MergeResult::FocusStack, all_bayer.load(std::sync::atomic::Ordering::Relaxed));
                lens = std::mem::take(&mut r.lens);
                unread_opcodes = r.unread_opcodes;
                reference_path = self.sources.get(r.reference).map(|s| s.1.as_str());
                let id = |i: usize| self.sources.get(i).map(|s| s.0.0);
                let info = json!({
                    "reference": id(r.reference),
                    "alignment": r.alignments.iter().map(|a| json!({"model": a.model, "inliers": a.inliers, "rmsPx": a.rms})).collect::<Vec<_>>(),
                    "skipped": r.skipped.iter().filter_map(|&i| id(i)).collect::<Vec<_>>(),
                    "ev": r.ev,
                });
                (r.image, r.color, r.orientation, r.metadata, r.baseline_exposure, lcc_merge::DngSamples::U16, None, info, None)
            }
            MergeKind::PixelShift { .. } => return self.run_pixel_shift(progress),
        };
        if !progress(0.9, "Writing DNG") {
            return Err("cancelled".into());
        }
        let mut metadata = metadata;
        if self.finish.stack {
            let names: Vec<&str> =
                self.sources.iter().map(|(_, p)| std::path::Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p)).collect();
            metadata.caption = Some(format!("Merged from {}", names.join(", ")));
        }
        metadata.software = Some(photo_merge_software());
        // (a preview is made of small versions of the photos, whose noise is not that of a demosaic: it says nothing of them)
        let marker = MergeMarker { result, bayer: bayer && self.preview.is_none(), scale };
        let written =
            lcc_merge::write_photo_merge_dng(&image, &color, orientation, &metadata, baseline, samples, &lens, unread_opcodes, Some(&marker));
        let dng = written.map_err(|e| match (&e, reference_path) {
            // (the refusal is about one file: say which)
            (lcc_merge::MergeError::OpcodesUnread(_), Some(path)) => format!("{path}: {e}"),
            _ => err(e),
        })?;
        info["width"] = json!(image.width);
        info["height"] = json!(image.height);
        let preview = match self.preview {
            Some(edge) => Some(render_preview(&dng, edge, self.finish.auto_settings, crop, ghost.as_ref().filter(|_| self.finish.show_overlay))?),
            None => None,
        };
        progress(1.0, "Done");
        Ok(MergeOutput { dng, preview, crop, info, layers })
    }
}

/// The panorama's pixels per pixel of its photos, along one axis: below 1 when a limit made it smaller, or when the photos
/// were read smaller (`work`).
fn pano_scale(r: &lcc_merge::PanoResult, work: Option<WorkScale>) -> f32 {
    let megapixels = (r.image.width * r.image.height) as f64 / 1e6;
    (megapixels / (r.native_megapixels * work.map_or(1.0, |w| w.area))).sqrt() as f32
}

/// `asked` is what the command asked for, `fit` what ran (held to memory): when the panorama came
/// out smaller than the photos' own resolution, `limit` says why (`memory`, `size`: Lightroom's
/// 512 MP / 65,000 px, or `asked`). Photos read smaller to fit in memory (`work`) make a panorama of fewer pixels than
/// their own: its native size is theirs, and the limit is memory.
fn pano_info(r: &lcc_merge::PanoResult, sources: &[(PhotoId, String)], asked: &PanoOptions, fit: &PanoOptions, work: Option<WorkScale>) -> Value {
    let megapixels = (r.image.width * r.image.height) as f64 / 1e6;
    let native = r.native_megapixels * work.map_or(1.0, |w| w.area);
    let why = if work.is_some() || (fit.max_megapixels < asked.max_megapixels && fit.max_megapixels < native) {
        "memory"
    } else if asked.max_megapixels < MAX_MEGAPIXELS && asked.max_megapixels < native {
        "asked"
    } else {
        "size"
    };
    let limit = (megapixels < native * 0.98).then_some(why);
    json!({
        "projection": r.projection,
        "used": r.used.iter().filter_map(|&i| sources.get(i).map(|s| s.0.0)).collect::<Vec<_>>(),
        "fov": [r.fov.0, r.fov.1],
        "rmsPx": r.rms,
        "gains": r.gains,
        "offsets": r.offsets,
        "vignette": r.vignette,
        "crop": r.crop,
        "megapixels": megapixels,
        "nativeMegapixels": native,
        "limit": limit,
    })
}

/// The stitch's refusal of more frames than it takes, given before any of them is decoded.
fn require_stitchable(frames: usize) -> std::result::Result<(), String> {
    use lcc_merge::pano::MAX_FRAMES;
    if frames > MAX_FRAMES {
        return Err(lcc_merge::MergeError::TooMany(frames, MAX_FRAMES).to_string());
    }
    Ok(())
}

/// Peak memory of a panorama per pixel of its output (bytes), measured as the peak resident size
/// of synthetic stitches of 20–81 MP from 38–154 MP of photos, rounded up from the smaller ones
/// (the larger need less): while the photos are projected they are still held, beside the tiles
/// ([`PANO_TILE_BYTES`] on top of the photos' own 12 bytes a pixel); the blend that follows, the
/// photos freed, peaks at [`PANO_BLEND_BYTES`]. Writing the DNG takes less than either.
///
/// The tile figure takes the photos to cover the output twice over, for planning before anything is decoded; the
/// stitch itself counts the tiles they do cover ([`panorama_output_limits`]).
const PANO_TILE_BYTES: usize = 2 * lcc_merge::pano::TILE_BYTES_PER_PIXEL;
const PANO_BLEND_BYTES: usize = 68;

/// What a merge may use of the computer's memory ([`crate::memory::total_ram`]: a cgroup's memory
/// limit when smaller): three quarters of it (the rest is the system's and the other apps'), less
/// the app's own memory budget (its caches).
pub(crate) fn merge_memory_bytes(ram: Option<usize>, cache_budget: usize) -> usize {
    // a computer whose memory we can't read (Windows) is taken to have 8 GB
    let ram = ram.unwrap_or_else(|| unknown_ram_fallback(usize::MAX));
    // 3/4 RAM without overflowing `usize`, including on 32-bit targets.
    let three_quarters = (ram / 4) * 3 + (ram % 4) * 3 / 4;
    three_quarters.saturating_sub(cache_budget)
}

pub(crate) fn unknown_ram_fallback(target_max: usize) -> usize {
    usize::try_from(8_u64 << 30).unwrap_or(target_max).min(target_max)
}

fn merge_memory(ram: Option<usize>, budget: usize) -> f64 {
    merge_memory_bytes(ram, budget) as f64
}

/// `pano` with its size held to what fits in memory beside its photos (`frame_px` pixels, 12
/// bytes each, loaded already): a panorama of five 51 MP photos may have up to 166 MP on a 16 GB
/// computer, 355 MP on 32 GB. Never below 40 megapixels, the size every panorama had before it
/// followed the photos' resolution, and never above what was asked.
pub(crate) fn fit_in_memory(pano: &PanoOptions, frame_px: f64, ram: Option<usize>) -> PanoOptions {
    fit_in_memory_beside(pano, frame_px, ram, crate::memory::budget())
}

/// [`fit_in_memory`] beside an app memory budget of `budget` bytes (tests give their own: the
/// process's follows the computer and `{ENV_PREFIX}_MEMORY_MB`).
pub(crate) fn fit_in_memory_beside(pano: &PanoOptions, frame_px: f64, ram: Option<usize>, budget: usize) -> PanoOptions {
    let room = merge_memory(ram, budget);
    let fits = ((room - frame_px * 12.0) / PANO_TILE_BYTES as f64).min(room / PANO_BLEND_BYTES as f64) / 1e6;
    PanoOptions { max_megapixels: pano.max_megapixels.min(fits.max(MIN_FITTED_MEGAPIXELS)), ..pano.clone() }
}

#[derive(Default)]
struct MergeDimensions {
    count: usize,
    largest_source: usize,
    frame_pixels: usize,
    largest_frame: usize,
    /// The longest edge of the largest photo as it is read (after any size limit).
    longest_edge: usize,
    /// Each photo as [`Self::add`] was given it, so the set can be measured again at another size ([`Self::at_edge`]).
    photos: Vec<(u32, u32, u32, u32)>,
    /// An HDR panorama's bracket size, when the photos' exposures (or the command) say it before anything is read.
    bracket: Option<usize>,
}

impl MergeDimensions {
    fn add(
        &mut self,
        width: u32,
        height: u32,
        decoder_width: u32,
        decoder_height: u32,
        preview_edge: Option<usize>,
    ) -> std::result::Result<(), String> {
        if width == 0 || height == 0 {
            return Err("Photo Merge cannot estimate memory for a photo with zero width or height".into());
        }
        if decoder_width == 0 || decoder_height == 0 {
            return Err("Photo Merge cannot estimate memory for a photo with zero source width or height".into());
        }
        let source_pixels = (decoder_width as usize)
            .checked_mul(decoder_height as usize)
            .ok_or_else(|| "Photo Merge cannot safely estimate memory: decoder dimensions overflow".to_string())?;
        let (frame_width, frame_height) = match preview_edge {
            Some(edge) => preview_dimensions(width, height, edge)?,
            None => (width, height),
        };
        let frame_pixels = (frame_width as usize)
            .checked_mul(frame_height as usize)
            .ok_or_else(|| "Photo Merge cannot safely estimate memory: photo dimensions overflow".to_string())?;
        self.count = self.count.checked_add(1).ok_or_else(|| "too many Photo Merge inputs to estimate safely".to_string())?;
        self.largest_source = self.largest_source.max(source_pixels);
        self.frame_pixels = self
            .frame_pixels
            .checked_add(frame_pixels)
            .ok_or_else(|| "Photo Merge cannot safely estimate memory: input dimensions overflow".to_string())?;
        self.largest_frame = self.largest_frame.max(frame_pixels);
        self.longest_edge = self.longest_edge.max(frame_width.max(frame_height) as usize);
        self.photos.push((width, height, decoder_width, decoder_height));
        Ok(())
    }

    /// The same photos read with their longest edge held to `edge` (a preview's frames, or a full-size merge read
    /// smaller to fit in memory).
    fn at_edge(&self, edge: Option<usize>) -> std::result::Result<MergeDimensions, String> {
        let mut d = MergeDimensions { bracket: self.bracket, ..MergeDimensions::default() };
        for &(width, height, decoder_width, decoder_height) in &self.photos {
            d.add(width, height, decoder_width, decoder_height, edge)?;
        }
        Ok(d)
    }

    /// An HDR panorama's bracket size and number of positions: from the command (`bracket` of 2 or more), else from the
    /// photos' exposures, else the worst case for each (half the photos in one bracket, half as many positions as photos).
    fn hdr_pano_layout(&self, bracket: usize) -> (usize, usize) {
        let n = self.count.max(1);
        match Some(bracket).filter(|b| *b >= 2).or(self.bracket).map(|b| b.min(n)) {
            Some(b) => (b, (n / b).max(1)),
            None => ((n / 2).max(1), (n / 2).max(1)),
        }
    }

    /// Whether a panorama of these photos gets the canvas memory allows: the room the photos leave for it while they
    /// are projected ([`panorama_output_limits`], what the stitch holds its canvas to at run time) is at least the
    /// smaller of its native size (taken as the photos' own area, or the size asked when smaller) and the largest canvas
    /// any read size could give (the blend's limit). Photos read so large that they crowd out their own panorama make a
    /// smaller one than the same photos read smaller (issue #2238 review). `None` for a merge that is not a panorama.
    fn canvas_fits(&self, kind: &MergeKind, available: usize) -> std::result::Result<Option<bool>, String> {
        let (pano, input_pixels) = match kind {
            MergeKind::Panorama { pano } => (pano, self.frame_pixels),
            MergeKind::HdrPanorama { pano, bracket, .. } => {
                let positions = self.hdr_pano_layout(*bracket).1;
                let merged =
                    self.largest_frame.checked_mul(positions).ok_or("Photo Merge cannot safely estimate memory: HDR panorama dimensions overflow")?;
                (pano, merged)
            }
            _ => return Ok(None),
        };
        if !(pano.max_megapixels.is_finite() && pano.max_megapixels > 0.0) {
            return Err("Photo Merge cannot safely estimate memory for an invalid panorama size".into());
        }
        // (finite, at least 1 and at most 512 million: the cast is exact)
        let asked = (pano.max_megapixels.min(MAX_MEGAPIXELS) * 1_000_000.0).floor().max(1.0) as usize;
        let wanted = input_pixels.min(asked).min(available / PANO_BLEND_BYTES);
        Ok(Some(panorama_output_limits(available, input_pixels)?.pixels >= wanted))
    }

    fn working_bytes(&self, kind: &MergeKind, preview: bool) -> std::result::Result<usize, String> {
        let overflow = |what: &str| format!("Photo Merge cannot safely estimate memory: {what} overflow");
        let rgb_bytes = |pixels: usize, what: &str| pixels.checked_mul(std::mem::size_of::<[f32; 3]>()).ok_or_else(|| overflow(what));
        let input_bytes = rgb_bytes(self.frame_pixels, "input dimensions")?;
        // a preview decodes PREVIEW_LOADS photos at a time ([`MergeJob::load_sources_as`]), a full-size merge one
        let decoder_slots = if preview { self.count.min(PREVIEW_LOADS).min(rayon::current_num_threads().max(1)) } else { 1 };
        let decoder_pixels = self.largest_source.checked_mul(decoder_slots.max(1)).ok_or_else(|| overflow("decoder dimensions"))?;
        let decoder_bytes = decoder_pixels.checked_mul(DECODE_WORKING_BYTES_PER_PIXEL).ok_or_else(|| overflow("decoder working set"))?;
        let cache_bytes = if preview { PREVIEW_CACHE_RESERVE_BYTES } else { 0 };
        // an HDR merge of `frame_pixels` held at once: the frames, their saturation maps and masks, the result, a decoder
        let hdr_peak = |frame_pixels: usize| -> std::result::Result<usize, String> {
            let hdr_work = frame_pixels.checked_mul(HDR_WORKING_BYTES_PER_PIXEL).ok_or_else(|| overflow("HDR working set"))?;
            let hdr_output_bytes =
                self.largest_frame.checked_mul(std::mem::size_of::<[f32; 3]>() + 4).ok_or_else(|| overflow("HDR output dimensions"))?;
            rgb_bytes(frame_pixels, "HDR input dimensions")?
                .checked_add(hdr_work)
                .and_then(|bytes| bytes.checked_add(hdr_output_bytes))
                .and_then(|bytes| bytes.checked_add(decoder_bytes))
                .ok_or_else(|| overflow("HDR working set"))
        };

        // A panorama of photos of `input_pixels` (held while they are projected), after a stage that peaked at `before`.
        // The stitch holds its canvas to the memory the photos leave ([`lcc_merge::pano::stitch_within_limits`]
        // with [`panorama_output_limits`]), so the full-size canvas is never what decides whether a merge can run
        // (issue #2238: a canvas of up to 512 MP was counted beside every photo, and a 15-photo HDR panorama was refused).
        // What has to fit is the photos and the smallest panorama worth making: one photo's size (or the size asked,
        // when smaller).
        let panorama_peak = |pano: &PanoOptions, input_pixels: usize, before: usize| -> std::result::Result<usize, String> {
            if !(pano.max_megapixels.is_finite() && pano.max_megapixels > 0.0) {
                return Err("Photo Merge cannot safely estimate memory for an invalid panorama size".into());
            }
            // (finite, at least 1 and at most 512 million: the cast is exact)
            let asked = (pano.max_megapixels.min(MAX_MEGAPIXELS) * 1_000_000.0).floor().max(1.0) as usize;
            let output_pixels = asked.min(self.largest_frame.max(1));
            let tile_bytes = output_pixels
                .checked_mul(PANO_TILE_BYTES)
                .zip(rgb_bytes(input_pixels, "panorama input dimensions").ok())
                .and_then(|(tiles, photos)| tiles.checked_add(photos))
                .ok_or_else(|| overflow("panorama working set"))?;
            let blend_bytes = output_pixels.checked_mul(PANO_BLEND_BYTES).ok_or_else(|| overflow("panorama working set"))?;
            Ok(tile_bytes.max(blend_bytes).max(before))
        };

        let operation_peak = match kind {
            MergeKind::Hdr { .. } => hdr_peak(self.frame_pixels)?,
            // frames stream through the stack one at a time: the running result, its weights and one frame
            MergeKind::FocusStack { .. } => self
                .largest_frame
                .checked_mul(lcc_merge::focus::WORKING_BYTES_PER_PIXEL)
                .and_then(|bytes| bytes.checked_add(decoder_bytes))
                .ok_or_else(|| "Photo Merge cannot safely estimate memory: focus stack working set overflow".to_string())?,
            MergeKind::Panorama { pano } => {
                let load_bytes = input_bytes.checked_add(decoder_bytes).ok_or_else(|| overflow("panorama loading working set"))?;
                panorama_peak(pano, self.frame_pixels, load_bytes)?
            }
            // One bracket is read and merged at a time ([`MergeJob::run`]), beside the brackets merged already (one
            // full-precision frame each); the panorama then stitches the merged frames. A bracket size neither the command
            // nor the photos' exposures give is taken at its worst for each stage: half the photos in one bracket, and
            // half as many positions as photos.
            MergeKind::HdrPanorama { pano, bracket, .. } => {
                let (bracket_size, positions) = self.hdr_pano_layout(*bracket);
                let bracket_pixels = self.largest_frame.checked_mul(bracket_size).ok_or_else(|| overflow("HDR bracket dimensions"))?;
                let merged_pixels = self.largest_frame.checked_mul(positions).ok_or_else(|| overflow("HDR panorama dimensions"))?;
                let held_before = rgb_bytes(merged_pixels.saturating_sub(self.largest_frame), "HDR panorama dimensions")?;
                let hdr_stage = hdr_peak(bracket_pixels)?.checked_add(held_before).ok_or_else(|| overflow("HDR working set"))?;
                panorama_peak(pano, merged_pixels, hdr_stage)?
            }
            // frames stream in one at a time: the merged image (6 bytes a node, 4 nodes per sensor pixel), its
            // bookkeeping byte and, while the DNG is written, about as much again
            // the registered merge keeps all frames' mosaics (2 bytes a sample) and, while it measures, their green
            // planes (1 byte a sensor pixel), then the merged image: 80 bytes a sensor pixel including the decoder
            // (measured on a 16-shot series of 45 megapixels: a peak of 59 bytes a pixel without it)
            MergeKind::PixelShift { registered: true } => self
                .largest_source
                .checked_mul(64)
                .and_then(|bytes| bytes.checked_add(decoder_bytes))
                .ok_or_else(|| "Photo Merge cannot safely estimate memory: pixel shift working set overflow".to_string())?,
            MergeKind::PixelShift { registered: false } => self
                .largest_source
                .checked_mul(4 * 12)
                .and_then(|bytes| bytes.checked_add(decoder_bytes))
                .ok_or_else(|| "Photo Merge cannot safely estimate memory: pixel shift working set overflow".to_string())?,
        };
        operation_peak.checked_add(cache_bytes).ok_or_else(|| "Photo Merge cannot safely estimate memory: preview working set overflow".to_string())
    }
}

fn preview_dimensions(width: u32, height: u32, edge: usize) -> std::result::Result<(u32, u32), String> {
    let edge = u32::try_from(edge).map_err(|_| "Photo Merge preview size is invalid".to_string())?;
    if edge == 0 {
        return Err("Photo Merge preview size is invalid".into());
    }
    let largest = width.max(height);
    if largest <= edge {
        return Ok((width, height));
    }
    let scaled = |side: u32| -> std::result::Result<u32, String> {
        let numerator = u64::from(side).checked_mul(u64::from(edge)).ok_or_else(|| "Photo Merge preview dimensions overflow".to_string())?;
        let divisor = u64::from(largest);
        let quotient = numerator / divisor;
        let rounded =
            quotient.checked_add(u64::from(numerator % divisor != 0)).ok_or_else(|| "Photo Merge preview dimensions overflow".to_string())?;
        Ok(u32::try_from(rounded).map_err(|_| "Photo Merge preview dimensions overflow".to_string())?.max(1))
    };
    if width >= height { Ok((edge, scaled(height)?)) } else { Ok((scaled(width)?, edge)) }
}

#[cfg(test)]
fn test_dimensions(dimensions: &[(u32, u32)], preview_edge: Option<usize>) -> std::result::Result<MergeDimensions, String> {
    let mut estimate = MergeDimensions::default();
    for &(width, height) in dimensions {
        estimate.add(width, height, width, height, preview_edge)?;
    }
    if estimate.count == 0 {
        return Err("Photo Merge needs at least one photo to estimate memory".into());
    }
    Ok(estimate)
}

#[cfg(test)]
pub(crate) fn estimate_merge_working_bytes(
    kind: &MergeKind,
    dimensions: &[(u32, u32)],
    preview_edge: Option<usize>,
) -> std::result::Result<usize, String> {
    test_dimensions(dimensions, preview_edge)?.working_bytes(kind, preview_edge.is_some())
}

/// What a full-size merge of photos of `dimensions` plans with `available` bytes: the size its photos are read at
/// (`None`: their own) and its estimated working set; an error when it cannot run even with its photos read small.
#[cfg(test)]
pub(crate) fn plan_merge_memory(
    kind: &MergeKind,
    dimensions: &[(u32, u32)],
    available: usize,
) -> std::result::Result<(Option<WorkScale>, usize), String> {
    let estimate = test_dimensions(dimensions, None)?;
    fit_merge_memory(&estimate, kind, available)
}

/// The smallest long edge a full-size panorama's photos are read at to fit in memory: below it a merge is no better
/// than its preview, and it is refused instead. Up to 1200 px a raw is read with the quick decode
/// ([`lcc_merge::load_frame_prepared`]: whole blocks of photosites averaged, as a preview reads them), which at a
/// reduction of five times or more (a 1024–1200 px read of a raw of 6000 px or more) is a downscale of its own and
/// loses no detail the reduced frame could hold.
pub(crate) const MIN_WORK_EDGE: usize = PREVIEW_EDGE;

/// A full-size merge of `dimensions` held to `available` bytes. Photos at their own size when they fit and leave the
/// panorama the canvas memory allows ([`MergeDimensions::canvas_fits`]). Otherwise a panorama's (and an HDR panorama's)
/// photos are read with their longest edge held to the largest size that both fits and leaves that canvas (no smaller
/// than [`MIN_WORK_EDGE`]), as Lightroom merges dozens of photos on any computer (issue #2238): reading the photos as
/// large as memory holds would leave the panorama a canvas of about one of them. Returns how the photos are read and
/// the estimated working set, or the refusal when even the smallest read size does not fit.
fn fit_merge_memory(dimensions: &MergeDimensions, kind: &MergeKind, available: usize) -> std::result::Result<(Option<WorkScale>, usize), String> {
    let estimated = dimensions.working_bytes(kind, false)?;
    let scalable = matches!(kind, MergeKind::Panorama { .. } | MergeKind::HdrPanorama { .. });
    let good = |d: &MergeDimensions, bytes: usize| -> std::result::Result<bool, String> {
        Ok(bytes <= available && d.canvas_fits(kind, available)?.unwrap_or(true))
    };
    if !scalable || dimensions.longest_edge <= MIN_WORK_EDGE || good(dimensions, estimated)? {
        check_merge_memory_budget(estimated, available)?;
        return Ok((None, estimated));
    }
    let at = |edge: usize| -> std::result::Result<(MergeDimensions, usize), String> {
        let d = dimensions.at_edge(Some(edge))?;
        let bytes = d.working_bytes(kind, false)?;
        Ok((d, bytes))
    };
    let (smallest, smallest_bytes) = at(MIN_WORK_EDGE)?;
    check_merge_memory_budget(smallest_bytes, available)?;
    // The largest edge that fits and leaves the canvas: the working set grows with the edge and the room left for the
    // canvas shrinks, so past it neither comes back (bisection, at most ~32 steps). When even the smallest edge leaves
    // less than that canvas, the smallest gives the largest one.
    let (mut low, mut high) = (MIN_WORK_EDGE, dimensions.longest_edge);
    let mut best = (smallest, smallest_bytes);
    while high.saturating_sub(low) > 1 {
        let mid = low + (high - low) / 2;
        let (d, bytes) = at(mid)?;
        if good(&d, bytes)? {
            low = mid;
            best = (d, bytes);
        } else {
            high = mid;
        }
    }
    let (d, bytes) = best;
    // how many times fewer pixels the photos are read with (at least 1)
    let area = if d.frame_pixels > 0 { (dimensions.frame_pixels as f64 / d.frame_pixels as f64).max(1.0) } else { 1.0 };
    Ok((Some(WorkScale { edge: low, area }), bytes))
}

/// The canvas (pixels) a panorama of `dimensions` read as `work` plans gets at run time: the smaller of its native size
/// (the photos' own area) and what the stitch holds it to beside them ([`panorama_output_limits`]).
#[cfg(test)]
pub(crate) fn planned_canvas_pixels(dimensions: &[(u32, u32)], work: Option<WorkScale>, available: usize) -> std::result::Result<usize, String> {
    let d = test_dimensions(dimensions, work.map(|w| w.edge))?;
    Ok(d.frame_pixels.min(panorama_output_limits(available, d.frame_pixels)?.pixels))
}

pub(crate) fn check_merge_memory_budget(needed: usize, available: usize) -> std::result::Result<(), String> {
    if needed > available {
        let gib = 1_u64 << 30;
        Err(format!(
            "Photo Merge needs an estimated {:.1} GiB of working memory, above the available merge memory budget of {:.1} GiB. Select fewer photos or use lower-resolution originals.",
            needed as f64 / gib as f64,
            available as f64 / gib as f64
        ))
    } else {
        Ok(())
    }
}

/// The pixels of `frames`.
fn frame_pixel_count(frames: &[Frame]) -> std::result::Result<usize, String> {
    frames.iter().try_fold(0usize, |total, frame| {
        let pixels = frame
            .width()
            .checked_mul(frame.height())
            .ok_or_else(|| "Photo Merge cannot safely estimate memory: frame dimensions overflow".to_string())?;
        total.checked_add(pixels).ok_or_else(|| "Photo Merge cannot safely estimate memory: frame dimensions overflow".to_string())
    })
}

fn panorama_output_limits(available: usize, frame_pixels: usize) -> std::result::Result<lcc_merge::pano::OutputLimits, String> {
    let input_bytes = frame_pixels
        .checked_mul(std::mem::size_of::<[f32; 3]>())
        .ok_or_else(|| "Photo Merge cannot safely estimate memory: panorama input dimensions overflow".to_string())?;
    let beside_photos = available.saturating_sub(input_bytes);
    let pixels = (beside_photos / PANO_TILE_BYTES).min(available / PANO_BLEND_BYTES);
    Ok(lcc_merge::pano::OutputLimits { pixels, tile_pixels: beside_photos / lcc_merge::pano::TILE_BYTES_PER_PIXEL })
}

/// The smallest size [`fit_in_memory`] holds a panorama to (megapixels).
pub(crate) const MIN_FITTED_MEGAPIXELS: f64 = 40.0;

/// One photo's exposure as its EXIF records it, for [`detect_bracket`]. Unknown or non-finite values are `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BracketExposure {
    /// log2(exposure time × ISO / f-number²) ([`lcc_merge::frame::exif_exposure`]).
    pub ev: Option<f64>,
    /// Exif `ExposureBiasValue` (EV): the camera's exposure compensation, which auto-exposure bracketing offsets.
    pub bias: Option<f64>,
}

impl BracketExposure {
    pub fn of(m: &lcc_meta::Metadata) -> Self {
        BracketExposure { ev: lcc_merge::frame::exif_exposure(m).filter(|v| v.is_finite()), bias: m.exposure_bias.filter(|v| v.is_finite()) }
    }
}

/// How far two exposures may differ and still count as the same bracket step (EV): nominal shutter speeds and
/// f-numbers are rounded (1/125 s is 1.06 EV from 1/60 s), and a step is ⅓ EV at least.
const SAME_STEP_EV: f64 = 0.25;
/// The spread a bracket needs (EV) to be one: a burst at one exposure is not.
const MIN_BRACKET_SPREAD_EV: f64 = 0.5;

/// Bracket size of an HDR panorama from its photos' EXIF, in shooting order: the smallest `b ≥ 2` that splits the
/// photos into at least two runs of `b` that each step through the same exposures. A run's steps are read from the
/// exposure compensation the camera wrote (auto-exposure bracketing offsets it), else from the exposures themselves,
/// either absolute (manual exposure) or relative to the run's first photo: the camera meters each position of the
/// panorama again in aperture priority, shutter priority, program or auto ISO, so the bracket's exposures shift from
/// one position to the next while their steps stay put. `None` when no size fits.
pub fn detect_bracket(shots: &[BracketExposure]) -> Option<usize> {
    let n = shots.len();
    let bias: Option<Vec<f64>> = shots.iter().map(|s| s.bias).collect();
    let ev: Option<Vec<f64>> = shots.iter().map(|s| s.ev).collect();
    (2..=n / 2).filter(|b| n.is_multiple_of(*b)).find(|&b| {
        bias.as_deref().is_some_and(|v| repeats_steps(v, b, false))
            || ev.as_deref().is_some_and(|v| repeats_steps(v, b, false) || repeats_steps(v, b, true))
    })
}

/// Whether every run of `b` in `v` steps through the values of the first run (each taken relative to its run's first
/// value when `relative`), and the first run spans a bracket's spread.
fn repeats_steps(v: &[f64], b: usize, relative: bool) -> bool {
    if b < 2 {
        return false;
    }
    let at = |k: usize| -> Option<f64> {
        let x = *v.get(k)?;
        if relative { Some(x - *v.get(k - k % b)?) } else { Some(x) }
    };
    let Some(first) = at(0) else { return false };
    let spread = (1..b).any(|k| at(k).is_some_and(|x| (x - first).abs() > MIN_BRACKET_SPREAD_EV));
    spread && (0..v.len()).all(|k| matches!((at(k), at(k % b)), (Some(x), Some(y)) if (x - y).abs() < SAME_STEP_EV))
}

/// Render a merged DNG like the library will show it (default raw settings, optionally Auto
/// Settings and the auto crop), with the deghost overlay tinted red.
fn render_preview(
    dng: &[u8],
    edge: usize,
    auto: bool,
    crop: Option<[f64; 4]>,
    ghost: Option<&lcc_raster::Plane>,
) -> std::result::Result<Rgba8, String> {
    let (src, info) = crate::files::load_bytes(dng, edge)?;
    let mut s = DevelopSettings::for_raw(info.as_shot_temp, info.as_shot_tint);
    // as the library opens a DNG that carries its lens corrections: with them on
    s.optics.lens_profile = info.lens_from_file;
    if auto {
        apply_auto(&mut s, &src, &info);
    }
    if let Some(c) = crop {
        s.crop.geometry.rect = lcc_geom::Rect::from_xywh(c[0], c[1], c[2], c[3]);
    }
    let req = RenderRequest { quality: Quality::Full, apply_crop: false, ..RenderRequest::fit(edge, edge) };
    let mut img = lcc_pipeline::render(&src, &info, &s, &req).image;
    if let Some(g) = ghost {
        let (w, h) = (img.width, img.height);
        for y in 0..h {
            for x in 0..w {
                let gx = ((x as f32 + 0.5) / w as f32 * g.width as f32) as usize;
                let gy = ((y as f32 + 0.5) / h as f32 * g.height as f32) as usize;
                let a = g.get(gx.min(g.width - 1), gy.min(g.height - 1)).clamp(0.0, 1.0) * 0.6;
                if a > 0.01 {
                    let p = &mut img.data[y * w + x];
                    p[0] = (p[0] as f32 * (1.0 - a) + 255.0 * a) as u8;
                    p[1] = (p[1] as f32 * (1.0 - a)) as u8;
                    p[2] = (p[2] as f32 * (1.0 - a)) as u8;
                }
            }
        }
    }
    if let Some(c) = crop {
        // draw the auto-crop frame
        let (w, h) = (img.width as f64, img.height as f64);
        let (x0, y0, x1, y1) = ((c[0] * w) as usize, (c[1] * h) as usize, ((c[0] + c[2]) * w) as usize, ((c[1] + c[3]) * h) as usize);
        for y in y0..y1.min(img.height) {
            for x in x0..x1.min(img.width) {
                if y == y0 || y + 1 == y1 || x == x0 || x + 1 == x1 {
                    img.data[y * img.width + x] = [255, 255, 255, 255];
                }
            }
        }
    }
    Ok(img)
}

fn apply_auto(s: &mut DevelopSettings, src: &Rgb32f, info: &SourceInfo) {
    let a = lcc_pipeline::auto::auto_tone(src, info, s);
    s.light.exposure = a.exposure;
    s.light.contrast = a.contrast;
    s.light.highlights = a.highlights;
    s.light.shadows = a.shadows;
    s.light.whites = a.whites;
    s.light.blacks = a.blacks;
    s.color.vibrance = a.vibrance;
    s.color.saturation = a.saturation;
}

/// `dir/<stem>-<suffix>.dng`, then `-2`, `-3`… (the candidates for a merge's output).
fn output_names(first: &str, suffix: &str) -> impl Iterator<Item = std::path::PathBuf> {
    output_names_ext(first, suffix, "dng")
}

fn output_names_ext(first: &str, suffix: &str, ext: &'static str) -> impl Iterator<Item = std::path::PathBuf> {
    let p = std::path::Path::new(first);
    let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Merge".into());
    let suffix = suffix.to_string();
    (1u64..).map(move |k| dir.join(if k == 1 { format!("{stem}-{suffix}.{ext}") } else { format!("{stem}-{suffix}-{k}.{ext}") }))
}

/// The options of a merge started from the app (the Photo Merge menu or its dialog). The dialog's Auto Settings and
/// Create Stack belong to HDR, panorama and focus-stack merges: a pixel-shift merge always starts like the camera's own
/// file (default settings, no Auto Settings) and sits on its frames in a stack, whatever the dialog or the options saved
/// from an earlier merge say.
pub fn parse_dialog(id: &str, p: &Value) -> Result<(MergeKind, MergeFinish)> {
    let (kind, mut finish) = parse(id, p)?;
    if id == "merge.pixelShift" {
        finish.auto_settings = false;
        finish.stack = true;
    }
    Ok((kind, finish))
}

/// Parse `merge.*` command parameters into a kind and finishing options.
pub fn parse(id: &str, p: &Value) -> Result<(MergeKind, MergeFinish)> {
    let bad = |m: String| EngineError::BadParams { cmd: id.into(), msg: m };
    let deghost: Deghost = serde_json::from_value(p.get("deghost").cloned().unwrap_or(json!("none"))).map_err(|e| bad(format!("deghost: {e}")))?;
    let hdr = HdrOptions { align: p.get("align").and_then(Value::as_bool).unwrap_or(true), deghost };
    let projection: Projection =
        serde_json::from_value(p.get("projection").cloned().unwrap_or(json!("auto"))).map_err(|e| bad(format!("projection: {e}")))?;
    let pano = PanoOptions {
        projection,
        boundary_warp: p.get("boundaryWarp").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 100.0),
        auto_crop: p.get("autoCrop").and_then(Value::as_bool).unwrap_or(false),
        fill_edges: p.get("fillEdges").and_then(Value::as_bool).unwrap_or(false),
        // the photos' own resolution unless asked (held to what fits in memory when it runs)
        max_megapixels: p.get("maxMegapixels").and_then(Value::as_f64).filter(|v| *v > 0.0).unwrap_or(MAX_MEGAPIXELS).min(MAX_MEGAPIXELS),
    };
    let kind = match id {
        "merge.hdr" => MergeKind::Hdr { hdr },
        "merge.panorama" => MergeKind::Panorama { pano },
        "merge.focusStack" => MergeKind::FocusStack { focus: FocusOptions { align: hdr.align } },
        "merge.pixelShift" => MergeKind::PixelShift {
            registered: match p.get("method").and_then(Value::as_str).unwrap_or("registered") {
                "registered" => true,
                "plain" => false,
                other => return Err(bad(format!("method: unknown `{other}` (registered, plain)"))),
            },
        },
        _ => MergeKind::HdrPanorama { hdr, pano, bracket: p.get("bracket").and_then(Value::as_u64).unwrap_or(0) as usize },
    };
    // a pixel-shift merge starts like the camera's own files (no Auto Settings) and sits on its frames in a stack
    let pixel_shift = id == "merge.pixelShift";
    let finish = MergeFinish {
        auto_settings: p.get("autoSettings").and_then(Value::as_bool).unwrap_or(!pixel_shift),
        stack: p.get("stack").and_then(Value::as_bool).unwrap_or(pixel_shift),
        show_overlay: p.get("showOverlay").and_then(Value::as_bool).unwrap_or(false),
        layers: layer_output(id, p).map_err(bad)?,
        output_dir: p.get("outputDir").and_then(Value::as_str).filter(|d| !d.is_empty()).map(str::to_string),
    };
    Ok((kind, finish))
}

/// `layers: true` and its options (`layersFormat`, `bitDepth`, `colorSpace`, `includeMerged`, `deghostMask`).
fn layer_output(id: &str, p: &Value) -> std::result::Result<Option<crate::merge_layers::LayerOutput>, String> {
    use crate::merge_layers::{LayerOutput, LayersFormat};
    if !p.get("layers").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(None);
    }
    if id != "merge.hdr" {
        return Err("layers: Merge to Layers is for HDR merges only".into());
    }
    let format = match p.get("layersFormat").and_then(Value::as_str).unwrap_or("psd") {
        "psd" => LayersFormat::Psd,
        "psb" => LayersFormat::Psb,
        "tiff" => return Err("layersFormat: layered TIFF is not supported; use psd or psb".into()),
        other => return Err(format!("layersFormat: unknown `{other}` (psd, psb)")),
    };
    let bit_depth = match p.get("bitDepth").and_then(Value::as_u64).unwrap_or(16) {
        8 => 8,
        16 => 16,
        other => return Err(format!("bitDepth: {other} (8 or 16)")),
    };
    let color_space = crate::cmd::edit_in::space(p.get("colorSpace").and_then(Value::as_str).unwrap_or("srgb"))?;
    Ok(Some(LayerOutput {
        format,
        bit_depth,
        color_space,
        include_merged: p.get("includeMerged").and_then(Value::as_bool).unwrap_or(false),
        deghost_mask: p.get("deghostMask").and_then(Value::as_bool).unwrap_or(false),
    }))
}

impl Session {
    /// Plan a merge of `ids` (catalog order of the given ids is kept). A photo named more than once is merged once
    /// (issue #1947): it adds nothing to the merge, and each copy would be decoded and held in memory.
    pub fn plan_merge(&self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId], preview: bool) -> Result<MergeJob> {
        let available = merge_memory_bytes(crate::memory::total_ram(), crate::memory::budget());
        self.plan_merge_with_budget(kind, finish, ids, preview, available)
    }

    pub(crate) fn plan_merge_with_budget(
        &self,
        kind: MergeKind,
        finish: MergeFinish,
        ids: &[PhotoId],
        preview: bool,
        available: usize,
    ) -> Result<MergeJob> {
        let mut sources = Vec::new();
        let preview_edge = preview.then_some(PREVIEW_EDGE);
        let mut dimensions = MergeDimensions::default();
        let read: ByteReader = match &self.media.file_bytes {
            Some(r) => r.clone(),
            None => Arc::new(|path: &str| crate::bounded_read::read_media(path).map_err(|e| format!("{path}: {e}"))),
        };
        let mut seen = std::collections::HashSet::new();
        for id in ids.iter().filter(|id| seen.insert(**id)) {
            let p = self.catalog.photo(*id).ok_or(lcc_catalog::CatalogError::NoPhoto(*id))?;
            match &p.source {
                Source::File { path } => {
                    // the catalog's (cropped) size bounds the decode: a raw's default crop trims only its margins
                    let (decoder_width, decoder_height) = (p.width, p.height);
                    dimensions.add(p.width, p.height, decoder_width, decoder_height, preview_edge).map_err(EngineError::Other)?;
                    sources.push((*id, path.clone()));
                }
                Source::Demo { .. } => return Err(EngineError::Other(format!("{} is a demo photo; Photo Merge needs photo files", p.file_name))),
            }
        }
        if sources.len() < kind.min_photos() {
            return Err(EngineError::Other(format!("select at least {} photos to merge", kind.min_photos())));
        }
        if matches!(kind, MergeKind::FocusStack { .. } | MergeKind::HdrPanorama { .. }) {
            // each frame is aligned to its neighbour, or an HDR panorama's brackets are runs of consecutive shots:
            // shooting order, whatever order they were picked in
            let key = |id: &PhotoId| self.catalog.photo(*id).map(|p| (p.captured.clone(), p.file_name.clone()));
            sources.sort_by_cached_key(|(id, _)| key(id));
        }
        let mut pixel_shift = None;
        let mut memory_limited = false;
        if matches!(kind, MergeKind::PixelShift { .. }) {
            if preview {
                return Err(EngineError::Other("Pixel Shift has no preview".into()));
            }
            let (ordered, plan) = self.plan_pixel_shift_checked(&sources).map_err(|e| EngineError::Other(e.to_string()))?;
            // a merge of the series that is already there does not stop this one: it gets a name of its own
            sources = ordered;
            pixel_shift = Some(plan);
        }
        if let MergeKind::HdrPanorama { bracket, .. } = &kind
            && *bracket < 2
        {
            dimensions.bracket = self.bracket_from_catalog(&sources);
        }
        let mut work_scale = None;
        if preview {
            let estimated = dimensions.working_bytes(&kind, preview).map_err(EngineError::Other)?;
            check_merge_memory_budget(estimated, available).map_err(EngineError::Other)?;
        } else if matches!(kind, MergeKind::PixelShift { registered: true })
            && dimensions.working_bytes(&kind, preview).map_err(EngineError::Other)? > available
        {
            // a registered pixel-shift merge that would not fit is merged plainly, and says so; the plain merge still has to fit
            memory_limited = true;
            let estimated = dimensions.working_bytes(&MergeKind::PixelShift { registered: false }, preview).map_err(EngineError::Other)?;
            check_merge_memory_budget(estimated, available).map_err(EngineError::Other)?;
        } else {
            // a panorama too large for memory reads its photos smaller instead of being refused
            work_scale = fit_merge_memory(&dimensions, &kind, available).map_err(EngineError::Other)?.0;
        }
        if let Some(plan) = pixel_shift.as_mut() {
            plan.memory_limited = memory_limited;
        }
        if let Some(lo) = finish.layers.as_ref().filter(|_| !preview) {
            if !matches!(kind, MergeKind::Hdr { .. }) {
                return Err(EngineError::Other("Merge to Layers is for HDR merges only".into()));
            }
            lo.check_size(sources.len(), dimensions.largest_frame).map_err(EngineError::Other)?;
        }
        let frames = preview.then(|| self.media.merge_frames.clone());
        // the album the merge is started from, while it can hold photos (not a smart album or folder)
        let album = match self.source {
            crate::view::LibrarySource::Album(a) => self.catalog.album(a).filter(|al| !al.is_smart() && !al.folder).map(|al| al.id),
            _ => None,
        };
        // each source's mosaic is repaired as its photo's plain development repairs it
        let repair: std::collections::HashMap<String, MosaicRepair> = sources
            .iter()
            .filter_map(|(id, path)| {
                let photo = self.catalog.photo(*id)?;
                Some((path.clone(), MosaicRepair::of(&LoadOptions::for_photo(photo), photo)))
            })
            .collect();
        Ok(MergeJob { kind, finish, sources, pixel_shift, preview: preview_edge, work_scale, album, read, frames, repair: Arc::new(repair) })
    }

    /// The bracket size of an HDR panorama of `sources` from the exposures the catalog keeps (shutter, ISO, aperture,
    /// as [`lcc_merge::frame::exif_exposure`] reads them from the files, and the exposure compensation): `None` when a photo has neither.
    fn bracket_from_catalog(&self, sources: &[(PhotoId, String)]) -> Option<usize> {
        let shots: Option<Vec<BracketExposure>> = sources
            .iter()
            .map(|(id, _)| {
                let m = &self.catalog.photo(*id)?.meta;
                let ev = m.shutter_seconds().filter(|t| *t > 0.0 && t.is_finite()).and_then(|t| {
                    let iso = m.iso.filter(|i| *i > 0).unwrap_or(100) as f64;
                    let n = m.aperture.map(f64::from).filter(|n| *n > 0.0 && n.is_finite()).unwrap_or(1.0);
                    Some((t * iso / (n * n)).log2()).filter(|ev| ev.is_finite())
                });
                let bias = m.exposure_bias.map(f64::from).filter(|b| b.is_finite());
                (ev.is_some() || bias.is_some()).then_some(BracketExposure { ev, bias })
            })
            .collect();
        shots.as_deref().and_then(detect_bracket)
    }

    /// Whether `ids` can be merged as one pixel-shift series: their headers are read (not their pixels), so a front end
    /// can refuse before anything is decoded. A merge of the series that is already there is no reason to refuse.
    pub fn pixel_shift_check(&self, ids: &[PhotoId]) -> std::result::Result<(), PixelShiftRefusal> {
        let mut sources = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(p) = self.catalog.photo(*id) else { continue };
            match &p.source {
                Source::File { path } => sources.push((*id, path.clone())),
                _ => return Err(PixelShiftRefusal::NotFiles { name: p.file_name.clone() }),
            }
        }
        self.plan_pixel_shift_checked(&sources).map(|_| ())
    }

    /// The frames Delete Merge Sources would delete for the merged photo `id`: those other than the reference frame that
    /// are still in the library (not deleted), and how many of those frames are gone. `None` when `id` is not a
    /// merged pixel-shift photo. Only what the merge or the import's check recorded counts, and the photo must still be
    /// the one recorded: the frame's own file name, a photo of its own (not the merged photo, not a merge itself, each
    /// at most once); anything else is counted as gone and never deleted.
    pub fn merge_sources_to_delete(&self, id: PhotoId) -> Option<(Vec<PhotoId>, usize)> {
        let sources = self.catalog.photo(id)?.merge_sources.clone()?;
        let (mut present, mut missing) = (Vec::<PhotoId>::new(), 0);
        for f in sources.frames.iter().filter(|f| f.index != sources.reference) {
            let photo = f.photo.filter(|p| *p != id && !present.contains(p)).and_then(|p| self.catalog.photo(p));
            match photo.filter(|p| !p.deleted && p.merge_sources.is_none() && p.file_name == f.file_name) {
                Some(p) => present.push(p.id),
                None => missing += 1,
            }
        }
        Some((present, missing))
    }

    /// The merge sources a merged pixel-shift file's own provenance names, found again in the library when the file is
    /// imported on its own. The file is untrusted, so a frame only counts as found when everything agrees: the photo is
    /// in the same folder as the merged file, has the frame's file name and capture time, is not a merge itself, its
    /// own maker note says it is that frame (the number and exposure counter the block lists, the block's shot count), and
    /// all the photos found together are frames of one series (same camera, exposure and geometry, counters and
    /// capture times that follow the frame numbers). If any of that fails for any frame, none is found: they stay in the
    /// list as not found, and nothing is ever deleted on the strength of a block that names other photos.
    pub(crate) fn restored_merge_sources(&self, merged_path: &str, prov: &lcc_raw::merge_provenance::Provenance) -> lcc_catalog::MergeSources {
        let mut sources = lcc_catalog::MergeSources {
            engine: prov.engine,
            shot_count: prov.shot_count,
            reference: prov.reference,
            scale: prov.scale,
            frames: prov
                .frames
                .iter()
                .map(|f| lcc_catalog::MergeSource {
                    photo: None,
                    index: f.index,
                    file_name: f.file_name.clone(),
                    captured: f.captured.clone(),
                    counter: f.counter,
                })
                .collect(),
            registration: prov.registration.as_ref().map(crate::merge_pixel_shift::catalog_registration_of_file),
        };
        let probe = lcc_catalog::Photo::new(PhotoId(0), Source::File { path: merged_path.to_string() }, "", "DNG", 0, 0, "");
        let Some(folder) = lcc_catalog::folder_of(&probe) else { return sources };
        // the candidates: by file name and capture time, in the merged file's folder
        let mut found: Vec<(usize, PhotoId, String)> = Vec::new();
        for p in self.catalog.photos() {
            let Source::File { path } = &p.source else { continue };
            if p.deleted || p.merge_sources.is_some() {
                continue;
            }
            let Some(k) = prov.frames.iter().position(|f| f.file_name == p.file_name && p.captured.as_deref() == Some(f.captured.as_str())) else {
                continue;
            };
            if lcc_catalog::folder_of(p).as_deref() == Some(folder.as_str()) {
                found.push((k, p.id, path.clone()));
            }
        }
        // a frame named by two photos is ambiguous
        let mut once = std::collections::HashSet::new();
        if !found.iter().all(|(k, _, _)| once.insert(*k)) {
            return sources;
        }
        let mut headers = Vec::with_capacity(found.len());
        for (k, id, path) in &found {
            let (Some(f), Ok(h)) = (prov.frames.get(*k), self.frame_header(*id, path)) else { return sources };
            if h.index != Some(f.index) || h.counter != Some(f.counter) || h.shot_count != Some(prov.shot_count) {
                return sources;
            }
            headers.push(h);
        }
        if lcc_raw::pixel_shift::check_subset(&headers, prov.shot_count).is_err() {
            return sources;
        }
        for (k, id, _) in found {
            if let Some(frame) = sources.frames.get_mut(k) {
                frame.photo = Some(id);
            }
        }
        sources
    }

    /// Check that `sources` are one complete pixel-shift series and put them in series order (frame 01 first). The
    /// message of a refusal says what is wrong with the selection.
    pub fn plan_pixel_shift(&self, sources: &[(PhotoId, String)]) -> Result<(Vec<(PhotoId, String)>, PixelShiftPlan)> {
        self.plan_pixel_shift_checked(sources).map_err(|e| EngineError::Other(e.to_string()))
    }

    /// The pixel-shift header of the photo `id` whose file is `path`: its first 512 KB are read, the whole file when the
    /// start does not hold what the header needs (an ordinary frame is judged from the start).
    fn frame_header(&self, id: PhotoId, path: &str) -> std::result::Result<lcc_raw::pixel_shift::FrameHeader, PixelShiftRefusal> {
        use lcc_raw::pixel_shift::{HEADER_PREFIX_BYTES, read_header, read_header_with};
        use std::io::Read;
        let name = self.catalog.photo(id).map(|p| p.file_name.clone()).unwrap_or_else(|| path.to_string());
        let unreadable = |reason: String| PixelShiftRefusal::Unreadable { name: name.clone(), reason };
        let header = match &self.media.file_bytes {
            Some(read) => read(path).map_err(unreadable).map(|bytes| read_header(&bytes)),
            None => (|| -> std::io::Result<_> {
                let (mut file, len) = lcc_readcap::open_read(std::path::Path::new(path), lcc_readcap::Follow::Links)?;
                let mut prefix = vec![0u8; usize::try_from(len).unwrap_or(usize::MAX).min(HEADER_PREFIX_BYTES)];
                file.read_exact(&mut prefix)?;
                Ok(read_header_with(&prefix, len, || crate::bounded_read::read_media(path).map_err(std::io::Error::from)))
            })()
            .map_err(|e| unreadable(e.to_string())),
        }?;
        header.map_err(|why| match why {
            // the start of the file did not show whether it is a frame, and the rest could not be read: an I/O failure,
            // not a verdict on the file
            lcc_raw::pixel_shift::HeaderError::Unreadable(reason) => unreadable(reason),
            why => PixelShiftRefusal::NotFrame { name: name.clone(), why },
        })
    }

    /// [`Session::plan_pixel_shift`] with the refusal as a value, for a front end that words it in the person's language.
    pub fn plan_pixel_shift_checked(
        &self,
        sources: &[(PhotoId, String)],
    ) -> std::result::Result<(Vec<(PhotoId, String)>, PixelShiftPlan), PixelShiftRefusal> {
        use lcc_raw::pixel_shift::{detect, series_shot_count};
        let mut headers = Vec::with_capacity(sources.len());
        for (id, path) in sources {
            headers.push(self.frame_header(*id, path)?);
        }
        // the series' mode first: a 4-, 8- or 32-shot series (whichever of its frames are chosen) is refused by name and
        // never judged as a 16-shot series that happens to be incomplete or complete
        let shots = series_shot_count(&headers).map_err(PixelShiftRefusal::Series)?;
        if lcc_merge::pixelshift::pattern_for(shots).is_none() {
            return Err(PixelShiftRefusal::Unsupported(shots));
        }
        let series = detect(&headers).map_err(PixelShiftRefusal::Series)?;
        // the series is of one camera (or `detect` refused it)
        let camera = headers.first().and_then(|h| h.camera.as_deref()).unwrap_or_default();
        if !lcc_merge::pixelshift::measured_camera(camera) {
            let camera = if camera.is_empty() { "an unnamed camera".to_string() } else { camera.to_string() };
            return Err(PixelShiftRefusal::UnsupportedCamera { camera });
        }
        let ordered: Vec<(PhotoId, String)> = series.order.iter().map(|&i| sources[i].clone()).collect();
        let frames = series
            .order
            .iter()
            .map(|&i| {
                let h = &headers[i];
                let p = self.catalog.photo(sources[i].0);
                PixelShiftFrame {
                    index: h.index.unwrap_or(0),
                    file_name: p.map(|p| p.file_name.clone()).unwrap_or_default(),
                    captured: p.and_then(|p| p.captured.clone()).unwrap_or_default(),
                    counter: h.counter.unwrap_or(0),
                }
            })
            .collect();
        let ids: Vec<PhotoId> = ordered.iter().map(|(id, _)| *id).collect();
        let metadata = pixel_shift_metadata(&self.catalog, &ids);
        Ok((ordered, PixelShiftPlan { count: series.count, frames, metadata, memory_limited: false }))
    }

    /// Write a finished (non-preview) merge next to its first source, import it, add it to the album
    /// the merge was started from, select it and apply Auto Settings / the auto crop. Returns `{id, path, …info}`.
    pub fn finish_merge(&mut self, job: &MergeJob, out: MergeOutput) -> Result<Value> {
        let first = &job.sources.first().ok_or_else(|| EngineError::Other("nothing merged".into()))?.1;
        let target = merge_target(first, job.finish.output_dir.as_deref());
        // a plain merge of a series has its own name beside the registered one; either takes the next free number
        // when its name is taken (a file is never replaced)
        let suffix = match (&job.kind, out.info.get("method").and_then(Value::as_str)) {
            (MergeKind::PixelShift { .. }, Some("plain")) => "PixelShift-Plain",
            _ => job.kind.suffix(),
        };
        // Import deduplicates by content: a repeated identical merge reuses (or restores) the result it already made
        let existing = self.existing_merge_result(&out.dng, "merge result", || output_names(&target, suffix))?;
        let (id, path, reused) = if let Some((id, path)) = existing {
            (id, path, true)
        } else {
            // A new file under a free name (never replacing one), complete and synced before it appears.
            let path = lcc_catalog::safe_file::write_new_unique(&mut output_names(&target, suffix), &out.dng)
                .map_err(|e| EngineError::Other(format!("could not write the merged DNG next to {first}: {e}")))?
                .to_string_lossy()
                .to_string();
            let report = match crate::import::import(self, std::slice::from_ref(&path), crate::import::ImportMode::Add) {
                Ok(report) => report,
                Err(e) => {
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
            };
            if let Some(id) = report.imported.first().copied().map(PhotoId) {
                (id, path, false)
            } else {
                let _ = std::fs::remove_file(&path);
                return Err(EngineError::Other(format!("the merged file {path} could not be imported: {:?}", report.failed)));
            }
        };
        let layered = match (&out.layers, &job.finish.layers) {
            (Some(doc), Some(_)) => Some(self.add_merge_layers(first, &doc.bytes, doc.extension)?),
            _ => None,
        };
        let mut under: Vec<PhotoId> = Vec::new();
        if !reused && job.finish.stack {
            under.extend(job.sources.iter().map(|(p, _)| *p));
        }
        if let Some((lid, _)) = &layered {
            under.push(*lid);
        }
        let mut ops: Vec<lcc_catalog::Op> = Vec::new();
        if !under.is_empty()
            && let Some(op) = self.catalog.stack_with_ops(id, &under)
        {
            ops.push(op);
        }
        // a pixel-shift merge remembers its frames (the DNG's own XMP says the same)
        if !reused && let (MergeKind::PixelShift { .. }, Some(plan)) = (&job.kind, &job.pixel_shift) {
            let frames = plan
                .frames
                .iter()
                .zip(&job.sources)
                .map(|(f, (photo, _))| lcc_catalog::MergeSource {
                    photo: Some(*photo),
                    index: f.index,
                    file_name: f.file_name.clone(),
                    captured: f.captured.clone(),
                    counter: f.counter,
                })
                .collect();
            let registration = crate::merge_pixel_shift::catalog_registration(&out.info);
            let engine = if registration.as_ref().is_some_and(|r| r.registered) {
                lcc_raw::merge_provenance::ENGINE_REGISTERED
            } else {
                lcc_raw::merge_provenance::ENGINE
            };
            let sources = lcc_catalog::MergeSources {
                engine,
                shot_count: plan.count,
                reference: 1,
                scale: lcc_merge::pixelshift::pattern_for(plan.count).map_or(1, |p| p.scale as u16),
                frames,
                registration,
            };
            ops.push(lcc_catalog::Op::SetMergeSources { id, sources: Some(Box::new(sources)) });
        }
        if !ops.is_empty() {
            self.commit("Stack with Sources", lcc_catalog::Op::Batch { ops })?;
        }
        self.selection = crate::Selection::single(id);
        // the result joins the album the merge was started from, if it still exists and still holds photos
        if let Some(a) = job.album
            && self.catalog.album(a).is_some_and(|al| !al.is_smart() && !al.folder && !al.photos.contains(&id))
        {
            self.execute("album.addPhotos", &json!({"id": a.0, "ids": [id.0]}))?;
        }
        if !reused && job.finish.auto_settings {
            self.execute("develop.auto", &json!({}))?;
        }
        if !reused
            && let Some(c) = out.crop
            && let Some(d) = self.develop_of(id)
        {
            let mut d = (*d).clone();
            d.crop.geometry.rect = lcc_geom::Rect::from_xywh(c[0], c[1], c[2], c[3]);
            self.set_develop(id, d, "Auto Crop")?;
        }
        let mut info = out.info;
        info["id"] = json!(id.0);
        info["path"] = json!(path);
        info["bytes"] = json!(out.dng.len());
        // a repeated identical merge gives the verified result it already made (no new file, edits kept)
        info["reused"] = json!(reused);
        if let Some((lid, lpath)) = layered {
            info["layers"] = json!({"id": lid.0, "path": lpath, "bytes": out.layers.as_ref().map(|d| d.bytes.len())});
        }
        Ok(info)
    }

    /// The library's photo whose content is exactly `bytes` (a merge result made before: merges are deterministic), so a
    /// repeated merge reuses it instead of writing a copy that import would refuse as a duplicate. A row whose live file
    /// still has those bytes is reused as it is. A row whose file is gone is restored: the file is written again under
    /// its old name, or under the first free name from `names` (the photo relinked to it) when the old one can't be
    /// written. A file that exists but changed, or a result in Recently Deleted, is an error: an existing file is never
    /// replaced. `None` when the library holds no such photo.
    fn existing_merge_result<I: Iterator<Item = std::path::PathBuf>>(
        &mut self,
        bytes: &[u8],
        what: &str,
        names: impl FnOnce() -> I,
    ) -> Result<Option<(PhotoId, String)>> {
        let hash = lcc_preview::hash_bytes(bytes).to_string();
        let candidates: Vec<(PhotoId, String, bool)> = self
            .catalog
            .photos()
            .filter_map(|p| {
                if p.content_hash.as_deref() != Some(hash.as_str()) {
                    return None;
                }
                let Source::File { path } = &p.source else { return None };
                Some((p.id, path.clone(), p.deleted))
            })
            .collect();
        let live = |path: &str| match &self.media.file_bytes {
            Some(read) => read(path).ok(),
            None => crate::bounded_read::read_media(path).ok(),
        };
        if let Some((id, path, _)) =
            candidates.iter().find(|(_, path, deleted)| !*deleted && live(path).is_some_and(|b| lcc_preview::hash_bytes(&b).to_string() == hash))
        {
            return Ok(Some((*id, path.clone())));
        }
        // a file gone from disk (not one that changed, nor one hidden behind a link) is written again
        let gone =
            |path: &str| self.media.file_bytes.is_none() && std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if let Some((id, path, _)) = candidates.iter().find(|(_, path, deleted)| !*deleted && gone(path)).cloned() {
            let restored = match lcc_catalog::safe_file::write_new(std::path::Path::new(&path), bytes) {
                Ok(()) => path.clone(),
                Err(_) => lcc_catalog::safe_file::write_new_unique(&mut names(), bytes)
                    .map_err(|e| EngineError::Other(format!("could not restore the {what} {path}: {e}")))?
                    .to_string_lossy()
                    .to_string(),
            };
            if restored == path {
                // the same bytes at the same place: drop whatever was decoded (or found missing) meanwhile
                self.media.forget(id);
            } else {
                let file_name =
                    std::path::Path::new(&restored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| restored.clone());
                let relink = lcc_catalog::Op::Relink { id, file_name, source: Source::File { path: restored.clone() }, format: None };
                if let Err(e) = self.commit("Restore Merge Result", relink) {
                    let _ = std::fs::remove_file(&restored);
                    return Err(e);
                }
            }
            return Ok(Some((id, restored)));
        }
        if let Some((id, path, deleted)) = candidates.first() {
            let state = if *deleted { "deleted" } else { "missing or changed" };
            return Err(EngineError::Other(format!(
                "existing {what} {id:?} has a {state} source at {path}; relink or remove it before repeating the merge"
            )));
        }
        Ok(None)
    }

    /// Write a Merge to Layers document next to `first` under a free name and import it, or reuse (restoring its file
    /// when it is gone) the identical document a repeated merge made before.
    fn add_merge_layers(&mut self, first: &str, bytes: &[u8], ext: &'static str) -> Result<(PhotoId, String)> {
        if let Some(found) = self.existing_merge_result(bytes, "layered result", || output_names_ext(first, "HDR-Layers", ext))? {
            return Ok(found);
        }
        let path = lcc_catalog::safe_file::write_new_unique(&mut output_names_ext(first, "HDR-Layers", ext), bytes)
            .map_err(|e| EngineError::Other(format!("could not write the layered file next to {first}: {e}")))?
            .to_string_lossy()
            .to_string();
        let report = match crate::import::import(self, std::slice::from_ref(&path), crate::import::ImportMode::Add) {
            Ok(report) => report,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        match report.imported.first().copied().map(PhotoId) {
            Some(id) => Ok((id, path)),
            None => {
                let _ = std::fs::remove_file(&path);
                Err(EngineError::Other(format!("the layered file {path} could not be imported: {:?}", report.failed)))
            }
        }
    }

    /// Plan, run and finish a merge synchronously (CLI, MCP, control channel).
    pub fn merge_now(&mut self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId]) -> Result<Value> {
        let job = self.plan_merge(kind, finish, ids, false)?;
        let out = job.run(&|_, _| true).map_err(EngineError::Other)?;
        self.finish_merge(&job, out)
    }
}
