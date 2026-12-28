//! `photo.qualityScan`: the Image Quality Scanner (issue #1313). It scores photos for technical
//! quality — blur, noise, exposure, compression artifacts ([`lcc_pipeline::quality`]) — over a
//! selection, the photos in view, a folder or the whole library, stores each score on the photo
//! (catalog format 21, [`lcc_catalog::QualityScan`]) so the Library can filter and sort by it
//! without scanning again, and maps scores to star ratings (0–5) and Pick Flags with configurable
//! cutoffs (issue #1362).
//!
//! A background scan is a row in the activity stack (cancellable), measures a batch of
//! thumbnail-level sources at a time on every core and writes the scores as one undo step when it
//! ends: [`Session::quality_scan_advance`] is its state machine, driven by `photo.qualityScanPump`
//! (which the app calls every frame) or run to the end by `wait: true` (the CLI, MCP, tests). A
//! cancelled run still stores what it finished.
//!
//! **Unscanned only** (the default) leaves photos that already carry a score alone; `rescan: true`
//! measures every target again and overwrites its score. Unless `applyFlags` is on, the scan only
//! says what flag a photo's score asks for (`verdict`); with it on, it writes that flag onto
//! photos the user has not flagged themselves, never touching a flag the user set. Star ratings
//! behave the same way behind `autoRate`: written onto photos the user never rated (or whose
//! rating an earlier scan wrote, so a re-scan may change its own), never onto a user-set rating —
//! unless `overwriteMetadata` is on, which replaces both, as the dialog's "Overwrite existing"
//! checkbox asks. The XMP sidecar sync (`xmp.auto_write`) applies to both through the same
//! `Op::SetRating`/`Op::SetFlag` ops a manual edit writes.
//!
//! The pixels are measured on the CPU, on several lanes at once: the scan is a decode and a few
//! passes over the plane, and the decode dominates.
//!
//! **Face-aware sharpness** (issue #1857, on by default): when a photo carries detected face boxes
//! in the catalog (`meta.regions` of kind Face), the blur/sharpness factor is measured inside them
//! rather than across the whole frame, so a Portrait Mode / shallow depth-of-field photo whose
//! background is deliberately soft is scored on its subject, not its bokeh. Photos without a
//! measurable face fall back to whole-frame sharpness; `faceAware: false` measures the whole frame
//! for every photo. The other three factors stay whole-frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lcc_catalog::{Flag, Op, Photo, PhotoId, QualityScan, QualityVerdict, Source};
use lcc_geom::Rect;
use lcc_meta::RegionKind;
use lcc_pipeline::quality::{QualityFactors, QualityWeights};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard, TaskHandle};
use crate::cmd::{CommandSpec, always, bad, cmd};
use crate::{Result, Session};

const C: &str = "photo.qualityScan";
/// Photos measured side by side: the sources of one batch are decoded and scored on this many
/// lanes (the same count assisted culling's signature pass uses).
const LANES: usize = 8;
/// The largest number of photos one run accepts: every photo of a large library is fine, a
/// runaway script asking for more is refused before anything is measured.
const MAX_TARGETS: usize = 2_000_000;

/// The scan's settings, as `photo.qualityScan` takes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanOptions {
    /// The score at or above which a photo is Accepted (0..100, at or above `rejected`).
    pub accepted: f32,
    /// The score at or below which a photo is Rejected (0..100, at or below `accepted`).
    pub rejected: f32,
    /// Write the Pick / Reject flags the scores ask for (only onto photos the user hasn't flagged).
    pub apply_flags: bool,
    /// Measure photos that carry a score already, and overwrite their score.
    pub rescan: bool,
    pub weights: QualityWeights,
    /// Measure sharpness inside the photo's detected face boxes (the catalog's face regions) so a
    /// deliberately soft background (Portrait Mode, bokeh) does not lower the score; a photo with
    /// no measurable face falls back to whole-frame sharpness. On by default (issue #1857).
    pub face_aware: bool,
    /// Write the star rating the score asks for (only onto photos the user never rated themselves).
    pub auto_rate: bool,
    /// "Overwrite existing": write the rating and the flag even onto photos the user rated/flagged.
    pub overwrite_metadata: bool,
    /// The scores at which a star steps up (0★→1★ through 4★→5★): five non-decreasing numbers in
    /// 0..=100. The default is the issue's own: `<20` 0★, `20–39` 1★, `40–54` 2★, `55–69` 3★,
    /// `70–84` 4★, `≥85` 5★.
    pub star_breaks: [f32; 5],
}

/// The issue's own breakpoints: `<20` 0★, `20–39` 1★, `40–54` 2★, `55–69` 3★, `70–84` 4★,
/// `≥85` 5★.
pub const DEFAULT_STAR_BREAKS: [f32; 5] = [20.0, 40.0, 55.0, 70.0, 85.0];

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            accepted: 70.0,
            rejected: 25.0,
            apply_flags: false,
            rescan: false,
            weights: QualityWeights::default(),
            face_aware: true,
            auto_rate: false,
            overwrite_metadata: false,
            star_breaks: DEFAULT_STAR_BREAKS,
        }
    }
}

impl ScanOptions {
    /// The options in `p`, refused before anything is measured when a number isn't one, the
    /// cutoffs cross, or every factor is switched off (a scan that scores nothing measures
    /// nothing).
    pub fn parse(p: &Value) -> Result<ScanOptions> {
        let d = ScanOptions::default();
        let accepted = cutoff(p, "accepted", d.accepted)?;
        let rejected = cutoff(p, "rejected", d.rejected)?;
        if accepted < rejected {
            return Err(bad(C, "`accepted` must be at or above `rejected`: the other way round, the two cutoffs overlap"));
        }
        let weights = QualityWeights {
            blur: weight(p, "blur", d.weights.blur)?,
            noise: weight(p, "noise", d.weights.noise)?,
            exposure: weight(p, "exposure", d.weights.exposure)?,
            compression: weight(p, "compression", d.weights.compression)?,
        };
        if weights.blur == 0.0 && weights.noise == 0.0 && weights.exposure == 0.0 && weights.compression == 0.0 {
            return Err(bad(C, "every factor's weight is 0: there is nothing to score"));
        }
        let star_breaks = star_breaks(p)?;
        Ok(ScanOptions {
            accepted,
            rejected,
            apply_flags: p.get("applyFlags").and_then(Value::as_bool).unwrap_or(d.apply_flags),
            rescan: p.get("rescan").and_then(Value::as_bool).unwrap_or(d.rescan),
            weights,
            face_aware: p.get("faceAware").and_then(Value::as_bool).unwrap_or(d.face_aware),
            auto_rate: p.get("autoRate").and_then(Value::as_bool).unwrap_or(d.auto_rate),
            overwrite_metadata: p.get("overwriteMetadata").and_then(Value::as_bool).unwrap_or(d.overwrite_metadata),
            star_breaks,
        })
    }
}

/// A number in 0..=100 for one of the two cutoffs, or its default.
fn cutoff(p: &Value, key: &str, default: f32) -> Result<f32> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_f64() {
            Some(x) if x.is_finite() && (0.0..=100.0).contains(&x) => Ok(x as f32),
            _ => Err(bad(C, format!("`{key}` must be a number from 0 to 100"))),
        },
    }
}

/// The weight of one factor (`weights: {blur, noise, exposure, compression}`), 0..=10.
fn weight(p: &Value, key: &str, default: f32) -> Result<f32> {
    match p.get("weights").and_then(|w| w.get(key)) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_f64() {
            Some(x) if x.is_finite() && (0.0..=10.0).contains(&x) => Ok(x as f32),
            _ => Err(bad(C, format!("`weights.{key}` must be a number from 0 to 10"))),
        },
    }
}

/// The five star breakpoints (`starBreaks`), defaulting to [`DEFAULT_STAR_BREAKS`]: five numbers
/// from 0 to 100, non-decreasing (an equal neighbour leaves its tier empty, the user's choice).
fn star_breaks(p: &Value) -> Result<[f32; 5]> {
    let Some(v) = p.get("starBreaks") else { return Ok(DEFAULT_STAR_BREAKS) };
    if v.is_null() {
        return Ok(DEFAULT_STAR_BREAKS);
    }
    let Some(list) = v.as_array() else { return Err(bad(C, "`starBreaks` must be an array of five numbers from 0 to 100")) };
    if list.len() != 5 {
        return Err(bad(C, "`starBreaks` must be an array of five numbers from 0 to 100"));
    }
    let mut out = [0.0f32; 5];
    for (i, item) in list.iter().enumerate() {
        match item.as_f64() {
            Some(x) if x.is_finite() && (0.0..=100.0).contains(&x) => out[i] = x as f32,
            _ => return Err(bad(C, format!("`starBreaks[{i}]` must be a number from 0 to 100"))),
        }
    }
    for (i, pair) in out.windows(2).enumerate() {
        if pair[1] < pair[0] {
            return Err(bad(C, format!("`starBreaks` must not decrease: `starBreaks[{}]` is below `starBreaks[{i}]`", i + 1)));
        }
    }
    Ok(out)
}

/// Whether a photo's source is (or was made from) a JPEG, so its blockiness could be looked at ([`blockiness_measured`]
/// decides whether it is). A raw's own data was never JPEG encoded (its embedded preview was, but the raw data is what is
/// scored); a preview-only raw is scored on the camera's JPEG, so it is.
pub fn jpeg_encoded(photo: &Photo) -> bool {
    photo.preview_only.is_some()
        || (matches!(photo.kind, lcc_catalog::MediaKind::Image)
            && ["jpg", "jpeg", "jpe", "jfif"].iter().any(|e| photo.format.eq_ignore_ascii_case(e)))
}

/// Whether the scan measures JPEG blockiness of `photo`: it is a JPEG file ([`jpeg_encoded`]) and its own pixels are no more
/// than the measure size ([`lcc_pipeline::quality::MEASURE_EDGE`], the edge of the thumbnail the scan reads). The scan reads
/// a thumbnail of a larger photo, on which the 8-pixel block grid is narrower than a pixel and a "clean" 100 would be a
/// guess, so its compression factor is not measured (absent). A photo whose size is not known (0) is not measured either.
/// A preview-only raw never is: the scan reads a thumbnail of its camera JPEG, which the catalog holds no size for (the
/// photo's own size is the raw's), and the camera's JPEG is larger than the measure size.
pub fn blockiness_measured(photo: &Photo) -> bool {
    jpeg_encoded(photo)
        && photo.preview_only.is_none()
        && photo.width > 0
        && photo.height > 0
        && lcc_pipeline::quality::blockiness_visible(photo.width as usize, photo.height as usize)
}

/// Whether a stored scan carries a compression factor that this build would not measure for `photo` ([`blockiness_measured`]):
/// a scan made before JPEGs over the measure size lost theirs stored a "clean" 100 there that nobody checked (the factors
/// carry no version of the build that measured them). Such a scan is measured again by an "unscanned only" scan, as if it
/// had none; a scan whose factor is absent, or measured for a photo this build measures, is kept.
fn stale_compression(photo: &Photo, scan: &QualityScan) -> bool {
    scan.compression.is_some() && !blockiness_measured(photo)
}

/// Score one decoded source: the factors, their combined score, and the verdict the two cutoffs
/// read from it. Sharpness is measured across the whole frame; [`score_with_faces`] reads it inside
/// the photo's face boxes instead (issue #1857).
pub fn score(img: &lcc_raster::Rgb32f, options: &ScanOptions, jpeg: bool) -> QualityScan {
    score_with_faces(img, options, jpeg, &[])
}

/// [`score`] with face-aware sharpness: `faces` are the photo's face boxes (normalized, on the
/// upright photo — the frame the decoded source is in). When the scan is face-aware and a box is
/// measurable, sharpness is read inside the boxes rather than across the whole frame; an empty list
/// (or `face_aware` off, which leaves the list empty upstream) measures the whole frame.
pub fn score_with_faces(img: &lcc_raster::Rgb32f, options: &ScanOptions, jpeg: bool, faces: &[Rect]) -> QualityScan {
    let factors: QualityFactors = QualityFactors::measure_with_faces(img, options.weights, jpeg, faces);
    score_from_factors(factors, options)
}

/// The face boxes a face-aware scan reads sharpness from: the photo's stored Face regions, named or
/// detected. An `IgnoredFace` is one the user chose to leave out (as people and matching leave it
/// out), so it is not measured. The boxes are normalized on the upright (EXIF-oriented) photo — the
/// same frame the decoded source is in: the file's own orientation is applied at decode, and the
/// user's Rotate Left/Right is a render-time turn the scan's source does not carry.
fn face_regions(photo: &Photo) -> Vec<Rect> {
    photo.meta.regions.iter().filter(|r| r.kind == RegionKind::Face).map(|r| r.rect).collect()
}

/// The scan `factors` ask for, as [`score`] stores it.
fn score_from_factors(factors: QualityFactors, options: &ScanOptions) -> QualityScan {
    // (a scan with every factor at weight 0 is refused, but a photo can still have no factor that is both weighted and
    // measured: compression alone weighted, and not measured for a raw or a JPEG over the measure size. It then has no score,
    // which is neither a bad one nor a good one: stored as 0 with a Pending verdict, so it is never rejected for it)
    let score = factors.score.unwrap_or(0.0);
    let verdict = match factors.score {
        Some(s) => QualityVerdict::of(s, options.accepted, options.rejected),
        None => QualityVerdict::Pending,
    };
    QualityScan {
        sharpness: factors.sharpness,
        noise: factors.noise,
        exposure: factors.exposure,
        compression: factors.compression,
        score,
        verdict,
        // (the flag and rating records are for the run that stores the scan: a measurement writes
        // neither yet)
        flag_written: None,
        rating_written: None,
    }
}

/// Whether `scan` has a score: some factor was both weighted by `options` and measured (compression is not measured for every
/// photo, [`blockiness_measured`]). When none was, the scan stores 0 and a Pending verdict ([`score_from_factors`]).
fn was_scored(scan: &QualityScan, options: &ScanOptions) -> bool {
    let w = options.weights;
    w.blur > 0.0 || w.noise > 0.0 || w.exposure > 0.0 || (w.compression > 0.0 && scan.compression.is_some())
}

/// The star rating a 0..100 `score` asks for with these breakpoints: `0` below the first, `5` at
/// or above the last; a non-finite score asks for none.
pub fn star_of(score: f32, breaks: &[f32; 5]) -> u8 {
    breaks.iter().filter(|b| score >= **b).count() as u8
}

/// The photo's flag once a scan that writes flags (`apply_flags`) stores `scan`: the verdict's
/// flag when the photo is unflagged, or when its flag is the one an earlier scan wrote (a rescan
/// may change its own flag); a flag the user set stays, and a `Pending` verdict changes nothing.
/// `previous` is the scan the photo carried before this run, if any. With `overwrite_metadata`,
/// the scan's flag is written even onto a flag the user set ("Overwrite existing").
pub fn flag_after(photo: &Photo, previous: Option<QualityScan>, scan: &QualityScan, options: &ScanOptions) -> Flag {
    let ours = photo.flag == Flag::None || previous.and_then(|q| q.flag_written) == Some(photo.flag);
    match scan.verdict.flag() {
        Some(flag) if options.apply_flags && (options.overwrite_metadata || ours) => flag,
        _ => photo.flag,
    }
}

/// The photo's star rating once a scan that writes ratings (`auto_rate`) stores `scan`: the stars
/// the score asks for when the photo was never rated by the user (rating `0`) or its rating is the
/// one an earlier scan wrote (a rescan may change its own), or — with `overwrite_metadata` —
/// whatever is there now; a rating the user set stays. Mirrors [`flag_after`].
pub fn rating_after(photo: &Photo, previous: Option<QualityScan>, scan: &QualityScan, options: &ScanOptions) -> u8 {
    // (a scan nothing could be scored for asks for no stars: its 0 is not a score)
    if !options.auto_rate || !was_scored(scan, options) {
        return photo.rating;
    }
    let star = star_of(scan.score, &options.star_breaks);
    let ours = photo.rating == 0 || previous.and_then(|q| q.rating_written) == Some(photo.rating);
    if options.overwrite_metadata || ours { star } else { photo.rating }
}

/// The photos a scan looks at: `ids` (or `id`) and nothing else when given, whatever `scope` says; else by `scope`:
/// - `scope: "selected"`: the selection, else the photos in view (the dialog's "the selected photos, else the
///   photos in view");
/// - `scope: "view"` (the default): every photo in view;
/// - `scope: "folder"`: every library photo in the folder shown — the Folders panel's choice, or
///   the folder Browse shows (its subfolders when the view shows them) — or in `path` (and its
///   subfolders, unless `subfolders: false`);
/// - `scope: "catalog"`: every library photo.
fn targets(s: &mut Session, p: &Value) -> Result<Vec<PhotoId>> {
    // (`id` names a photo as `ids` does: left out here, a call for one photo would take the whole view)
    let explicit_ids = ["ids", "id"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null()));
    let scope = match p.get("scope").and_then(Value::as_str) {
        Some(scope) => scope,
        None if explicit_ids => "selected",
        None => "view",
    };
    let mut ids: Vec<PhotoId> = match scope {
        // named photos are the whole target, whatever the scope (as `photo.analyze` resolves them): a scope never
        // adds photos the caller did not name, since the run may write flags and ratings onto every one it takes
        "selected" | "view" | "folder" | "catalog" if explicit_ids => s.targets(p)?,
        "selected" => {
            if s.selection.ids.is_empty() {
                // nothing selected (or one photo open with no selection): the view, so the dialog's
                // "the photos in view" is what happens
                s.visible_cloned()
            } else {
                s.selected()
            }
        }
        "view" => s.visible_cloned(),
        "folder" => {
            let path = p.get("path").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
            let (dir, deep) = match path {
                Some(path) => {
                    // (read as the catalog reads a folder's identity: either separator, `..` resolved)
                    let dir = lcc_catalog::query::folder_key(path);
                    if dir.is_empty() {
                        return Err(bad(C, format!("`path` must be a folder, not {path:?}")));
                    }
                    let deep = p.get("subfolders").and_then(Value::as_bool).unwrap_or(true);
                    (dir, deep)
                }
                None => {
                    // the folder the Library shows: the Folders panel's choice, or the folder
                    // Browse shows on disk (the photos of it the library has)
                    match s.library_folder.clone() {
                        Some(dir) => (dir, s.folder_subfolders),
                        None => match s.browse.as_ref() {
                            Some(browse) => {
                                let dir = lcc_catalog::query::folder_key(&browse.path);
                                if dir.is_empty() {
                                    return Err(bad(C, "`scope: \"folder\"` scans the folder shown: open one, or give `path`"));
                                }
                                (dir, browse.subfolders)
                            }
                            None => {
                                return Err(bad(C, "`scope: \"folder\"` scans the folder shown: open one, or give `path`"));
                            }
                        },
                    }
                }
            };
            s.catalog
                .photos()
                .filter(|ph| ph.in_library())
                .filter(|ph| match &ph.source {
                    Source::File { path } => {
                        // (a file's path is one name below its folder, so its own folder is `len == 1`)
                        lcc_catalog::query::folder_within(path, &dir)
                            && (deep || lcc_catalog::query::folder_rest(path, &dir).is_some_and(|rest| rest.len() == 1))
                    }
                    _ => false,
                })
                .map(|ph| ph.id)
                .collect()
        }
        "catalog" => s.catalog.photos().filter(|ph| ph.in_library()).map(|ph| ph.id).collect(),
        other => return Err(bad(C, format!("`scope` must be selected, view, folder or catalog, not {other:?}"))),
    };
    // one entry per photo, in a stable order
    ids.sort_unstable_by_key(|id| id.0);
    ids.dedup();
    ids.retain(|id| s.catalog.photo(*id).is_some());
    if ids.len() > MAX_TARGETS {
        return Err(bad(C, format!("at most {MAX_TARGETS} photos at a time")));
    }
    Ok(ids)
}

/// What a measurement thread sends back for one photo: the flag it had (so the scan can tell
/// whether it changes it), and its scores or why it has none.
type Measured = std::result::Result<QualityScan, String>;

/// One photo of a batch, as the thread measures it.
struct Frame {
    id: PhotoId,
    flag: Flag,
    jpeg: bool,
    /// The face boxes sharpness is read from when the scan is face-aware (empty otherwise, or when
    /// the photo has no face regions): the whole frame is measured then.
    faces: Vec<Rect>,
    source: crate::media::SourceRef,
}

impl Frame {
    /// The frame of `photo` read through `source`: blockiness is measured when [`blockiness_measured`] says it can be seen,
    /// and the face boxes sharpness is read from are carried when the scan is face-aware (issue #1857; empty otherwise, so
    /// the whole frame is measured).
    fn of(photo: &Photo, source: crate::media::SourceRef, options: &ScanOptions) -> Frame {
        let faces = if options.face_aware { face_regions(photo) } else { Vec::new() };
        Frame { id: photo.id, flag: photo.flag, jpeg: blockiness_measured(photo), faces, source }
    }
}

/// A background scan: the photos still to do, the batch measuring now, and everything measured so
/// far (kept until the run ends and it is all written in one undo step).
pub struct QualityScanRun {
    queue: std::collections::VecDeque<PhotoId>,
    options: ScanOptions,
    cancel: Arc<AtomicBool>,
    /// The batch measuring now (its results, how many arrived), while it runs.
    inflight: Option<(Receiver<(PhotoId, Flag, Measured)>, usize, usize)>,
    /// Measured photos, waiting for the run's last batch.
    results: Vec<(PhotoId, Flag, Measured)>,
    measured: u64,
    failed: u64,
    cancelled: bool,
    /// Photos left alone because they carry a score already (unscanned only).
    skipped: u64,
    /// Clips skipped (a poster frame is not the clip's quality).
    clips: u64,
    /// How many photos the run was started for.
    total: u64,
    /// The activity row: dropped, the row goes.
    task: TaskGuard,
    /// A background run (rank 3, `crate::sched`): no new batch starts while an export, an import or the photo on
    /// screen needs the machine. A run asked to `wait` is not paced.
    paced: bool,
}

impl QualityScanRun {
    /// The run's state, as `photo.qualityScanPump` and `status` answer while it runs.
    fn progress(&self) -> Value {
        // (`done` never passes `total`: one result per frame, counted as it arrives)
        let inflight = self.inflight.as_ref().map_or(0, |(_, done, total)| total.saturating_sub(*done) as u64);
        json!({
            "active": true,
            "done": false,
            "photos": self.total,
            "measured": self.measured,
            "remaining": self.queue.len() as u64 + inflight,
            "cancelled": self.cancel.load(Ordering::Relaxed),
        })
    }
}

impl Session {
    /// Starts one batch: its sources are resolved here (a handle each, nothing decoded), then a
    /// thread of its own decodes and scores them in parallel. `None` when the batch had no photo
    /// left to measure; `Some(Err(n))` when a thread couldn't be made (those `n` are failures).
    #[allow(clippy::type_complexity)]
    fn quality_scan_batch(
        &mut self,
        ids: Vec<PhotoId>,
        options: ScanOptions,
        handle: TaskHandle,
    ) -> Option<std::result::Result<(Receiver<(PhotoId, Flag, Measured)>, usize, usize), usize>> {
        let mut frames = Vec::with_capacity(ids.len());
        for id in ids {
            // (cloned out: `source_ref` takes `&mut self`)
            let Some(photo) = self.catalog.photo(id).cloned() else { continue };
            let source = self.media.source_ref(&photo, crate::media::SourceLevel::Thumb);
            frames.push(Frame::of(&photo, source, &options));
        }
        if frames.is_empty() {
            return None;
        }
        let total = frames.len();
        let (tx, rx) = channel();
        // (the thread counts each photo in the activity row itself; the row goes when the run
        // ends, not when a batch's last lane does)
        let spawned = std::thread::Builder::new().name("quality-scan".into()).spawn(move || {
            use rayon::prelude::*;
            frames.into_par_iter().for_each_with(tx, |tx, frame| {
                let measured = frame
                    .source
                    .load()
                    .map_err(|e| format!("can't read the {}: {e}", frame.id.0))
                    .map(|img| score_with_faces(&img, &options, frame.jpeg, &frame.faces));
                match &measured {
                    Ok(_) => handle.item_done(),
                    Err(why) => handle.item_failed(why),
                }
                // (the receiver gone means the run was abandoned: drop the result, don't wait)
                let _ = tx.send((frame.id, frame.flag, measured));
            });
        });
        match spawned {
            Ok(_) => Some(Ok((rx, 0, total))),
            Err(_) => Some(Err(total)),
        }
    }

    /// One step of a background scan: takes in the batch that finished and starts the next, or —
    /// when nothing is left — writes every score in one undo step and answers the summary
    /// (`{active: false, done: true, …}`); `{active: false, done: false}` when no scan runs.
    /// Cheap: called every frame.
    pub fn quality_scan_advance(&mut self) -> Value {
        let Some(mut run) = self.quality_scan.take() else {
            return json!({"active": false, "done": false});
        };
        loop {
            // 1. take in the batch measuring now
            let mut batch = run.inflight.take();
            let mut finished = false;
            if let Some((rx, done, total)) = batch.as_mut() {
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok((id, flag, measured)) => {
                            // (failures are counted where the results are written: one per photo)
                            if measured.is_ok() {
                                run.measured += 1;
                            }
                            run.results.push((id, flag, measured));
                            *done += 1;
                        }
                        // (a disconnected channel has handed over everything it held already)
                        Err(TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                    }
                }
                // every result is in, or the sender is gone (a lane panicked: what arrived counts)
                finished = *done >= *total || disconnected;
            }
            if let Some((rx, done, total)) = batch.take()
                && !finished
            {
                run.inflight = Some((rx, done, total));
                run.task.progress(run.measured, run.total);
                let progress = run.progress();
                self.quality_scan = Some(run);
                return progress;
            }
            // 2. cancelled, or nothing left: write what was measured and end
            if run.cancel.load(Ordering::Relaxed) {
                run.cancelled = true;
            }
            if run.cancelled || run.queue.is_empty() {
                return match self.finish_quality_scan(run) {
                    Ok(summary) => summary,
                    Err(e) => json!({"active": false, "done": true, "error": e.to_string()}),
                };
            }
            // 3. the next batch, once there is spare capacity for it (the batch measuring finishes on its own)
            if run.paced
                && let Some(why) = self.spare_held()
            {
                run.task.progress(run.measured, run.total);
                let mut progress = run.progress();
                progress["heldBy"] = json!(why);
                self.quality_scan = Some(run);
                return progress;
            }
            let next: Vec<PhotoId> = run.queue.drain(..LANES.min(run.queue.len())).collect();
            let handle = run.task.handle();
            match self.quality_scan_batch(next, run.options, handle) {
                Some(Ok(inflight)) => {
                    run.inflight = Some(inflight);
                    run.task.progress(run.measured, run.total);
                    let progress = run.progress();
                    self.quality_scan = Some(run);
                    return progress;
                }
                Some(Err(lost)) => {
                    // a thread couldn't be made: those photos count as failed, and the loop goes on
                    run.failed += lost as u64;
                    continue;
                }
                // nothing in the batch could be measured: the loop goes on with the one after it
                None => continue,
            }
        }
    }

    /// Writes a run's measured scores (one undo step) and answers its summary.
    fn finish_quality_scan(&mut self, mut run: QualityScanRun) -> Result<Value> {
        let results = std::mem::take(&mut run.results);
        let mut accepted = 0u64;
        let mut pending = 0u64;
        let mut unscored = 0u64;
        let mut rejected = 0u64;
        let mut flagged = 0u64;
        let mut rated = 0u64;
        let mut failures: Vec<Value> = Vec::new();
        let mut photos = Vec::with_capacity(run.measured as usize);
        let mut ops: Vec<Op> = Vec::with_capacity(run.measured as usize * 3);
        for (id, flag_before, measured) in results {
            let scan = match measured {
                Ok(scan) => scan,
                Err(e) => {
                    // (counted here, not when the batch arrived: one failure, one entry)
                    run.failed += 1;
                    failures.push(json!([id.0, e]));
                    continue;
                }
            };
            let Some(photo) = self.catalog.photo(id) else { continue };
            let mut analysis = photo.analysis.unwrap_or_default();
            let previous = analysis.quality;
            // the focus the scan measured is the assisted culling's own focus measure: keep the
            // two in one number, and the best-of-burst and other culling marks as they were
            analysis.sharpness = scan.sharpness;
            let rating_before = photo.rating;
            let flag = flag_after(photo, previous, &scan, &run.options);
            // the flag a scan writes is its own, so a later scan may change it; a flag it leaves
            // alone is the user's. The record says which: the flag just written, the one an earlier
            // scan wrote and this one kept, or none (the photo's flag is not the scan's)
            let flag_written = if flag != flag_before { Some(flag) } else { previous.and_then(|old| old.flag_written).filter(|old| *old == flag) };
            // the rating behaves the same way: its record travels with the scan, so a re-scan may
            // change a rating the scan wrote but never a rating the user set (unless the run says
            // "Overwrite existing")
            let rating = rating_after(photo, previous, &scan, &run.options);
            let rating_written =
                if rating != rating_before { Some(rating) } else { previous.and_then(|old| old.rating_written).filter(|old| *old == rating) };
            analysis.quality = Some(lcc_catalog::QualityScan { flag_written, rating_written, ..scan });
            ops.push(Op::SetAnalysis { id, analysis: Some(analysis) });
            if rating != rating_before {
                ops.push(Op::SetRating { id, rating });
                rated += 1;
            }
            if flag != flag_before {
                ops.push(Op::SetFlag { id, flag });
                flagged += 1;
            }
            // (a scan nothing was scored for has the Pending verdict, so it is counted there; `unscored` says how many of the
            // pending ones have no score at all, not a score between the cutoffs)
            match scan.verdict {
                QualityVerdict::Accepted => accepted += 1,
                QualityVerdict::Pending => pending += 1,
                QualityVerdict::Rejected => rejected += 1,
            }
            unscored += u64::from(!scan.has_score());
            photos.push(json!({
                "id": id.0,
                "score": scan.has_score().then(|| round1(scan.score)),
                "sharpness": round1(scan.sharpness),
                "noise": round1(scan.noise),
                "exposure": round1(scan.exposure),
                "compression": scan.compression.map(round1),
                "verdict": scan.verdict.as_str(),
                "flag": flag,
                "rating": rating,
            }));
        }
        if !ops.is_empty() {
            self.commit("Image Quality Scan", Op::Batch { ops })?;
        }
        let failed = run.failed;
        drop(run.task);
        let summary = json!({
            "active": false,
            "done": true,
            "measured": photos.len() as u64,
            "skipped": run.skipped,
            "clips": run.clips,
            "accepted": accepted,
            "pending": pending,
            "unscored": unscored,
            "rejected": rejected,
            "flagged": flagged,
            "rated": rated,
            "failed": failed,
            "failures": failures,
            "cancelled": run.cancelled,
            "photos": photos,
        });
        Ok(summary)
    }
}

fn round1(v: f32) -> f64 {
    (f64::from(v) * 10.0).round() / 10.0
}

/// `photo.qualityScan`.
fn quality_scan(s: &mut Session, p: &Value) -> Result<Value> {
    if p.get("cancel").and_then(Value::as_bool).unwrap_or(false) {
        let cancelled = s.quality_scan.as_ref().is_some_and(|run| {
            run.cancel.store(true, Ordering::Relaxed);
            true
        });
        return Ok(json!({"cancelled": cancelled}));
    }
    if p.get("status").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(match &s.quality_scan {
            Some(run) => run.progress(),
            None => json!({"active": false, "done": false}),
        });
    }
    let options = ScanOptions::parse(p)?;
    let ids = targets(s, p)?;
    if s.quality_scan.as_ref().is_some_and(|run| !run.cancel.load(Ordering::Relaxed)) {
        return Err(bad(C, "a scan is in progress already (`{\"cancel\": true}` stops it)"));
    }
    // Unscanned only: photos that carry a score are left alone, and counted as skipped. A clip's
    // poster frame is not the clip's quality: clips are skipped too.
    let mut queue: Vec<PhotoId> = Vec::with_capacity(ids.len());
    let mut skipped = 0u64;
    let mut clips = 0u64;
    for id in ids {
        let Some(photo) = s.catalog.photo(id) else { continue };
        if photo.kind == lcc_catalog::MediaKind::Video {
            clips += 1;
            continue;
        }
        if !options.rescan && photo.analysis.and_then(|a| a.quality).is_some_and(|q| !stale_compression(photo, &q)) {
            skipped += 1;
            continue;
        }
        queue.push(id);
    }
    if queue.is_empty() {
        // nothing to measure: say so plainly, without an empty activity row
        return Ok(json!({
            "active": false, "done": true, "measured": 0, "skipped": skipped, "clips": clips,
            "accepted": 0, "pending": 0, "unscored": 0, "rejected": 0, "flagged": 0, "rated": 0,
            "failed": 0, "failures": [], "cancelled": false, "photos": [],
        }));
    }
    let total = queue.len() as u64;
    if p.get("wait").and_then(Value::as_bool).unwrap_or(false) {
        // the row's ✕ (from an agent's other connection, a test) stops it between batches, as in
        // the background; what was measured is kept
        let cancel = Arc::new(AtomicBool::new(false));
        let task = s.activity.start_batch("qualityScan", "Scanning image quality", Cancel::Flag(cancel.clone()));
        s.quality_scan = Some(QualityScanRun {
            queue: queue.into(),
            options,
            cancel,
            inflight: None,
            results: Vec::new(),
            measured: 0,
            failed: 0,
            cancelled: false,
            skipped,
            clips,
            total,
            task,
            paced: false,
        });
        // run the state machine to the end right here: the frame it ends on is the summary
        return Ok(s.wait_for_quality_scan(WAIT_LIMIT));
    }
    // a run already cancelled is over as far as a new scan is concerned: it is left for its own
    // pump to write (what it measured before the ✕ is kept — a stopped scan is not a lost one),
    // and the queue it still held goes with it
    if s.quality_scan.as_ref().is_some_and(|run| run.cancel.load(Ordering::Relaxed)) {
        s.quality_scan = None;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    // (the label is translated in the Activity stack; how far it is shows in its progress)
    let task = s.activity.start_batch("qualityScan", "Scanning image quality", Cancel::Flag(cancel.clone()));
    task.progress(0, total);
    s.quality_scan = Some(QualityScanRun {
        queue: queue.into(),
        options,
        cancel,
        inflight: None,
        results: Vec::new(),
        measured: 0,
        failed: 0,
        cancelled: false,
        skipped,
        clips,
        total,
        task,
        paced: true,
    });
    Ok(json!({"started": true, "done": false, "photos": total, "skipped": skipped, "clips": clips}))
}

/// How long `wait: true` runs a scan before it gives the caller the scan's progress instead of its summary.
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

impl Session {
    /// Runs the scan that is active to its end right here (`wait: true`) and answers its summary. A batch measures on its own
    /// threads, so while one runs this sleeps a moment between steps that moved nothing rather than spin. Past `limit` it
    /// stops waiting and answers the scan's progress (`done: false`, `active: true`, how many are measured and remaining, and
    /// `timedOut: true`): the scan itself goes on, to be taken in by `photo.qualityScanPump` or looked at with `status`, and
    /// is never reported as done before it is. A scan that ends without a summary answers what the state machine says.
    fn wait_for_quality_scan(&mut self, limit: std::time::Duration) -> Value {
        let began = web_time::Instant::now();
        let mut last: Option<(Value, Value)> = None;
        loop {
            let step = self.quality_scan_advance();
            if step["done"] == true || step["active"] != true {
                return step;
            }
            if began.elapsed() >= limit {
                let mut progress = step;
                progress["timedOut"] = json!(true);
                return progress;
            }
            let now = (step["measured"].clone(), step["remaining"].clone());
            if last.as_ref() == Some(&now) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            last = Some(now);
        }
    }

    /// Before a front end without a window ends (lcc-cli `run`, the MCP server; issue #1768), with a scan still running —
    /// started without `wait`, or a `wait` that passed its limit. Nothing drives a scan there but the caller (the app's
    /// frames do it through `photo.qualityScanPump`), so the process would otherwise drop it and every score it measured.
    /// `to_the_end` (the user at a shell asked for the scan) measures the rest first; otherwise (an agent's server going
    /// away) it stops between batches. Either way what was measured is written. The run's summary, when one was running.
    pub fn finish_quality_scan_before_exit(&mut self, to_the_end: bool) -> Option<Value> {
        let run = self.quality_scan.as_mut()?;
        if to_the_end {
            log::warn!("Image Quality Scan: finishing the scan still running before exiting");
            run.paced = false;
        } else {
            run.cancel.store(true, Ordering::Relaxed);
        }
        // (no limit: a cancelled run ends with the batch measuring now; a run to the end measures only what was asked, and
        // Ctrl+C still stops the process)
        Some(self.wait_for_quality_scan(std::time::Duration::MAX))
    }
}

/// Cheap every frame: moves a background scan along and answers its progress; the frame it ends,
/// its summary (once).
pub fn pump(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(s.quality_scan_advance())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "photo.qualityScan",
            "Image Quality Scan",
            ["Library"],
            None,
            "{scope?: selected|view|folder|catalog (selected: the selection, else the photos in view; view (the default): the photos in view; folder: the folder shown (the Folders panel's or Browse's), or `path`; catalog: the whole library), ids? or id? (only these photos, whatever the scope), path?, subfolders?: bool (true), accepted?: 0..100 (70), rejected?: 0..100 (25), applyFlags?: bool (false), rescan?: bool (false), weights?: {blur, noise, exposure, compression: 0..10 (1)}, faceAware?: bool (true), autoRate?: bool (false), overwriteMetadata?: bool (false), starBreaks?: [number, number, number, number, number] ([20, 40, 55, 70, 85]; the scores at which a star steps up), wait?: bool, cancel?: bool, status?: bool}: score photos for technical quality (sharpness or blur, noise, exposure and JPEG compression artifacts) and store each score on the photo with a verdict from the two cutoffs; `faceAware` measures sharpness inside the photo's detected face boxes (the catalog's face regions) so a Portrait Mode / bokeh background does not lower the score, falling back to the whole frame when a photo has no measurable face (the other factors stay whole-frame); `applyFlags` also writes Pick / Reject onto photos the user has not flagged (a flag an earlier scan wrote is the scan's own, so a rescan may change it) and `autoRate` writes the star rating the score asks for the same way (a rating the user set always stays; `overwriteMetadata` replaces both, \"Overwrite existing\"); `rescan` measures photos that carry a score already; runs in the background (an activity row, cancellable: cancelling keeps what it measured) and `wait` runs it now → the summary {active: false, done: true, measured, skipped, clips, accepted, pending, unscored (how many of the pending photos nothing was scored for: stored with score 0 and a Pending verdict, never flagged or rated for it, and read by the score filters as having no score), rejected, flagged, rated, failed, failures, cancelled, photos} or, started in the background, {started: true, done: false, photos, skipped, clips}",
            always,
            quality_scan
        ),
        cmd!(
            query "photo.qualityScanPump",
            "Image Quality Scan: Take Results",
            [],
            None,
            "{}: cheap every frame: moves a background scan along and returns its progress {active, done, photos, measured, remaining, cancelled}; the frame it ends, its summary (one undo step) → {active, done, measured, skipped, clips, accepted, pending, unscored (of pending), rejected, flagged, rated, failed, failures, cancelled, photos}",
            always,
            pump
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cutoffs are inclusive, the rejected one winning where they touch, and a score that
    /// isn't a number is Pending (never a flag).
    #[test]
    fn verdicts_follow_the_two_cutoffs() {
        assert_eq!(QualityVerdict::of(70.0, 70.0, 25.0), QualityVerdict::Accepted);
        assert_eq!(QualityVerdict::of(69.9, 70.0, 25.0), QualityVerdict::Pending);
        assert_eq!(QualityVerdict::of(25.0, 70.0, 25.0), QualityVerdict::Rejected);
        assert_eq!(QualityVerdict::of(25.1, 70.0, 25.0), QualityVerdict::Pending);
        assert_eq!(QualityVerdict::of(f32::NAN, 70.0, 25.0), QualityVerdict::Pending);
        // both cutoffs at one number: that score is a reject (nothing sits above it and below it)
        assert_eq!(QualityVerdict::of(50.0, 50.0, 50.0), QualityVerdict::Rejected);
    }

    /// Options: hostile numbers are refused with an actionable message, not measured around.
    #[test]
    fn options_refuse_what_they_cannot_use() {
        let parse = |v: Value| ScanOptions::parse(&v);
        assert!(parse(json!({})).is_ok());
        for bad in [json!({"accepted": 101}), json!({"rejected": -1}), json!({"accepted": "high"}), json!({"accepted": 20, "rejected": 40})] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
        let none = json!({"weights": {"blur": 0, "noise": 0, "exposure": 0, "compression": 0}});
        assert!(parse(none).is_err(), "nothing to score");
        let nan = json!({"weights": {"blur": null}});
        assert!(parse(nan).is_ok(), "an absent weight takes its default");
    }

    /// A JPEG photo and a preview-only raw are measured for blockiness; a raw is not.
    #[test]
    fn blockiness_is_measured_on_jpeg_sources_only() {
        use lcc_catalog::Photo;
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 4, 4, "2026-01-01");
        assert!(jpeg_encoded(&p));
        p.format = "CR3".into();
        p.kind = lcc_catalog::MediaKind::Raw;
        assert!(!jpeg_encoded(&p));
        p.preview_only = Some("unsupported variant".into());
        assert!(jpeg_encoded(&p), "a preview-only raw is scored on the camera's JPEG");
    }

    /// A JPEG larger than the thumbnail the scan reads is not measured for blockiness (a thumbnail of it shows no block
    /// grid): at the thumbnail edge exactly it is, one pixel over (either side) it is not, nor is a photo of no known size;
    /// and the scan's measure size is the thumbnail level's edge.
    #[test]
    fn blockiness_is_not_measured_on_a_photo_larger_than_the_thumbnail() {
        use lcc_catalog::Photo;
        let edge = crate::media::SourceLevel::Thumb.max_edge();
        assert_eq!(edge, lcc_pipeline::quality::MEASURE_EDGE, "the scan measures at the edge of the thumbnail it reads");
        let photo = |w: u32, h: u32| Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", w, h, "2026-01-01");
        let e = edge as u32;
        assert!(blockiness_measured(&photo(e, e / 2)));
        assert!(blockiness_measured(&photo(e / 2, e)));
        assert!(!blockiness_measured(&photo(e + 1, 10)));
        assert!(!blockiness_measured(&photo(10, e + 1)));
        assert!(!blockiness_measured(&photo(6000, 4000)));
        assert!(!blockiness_measured(&photo(0, 0)), "the size is not known");
        // either side of the size unknown is not known (a width of 0 with a height, a height of 0 with a width)
        assert!(!blockiness_measured(&photo(0, 100)) && !blockiness_measured(&photo(100, 0)));
        // and a small file that is not a JPEG has no JPEG blocks to see, at a size that would be measured
        let png = Photo { format: "PNG".into(), ..photo(300, 200) };
        assert!(!jpeg_encoded(&png) && !blockiness_measured(&png));
        // a raw's preview-only JPEG: large, so not measured either (and a raw is not JPEG at all)
        let mut raw = photo(6000, 4000);
        raw.format = "CR3".into();
        raw.kind = lcc_catalog::MediaKind::Raw;
        assert!(!blockiness_measured(&raw));
        raw.preview_only = Some("unsupported variant".into());
        assert!(!blockiness_measured(&raw), "its preview is a large JPEG");
        // whatever size the catalog holds for it (the raw's): a preview-only raw is never measured for blockiness, as the
        // manual says, and as the thumbnail of its camera JPEG shows no block grid
        for (w, h) in [(100, 100), (e, e), (1, 1)] {
            let mut small = photo(w, h);
            small.format = "CR3".into();
            small.kind = lcc_catalog::MediaKind::Raw;
            small.preview_only = Some("unsupported variant".into());
            assert!(jpeg_encoded(&small) && !blockiness_measured(&small), "{w}x{h}");
        }
    }

    /// A clean, modestly sharp thumbnail with ordinary low-level 8-bit variation still uses the
    /// rating scale when its large JPEG has no measurable compression factor. The former sub-code
    /// noise calibration read that variation as maximum noise; once compression stopped supplying
    /// a false clean 100, this fixture scored 38 and every similar photo fell into the 1★ band
    /// (#1939).
    #[test]
    fn a_large_clean_jpeg_does_not_collapse_to_one_star() {
        let (width, height) = (512, 341);
        let mut data = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                // Broad, clean tonal detail with one or two display-code levels of thumbnail/JPEG
                // variation: texture, not visible grain.
                let patch = if (x / 48 + y / 48) % 2 == 0 { 64 } else { 160 };
                let texture = ((x * 17 + y * 31) % 5) as i32 - 2;
                let v = lcc_color::transfer::srgb_to_linear((patch + texture) as f32 / 255.0);
                data.push([v; 3]);
            }
        }
        let thumbnail = lcc_raster::Rgb32f { width, height, data };
        let photo = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "large.jpg", "JPEG", 6000, 4000, "2026-01-01");
        let options = ScanOptions { auto_rate: true, ..ScanOptions::default() };
        let scan = score(&thumbnail, &options, blockiness_measured(&photo));

        assert!(scan.compression.is_none(), "the thumbnail cannot reveal the source JPEG's block grid");
        assert!(scan.noise > 75.0, "ordinary low-level texture reads as freedom from noise: {scan:?}");
        assert!(scan.score >= 55.0, "the available-factor score stays out of the 1★ band: {scan:?}");
        assert!(star_of(scan.score, &options.star_breaks) >= 3, "the score uses the rating scale: {scan:?}");
        assert!(rating_after(&photo, None, &scan, &options) >= 3, "the rating written follows that score");
    }

    /// A scan nothing could be scored for is not a bad scan (REVIEW3-34): with only compression weighted, and compression not
    /// measured (a raw, a JPEG over the thumbnail size), no factor has both a weight and a measure, so the verdict is Pending
    /// where a score of 0 would be Rejected, no flag or star is asked for, and a measured one is judged as always.
    #[test]
    fn a_scan_with_nothing_to_score_is_pending_not_rejected() {
        let only_compression = ScanOptions {
            weights: QualityWeights { blur: 0.0, noise: 0.0, exposure: 0.0, compression: 1.0 },
            auto_rate: true,
            apply_flags: true,
            ..ScanOptions::default()
        };
        let factors = |compression| QualityFactors { sharpness: 80.0, noise: 80.0, exposure: 80.0, compression, score: None };
        let unmeasured = score_from_factors(factors(None), &only_compression);
        assert_eq!((unmeasured.verdict, unmeasured.score), (QualityVerdict::Pending, 0.0), "{unmeasured:?}");
        assert!(!unmeasured.has_score(), "the catalog's readers (filter, rule, sort) read it as having no score");
        assert_eq!(QualityVerdict::of(0.0, only_compression.accepted, only_compression.rejected), QualityVerdict::Rejected, "(what 0 would be)");
        let photo = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 4000, 3000, "2026-01-01");
        assert_eq!(flag_after(&photo, None, &unmeasured, &only_compression), Flag::None, "no Reject is written");
        let rated = Photo { rating: 3, ..photo.clone() };
        assert_eq!(rating_after(&rated, None, &unmeasured, &only_compression), 3, "no star is asked for");
        let previous = QualityScan { rating_written: Some(3), ..QualityScan::default() };
        assert_eq!(rating_after(&rated, Some(previous), &unmeasured, &only_compression), 3, "not even over a rating an earlier scan wrote");
        // measured, the compression is the score, and the cutoffs read it
        let measured = score_from_factors(QualityFactors { score: Some(10.0), ..factors(Some(10.0)) }, &only_compression);
        assert_eq!((measured.verdict, measured.score), (QualityVerdict::Rejected, 10.0));
        assert!(measured.has_score());
        assert_eq!(rating_after(&rated, None, &measured, &only_compression), rated.rating, "(a rating a user set stays)");
        let unrated = Photo { rating: 0, ..photo };
        assert_eq!(rating_after(&unrated, None, &measured, &only_compression), 0, "10 is below the first star");
        // with a factor weighted that is measured for every photo the scan scores as ever
        let all = ScanOptions::default();
        let scored = score_from_factors(QualityFactors { score: Some(90.0), ..factors(None) }, &all);
        assert_eq!(scored.verdict, QualityVerdict::Accepted);
    }

    /// A scan stored before JPEGs over the thumbnail size lost their compression factor carries a "clean" 100 for one nobody
    /// measured (REVIEW3-30): "unscanned only" measures it again, and keeps a scan whose factor is absent, or measured for a
    /// photo this build measures (a JPEG at the thumbnail size, which has one).
    #[test]
    fn a_stored_compression_factor_this_build_would_not_measure_is_measured_again() {
        let edge = crate::media::SourceLevel::Thumb.max_edge() as u32;
        let photo = |w: u32, h: u32| Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", w, h, "2026-01-01");
        let with = |c: Option<f32>| QualityScan { compression: c, score: 80.0, ..QualityScan::default() };
        assert!(stale_compression(&photo(6000, 4000), &with(Some(100.0))), "a large JPEG with a factor: stale");
        assert!(stale_compression(&photo(edge + 1, 10), &with(Some(100.0))), "one pixel over the edge");
        assert!(!stale_compression(&photo(edge, edge), &with(Some(100.0))), "at the edge it is measured");
        assert!(!stale_compression(&photo(edge - 1, 10), &with(Some(60.0))), "below it too");
        assert!(!stale_compression(&photo(6000, 4000), &with(None)), "no factor is nothing to remeasure");
        assert!(stale_compression(&photo(0, 0), &with(Some(100.0))), "a size not known is not measured now");
        // and through the command: the stale scan is measured again, the others are skipped
        let mut s = crate::Session::with_demo();
        let base = s.visible_cloned()[0];
        let make = |s: &mut crate::Session, n: u64, w: u32, compression: Option<f32>| {
            let mut p: Photo = (**s.catalog.photo(base).expect("a demo photo")).clone();
            p.id = PhotoId(7000 + n);
            p.format = "JPEG".into();
            p.kind = lcc_catalog::MediaKind::Image;
            p.preview_only = None;
            p.analysis = None;
            (p.width, p.height) = (w, w);
            let id = p.id;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            let analysis = lcc_catalog::Analysis { quality: Some(with(compression)), ..Default::default() };
            s.catalog.apply(Op::SetAnalysis { id, analysis: Some(analysis) }).unwrap();
            id
        };
        let (stale, absent, small) = (make(&mut s, 1, 4000, Some(100.0)), make(&mut s, 2, 4000, None), make(&mut s, 3, edge, Some(100.0)));
        let r = s.execute("photo.qualityScan", &json!({"ids": [stale.0, absent.0, small.0], "wait": true})).unwrap();
        assert_eq!((r["measured"].as_u64(), r["skipped"].as_u64()), (Some(1), Some(2)), "{r}");
        assert_eq!(r["photos"][0]["id"], stale.0, "{r}");
        assert!(
            s.catalog.photo(stale).unwrap().analysis.and_then(|a| a.quality).is_some_and(|q| q.compression.is_none()),
            "no false clean 100 stays"
        );
    }

    /// `wait: true` waits on the scan, and past its limit answers the scan's progress, not a summary that says done (REVIEW3-35):
    /// with no time at all it reports `done: false` with the real counts and goes on in the background, and a further wait
    /// takes the real summary.
    #[test]
    fn waiting_past_the_limit_answers_progress_never_a_made_up_summary() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<u64> = s.visible_cloned().iter().take(4).map(|i| i.0).collect();
        let r = s.execute("photo.qualityScan", &json!({"ids": ids, "rescan": true})).unwrap();
        assert_eq!(r["started"], true, "{r}");
        let r = s.wait_for_quality_scan(std::time::Duration::ZERO);
        assert_eq!((r["done"].clone(), r["active"].clone(), r["timedOut"].clone()), (json!(false), json!(true), json!(true)), "{r}");
        assert_eq!(r["photos"], 4, "{r}");
        assert!(r["measured"].is_u64() && r["remaining"].is_u64(), "the actual counts: {r}");
        // the run is still there, and another scan is refused while it is
        let again = s.execute("photo.qualityScan", &json!({"ids": ids, "rescan": true}));
        assert!(again.is_err(), "a scan is in progress");
        let r = s.wait_for_quality_scan(std::time::Duration::from_secs(300));
        assert_eq!(r["done"], true, "{r}");
        assert!(r["measured"].as_u64().unwrap_or(0) >= 4, "the real summary: {r}");
        assert!(r.get("timedOut").is_none(), "{r}");
        // nothing running: what the state machine says, not a summary
        let r = s.wait_for_quality_scan(std::time::Duration::ZERO);
        assert_eq!((r["active"].clone(), r["done"].clone()), (json!(false), json!(false)), "{r}");
    }

    /// The scan's frames carry the answer: a small JPEG's is measured for blockiness, the same photo at a larger size is not
    /// (read through the session's own sources, as a scan does).
    #[test]
    fn the_scans_frame_for_a_large_jpeg_is_not_measured_for_blockiness() {
        let mut s = crate::Session::with_demo();
        let id = s.visible_cloned()[0];
        let mut photo: Photo = (**s.catalog.photo(id).expect("a demo photo")).clone();
        photo.format = "JPEG".into();
        photo.kind = lcc_catalog::MediaKind::Image;
        photo.preview_only = None;
        let edge = crate::media::SourceLevel::Thumb.max_edge() as u32;
        for (w, h, measured) in [(edge, edge, true), (edge + 1, edge, false)] {
            photo.width = w;
            photo.height = h;
            let source = s.media.source_ref(&photo, crate::media::SourceLevel::Thumb);
            assert_eq!(Frame::of(&photo, source, &ScanOptions::default()).jpeg, measured, "{w}x{h}");
        }
    }

    /// The scan writes a flag only onto an unflagged photo (or one whose flag an earlier scan
    /// wrote), and only when asked to.
    #[test]
    fn flags_follow_the_verdict_and_the_users_choice() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 4, 4, "2026-01-01");
        let accepted = QualityScan { score: 90.0, verdict: QualityVerdict::Accepted, ..QualityScan::default() };
        let rejected = QualityScan { score: 10.0, verdict: QualityVerdict::Rejected, ..QualityScan::default() };
        let flagging = ScanOptions { apply_flags: true, ..ScanOptions::default() };
        let not_flagging = ScanOptions::default();
        assert_eq!(flag_after(&p, None, &accepted, &not_flagging), Flag::None, "not asked to flag");
        assert_eq!(flag_after(&p, None, &accepted, &flagging), Flag::Pick);
        assert_eq!(flag_after(&p, None, &rejected, &flagging), Flag::Reject);
        // a flag the user set stays
        p.flag = Flag::Pick;
        assert_eq!(flag_after(&p, None, &rejected, &flagging), Flag::Pick, "the user's flag stays");
        // ... but "Overwrite existing" replaces it
        let overwriting = ScanOptions { apply_flags: true, overwrite_metadata: true, ..ScanOptions::default() };
        assert_eq!(flag_after(&p, None, &rejected, &overwriting), Flag::Reject, "overwrite replaces the user's flag");
        // ... unless it is the one a scan wrote: a rescan may change its own
        let ours = QualityScan { flag_written: Some(Flag::Pick), ..accepted };
        assert_eq!(flag_after(&p, Some(ours), &rejected, &flagging), Flag::Reject, "the scan's own flag may change");
        // and the flag of the scan before this one is not the user's either way
        p.flag = Flag::Reject;
        assert_eq!(flag_after(&p, Some(ours), &accepted, &flagging), Flag::Reject, "the flag is not the scan's record");
        // a verdict between the cutoffs asks for nothing
        p.flag = Flag::None;
        let pending = QualityScan { score: 50.0, verdict: QualityVerdict::Pending, ..QualityScan::default() };
        assert_eq!(flag_after(&p, None, &pending, &flagging), Flag::None);
    }

    /// Star ratings: the score asks for a star by the breakpoints, the scan writes it only onto a
    /// photo the user never rated (or whose rating an earlier scan wrote), and "Overwrite
    /// existing" replaces even a user-set rating. A scan that does not write ratings changes none.
    #[test]
    fn ratings_follow_the_score_and_the_users_choice() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 4, 4, "2026-01-01");
        let rating = ScanOptions { auto_rate: true, ..ScanOptions::default() };
        let low = QualityScan { score: 30.0, ..QualityScan::default() };
        // the defaults: 0 <20, 20 1★, 40 2★, 55 3★, 70 4★, 85 5★
        let stars = |score: f32| star_of(score, &DEFAULT_STAR_BREAKS);
        assert_eq!(stars(0.0), 0);
        assert_eq!(stars(19.9), 0);
        assert_eq!(stars(20.0), 1);
        assert_eq!(stars(39.9), 1);
        assert_eq!(stars(40.0), 2);
        assert_eq!(stars(54.9), 2);
        assert_eq!(stars(55.0), 3);
        assert_eq!(stars(69.9), 3);
        assert_eq!(stars(70.0), 4);
        assert_eq!(stars(84.9), 4);
        assert_eq!(stars(85.0), 5);
        assert_eq!(stars(100.0), 5);
        assert_eq!(stars(f32::NAN), 0);
        // not asked to rate: nothing changes
        assert_eq!(rating_after(&p, None, &low, &ScanOptions::default()), 0);
        // an unrated photo takes the scan's star
        assert_eq!(rating_after(&p, None, &low, &rating), 1);
        // a rating the user set stays
        p.rating = 4;
        assert_eq!(rating_after(&p, None, &low, &rating), 4, "the user's rating stays");
        // ... unless "Overwrite existing" is on
        let overwriting = ScanOptions { auto_rate: true, overwrite_metadata: true, ..ScanOptions::default() };
        assert_eq!(rating_after(&p, None, &low, &overwriting), 1, "overwrite replaces the user's rating");
        // ... or unless the rating is the one an earlier scan wrote: a rescan may change its own
        let ours = QualityScan { rating_written: Some(4), ..low };
        assert_eq!(rating_after(&p, Some(ours), &low, &rating), 1, "the scan's own rating may change");
        // and the record stays a record: a user rating in place is not the scan's
        p.rating = 2;
        assert_eq!(rating_after(&p, Some(ours), &low, &rating), 2, "a user rating in place is not the scan's");
        // custom breakpoints are read as given
        let custom = ScanOptions { auto_rate: true, star_breaks: [10.0, 30.0, 50.0, 70.0, 90.0], ..ScanOptions::default() };
        p.rating = 0;
        let scan = QualityScan { score: 50.0, ..QualityScan::default() };
        assert_eq!(rating_after(&p, None, &scan, &custom), 3, "the third custom breakpoint is reached at 50");
    }

    /// The breakpoints and the rest of the new options: hostile numbers are refused with an
    /// actionable message, hostile shapes of the list too.
    #[test]
    fn star_breaks_are_checked() {
        let parse = |v: Value| ScanOptions::parse(&v);
        assert_eq!(parse(json!({"starBreaks": [20, 40, 55, 70, 85]})).map(|o| o.star_breaks).ok(), Some(DEFAULT_STAR_BREAKS));
        for bad in [
            json!({"starBreaks": [20, 40, 55, 70]}),
            json!({"starBreaks": [20, 40, 55, 70, 85, 95]}),
            json!({"starBreaks": [20, 40, 55, 70, "85"]}),
            json!({"starBreaks": [20, 40, 55, 70, 101]}),
            json!({"starBreaks": [20, 40, 55, 70, -1]}),
            json!({"starBreaks": [85, 70, 55, 40, 20]}),
            json!({"starBreaks": "20,40"}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
        // equal neighbours are allowed: that tier is empty
        assert!(parse(json!({"starBreaks": [20, 20, 55, 70, 85]})).is_ok());
        // the toggles
        assert!(parse(json!({})).map(|o| !o.auto_rate && !o.overwrite_metadata).unwrap_or(false));
        let all = parse(json!({"autoRate": true, "overwriteMetadata": true})).map(|o| (o.auto_rate, o.overwrite_metadata));
        assert_eq!(all.ok(), Some((true, true)));
        // names a scan does not take are ignored rather than refused, so a command written by hand
        // (or with a key this scanner never had) still runs
        assert!(parse(json!({"gpu": true, "precision": "fp16", "batchSize": 8})).is_ok());
    }

    /// Face-aware sharpness is on by default and reads as a bool (issue #1857).
    #[test]
    fn face_aware_defaults_on_and_parses() {
        let parse = |v: Value| ScanOptions::parse(&v);
        assert!(parse(json!({})).map(|o| o.face_aware).unwrap_or(false), "on by default");
        assert!(parse(json!({"faceAware": null})).map(|o| o.face_aware).unwrap_or(false), "absent takes the default");
        assert_eq!(parse(json!({"faceAware": false})).map(|o| o.face_aware).ok(), Some(false));
        assert_eq!(parse(json!({"faceAware": true})).map(|o| o.face_aware).ok(), Some(true));
        // a non-bool is not read as one: the default stands (the scanner ignores what it cannot use)
        assert!(parse(json!({"faceAware": "yes"})).map(|o| o.face_aware).unwrap_or(false));
    }

    /// A portrait for the face-aware tests: a smooth gradient background (the bokeh) with a
    /// fine-detail face box — the only sharp part of the frame.
    fn portrait(face: Rect, sharp: bool) -> lcc_raster::Rgb32f {
        let (x0, y0, x1, y1) = (
            (face.x0 * 256.0).round() as usize,
            (face.y0 * 256.0).round() as usize,
            (face.x1 * 256.0).round() as usize,
            (face.y1 * 256.0).round() as usize,
        );
        let mut data = vec![[0f32; 3]; 256 * 256];
        for y in 0..256 {
            for x in 0..256 {
                let v = if x >= x0 && x < x1 && y >= y0 && y < y1 {
                    if sharp { if (x / 2 + y / 2) % 2 == 0 { 0.65 } else { 0.25 } } else { 0.45 }
                } else {
                    0.30 + 0.30 * (x as f32 / 256.0)
                };
                data[y * 256 + x] = [v, v, v];
            }
        }
        lcc_raster::Rgb32f { width: 256, height: 256, data }
    }

    /// Scoring with face boxes reads the sharp subject, not the soft background; with no boxes it is
    /// exactly the whole-frame score (issue #1857).
    #[test]
    fn face_aware_scoring_reads_the_face_boxes() {
        let face = Rect { x0: 0.35, y0: 0.30, x1: 0.55, y1: 0.55 };
        let img = portrait(face, true);
        let options = ScanOptions::default();
        let whole = score(&img, &options, true);
        let aware = score_with_faces(&img, &options, true, &[face]);
        assert!(whole.sharpness < 5.0, "the bokeh background drags the whole frame down: {}", whole.sharpness);
        assert!(aware.sharpness > 20.0, "the sharp face reads as sharp: {}", aware.sharpness);
        assert!(aware.sharpness > whole.sharpness + 15.0, "{} vs {}", aware.sharpness, whole.sharpness);
        assert_eq!(score_with_faces(&img, &options, true, &[]), whole, "no boxes: the whole frame");
        // blur-only weights isolate sharpness: the combined score is the face's sharpness
        let blur_only = ScanOptions { weights: QualityWeights { blur: 1.0, noise: 0.0, exposure: 0.0, compression: 0.0 }, ..ScanOptions::default() };
        let aware_blur = score_with_faces(&img, &blur_only, true, &[face]);
        assert!((aware_blur.score - aware_blur.sharpness).abs() < 1e-3, "{} vs {}", aware_blur.score, aware_blur.sharpness);
        // a blurred face still reads low: face-aware rescues deliberate bokeh, not missed focus
        let blurred = score_with_faces(&portrait(face, false), &options, true, &[face]);
        assert!(blurred.sharpness < 5.0, "{}", blurred.sharpness);
    }

    /// The boxes a face-aware scan reads are the photo's Face regions — named or detected — and not
    /// an IgnoredFace (one the user chose to leave out) or another kind of region.
    #[test]
    fn face_regions_reads_face_boxes_not_ignored() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 4, 4, "2026-01-01");
        let face = Rect { x0: 0.2, y0: 0.2, x1: 0.4, y1: 0.5 };
        let ignored = Rect { x0: 0.6, y0: 0.6, x1: 0.8, y1: 0.9 };
        p.meta.regions = vec![
            lcc_meta::Region { rect: face, kind: RegionKind::Face, name: Some("Ann".into()), description: None },
            lcc_meta::Region { rect: ignored, kind: RegionKind::IgnoredFace, name: None, description: None },
            lcc_meta::Region { rect: face, kind: RegionKind::Pet, name: None, description: None },
        ];
        assert_eq!(face_regions(&p), vec![face], "only the Face region, not the ignored one or the pet");
        p.meta.regions.clear();
        assert!(face_regions(&p).is_empty(), "a photo with no regions carries no boxes");
    }
}
