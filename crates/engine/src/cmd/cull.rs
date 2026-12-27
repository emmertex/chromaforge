//! Assisted culling (issue #1996): face-aware subject focus, eye focus & open/closed/uncertain
//! detection (reusing cached MediaPipe eye reports when present, with honest classical fallback),
//! zero-model reject categories (misfires, under/overexposure with adjustable sensitivity,
//! documents & receipts with face guard), burst & visual similarity catalog stacking, catalog
//! caching for instant threshold re-evaluation, manual badge overrides, and bulk metadata/collection
//! actions.
//!
//! Legacy `Analysis` fields (`sharpness`, `bestOfGroup`, `clipped`, `eyesOpen`, `aesthetic`,
//! `cullScore`, `suggestedStars`) continue to be written alongside `Photo.cull_report` for full
//! backwards compatibility.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;
use web_time::Instant;

use lcc_catalog::{
    AlbumId, Analysis, CULL_REPORT_VERSION, ColorLabel, CullBadge, CullOverride, CullReasons, CullReport, CullThresholds, EyesState, FaceCullScore,
    Flag, Op, Photo, PhotoId, Source, StackId,
};
use lcc_preview::PreviewCache;
use lcc_raster::Rgb32f;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::activity::{Cancel, TaskGuard, TaskHandle};
use crate::{LibrarySource, Result, Session};

/// Photos decoded and scored side by side per background batch (`photo.analyze` and `cull.stackBursts`).
const LANES: usize = 8;
/// How long `wait: true` waits on a background run before returning its live progress with `timedOut: true`.
const WAIT_LIMIT: Duration = Duration::from_secs(30 * 60);

/// Seconds between shots of the same burst at most (default of `burstGap`).
const BURST_GAP: f64 = 10.0;
/// Signature similarity for "the same scene" (default of `similarity`).
const SAME: f64 = 0.93;
/// The longest `burstGap` accepted: a day.
const MAX_GAP: f64 = 86_400.0;
/// Eye openness below which YuNet landmark contrast reads as closed (above `OPEN_FROM` = open; between = uncertain).
const FALLBACK_CLOSED_BELOW: f32 = 0.22;
const FALLBACK_OPEN_FROM: f32 = 0.42;
/// Minimum normalized face width for classical eye-contrast fallback to classify open/closed rather than uncertain.
const FALLBACK_MIN_FACE_W: f32 = 0.04;
/// Pairwise clustering cap before falling back to a sorted sliding window.
const FULL_PAIRWISE_LIMIT: usize = 2000;
/// Sliding window radius used when `ignoreTimestamp` runs on more than `FULL_PAIRWISE_LIMIT` photos.
const WINDOW_RADIUS: usize = 128;

/// Why eyes-open was not measured for a run of `photo.analyze` (a closed vocabulary: the answer
/// carries [`EyesGap::as_str`] as `eyesUnavailable.reason`, and nothing branches on the message).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EyesGap {
    /// The face model is not downloaded (a frontend offers the download).
    ModelNotInstalled,
    /// The face model is not in this build, or is there but unusable.
    ModelUnusable,
    /// The model ran and failed on at least one photo.
    DetectFailed,
}

impl EyesGap {
    fn as_str(self) -> &'static str {
        match self {
            EyesGap::ModelNotInstalled => "modelNotInstalled",
            EyesGap::ModelUnusable => "modelUnusable",
            EyesGap::DetectFailed => "detectFailed",
        }
    }
}

/// Why eyes-open is missing from a run's answer, and for how many photos.
struct EyesGapRun {
    reason: EyesGap,
    /// The model's (or the install's) own message: the first one when several photos failed.
    message: String,
    /// The photos it cost the eyes of: every photo without cached eye metrics when there is no
    /// usable model, or those the model failed on for [`EyesGap::DetectFailed`].
    photos: usize,
}

/// What the face model gave for one photo (`None`: there is no model to ask): its eyes-open value, which is `None` when
/// it found no face. A failure keeps the first message and counts every photo it failed on in `gap`.
fn note_eyes(outcome: Option<std::result::Result<Option<f32>, String>>, gap: &mut Option<EyesGapRun>) -> Option<f32> {
    match outcome {
        Some(Ok(eyes)) => eyes,
        Some(Err(message)) => {
            gap.get_or_insert_with(|| EyesGapRun { reason: EyesGap::DetectFailed, message, photos: 0 }).photos += 1;
            None
        }
        None => None,
    }
}

/// The suggested stars and flag (0 none, 1 pick, 2 reject) for a cull score. No score, no
/// suggestion: a photo whose measures are not numbers is neither one star nor a reject. (A run spreads its stars by
/// rank, [`lcc_pipeline::cull::spread_stars`]; this is one photo's own suggestion.)
#[cfg(test)]
fn suggestion(score: Option<f32>) -> (Option<u8>, u8) {
    (score.and_then(lcc_pipeline::cull::suggested_stars), score.map_or(0, lcc_pipeline::cull::suggested_flag))
}

fn secs(iso: &str) -> Option<i64> {
    // a year or a month alone has no time to find a burst by
    let d = lcc_meta::DateTime::parse_iso(iso).filter(lcc_meta::DateTime::is_full)?;
    Some(d.unix_seconds())
}

fn round1(v: f32) -> f32 {
    if v.is_finite() { (v * 10.0).round() / 10.0 } else { 0.0 }
}

fn round3(v: f32) -> f32 {
    if v.is_finite() { (v * 1000.0).round() / 1000.0 } else { 0.0 }
}

fn dedup_ids(ids: Vec<PhotoId>) -> Vec<PhotoId> {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.into_iter().filter(|id| seen.insert(*id)).collect()
}

/// Resolve photo targets from `ids`, else `scope` (`auto`, `selection`, `view`, `folder`,
/// `collection` / `album`, `catalog`). Default (`auto`) keeps `photo.analyze`'s historical contract:
/// multi-selection when > 1 photo is selected, otherwise all photos currently in view.
fn resolve_targets(s: &mut Session, p: &Value, cmd_name: &str) -> Result<Vec<PhotoId>> {
    if p.get("ids").is_some_and(|v| !v.is_null()) {
        return Ok(dedup_ids(s.targets(p)?));
    }
    let scope = p.get("scope").and_then(Value::as_str).unwrap_or("auto");
    let raw = match scope {
        "auto" => {
            if s.selection.ids.len() > 1 {
                s.targets(p)?
            } else {
                s.visible_cloned()
            }
        }
        "selection" => s.selected(),
        "view" => s.visible_cloned(),
        "catalog" => s.catalog.photos().filter(|ph| ph.in_library()).map(|ph| ph.id).collect(),
        "folder" => {
            let path = p.get("path").or_else(|| p.get("folder")).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
            let (dir, deep) = match path {
                Some(path) => {
                    let dir = lcc_catalog::query::folder_key(path);
                    if dir.is_empty() {
                        return Err(bad(cmd_name, format!("`path` must be a folder, not {path:?}")));
                    }
                    let deep = p.get("subfolders").and_then(Value::as_bool).unwrap_or(true);
                    (dir, deep)
                }
                None => match s.library_folder.clone() {
                    Some(dir) => (dir, s.folder_subfolders),
                    None => match s.browse.as_ref() {
                        Some(browse) => {
                            let dir = lcc_catalog::query::folder_key(&browse.path);
                            if dir.is_empty() {
                                return Err(bad(cmd_name, "`scope: \"folder\"` needs an open folder or `path`"));
                            }
                            (dir, browse.subfolders)
                        }
                        None => return Err(bad(cmd_name, "`scope: \"folder\"` needs an open folder or `path`")),
                    },
                },
            };
            s.catalog
                .photos()
                .filter(|ph| ph.in_library())
                .filter(|ph| match &ph.source {
                    Source::File { path } => {
                        lcc_catalog::query::folder_within(path, &dir)
                            && (deep || lcc_catalog::query::folder_rest(path, &dir).is_some_and(|rest| rest.len() == 1))
                    }
                    _ => false,
                })
                .map(|ph| ph.id)
                .collect()
        }
        "collection" | "album" => {
            let explicit = p.get("collection").or_else(|| p.get("album")).and_then(Value::as_u64).map(AlbumId);
            let aid = explicit
                .or(match s.source {
                    LibrarySource::Album(id) => Some(id),
                    _ => None,
                })
                .ok_or_else(|| bad(cmd_name, "`scope: \"collection\"` needs `collection` (or an open collection)"))?;
            let album = s.catalog.album(aid).ok_or_else(|| bad(cmd_name, "no such collection"))?;
            if album.folder {
                return Err(bad(cmd_name, "collection sets do not hold photos directly; pick a collection"));
            }
            s.catalog.album_photos(aid)
        }
        other => {
            return Err(bad(cmd_name, format!("unknown `scope` {other:?}; expected selection, view, folder, collection or catalog")));
        }
    };
    Ok(dedup_ids(raw))
}

fn opt_pct(p: &Value, key: &str, cmd_name: &str) -> Result<Option<f32>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(x) if x.is_finite() && (0.0..=100.0).contains(&x) => Ok(Some(x as f32)),
            _ => Err(bad(cmd_name, format!("`{key}` must be a number from 0 to 100"))),
        },
    }
}

fn parse_thresholds(p: &Value, cmd_name: &str, mut t: CullThresholds) -> Result<CullThresholds> {
    if let Some(v) = opt_pct(p, "subjectFocus", cmd_name)? {
        t.subject_focus = v;
    }
    if let Some(v) = opt_pct(p, "eyeFocus", cmd_name)? {
        t.eye_focus = v;
    }
    if let Some(v) = p.get("requireEyesOpen").and_then(Value::as_bool) {
        t.require_eyes_open = v;
    }
    if let Some(v) = p.get("mainOnly").and_then(Value::as_bool) {
        t.main_subjects_only = v;
    }
    if let Some(v) = p.get("detectMisfires").and_then(Value::as_bool) {
        t.detect_misfires = v;
    }
    if let Some(v) = opt_pct(p, "misfireSensitivity", cmd_name)? {
        t.misfire_sensitivity = v;
    }
    if let Some(v) = p.get("detectExposure").and_then(Value::as_bool) {
        t.detect_exposure = v;
    }
    if let Some(v) = opt_pct(p, "exposureSensitivity", cmd_name)? {
        t.exposure_sensitivity = v;
    }
    if let Some(v) = p.get("detectDocuments").and_then(Value::as_bool) {
        t.detect_documents = v;
    }
    if let Some(v) = opt_pct(p, "documentSensitivity", cmd_name)? {
        t.document_sensitivity = v;
    }
    if let Some(v) = opt_pct(p, "selectMin", cmd_name)? {
        t.select_min = v;
    }
    Ok(t.sanitized())
}

fn rect_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ax0 = a[0].min(a[2]);
    let ax1 = a[0].max(a[2]);
    let ay0 = a[1].min(a[3]);
    let ay1 = a[1].max(a[3]);
    let bx0 = b[0].min(b[2]);
    let bx1 = b[0].max(b[2]);
    let by0 = b[1].min(b[3]);
    let by1 = b[1].max(b[3]);
    let iw = (ax1.min(bx1) - ax0.max(bx0)).max(0.0);
    let ih = (ay1.min(by1) - ay0.max(by0)).max(0.0);
    let inter = iw * ih;
    let union = (ax1 - ax0) * (ay1 - ay0) + (bx1 - bx0) * (by1 - by0) - inter;
    if union > 1e-6 { inter / union } else { 0.0 }
}

fn match_person(rect: [f32; 4], regions: &[lcc_meta::Region]) -> Option<String> {
    let cx = (rect[0] + rect[2]) * 0.5;
    let cy = (rect[1] + rect[3]) * 0.5;
    let mut best: Option<(f32, &str)> = None;
    for r in regions {
        if r.kind != lcc_meta::RegionKind::Face {
            continue;
        }
        let Some(name) = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { continue };
        let rr = [r.rect.x0 as f32, r.rect.y0 as f32, r.rect.x1 as f32, r.rect.y1 as f32];
        if !rr.iter().all(|v| v.is_finite()) {
            continue;
        }
        let iou = rect_iou(rect, rr);
        let contains = cx >= rr[0].min(rr[2]) && cx <= rr[0].max(rr[2]) && cy >= rr[1].min(rr[3]) && cy <= rr[1].max(rr[3]);
        let score = if iou >= 0.2 {
            iou
        } else if contains {
            0.19
        } else {
            0.0
        };
        if score > 0.0 && best.is_none_or(|(b, _)| score > b) {
            best = Some((score, name));
        }
    }
    best.map(|(_, n)| n.to_string())
}

fn cached_eye_report(rendered: &PreviewCache, eye_dir: Option<&std::path::Path>, photo: &Photo) -> Option<crate::eyes::EyeReport> {
    let dir = eye_dir?;
    let Source::File { path } = &photo.source else { return None };
    let key = crate::eye_store::file_key(path, dir)?;
    crate::eye_store::read(rendered, key, photo.id)
}

struct MeasuredPhoto {
    id: PhotoId,
    captured: Option<i64>,
    sig: [f32; 64],
    report: CullReport,
    legacy_eyes: Option<f32>,
    cached: bool,
}

fn compute_overall(r: &CullReport) -> f32 {
    let focus = (r.subject_focus / 100.0).clamp(0.0, 1.0);
    let exp_worst = r.underexposed.max(r.overexposed).clamp(0.0, 100.0);
    let exposure_ok = (1.0 - exp_worst / 100.0).clamp(0.0, 1.0);
    let clean = 1.0 - r.clipped.clamp(0.0, 1.0);
    let burst = if r.burst_group.is_some() { if r.burst_best { 1.0 } else { 0.45 } } else { 0.78 };
    let eyes_term = match r.eyes {
        EyesState::Open => 1.0,
        EyesState::None => 0.70,
        EyesState::Uncertain => 0.55,
        EyesState::Closed => 0.10,
    };
    let eye_sharp = r.eye_focus.map_or(focus, |e| (e / 100.0).clamp(0.0, 1.0));
    let aes = ((r.aesthetic - 1.0) / 9.0).clamp(0.0, 1.0);
    let mut score = 0.28 * focus + 0.16 * eye_sharp + 0.16 * eyes_term + 0.14 * exposure_ok + 0.08 * clean + 0.10 * burst + 0.08 * aes;
    // Penalize strong misfire or document likelihood cleanly on the 0..100 keeper scale.
    let misfire_pen = ((r.misfire - 40.0) / 60.0).clamp(0.0, 1.0) * 0.55;
    let doc_pen = ((r.document - 45.0) / 55.0).clamp(0.0, 1.0) * 0.35;
    score = (score * (1.0 - misfire_pen.max(doc_pen))).clamp(0.0, 1.0);
    (score * 100.0).clamp(0.0, 100.0)
}

fn measure_photo(
    src: &Rgb32f,
    photo: &Photo,
    stamp: String,
    eye_report: Option<&crate::eyes::EyeReport>,
    detector: Option<&super::face_detect::Finder>,
    prev_manual: Option<CullOverride>,
    thresholds: CullThresholds,
) -> (CullReport, [f32; 64], Option<f32>, Option<String>) {
    use crate::eyes::Lids;
    use lcc_pipeline::cull;

    let regions = &photo.meta.regions;
    enum RawFaces {
        EyeModel(Vec<crate::eyes::EyeShot>),
        Detector(Vec<lcc_faces::yunet::Face>),
        Regions(Vec<([f32; 4], Option<String>)>),
    }

    let mut detect_failed: Option<String> = None;
    let raw = if let Some(er) = eye_report.filter(|er| !er.eyes.is_empty()) {
        RawFaces::EyeModel(er.eyes.clone())
    } else if let Some(det) = detector {
        let rgb: Vec<u8> = src
            .data
            .iter()
            .flat_map(|c| {
                [0, 1, 2].map(|i| (lcc_color::transfer::linear_to_srgb(c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0)) * 255.0).round() as u8)
            })
            .collect();
        match det.detect(&rgb, src.width, src.height, false) {
            Ok(faces) if !faces.is_empty() => RawFaces::Detector(faces),
            Ok(_) => RawFaces::Regions(region_faces(regions)),
            Err(message) => {
                detect_failed = Some(message);
                RawFaces::Regions(region_faces(regions))
            }
        }
    } else {
        RawFaces::Regions(region_faces(regions))
    };

    let boxes: Vec<[f32; 4]> = match &raw {
        RawFaces::EyeModel(shots) => shots.iter().map(|e| e.face).collect(),
        RawFaces::Detector(faces) => faces.iter().map(|f| [f.x0, f.y0, f.x1, f.y1]).collect(),
        RawFaces::Regions(regs) => regs.iter().map(|(r, _)| *r).collect(),
    };

    let lm_specs: Vec<(&[(f32, f32)], f32)> = match &raw {
        RawFaces::Detector(faces) => faces.iter().map(|f| (f.landmarks.as_slice(), (f.x1 - f.x0).abs())).collect(),
        RawFaces::EyeModel(_) | RawFaces::Regions(_) => Vec::new(),
    };
    let (m, lm_eyes) = cull::measure_frame_with_landmarks(src, &boxes, &lm_specs);
    let mut legacy_eyes: Option<f32> = None;
    let mut face_scores: Vec<FaceCullScore> = Vec::with_capacity(boxes.len());

    match raw {
        RawFaces::EyeModel(shots) => {
            for (i, shot) in shots.into_iter().enumerate() {
                let fsharp = m.face_sharpness.get(i).copied().flatten().unwrap_or(m.subject_focus);
                // Map eyes.rs empirical sharpness (SOFT_FROM=16, SHARP_FROM=28, crisp=28..56) to 0..100.
                let esharp = if shot.sharpness.is_finite() { Some(((shot.sharpness / 50.0) * 100.0).clamp(0.0, 100.0)) } else { None };
                let eyes = match shot.lids {
                    Lids::Open => EyesState::Open,
                    Lids::Closed => EyesState::Closed,
                    Lids::Half | Lids::Unknown | Lids::Hidden => EyesState::Uncertain,
                };
                if legacy_eyes.is_none() {
                    legacy_eyes = shot.openness.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
                }
                face_scores.push(FaceCullScore {
                    rect: shot.face,
                    person: match_person(shot.face, regions),
                    main_subject: shot.main,
                    face_sharpness: fsharp,
                    eye_sharpness: esharp,
                    eyes,
                    eye_openness: shot.openness.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0)),
                    sunglasses: shot.lids == Lids::Hidden,
                    from_eye_model: true,
                });
            }
        }
        RawFaces::Detector(faces) => {
            let max_w = faces.iter().map(|f| (f.x1 - f.x0).abs()).fold(0.0f32, f32::max);
            for (i, f) in faces.into_iter().enumerate() {
                let rect = [f.x0, f.y0, f.x1, f.y1];
                let fw = (f.x1 - f.x0).abs();
                let main = max_w <= 0.0 || fw >= max_w * 0.5;
                let fsharp = m.face_sharpness.get(i).copied().flatten().unwrap_or(m.subject_focus);
                let esharp = lm_eyes.get(i).copied().flatten().or_else(|| m.eye_band_sharpness.get(i).copied().flatten());
                let open = cull::eyes_open(src, &f.landmarks);
                if legacy_eyes.is_none() {
                    legacy_eyes = open;
                }
                let eyes = match open {
                    Some(v) if fw >= FALLBACK_MIN_FACE_W && v < FALLBACK_CLOSED_BELOW => EyesState::Closed,
                    Some(v) if fw >= FALLBACK_MIN_FACE_W && v >= FALLBACK_OPEN_FROM => EyesState::Open,
                    _ => EyesState::Uncertain,
                };
                face_scores.push(FaceCullScore {
                    rect,
                    person: match_person(rect, regions),
                    main_subject: main,
                    face_sharpness: fsharp,
                    eye_sharpness: esharp,
                    eyes,
                    eye_openness: open,
                    sunglasses: false,
                    from_eye_model: false,
                });
            }
        }
        RawFaces::Regions(regs) => {
            let max_w = regs.iter().map(|(r, _)| (r[2] - r[0]).abs()).fold(0.0f32, f32::max);
            for (i, (rect, name)) in regs.into_iter().enumerate() {
                let fw = (rect[2] - rect[0]).abs();
                let main = max_w <= 0.0 || fw >= max_w * 0.5;
                let fsharp = m.face_sharpness.get(i).copied().flatten().unwrap_or(m.subject_focus);
                let esharp = m.eye_band_sharpness.get(i).copied().flatten();
                // Without eye landmarks or the MediaPipe lid model, never guess eyes-open from a stored face box.
                face_scores.push(FaceCullScore {
                    rect,
                    person: name,
                    main_subject: main,
                    face_sharpness: fsharp,
                    eye_sharpness: esharp,
                    eyes: EyesState::Uncertain,
                    eye_openness: None,
                    sunglasses: false,
                    from_eye_model: false,
                });
            }
        }
    }

    // Largest faces first for consistent inspection order.
    face_scores.sort_by(|a, b| {
        let aa = (a.rect[2] - a.rect[0]).abs() * (a.rect[3] - a.rect[1]).abs();
        let ba = (b.rect[2] - b.rect[0]).abs() * (b.rect[3] - b.rect[1]).abs();
        ba.total_cmp(&aa)
    });
    face_scores.truncate(64);

    let mut report = CullReport {
        version: CULL_REPORT_VERSION,
        content_stamp: Some(stamp),
        subject_focus: m.subject_focus,
        frame_focus: m.frame_focus,
        face_aware: m.face_aware,
        eye_focus: None,
        eyes: EyesState::None,
        misfire: m.misfire,
        underexposed: m.exposure.underexposed,
        overexposed: m.exposure.overexposed,
        document: m.document,
        clipped: m.clipped,
        aesthetic: m.aesthetic,
        overall: 0.0,
        burst_group: None,
        burst_best: false,
        signature_q: cull::quantize_signature(&m.signature),
        faces: face_scores,
        auto_badge: CullBadge::Review,
        manual: prev_manual,
        reasons: CullReasons::default(),
        thresholds,
    };
    report.evaluate(thresholds);
    report.overall = compute_overall(&report);
    report.evaluate(thresholds);
    (report, m.signature, legacy_eyes, detect_failed)
}

fn region_faces(regions: &[lcc_meta::Region]) -> Vec<([f32; 4], Option<String>)> {
    let mut out = Vec::new();
    for r in regions {
        if r.kind != lcc_meta::RegionKind::Face {
            continue;
        }
        let rect = [r.rect.x0 as f32, r.rect.y0 as f32, r.rect.x1 as f32, r.rect.y1 as f32];
        if !rect.iter().all(|v| v.is_finite()) {
            continue;
        }
        let w = (rect[2] - rect[0]).abs();
        let h = (rect[3] - rect[1]).abs();
        if w < 0.015 || h < 0.015 {
            continue;
        }
        let name = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
        out.push(([rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3])], name));
    }
    out
}

/// Disjoint-set union helper for timestamp-independent visual similarity clustering.
struct Dsu {
    parent: Vec<usize>,
}

impl Dsu {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect() }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while let Some(&p) = self.parent.get(x) {
            if p == x {
                break;
            }
            let gp = self.parent.get(p).copied().unwrap_or(p);
            if let Some(slot) = self.parent.get_mut(x) {
                *slot = gp;
            }
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
            if let Some(slot) = self.parent.get_mut(hi) {
                *slot = lo;
            }
        }
    }
}

/// Group consecutive timestamp-close look-alike shots (default) or visually similar frames ignoring
/// capture timestamp (`ignore_timestamp: true`). Expects `rows` already sorted by `(captured, id)`.
fn assign_burst_groups(rows: &[MeasuredPhoto], gap: f64, same: f32, ignore_timestamp: bool) -> Vec<Option<u32>> {
    let n = rows.len();
    let mut group_of: Vec<Option<u32>> = vec![None; n];
    if n < 2 {
        return group_of;
    }
    if !ignore_timestamp {
        let mut next = 1u32;
        for i in 1..n {
            let (Some(a), Some(b)) = (rows.get(i - 1), rows.get(i)) else { continue };
            let close = matches!((a.captured, b.captured), (Some(x), Some(y)) if (y.saturating_sub(x)).unsigned_abs() as f64 <= gap);
            if close && lcc_pipeline::cull::similarity(&a.sig, &b.sig) >= same {
                let prev = group_of.get(i - 1).copied().flatten();
                let g = match prev {
                    Some(existing) => existing,
                    None => {
                        let id = next;
                        next = next.saturating_add(1);
                        if let Some(slot) = group_of.get_mut(i - 1) {
                            *slot = Some(id);
                        }
                        id
                    }
                };
                if let Some(slot) = group_of.get_mut(i) {
                    *slot = Some(g);
                }
            }
        }
        return group_of;
    }

    // Visual similarity clustering independent of capture timestamp.
    let mut dsu = Dsu::new(n);
    if n <= FULL_PAIRWISE_LIMIT {
        for i in 0..n {
            let Some(a) = rows.get(i) else { continue };
            for j in (i + 1)..n {
                let Some(b) = rows.get(j) else { continue };
                if lcc_pipeline::cull::similarity(&a.sig, &b.sig) >= same {
                    dsu.union(i, j);
                }
            }
        }
    } else {
        // Projection sort on deterministic alternating weights so near-identical signatures stay adjacent.
        let mut order: Vec<(usize, f32)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let key = r.sig.iter().enumerate().map(|(k, &v)| if k.is_multiple_of(2) { v } else { -v * 0.5 }).sum::<f32>();
                (i, key)
            })
            .collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
        for pos in 0..order.len() {
            let Some(&(i, _)) = order.get(pos) else { continue };
            let Some(a) = rows.get(i) else { continue };
            for other in (pos + 1)..(pos + 1 + WINDOW_RADIUS).min(order.len()) {
                let Some(&(j, _)) = order.get(other) else { continue };
                let Some(b) = rows.get(j) else { continue };
                if lcc_pipeline::cull::similarity(&a.sig, &b.sig) >= same {
                    dsu.union(i, j);
                }
            }
        }
    }

    let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        members.entry(dsu.find(i)).or_default().push(i);
    }
    let mut roots: Vec<usize> = members.iter().filter(|(_, v)| v.len() >= 2).map(|(k, _)| *k).collect();
    roots.sort_unstable();
    for (idx, root) in roots.into_iter().enumerate() {
        let gid = (idx as u32).saturating_add(1);
        if let Some(list) = members.get(&root) {
            for &i in list {
                if let Some(slot) = group_of.get_mut(i) {
                    *slot = Some(gid);
                }
            }
        }
    }
    group_of
}

/// Pick the best photo index per burst group (highest badge rank, overall score, then subject focus).
fn best_per_group(rows: &[MeasuredPhoto], group_of: &[Option<u32>]) -> HashMap<u32, usize> {
    let mut best: HashMap<u32, (usize, (u8, i32, i32))> = HashMap::new();
    for (i, g) in group_of.iter().enumerate() {
        let Some(g) = *g else { continue };
        let Some(row) = rows.get(i) else { continue };
        let (br, sr) = row.report.burst_rank();
        let fr = (row.report.subject_focus * 100.0).round() as i32;
        let rank = (br, sr, fr);
        match best.get_mut(&g) {
            Some(entry) if rank > entry.1 => *entry = (i, rank),
            None => {
                best.insert(g, (i, rank));
            }
            _ => {}
        }
    }
    best.into_iter().map(|(g, (i, _))| (g, i)).collect()
}

/// Build catalog stack ops for a list of `(top_photo, rank, all_members)` burst groups, merging any
/// two groups that touch the same existing catalog stack so the resulting `Op::Batch` never conflicts.
fn build_stack_ops(s: &mut Session, raw_groups: &[(PhotoId, (u8, i32), Vec<PhotoId>)], collapsed: bool) -> (Vec<Op>, usize, usize) {
    if raw_groups.is_empty() {
        return (Vec::new(), 0, 0);
    }
    let mut dsu = Dsu::new(raw_groups.len());
    let mut by_stack: HashMap<StackId, usize> = HashMap::new();
    let mut by_photo: HashMap<PhotoId, usize> = HashMap::new();
    for (gi, (_, _, members)) in raw_groups.iter().enumerate() {
        for &pid in members {
            if let Some(&prev) = by_photo.get(&pid) {
                dsu.union(prev, gi);
            } else {
                by_photo.insert(pid, gi);
            }
            if let Some(st) = s.catalog.stack_of(pid) {
                if let Some(&prev) = by_stack.get(&st.id) {
                    dsu.union(prev, gi);
                } else {
                    by_stack.insert(st.id, gi);
                }
            }
        }
    }
    let mut merged: HashMap<usize, Vec<usize>> = HashMap::new();
    for gi in 0..raw_groups.len() {
        merged.entry(dsu.find(gi)).or_default().push(gi);
    }
    let mut roots: Vec<usize> = merged.keys().copied().collect();
    roots.sort_unstable();

    let mut ops = Vec::new();
    let mut stack_count = 0usize;
    let mut photo_count = 0usize;
    for root in roots {
        let Some(indices) = merged.get(&root) else { continue };
        let mut all_members = Vec::new();
        let mut seen = HashSet::new();
        let mut best_top: Option<(PhotoId, (u8, i32))> = None;
        for &gi in indices {
            let Some((top, rank, members)) = raw_groups.get(gi) else { continue };
            if best_top.is_none_or(|(_, r)| *rank > r) {
                best_top = Some((*top, *rank));
            }
            for &pid in members {
                if seen.insert(pid) {
                    all_members.push(pid);
                }
            }
        }
        let Some((top, _)) = best_top else { continue };
        if all_members.len() < 2 {
            continue;
        }
        if let Some(op) = s.catalog.group_ops(top, &all_members, collapsed) {
            ops.push(op);
            stack_count += 1;
            photo_count += all_members.len();
        }
    }
    (ops, stack_count, photo_count)
}

fn count_badges(reports: impl Iterator<Item = Option<CullBadge>>) -> Value {
    let (mut select, mut review, mut reject, mut cleared) = (0usize, 0usize, 0usize, 0usize);
    for b in reports {
        match b {
            Some(CullBadge::Select) => select += 1,
            Some(CullBadge::Review) => review += 1,
            Some(CullBadge::Reject) => reject += 1,
            None => cleared += 1,
        }
    }
    json!({"select": select, "review": review, "reject": reject, "cleared": cleared})
}

fn report_json(id: PhotoId, r: &CullReport) -> Value {
    let faces: Vec<Value> = r
        .faces
        .iter()
        .map(|f| {
            json!({
                "rect": f.rect,
                "person": f.person,
                "mainSubject": f.main_subject,
                "faceSharpness": round1(f.face_sharpness),
                "eyeSharpness": f.eye_sharpness.map(round1),
                "eyes": f.eyes.as_str(),
                "eyeOpenness": f.eye_openness.map(round3),
                "sunglasses": f.sunglasses,
                "fromEyeModel": f.from_eye_model,
            })
        })
        .collect();
    json!({
        "id": id.0,
        "measured": r.is_measured(),
        "badge": r.badge_key(),
        "autoBadge": r.auto_badge.as_str(),
        "manual": r.manual.map(CullOverride::as_str),
        "subjectFocus": round1(r.subject_focus),
        "frameFocus": round1(r.frame_focus),
        "faceAware": r.face_aware,
        "eyeFocus": r.eye_focus.map(round1),
        "eyes": r.eyes.as_str(),
        "misfire": round1(r.misfire),
        "underexposed": round1(r.underexposed),
        "overexposed": round1(r.overexposed),
        "document": round1(r.document),
        "clipped": round3(r.clipped),
        "aesthetic": round1(r.aesthetic),
        "overall": round1(r.overall),
        "burstGroup": r.burst_group,
        "burstBest": r.burst_best,
        "reasons": r.reasons.keys(),
        "faces": faces,
        "thresholds": r.thresholds,
    })
}

fn parse_flag_opt(p: &Value, key: &str, cmd_name: &str) -> Result<Option<Flag>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("pick") => Ok(Some(Flag::Pick)),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("reject") => Ok(Some(Flag::Reject)),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("none") => Ok(Some(Flag::None)),
        Some(other) => Err(bad(cmd_name, format!("`{key}` must be pick, reject or none, not {other}"))),
    }
}

fn parse_label_opt(p: &Value, key: &str, cmd_name: &str) -> Result<Option<Option<ColorLabel>>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(Value::String(s)) => ColorLabel::parse(s)
            .map(|c| Some(Some(c)))
            .ok_or_else(|| bad(cmd_name, format!("`{key}` must be red, yellow, green, blue, purple or none, not {s:?}"))),
        Some(other) => Err(bad(cmd_name, format!("`{key}` must be a color label name, not {other}"))),
    }
}

fn parse_stars_opt(p: &Value, key: &str, cmd_name: &str) -> Result<Option<u8>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if n <= 5 => Ok(Some(n as u8)),
            _ => Err(bad(cmd_name, format!("`{key}` must be an integer from 0 to 5"))),
        },
    }
}

fn parse_regular_album_opt(s: &Session, p: &Value, key: &str, cmd_name: &str) -> Result<Option<AlbumId>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| bad(cmd_name, format!("`{key}` must be a collection id")))?;
            let aid = AlbumId(raw);
            let al = s.catalog.album(aid).ok_or_else(|| bad(cmd_name, format!("no such collection for `{key}`: {raw}")))?;
            if al.folder || al.is_smart() {
                return Err(bad(cmd_name, format!("`{key}` must name a regular collection (not a set or smart collection)")));
            }
            Ok(Some(aid))
        }
    }
}

fn apply_batch_ops(
    s: &Session,
    ids: &[PhotoId],
    reports: Option<&HashMap<PhotoId, CullReport>>,
    p: &Value,
    cmd_name: &str,
) -> Result<(Vec<Op>, Value)> {
    let overwrite = p.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
    let apply_flags = p.get("applyFlags").and_then(Value::as_bool).unwrap_or(false);
    let select_flag = parse_flag_opt(p, "selectFlag", cmd_name)?.or(if apply_flags { Some(Flag::Pick) } else { None });
    let review_flag = parse_flag_opt(p, "reviewFlag", cmd_name)?;
    let reject_flag = parse_flag_opt(p, "rejectFlag", cmd_name)?.or(if apply_flags { Some(Flag::Reject) } else { None });

    let apply_ratings = p.get("applyRatings").and_then(Value::as_bool).unwrap_or(false);
    let use_suggested = p.get("useSuggestedStars").and_then(Value::as_bool).unwrap_or(false);
    let select_stars = parse_stars_opt(p, "selectStars", cmd_name)?;
    let review_stars = parse_stars_opt(p, "reviewStars", cmd_name)?;
    let reject_stars = parse_stars_opt(p, "rejectStars", cmd_name)?;

    let select_label = parse_label_opt(p, "selectLabel", cmd_name)?;
    let review_label = parse_label_opt(p, "reviewLabel", cmd_name)?;
    let reject_label = parse_label_opt(p, "rejectLabel", cmd_name)?;

    let select_col = parse_regular_album_opt(s, p, "selectCollection", cmd_name)?;
    let review_col = parse_regular_album_opt(s, p, "reviewCollection", cmd_name)?;
    let reject_col = parse_regular_album_opt(s, p, "rejectCollection", cmd_name)?;
    let doc_col = parse_regular_album_opt(s, p, "documentCollection", cmd_name)?;
    let move_from = parse_regular_album_opt(s, p, "moveFromCollection", cmd_name)?;

    let mut ops = Vec::new();
    let mut album_adds: HashMap<AlbumId, Vec<PhotoId>> = HashMap::new();
    let mut moved_ids: HashSet<PhotoId> = HashSet::new();
    let (mut flagged, mut rated, mut labeled) = (0usize, 0usize, 0usize);
    let (mut skipped_unscanned, mut skipped_non_library) = (0usize, 0usize);

    for &id in ids {
        let Some(photo) = s.catalog.photo(id) else { continue };
        let report = reports.and_then(|m| m.get(&id)).or(photo.cull_report.as_deref());
        let Some(r) = report else {
            skipped_unscanned += 1;
            continue;
        };
        let badge = r.effective_badge();

        // Pick Flags
        let want_flag = match badge {
            Some(CullBadge::Select) => select_flag,
            Some(CullBadge::Review) => review_flag,
            Some(CullBadge::Reject) => reject_flag,
            None => None,
        };
        if let Some(f) = want_flag
            && (overwrite || photo.flag == Flag::None)
            && photo.flag != f
        {
            ops.push(Op::SetFlag { id, flag: f });
            flagged += 1;
        }

        // Star Ratings
        let want_stars = match badge {
            Some(CullBadge::Select) => select_stars.or(if apply_ratings && !use_suggested { Some(5) } else { None }),
            Some(CullBadge::Review) => review_stars.or(if apply_ratings && !use_suggested { Some(3) } else { None }),
            Some(CullBadge::Reject) => reject_stars.or(if apply_ratings && !use_suggested { Some(1) } else { None }),
            None => None,
        }
        .or_else(|| {
            // the stars the run suggested (spread by rank, issue #1769), else the report's own score's
            let run = photo.analysis.and_then(|a| a.suggested);
            if apply_ratings && use_suggested {
                run.or_else(|| lcc_pipeline::cull::suggested_stars((r.overall / 100.0).clamp(0.0, 1.0)))
            } else {
                None
            }
        });
        if let Some(stars) = want_stars
            && (overwrite || photo.rating == 0)
            && photo.rating != stars
        {
            ops.push(Op::SetRating { id, rating: stars });
            rated += 1;
        }

        // Color Labels
        let want_label = match badge {
            Some(CullBadge::Select) => select_label,
            Some(CullBadge::Review) => review_label,
            Some(CullBadge::Reject) => reject_label,
            None => None,
        };
        if let Some(lbl) = want_label
            && (overwrite || photo.label.is_none())
            && photo.label != lbl
        {
            ops.push(Op::SetLabel { id, label: lbl });
            labeled += 1;
        }

        // Collection adds / moves (documents can also route to their own collection)
        let mut targets: Vec<AlbumId> = Vec::new();
        if let Some(dest) = match badge {
            Some(CullBadge::Select) => select_col,
            Some(CullBadge::Review) => review_col,
            Some(CullBadge::Reject) => reject_col,
            None => None,
        } {
            targets.push(dest);
        }
        if r.reasons.document
            && let Some(dest) = doc_col
            && !targets.contains(&dest)
        {
            targets.push(dest);
        }
        if !targets.is_empty() {
            if !photo.in_library() {
                skipped_non_library += 1;
            } else {
                for dest in targets {
                    album_adds.entry(dest).or_default().push(id);
                    if move_from.is_some_and(|src_id| src_id != dest) {
                        moved_ids.insert(id);
                    }
                }
            }
        }
    }

    let mut added_to_collections = 0usize;
    let mut album_keys: Vec<AlbumId> = album_adds.keys().copied().collect();
    album_keys.sort_by_key(|a| a.0);
    for aid in album_keys {
        let Some(to_add) = album_adds.get(&aid) else { continue };
        let Some(al) = s.catalog.album(aid) else { continue };
        let mut members = al.photos.clone();
        let before = members.len();
        for &pid in to_add {
            if !members.contains(&pid) {
                members.push(pid);
            }
        }
        if members.len() != before {
            added_to_collections += members.len() - before;
            ops.push(Op::SetAlbumPhotos { id: aid, photos: members });
        }
    }

    let mut removed_from_collection = 0usize;
    if let Some(src_id) = move_from
        && !moved_ids.is_empty()
        && let Some(al) = s.catalog.album(src_id)
    {
        let mut members = al.photos.clone();
        let before = members.len();
        members.retain(|pid| !moved_ids.contains(pid));
        if members.len() != before {
            removed_from_collection = before - members.len();
            ops.push(Op::SetAlbumPhotos { id: src_id, photos: members });
        }
    }

    let summary = json!({
        "flagged": flagged,
        "rated": rated,
        "labeled": labeled,
        "addedToCollections": added_to_collections,
        "removedFromCollection": removed_from_collection,
        "skippedUnscanned": skipped_unscanned,
        "skippedNonLibrary": skipped_non_library,
    });
    Ok((ops, summary))
}

/// An in-flight worker batch channel together with how many of its items have arrived so far.
struct Inflight<T> {
    rx: Receiver<T>,
    done: usize,
    total: usize,
}

/// Parsed options carried across a background `photo.analyze` run.
struct CullAnalyzeOptions {
    reject_below: Option<f32>,
    pick_best: bool,
    apply_ratings: bool,
    apply_flags: bool,
    reset_overrides: bool,
    ignore_timestamp: bool,
    stack_bursts: bool,
    collapsed: bool,
    gap: f64,
    same: f32,
    thresholds: CullThresholds,
    extra_apply_params: Option<Value>,
}

struct AnalyzeFrame {
    photo: Photo,
    stamp: String,
    captured: Option<i64>,
    source: crate::media::SourceRef,
    prev_manual: Option<CullOverride>,
}

struct MeasuredWorkerPhoto {
    row: MeasuredPhoto,
    eyes_unmeasured: bool,
    detect_failed: Option<String>,
}

struct AnalyzeOutcome {
    id: PhotoId,
    stamp: String,
    result: std::result::Result<MeasuredWorkerPhoto, String>,
}

/// A background Assisted Culling scan (`photo.analyze` / `photo.analyzePump`): photos still to
/// decode, the batch measuring now, cached/finished rows awaiting the single undo commit on finish,
/// and the activity stack row ([`TaskGuard`]).
pub struct CullAnalyzeRun {
    queue: VecDeque<PhotoId>,
    options: CullAnalyzeOptions,
    eye_dir: Option<PathBuf>,
    detector: Option<Arc<super::face_detect::Finder>>,
    eyes_gap: Option<EyesGapRun>,
    eyes_unmeasured: usize,
    cancel: Arc<AtomicBool>,
    inflight: Option<Inflight<AnalyzeOutcome>>,
    rows: Vec<MeasuredPhoto>,
    failed: Vec<Value>,
    cached: usize,
    measured: usize,
    failed_worker: usize,
    cancelled: bool,
    total: u64,
    task: TaskGuard,
    /// Background runs (rank 3, `crate::sched`) wait when exports/imports/screen need the machine;
    /// `wait: true` runs are not paced.
    paced: bool,
}

impl CullAnalyzeRun {
    fn done_count(&self) -> u64 {
        (self.measured + self.failed_worker) as u64
    }

    fn progress(&self) -> Value {
        let inflight = self.inflight.as_ref().map_or(0, |b| b.total.saturating_sub(b.done) as u64);
        json!({
            "active": true,
            "done": false,
            "photos": self.total,
            "cached": self.cached,
            "measured": self.measured,
            "remaining": self.queue.len() as u64 + inflight,
            "cancelled": self.cancel.load(Ordering::Relaxed),
        })
    }
}

fn has_extra_apply_params(p: &Value) -> bool {
    [
        "selectLabel",
        "reviewLabel",
        "rejectLabel",
        "selectCollection",
        "reviewCollection",
        "rejectCollection",
        "documentCollection",
        "selectFlag",
        "reviewFlag",
        "rejectFlag",
        "selectStars",
        "reviewStars",
        "rejectStars",
    ]
    .iter()
    .any(|k| p.get(*k).is_some_and(|v| !v.is_null() && v.as_str() != Some("")))
}

fn spawn_analyze_batch(
    frames: Vec<AnalyzeFrame>,
    rendered: Arc<PreviewCache>,
    eye_dir: Option<PathBuf>,
    detector: Option<Arc<super::face_detect::Finder>>,
    thresholds: CullThresholds,
    handle: TaskHandle,
) -> std::result::Result<Inflight<AnalyzeOutcome>, (Vec<PhotoId>, String)> {
    let total = frames.len();
    let ids: Vec<PhotoId> = frames.iter().map(|f| f.photo.id).collect();
    let (tx, rx) = channel();
    let worker_handle = handle.clone();
    let spawned = std::thread::Builder::new().name("cull-analyze".into()).spawn(move || {
        use rayon::prelude::*;
        frames.into_par_iter().for_each_with(tx, |tx, frame| {
            let id = frame.photo.id;
            let stamp = frame.stamp;
            let result = match frame.source.load() {
                Ok(src) => {
                    let er = cached_eye_report(&rendered, eye_dir.as_deref(), &frame.photo);
                    let has_cached_eyes = er.as_ref().is_some_and(|r| !r.eyes.is_empty());
                    let eyes_unmeasured = !has_cached_eyes && detector.is_none();
                    let (report, sig, legacy_eyes, detect_failed) =
                        measure_photo(&src, &frame.photo, stamp.clone(), er.as_ref(), detector.as_deref(), frame.prev_manual, thresholds);
                    worker_handle.item_done();
                    Ok(MeasuredWorkerPhoto {
                        row: MeasuredPhoto { id, captured: frame.captured, sig, report, legacy_eyes, cached: false },
                        eyes_unmeasured,
                        detect_failed,
                    })
                }
                Err(e) => {
                    worker_handle.item_failed(&e);
                    Err(e)
                }
            };
            let _ = tx.send(AnalyzeOutcome { id, stamp, result });
        });
    });
    match spawned {
        Ok(_) => Ok(Inflight { rx, done: 0, total }),
        Err(e) => {
            let msg = format!("worker thread unavailable: {e}");
            for _ in 0..total {
                handle.item_failed(&msg);
            }
            Err((ids, msg))
        }
    }
}

impl Session {
    /// One step of a background Assisted Culling scan (`photo.analyzePump`): drains finished worker
    /// items and launches the next batch, or — once done or cancelled — commits all finished scores
    /// in one undo step and returns the summary (`{active: false, done: true, …}`).
    pub fn cull_analyze_advance(&mut self) -> Value {
        let Some(mut run) = self.cull_analyze.take() else {
            return json!({"active": false, "done": false});
        };
        loop {
            let mut batch = run.inflight.take();
            let mut finished = false;
            if let Some(b) = batch.as_mut() {
                let mut disconnected = false;
                loop {
                    match b.rx.try_recv() {
                        Ok(outcome) => {
                            match outcome.result {
                                Ok(m) => {
                                    self.signatures.insert(outcome.stamp, m.row.sig);
                                    if m.eyes_unmeasured {
                                        run.eyes_unmeasured += 1;
                                    }
                                    if let Some(msg) = m.detect_failed {
                                        let _ = note_eyes(Some(Err(msg)), &mut run.eyes_gap);
                                    }
                                    run.rows.push(m.row);
                                    run.measured += 1;
                                }
                                Err(e) => {
                                    run.failed.push(json!([outcome.id.0, e]));
                                    run.failed_worker += 1;
                                }
                            }
                            b.done += 1;
                        }
                        Err(TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                    }
                }
                finished = b.done >= b.total || disconnected;
            }
            if let Some(b) = batch.take()
                && !finished
            {
                run.inflight = Some(b);
                run.task.progress(run.done_count(), run.total);
                let progress = run.progress();
                self.cull_analyze = Some(run);
                return progress;
            }
            if run.cancel.load(Ordering::Relaxed) {
                run.cancelled = true;
            }
            if run.cancelled || run.queue.is_empty() {
                return match self.finish_cull_analyze(run) {
                    Ok(summary) => summary,
                    Err(e) => json!({"active": false, "done": true, "error": e.to_string()}),
                };
            }
            if run.paced
                && let Some(why) = self.spare_held()
            {
                run.task.progress(run.done_count(), run.total);
                let mut progress = run.progress();
                progress["heldBy"] = json!(why);
                self.cull_analyze = Some(run);
                return progress;
            }
            let next: Vec<PhotoId> = run.queue.drain(..LANES.min(run.queue.len())).collect();
            let mut frames = Vec::with_capacity(next.len());
            for id in next {
                let Some(photo) = self.catalog.photo(id) else {
                    run.failed.push(json!([id.0, "no such photo"]));
                    run.failed_worker += 1;
                    run.task.item_failed("no such photo");
                    continue;
                };
                let photo = Photo::clone(photo);
                let stamp = crate::media::content_key(&photo);
                let captured = photo.captured.as_deref().and_then(secs);
                let prev_manual = if run.options.reset_overrides { None } else { photo.cull_report.as_deref().and_then(|r| r.manual) };
                let source = self.media.source_ref(&photo, crate::media::SourceLevel::Thumb);
                frames.push(AnalyzeFrame { photo, stamp, captured, source, prev_manual });
            }
            if frames.is_empty() {
                continue;
            }
            match spawn_analyze_batch(
                frames,
                Arc::clone(&self.media.rendered),
                run.eye_dir.clone(),
                run.detector.clone(),
                run.options.thresholds,
                run.task.handle(),
            ) {
                Ok(inflight) => {
                    run.inflight = Some(inflight);
                    run.task.progress(run.done_count(), run.total);
                    let progress = run.progress();
                    self.cull_analyze = Some(run);
                    return progress;
                }
                Err((lost, msg)) => {
                    for id in lost {
                        run.failed.push(json!([id.0, msg]));
                        run.failed_worker += 1;
                    }
                }
            }
        }
    }

    fn finish_cull_analyze(&mut self, run: CullAnalyzeRun) -> Result<Value> {
        let CullAnalyzeRun { options, mut eyes_gap, eyes_unmeasured, rows, failed, cached, measured, cancelled, task, .. } = run;
        if let Some(gap) = eyes_gap.as_mut().filter(|g| g.reason != EyesGap::DetectFailed) {
            gap.photos = eyes_unmeasured;
        }
        if eyes_gap.as_ref().is_some_and(|g| g.photos == 0) {
            eyes_gap = None;
        }
        let summary = self.finish_cull_analyze_rows(&options, rows, failed, cached, measured, eyes_gap, cancelled);
        drop(task);
        summary
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_cull_analyze_rows(
        &mut self,
        options: &CullAnalyzeOptions,
        mut rows: Vec<MeasuredPhoto>,
        failed: Vec<Value>,
        cached_count: usize,
        measured_count: usize,
        eyes_gap: Option<EyesGapRun>,
        cancelled: bool,
    ) -> Result<Value> {
        const C: &str = "photo.analyze";
        rows.sort_by_key(|r| (r.captured.unwrap_or(i64::MAX), r.id));
        let group_of = assign_burst_groups(&rows, options.gap, options.same, options.ignore_timestamp);
        let best = best_per_group(&rows, &group_of);

        let mut ops = Vec::new();
        let (mut rejected, mut picked) = (0usize, 0usize);
        let (mut rated, mut flagged) = (0usize, 0usize);
        let mut out = Vec::with_capacity(rows.len());
        let mut report_map: HashMap<PhotoId, CullReport> = HashMap::with_capacity(rows.len());
        let mut burst_members: HashMap<u32, Vec<PhotoId>> = HashMap::new();
        // every photo's cull score first, so the run's suggested stars can be spread by rank (issue #1769)
        let scores: Vec<Option<f32>> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let g = group_of.get(i).copied().flatten();
                let is_best = g.is_some_and(|gid| best.get(&gid).is_some_and(|&bi| bi == i));
                lcc_pipeline::cull::cull_score(
                    row.report.subject_focus,
                    row.report.clipped,
                    is_best,
                    g.is_some(),
                    row.legacy_eyes,
                    row.report.aesthetic,
                )
            })
            .collect();
        let spread = lcc_pipeline::cull::spread_stars(&scores);

        for (i, row) in rows.iter_mut().enumerate() {
            let g = group_of.get(i).copied().flatten();
            let is_best = g.is_some_and(|gid| best.get(&gid).is_some_and(|&bi| bi == i));
            row.report.burst_group = g;
            row.report.burst_best = is_best;
            row.report.overall = compute_overall(&row.report);
            row.report.evaluate(options.thresholds);
            if let Some(gid) = g {
                burst_members.entry(gid).or_default().push(row.id);
            }

            let sharp = row.report.subject_focus;
            let clip = row.report.clipped;
            let aesthetic = row.report.aesthetic;
            let score = scores.get(i).copied().flatten();
            let stars = spread.get(i).copied().flatten();
            let suggest = score.map_or(0, |v| lcc_pipeline::cull::spread_flag(v, stars));

            let photo = self.catalog.photo(row.id);
            let next_analysis = Analysis {
                sharpness: sharp,
                clipped: clip,
                group: g,
                best: is_best,
                eyes_open: row.legacy_eyes,
                aesthetic: Some(aesthetic),
                cull_score: score,
                suggested: stars,
                // preserve any Image Quality Scanner verdict/score and AI aesthetic score on the photo
                quality: photo.and_then(|ph| ph.analysis).and_then(|a| a.quality),
                ai_aesthetic: photo.and_then(|ph| ph.analysis).and_then(|a| a.ai_aesthetic),
            };
            if photo.and_then(|ph| ph.analysis) != Some(next_analysis) {
                ops.push(Op::SetAnalysis { id: row.id, analysis: Some(next_analysis) });
            }
            if photo.and_then(|ph| ph.cull_report.as_deref()) != Some(&row.report) {
                ops.push(Op::SetCullReport { id: row.id, report: Some(Box::new(row.report.clone())) });
            }

            let flag = photo.map(|ph| ph.flag).unwrap_or_default();
            if options.reject_below.is_some_and(|t| sharp < t) && flag != Flag::Reject {
                ops.push(Op::SetFlag { id: row.id, flag: Flag::Reject });
                rejected += 1;
            } else if options.pick_best && is_best && flag == Flag::None {
                ops.push(Op::SetFlag { id: row.id, flag: Flag::Pick });
                picked += 1;
            }
            if let Some(stars) = stars
                && options.apply_ratings
                && photo.is_some_and(|ph| ph.rating == 0)
            {
                ops.push(Op::SetRating { id: row.id, rating: stars });
                rated += 1;
            }
            if options.apply_flags && flag == Flag::None && suggest != 0 {
                ops.push(Op::SetFlag { id: row.id, flag: if suggest == 2 { Flag::Reject } else { Flag::Pick } });
                flagged += 1;
            }

            report_map.insert(row.id, row.report.clone());
            let mut entry = report_json(row.id, &row.report);
            if let Some(obj) = entry.as_object_mut() {
                // Legacy fields preserved for full compatibility with existing callers/tests.
                obj.insert("sharpness".into(), json!(round1(sharp)));
                obj.insert("group".into(), json!(g));
                obj.insert("best".into(), json!(is_best));
                obj.insert("eyesOpen".into(), json!(row.legacy_eyes));
                obj.insert("cullScore".into(), json!(score.map(round3)));
                obj.insert("suggestedStars".into(), json!(stars));
                obj.insert(
                    "suggestedFlag".into(),
                    json!(match suggest {
                        1 => "pick",
                        2 => "reject",
                        _ => "",
                    }),
                );
                obj.insert("cached".into(), json!(row.cached));
            }
            out.push(entry);
        }

        // Optional label/collection routing in the same undo step when requested on `photo.analyze`.
        let extra_summary = if let Some(stripped) = options.extra_apply_params.as_ref() {
            let target_ids: Vec<PhotoId> = rows.iter().map(|r| r.id).collect();
            let (extra_ops, sum) = apply_batch_ops(self, &target_ids, Some(&report_map), stripped, C)?;
            ops.extend(extra_ops);
            Some(sum)
        } else {
            None
        };

        // Optional catalog stacking of detected bursts with the highest-ranked candidate on top.
        let (mut stacks_created, mut stacked_photos) = (0usize, 0usize);
        if options.stack_bursts && !best.is_empty() {
            let mut gids: Vec<u32> = best.keys().copied().collect();
            gids.sort_unstable();
            let mut raw_groups = Vec::with_capacity(gids.len());
            for gid in gids {
                if let (Some(&bi), Some(members)) = (best.get(&gid), burst_members.get(&gid))
                    && let Some(top_row) = rows.get(bi)
                {
                    raw_groups.push((top_row.id, top_row.report.burst_rank(), members.clone()));
                }
            }
            let (stack_ops, sc, sp) = build_stack_ops(self, &raw_groups, options.collapsed);
            ops.extend(stack_ops);
            stacks_created = sc;
            stacked_photos = sp;
        }

        let counts = count_badges(rows.iter().map(|r| r.report.effective_badge()));
        if !ops.is_empty() {
            self.commit("Assisted Culling", Op::Batch { ops })?;
        }
        let eyes_unavailable = eyes_gap.map(|g| json!({"reason": g.reason.as_str(), "message": g.message, "photos": g.photos}));
        let mut resp = json!({
            "active": false,
            "done": true,
            "cancelled": cancelled,
            "photos": out,
            "groups": best.len(),
            "rejected": rejected,
            "picked": picked,
            "rated": rated,
            "flagged": flagged,
            "cached": cached_count,
            "measured": measured_count,
            "stacks": stacks_created,
            "stacked": stacked_photos,
            "counts": counts,
            "failed": failed,
            "eyesUnavailable": eyes_unavailable,
        });
        if let (Some(obj), Some(extra)) = (resp.as_object_mut(), extra_summary) {
            let extra_flagged = extra.get("flagged").and_then(Value::as_u64).unwrap_or(0) as usize;
            let extra_rated = extra.get("rated").and_then(Value::as_u64).unwrap_or(0) as usize;
            obj.insert("flagged".into(), json!(flagged + extra_flagged));
            obj.insert("rated".into(), json!(rated + extra_rated));
            obj.insert("labeled".into(), extra["labeled"].clone());
            obj.insert("addedToCollections".into(), extra["addedToCollections"].clone());
            obj.insert("removedFromCollection".into(), extra["removedFromCollection"].clone());
        }
        Ok(resp)
    }

    /// [`Session::finish_scans_before_exit`] for `photo.analyze` and `cull.stackBursts`.
    pub(crate) fn finish_culling_before_exit(&mut self, to_the_end: bool) -> [Option<Value>; 2] {
        // (no limit: a cancelled run ends with the batch measuring now, and Ctrl+C still stops the process)
        let analyze = match self.cull_analyze.as_mut() {
            Some(run) => {
                if to_the_end {
                    log::warn!("Assisted Culling: finishing the scan still running before exiting");
                    run.paced = false;
                } else {
                    run.cancel.store(true, Ordering::Relaxed);
                }
                Some(self.wait_for_cull_analyze(Duration::MAX))
            }
            None => None,
        };
        let stacks = match self.cull_stack.as_mut() {
            Some(run) => {
                if to_the_end {
                    log::warn!("Stack Similar Bursts: finishing the run still going before exiting");
                    run.paced = false;
                } else {
                    run.cancel.store(true, Ordering::Relaxed);
                }
                Some(self.wait_for_cull_stack(Duration::MAX))
            }
            None => None,
        };
        [analyze, stacks]
    }

    fn wait_for_cull_analyze(&mut self, limit: Duration) -> Value {
        let began = Instant::now();
        let mut last: Option<(Value, Value)> = None;
        loop {
            let step = self.cull_analyze_advance();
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
                std::thread::sleep(Duration::from_millis(2));
            }
            last = Some(now);
        }
    }
}

fn analyze(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.analyze";
    if p.get("cancel").and_then(Value::as_bool).unwrap_or(false) {
        let cancelled = s.cull_analyze.as_ref().is_some_and(|run| {
            run.cancel.store(true, Ordering::Relaxed);
            true
        });
        return Ok(json!({"cancelled": cancelled}));
    }
    if p.get("status").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(match &s.cull_analyze {
            Some(run) => run.progress(),
            None => json!({"active": false, "done": false}),
        });
    }
    let ids = resolve_targets(s, p, C)?;
    let (gap, same) = burst_params(p, C)?;
    let thresholds = parse_thresholds(p, C, CullThresholds::default())?;
    let rescan = p.get("rescan").and_then(Value::as_bool).unwrap_or(false);
    let reset_overrides = p.get("resetOverrides").and_then(Value::as_bool).unwrap_or(false);
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let extra_apply_params = if has_extra_apply_params(p) {
        let mut stripped = p.clone();
        if let Some(obj) = stripped.as_object_mut() {
            // Avoid double-applying legacy `applyFlags` / `applyRatings` handled above.
            obj.insert("applyFlags".into(), json!(false));
            obj.insert("applyRatings".into(), json!(false));
        }
        Some(stripped)
    } else {
        None
    };
    let options = CullAnalyzeOptions {
        reject_below: opt_pct(p, "rejectBelow", C)?,
        pick_best: p.get("pickBest").and_then(Value::as_bool).unwrap_or(false),
        apply_ratings: p.get("applyRatings").and_then(Value::as_bool).unwrap_or(false),
        apply_flags: p.get("applyFlags").and_then(Value::as_bool).unwrap_or(false),
        reset_overrides,
        ignore_timestamp: p.get("ignoreTimestamp").and_then(Value::as_bool).unwrap_or(false),
        stack_bursts: p.get("stackBursts").and_then(Value::as_bool).unwrap_or(false),
        collapsed: p.get("collapsed").and_then(Value::as_bool).unwrap_or(true),
        gap,
        same,
        thresholds,
        extra_apply_params,
    };

    if s.cull_analyze.as_ref().is_some_and(|run| !run.cancel.load(Ordering::Relaxed)) {
        return Err(bad(C, "an Assisted Culling scan is in progress already (`{\"cancel\": true}` stops it)"));
    }

    let mut rows: Vec<MeasuredPhoto> = Vec::with_capacity(ids.len());
    let mut queue: VecDeque<PhotoId> = VecDeque::new();
    let mut failed = Vec::new();
    let mut cached_count = 0usize;

    for id in ids {
        let Some(photo) = s.catalog.photo(id) else {
            failed.push(json!([id.0, "no such photo"]));
            continue;
        };
        let stamp = crate::media::content_key(photo);
        let captured = photo.captured.as_deref().and_then(secs);

        // Reuse cached per-photo CullReport when source stamp matches and signature is stored.
        if !rescan
            && let Some(mut rep) = photo.cull_report.as_deref().cloned()
            && rep.version == CULL_REPORT_VERSION
            && rep.content_stamp.as_deref() == Some(stamp.as_str())
            && let Some(sig) = lcc_pipeline::cull::dequantize_signature(&rep.signature_q)
        {
            if reset_overrides {
                rep.manual = None;
            }
            rep.burst_group = None;
            rep.burst_best = false;
            rep.evaluate(thresholds);
            let legacy_eyes = photo.analysis.and_then(|a| a.eyes_open).or_else(|| rep.faces.first().and_then(|f| f.eye_openness));
            s.signatures.entry(stamp).or_insert(sig);
            rows.push(MeasuredPhoto { id, captured, sig, report: rep, legacy_eyes, cached: true });
            cached_count += 1;
            continue;
        }
        queue.push_back(id);
    }

    if queue.is_empty() {
        // Every target is already cached (or missing): finish immediately without an empty activity row.
        return s.finish_cull_analyze_rows(&options, rows, failed, cached_count, 0, None, false);
    }

    use super::face_detect::NoDetector;
    let eye_dir = s.eye_model_dir();
    // A missing or broken face model is reported with the answer, not hidden: culling still runs, without eyes.
    let (detector, eyes_gap) = match super::face_detect::detector(s) {
        Ok(d) => (Some(d), None),
        Err(NoDetector::NotInstalled(message)) => (None, Some(EyesGapRun { reason: EyesGap::ModelNotInstalled, message, photos: 0 })),
        Err(NoDetector::Unusable(message)) => (None, Some(EyesGapRun { reason: EyesGap::ModelUnusable, message, photos: 0 })),
    };

    if s.cull_analyze.as_ref().is_some_and(|run| run.cancel.load(Ordering::Relaxed)) {
        let _ = s.cull_analyze_advance();
        if s.cull_analyze.as_ref().is_some_and(|run| run.cancel.load(Ordering::Relaxed)) {
            s.cull_analyze = None;
        }
    }

    let total = queue.len() as u64;
    let cancel = Arc::new(AtomicBool::new(false));
    let task = s.activity.start_batch("cullAnalyze", "Analyzing photos for culling", Cancel::Flag(cancel.clone()));
    task.progress(0, total);
    s.cull_analyze = Some(CullAnalyzeRun {
        queue,
        options,
        eye_dir,
        detector,
        eyes_gap,
        eyes_unmeasured: 0,
        cancel,
        inflight: None,
        rows,
        failed,
        cached: cached_count,
        measured: 0,
        failed_worker: 0,
        cancelled: false,
        total,
        task,
        paced: !wait,
    });
    if wait {
        return Ok(s.wait_for_cull_analyze(WAIT_LIMIT));
    }
    Ok(json!({"started": true, "active": true, "done": false, "photos": total, "cached": cached_count}))
}

/// Cheap every frame: moves a background Assisted Culling scan along and answers its progress;
/// the frame it ends, writes every score in one undo step and returns its summary once.
pub fn analyze_pump(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(s.cull_analyze_advance())
}

/// Instant zero-decode re-evaluation of cached [`CullReport`] badges under new thresholds.
fn reevaluate(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "cull.reevaluate";
    let ids = resolve_targets(s, p, C)?;
    let reset_overrides = p.get("resetOverrides").and_then(Value::as_bool).unwrap_or(false);
    let mut ops = Vec::new();
    let (mut updated, mut unchanged, mut unscanned) = (0usize, 0usize, 0usize);
    let mut badges: Vec<Option<CullBadge>> = Vec::new();

    for id in ids {
        let Some(photo) = s.catalog.photo(id) else { continue };
        let Some(orig) = photo.cull_report.as_deref() else {
            unscanned += 1;
            continue;
        };
        let mut next = orig.clone();
        if reset_overrides {
            next.manual = None;
        }
        let thresholds = parse_thresholds(p, C, next.thresholds)?;
        if next.is_measured() {
            next.evaluate(thresholds);
        } else {
            next.thresholds = thresholds;
        }
        badges.push(next.effective_badge());
        if &next != orig {
            ops.push(Op::SetCullReport { id, report: Some(Box::new(next)) });
            updated += 1;
        } else {
            unchanged += 1;
        }
    }

    if !ops.is_empty() {
        s.commit("Re-evaluate Assisted Culling", Op::Batch { ops })?;
    }
    Ok(json!({
        "updated": updated,
        "unchanged": unchanged,
        "unscanned": unscanned,
        "counts": count_badges(badges.into_iter()),
    }))
}

/// What `photo.clearAnalysis` removes: everything, only the Image Quality Scanner's result, or only Assisted Culling's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClearWhat {
    All,
    Quality,
    Culling,
}

/// A photo's analysis with `what` taken out (`None` when nothing is left). Clearing culling keeps a quality scan and the
/// sharpness it measured; clearing quality keeps culling's measures, and drops the whole record when it held only the scan.
/// The AI aesthetic score (#488) is neither: it comes from the semantic index, so every clear keeps it.
fn cleared_analysis(a: Option<Analysis>, what: ClearWhat) -> Option<Analysis> {
    let a = a?;
    let ai = Analysis { ai_aesthetic: a.ai_aesthetic, ..Analysis::default() };
    let next = match what {
        ClearWhat::All => ai,
        ClearWhat::Quality => {
            // a record that held only the scan (and the sharpness it measured) goes with it
            let has_cull = a.cull_score.is_some() || a.suggested.is_some() || a.aesthetic.is_some() || a.group.is_some() || a.eyes_open.is_some();
            if has_cull { Analysis { quality: None, ..a } } else { ai }
        }
        ClearWhat::Culling => match a.quality {
            Some(q) => Analysis { sharpness: q.sharpness, quality: Some(q), ..ai },
            None => ai,
        },
    };
    // nothing left but defaults: no record at all
    (next != Analysis::default()).then_some(next)
}

/// Remove stored Image Quality Scanner and/or Assisted Culling results (issue #1769) in one undo step. Flags, ratings,
/// labels and stacks a run wrote stay: they are the photo's own metadata now.
fn clear_analysis(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.clearAnalysis";
    let what = match p.get("what").and_then(Value::as_str).unwrap_or("all") {
        "all" => ClearWhat::All,
        "quality" => ClearWhat::Quality,
        "culling" | "cull" => ClearWhat::Culling,
        other => return Err(bad(C, format!("unknown `what` {other:?}; expected all, quality or culling"))),
    };
    let ids = if p.get("scope").is_some_and(|v| !v.is_null()) || p.get("ids").is_some_and(|v| !v.is_null()) {
        resolve_targets(s, p, C)?
    } else {
        dedup_ids(s.targets(p)?)
    };
    let (mut ops, mut cleared) = (Vec::new(), 0usize);
    for id in &ids {
        let Some(photo) = s.catalog.photo(*id) else { continue };
        let analysis = cleared_analysis(photo.analysis, what);
        let drop_report = what != ClearWhat::Quality && photo.cull_report.is_some();
        let before = ops.len();
        if analysis != photo.analysis {
            ops.push(Op::SetAnalysis { id: *id, analysis });
        }
        if drop_report {
            ops.push(Op::SetCullReport { id: *id, report: None });
        }
        if ops.len() > before {
            cleared += 1;
        }
    }
    if !ops.is_empty() {
        s.commit("Clear Analysis Results", Op::Batch { ops })?;
    }
    Ok(json!({"cleared": cleared, "unchanged": ids.len().saturating_sub(cleared)}))
}

/// Manual Assisted Culling badge override (`select`, `reject`, `clear`, or `auto` to restore).
fn set_badge(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "cull.setBadge";
    let badge_str = p.get("badge").and_then(Value::as_str).ok_or_else(|| bad(C, "missing `badge` (select, reject, clear, or auto)"))?;
    let override_val = if badge_str.eq_ignore_ascii_case("select") {
        Some(CullOverride::Select)
    } else if badge_str.eq_ignore_ascii_case("reject") {
        Some(CullOverride::Reject)
    } else if badge_str.eq_ignore_ascii_case("clear") || badge_str.eq_ignore_ascii_case("cleared") {
        Some(CullOverride::Cleared)
    } else if badge_str.eq_ignore_ascii_case("auto") {
        None
    } else {
        return Err(bad(C, format!("`badge` must be select, reject, clear or auto, not {badge_str:?}")));
    };

    // the photos named; else those of a `scope`, as the other culling commands read it; else the selection
    let given = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
    let ids = if given("scope") && !given("ids") && !given("id") { resolve_targets(s, p, C)? } else { dedup_ids(s.targets(p)?) };
    let mut ops = Vec::new();
    for id in ids {
        let Some(photo) = s.catalog.photo(id) else { continue };
        match (photo.cull_report.as_deref(), override_val) {
            (Some(orig), next_manual) => {
                if !orig.is_measured() && matches!(next_manual, None | Some(CullOverride::Cleared)) {
                    ops.push(Op::SetCullReport { id, report: None });
                } else if orig.manual != next_manual {
                    let mut next = orig.clone();
                    next.manual = next_manual;
                    ops.push(Op::SetCullReport { id, report: Some(Box::new(next)) });
                }
            }
            (None, Some(m @ (CullOverride::Select | CullOverride::Reject))) => {
                ops.push(Op::SetCullReport { id, report: Some(Box::new(CullReport::manual_only(m))) });
            }
            (None, Some(CullOverride::Cleared) | None) => {}
        }
    }
    let changed = ops.len();
    if changed > 0 {
        let label = match override_val {
            Some(CullOverride::Select) => "Mark as Select",
            Some(CullOverride::Reject) => "Mark as Reject",
            Some(CullOverride::Cleared) => "Clear Cull Badge",
            None => "Restore Automatic Cull Badge",
        };
        s.commit(label, Op::Batch { ops })?;
    }
    Ok(json!({"changed": changed, "badge": badge_str.to_ascii_lowercase()}))
}

/// Parsed options carried across a background `cull.stackBursts` run.
struct CullStackOptions {
    gap: f64,
    same: f32,
    ignore_timestamp: bool,
    collapsed: bool,
    pick_best: bool,
}

struct StackFrame {
    id: PhotoId,
    stamp: String,
    source: crate::media::SourceRef,
}

struct StackOutcome {
    id: PhotoId,
    stamp: String,
    result: std::result::Result<[f32; 64], String>,
}

/// A background burst-stacking run (`cull.stackBursts` / `cull.stackBurstsPump`): decodes thumbnails
/// only for photos without a cached signature, caches every signature as it arrives, and creates
/// catalog stacks in one undo step when done.
pub struct CullStackRun {
    queue: VecDeque<PhotoId>,
    options: CullStackOptions,
    cancel: Arc<AtomicBool>,
    inflight: Option<Inflight<StackOutcome>>,
    rows: Vec<MeasuredPhoto>,
    failed: Vec<Value>,
    cached: usize,
    measured: usize,
    failed_worker: usize,
    cancelled: bool,
    total: u64,
    task: TaskGuard,
    paced: bool,
}

impl CullStackRun {
    fn done_count(&self) -> u64 {
        (self.measured + self.failed_worker) as u64
    }

    fn progress(&self) -> Value {
        let inflight = self.inflight.as_ref().map_or(0, |b| b.total.saturating_sub(b.done) as u64);
        json!({
            "active": true,
            "done": false,
            "photos": self.total,
            "cached": self.cached,
            "measured": self.measured,
            "remaining": self.queue.len() as u64 + inflight,
            "cancelled": self.cancel.load(Ordering::Relaxed),
        })
    }
}

fn stack_row_for(photo: &Photo, stamp: String, sig: [f32; 64], cached: bool) -> MeasuredPhoto {
    let captured = photo.captured.as_deref().and_then(secs);
    let fallback_sharp = photo.analysis.map_or(0.0, |a| a.sharpness);
    let report = photo.cull_report.as_deref().cloned().unwrap_or_else(|| CullReport {
        version: 0,
        content_stamp: Some(stamp),
        subject_focus: fallback_sharp,
        frame_focus: fallback_sharp,
        face_aware: false,
        eye_focus: None,
        eyes: EyesState::None,
        misfire: 0.0,
        underexposed: 0.0,
        overexposed: 0.0,
        document: 0.0,
        clipped: 0.0,
        aesthetic: 5.0,
        overall: fallback_sharp,
        burst_group: None,
        burst_best: false,
        signature_q: lcc_pipeline::cull::quantize_signature(&sig),
        faces: Vec::new(),
        auto_badge: CullBadge::Review,
        manual: None,
        reasons: CullReasons::default(),
        thresholds: CullThresholds::default(),
    });
    MeasuredPhoto { id: photo.id, captured, sig, report, legacy_eyes: None, cached }
}

fn spawn_stack_batch(frames: Vec<StackFrame>, handle: TaskHandle) -> std::result::Result<Inflight<StackOutcome>, (Vec<PhotoId>, String)> {
    let total = frames.len();
    let ids: Vec<PhotoId> = frames.iter().map(|f| f.id).collect();
    let (tx, rx) = channel();
    let worker_handle = handle.clone();
    let spawned = std::thread::Builder::new().name("cull-stack-bursts".into()).spawn(move || {
        use rayon::prelude::*;
        frames.into_par_iter().for_each_with(tx, |tx, frame| {
            let result = match frame.source.load() {
                Ok(src) => {
                    let sig = lcc_pipeline::cull::signature(&src);
                    worker_handle.item_done();
                    Ok(sig)
                }
                Err(e) => {
                    worker_handle.item_failed(&e);
                    Err(e)
                }
            };
            let _ = tx.send(StackOutcome { id: frame.id, stamp: frame.stamp, result });
        });
    });
    match spawned {
        Ok(_) => Ok(Inflight { rx, done: 0, total }),
        Err(e) => {
            let msg = format!("worker thread unavailable: {e}");
            for _ in 0..total {
                handle.item_failed(&msg);
            }
            Err((ids, msg))
        }
    }
}

impl Session {
    /// One step of a background burst-stacking run (`cull.stackBurstsPump`): drains finished
    /// signatures into `self.signatures` and launches the next batch, or — once done — builds
    /// catalog stacks in one undo step. Cancelling keeps every decoded signature cached and leaves
    /// existing stacks untouched.
    pub fn cull_stack_advance(&mut self) -> Value {
        let Some(mut run) = self.cull_stack.take() else {
            return json!({"active": false, "done": false});
        };
        loop {
            let mut batch = run.inflight.take();
            let mut finished = false;
            if let Some(b) = batch.as_mut() {
                let mut disconnected = false;
                loop {
                    match b.rx.try_recv() {
                        Ok(outcome) => {
                            match outcome.result {
                                Ok(sig) => {
                                    self.signatures.insert(outcome.stamp.clone(), sig);
                                    if let Some(photo) = self.catalog.photo(outcome.id) {
                                        run.rows.push(stack_row_for(photo, outcome.stamp, sig, false));
                                    }
                                    run.measured += 1;
                                }
                                Err(e) => {
                                    run.failed.push(json!([outcome.id.0, e]));
                                    run.failed_worker += 1;
                                }
                            }
                            b.done += 1;
                        }
                        Err(TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                    }
                }
                finished = b.done >= b.total || disconnected;
            }
            if let Some(b) = batch.take()
                && !finished
            {
                run.inflight = Some(b);
                run.task.progress(run.done_count(), run.total);
                let progress = run.progress();
                self.cull_stack = Some(run);
                return progress;
            }
            if run.cancel.load(Ordering::Relaxed) {
                run.cancelled = true;
            }
            if run.cancelled || run.queue.is_empty() {
                return match self.finish_cull_stack(run) {
                    Ok(summary) => summary,
                    Err(e) => json!({"active": false, "done": true, "error": e.to_string()}),
                };
            }
            if run.paced
                && let Some(why) = self.spare_held()
            {
                run.task.progress(run.done_count(), run.total);
                let mut progress = run.progress();
                progress["heldBy"] = json!(why);
                self.cull_stack = Some(run);
                return progress;
            }
            let next: Vec<PhotoId> = run.queue.drain(..LANES.min(run.queue.len())).collect();
            let mut frames = Vec::with_capacity(next.len());
            for id in next {
                let Some(photo) = self.catalog.photo(id).cloned() else {
                    run.failed_worker += 1;
                    run.task.item_failed("no such photo");
                    continue;
                };
                let stamp = crate::media::content_key(&photo);
                let source = self.media.source_ref(&photo, crate::media::SourceLevel::Thumb);
                frames.push(StackFrame { id, stamp, source });
            }
            if frames.is_empty() {
                continue;
            }
            match spawn_stack_batch(frames, run.task.handle()) {
                Ok(inflight) => {
                    run.inflight = Some(inflight);
                    run.task.progress(run.done_count(), run.total);
                    let progress = run.progress();
                    self.cull_stack = Some(run);
                    return progress;
                }
                Err((lost, msg)) => {
                    for id in lost {
                        run.failed.push(json!([id.0, msg]));
                        run.failed_worker += 1;
                    }
                }
            }
        }
    }

    fn finish_cull_stack(&mut self, run: CullStackRun) -> Result<Value> {
        let CullStackRun { options, rows, failed, cached, measured, cancelled, task, .. } = run;
        if cancelled {
            drop(task);
            return Ok(json!({
                "active": false,
                "done": true,
                "cancelled": true,
                "groups": [],
                "stacks": 0,
                "stacked": 0,
                "picked": 0,
                "cached": cached,
                "measured": measured,
                "failed": failed,
            }));
        }
        let summary = self.finish_cull_stack_rows(&options, rows, failed, cached, measured);
        drop(task);
        summary
    }

    fn finish_cull_stack_rows(
        &mut self,
        options: &CullStackOptions,
        mut rows: Vec<MeasuredPhoto>,
        failed: Vec<Value>,
        cached: usize,
        measured: usize,
    ) -> Result<Value> {
        rows.sort_by_key(|r| (r.captured.unwrap_or(i64::MAX), r.id));
        let group_of = assign_burst_groups(&rows, options.gap, options.same, options.ignore_timestamp);
        let best = best_per_group(&rows, &group_of);

        let mut ops = Vec::new();
        let mut picked = 0usize;
        let mut burst_members: HashMap<u32, Vec<PhotoId>> = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            let g = group_of.get(i).copied().flatten();
            let is_best = g.is_some_and(|gid| best.get(&gid).is_some_and(|&bi| bi == i));
            if let Some(gid) = g {
                burst_members.entry(gid).or_default().push(row.id);
            }
            if let Some(photo) = self.catalog.photo(row.id) {
                if let Some(orig) = photo.cull_report.as_deref()
                    && (orig.burst_group != g || orig.burst_best != is_best)
                {
                    let mut next = orig.clone();
                    next.burst_group = g;
                    next.burst_best = is_best;
                    if next.is_measured() {
                        next.overall = compute_overall(&next);
                        next.evaluate(next.thresholds);
                    }
                    ops.push(Op::SetCullReport { id: row.id, report: Some(Box::new(next)) });
                }
                if let Some(mut a) = photo.analysis
                    && (a.group != g || a.best != is_best)
                {
                    a.group = g;
                    a.best = is_best;
                    ops.push(Op::SetAnalysis { id: row.id, analysis: Some(a) });
                }
                if options.pick_best && is_best && photo.flag == Flag::None {
                    ops.push(Op::SetFlag { id: row.id, flag: Flag::Pick });
                    picked += 1;
                }
            }
        }

        let mut gids: Vec<u32> = best.keys().copied().collect();
        gids.sort_unstable();
        let mut raw_groups = Vec::with_capacity(gids.len());
        let mut group_json = Vec::with_capacity(gids.len());
        for gid in gids {
            if let (Some(&bi), Some(members)) = (best.get(&gid), burst_members.get(&gid))
                && let Some(top_row) = rows.get(bi)
            {
                raw_groups.push((top_row.id, top_row.report.burst_rank(), members.clone()));
                group_json.push(json!({
                    "group": gid,
                    "top": top_row.id.0,
                    "photos": members.iter().map(|id| id.0).collect::<Vec<_>>(),
                }));
            }
        }
        let (stack_ops, stacks, stacked) = build_stack_ops(self, &raw_groups, options.collapsed);
        ops.extend(stack_ops);

        if !ops.is_empty() {
            self.commit("Stack Similar Bursts", Op::Batch { ops })?;
        }
        Ok(json!({
            "active": false,
            "done": true,
            "cancelled": false,
            "groups": group_json,
            "stacks": stacks,
            "stacked": stacked,
            "picked": picked,
            "cached": cached,
            "measured": measured,
            "failed": failed,
        }))
    }

    fn wait_for_cull_stack(&mut self, limit: Duration) -> Value {
        let began = Instant::now();
        let mut last: Option<(Value, Value)> = None;
        loop {
            let step = self.cull_stack_advance();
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
                std::thread::sleep(Duration::from_millis(2));
            }
            last = Some(now);
        }
    }
}

/// Group rapid-fire bursts or visually near-identical frames into real catalog stacks, keeping the
/// highest-ranked candidate on top for side-by-side comparison. Uses cached signatures immediately;
/// photos lacking a cached signature are decoded in the background under an Activity row.
fn stack_bursts(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "cull.stackBursts";
    if p.get("cancel").and_then(Value::as_bool).unwrap_or(false) {
        let cancelled = s.cull_stack.as_ref().is_some_and(|run| {
            run.cancel.store(true, Ordering::Relaxed);
            true
        });
        return Ok(json!({"cancelled": cancelled}));
    }
    if p.get("status").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(match &s.cull_stack {
            Some(run) => run.progress(),
            None => json!({"active": false, "done": false}),
        });
    }
    let ids = resolve_targets(s, p, C)?;
    let (gap, same) = burst_params(p, C)?;
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let options = CullStackOptions {
        gap,
        same,
        ignore_timestamp: p.get("ignoreTimestamp").and_then(Value::as_bool).unwrap_or(false),
        collapsed: p.get("collapsed").and_then(Value::as_bool).unwrap_or(true),
        pick_best: p.get("pickBest").and_then(Value::as_bool).unwrap_or(false),
    };

    if s.cull_stack.as_ref().is_some_and(|run| !run.cancel.load(Ordering::Relaxed)) {
        return Err(bad(C, "a burst-stacking run is in progress already (`{\"cancel\": true}` stops it)"));
    }

    let mut rows: Vec<MeasuredPhoto> = Vec::with_capacity(ids.len());
    let mut queue: VecDeque<PhotoId> = VecDeque::new();
    let mut cached = 0usize;
    for id in ids {
        let Some(photo) = s.catalog.photo(id) else { continue };
        let stamp = crate::media::content_key(photo);
        let sig = photo
            .cull_report
            .as_deref()
            .and_then(|r| lcc_pipeline::cull::dequantize_signature(&r.signature_q))
            .or_else(|| s.signatures.get(&stamp).copied());
        if let Some(sig) = sig {
            rows.push(stack_row_for(photo, stamp, sig, true));
            cached += 1;
        } else {
            queue.push_back(id);
        }
    }

    if queue.is_empty() {
        // All signatures are already cached: group and stack immediately without an empty activity row.
        return s.finish_cull_stack_rows(&options, rows, Vec::new(), cached, 0);
    }

    if s.cull_stack.as_ref().is_some_and(|run| run.cancel.load(Ordering::Relaxed)) {
        let _ = s.cull_stack_advance();
        if s.cull_stack.as_ref().is_some_and(|run| run.cancel.load(Ordering::Relaxed)) {
            s.cull_stack = None;
        }
    }

    let total = queue.len() as u64;
    let cancel = Arc::new(AtomicBool::new(false));
    let task = s.activity.start_batch("cullStackBursts", "Stacking similar bursts", Cancel::Flag(cancel.clone()));
    task.progress(0, total);
    s.cull_stack = Some(CullStackRun {
        queue,
        options,
        cancel,
        inflight: None,
        rows,
        failed: Vec::new(),
        cached,
        measured: 0,
        failed_worker: 0,
        cancelled: false,
        total,
        task,
        paced: !wait,
    });
    if wait {
        return Ok(s.wait_for_cull_stack(WAIT_LIMIT));
    }
    Ok(json!({"started": true, "active": true, "done": false, "photos": total, "cached": cached}))
}

/// Cheap every frame: moves a background burst-stacking run along and answers its progress;
/// the frame it ends, writes catalog stacks in one undo step and returns its summary once.
pub fn stack_bursts_pump(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(s.cull_stack_advance())
}

/// Apply Assisted Culling badges in bulk to Pick Flags, Star Ratings, Color Labels, and/or Collections.
fn apply_cull(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "cull.apply";
    let ids = resolve_targets(s, p, C)?;
    let (ops, summary) = apply_batch_ops(s, &ids, None, p, C)?;
    if !ops.is_empty() {
        s.commit("Apply Assisted Culling", Op::Batch { ops })?;
    }
    Ok(summary)
}

/// Query cached Assisted Culling breakdown for a single photo (`id`) or a scope summary.
fn get_report(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "cull.report";
    if p.get("id").is_some_and(|v| !v.is_null()) || (p.get("ids").is_none_or(Value::is_null) && p.get("scope").is_none_or(Value::is_null)) {
        let id = s.photo_or_active(p, C)?;
        let photo = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?;
        return match photo.cull_report.as_deref() {
            Some(r) => Ok(report_json(id, r)),
            None => Ok(json!({"id": id.0, "scanned": false})),
        };
    }
    let ids = resolve_targets(s, p, C)?;
    let mut photos = Vec::new();
    let mut badges = Vec::new();
    let mut unscanned = 0usize;
    for id in ids {
        match s.catalog.photo(id).and_then(|ph| ph.cull_report.as_deref()) {
            Some(r) => {
                badges.push(r.effective_badge());
                photos.push(report_json(id, r));
            }
            None => unscanned += 1,
        }
    }
    Ok(json!({
        "photos": photos,
        "unscanned": unscanned,
        "counts": count_badges(badges.into_iter()),
    }))
}

/// `burstGap` (seconds, 0..=a day) and `similarity` (0..=1) of `photo.analyze` / `cull.stackBursts`,
/// refused before anything is measured when they are not numbers in range.
fn burst_params(p: &Value, cmd_name: &str) -> Result<(f64, f32)> {
    let num = |key: &str, d: f64, max: f64| -> Result<f64> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(d),
            Some(v) => match v.as_f64() {
                Some(x) if x.is_finite() && (0.0..=max).contains(&x) => Ok(x),
                _ => Err(super::bad(cmd_name, format!("`{key}` must be a number from 0 to {max}"))),
            },
        }
    };
    Ok((num("burstGap", BURST_GAP, MAX_GAP)?, num("similarity", SAME, 1.0)? as f32))
}

/// The query belongs to the originally clicked photo even if selection changes mid-scan.
pub struct SimilarRun {
    id: PhotoId,
    params: Value,
    rx: Receiver<Vec<(String, [f32; 64])>>,
    task: TaskGuard,
}

// Version both the descriptor and its encoding. Keep full precision for threshold comparisons.
fn frame_signature(frame: &StackFrame, cache: &PreviewCache) -> std::result::Result<[f32; 64], String> {
    let key = lcc_preview::Hasher128::new().str("find-similar-v1").str(&frame.stamp).finish();
    if let Some(bytes) = cache.get_data(key)
        && bytes.len() == 256
    {
        let mut sig = [0.; 64];
        for (v, b) in sig.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *v = f32::from_le_bytes(*b);
        }
        if sig.iter().all(|v| v.abs() <= 1.0) {
            return Ok(sig);
        }
    }
    let src = frame.source.load()?;
    let sig = lcc_pipeline::cull::signature(&src);
    if cache.disk().is_some() {
        cache.put_data(key, &sig.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
    }
    Ok(sig)
}

fn measure_similar(frames: Vec<StackFrame>, cache: &PreviewCache, task: &TaskHandle) -> Vec<(String, [f32; 64])> {
    use rayon::prelude::*;
    let mut results = Vec::new();
    for chunk in frames.chunks(LANES) {
        if task.is_cancelled() {
            break;
        }
        let batch: Vec<_> = chunk
            .par_iter()
            .filter_map(|frame| match frame_signature(frame, cache) {
                Ok(sig) => {
                    task.item_done();
                    Some((frame.stamp.clone(), sig))
                }
                Err(e) => {
                    task.item_failed(&e);
                    None
                }
            })
            .collect();
        results.extend(batch);
    }
    results
}

fn find_similar(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findSimilar";
    if p.get("pump") == Some(&Value::Bool(true)) {
        let Some(run) = s.similar.take() else { return Ok(json!({"active":false})) };
        match run.rx.try_recv() {
            Ok(results) => {
                // The grid reports the match count. Keep Activity's summary for failures or cancellation.
                if !run.task.is_cancelled() && results.len() as u64 == run.task.done() {
                    run.task.reports_itself();
                }
                s.signatures.extend(results);
            }
            Err(TryRecvError::Empty) => {
                s.similar = Some(run);
                return Ok(json!({"active":true}));
            }
            Err(TryRecvError::Disconnected) => return Err(bad(C, "similarity worker stopped")),
        }
        if run.task.is_cancelled() {
            return Ok(json!({"cancelled":true}));
        }
        return similar_results(s, run.id, &run.params);
    }
    if s.similar.is_some() {
        return Err(bad(C, "a similarity search is already running"));
    }
    let id = s.photo_or_active(p, C)?;
    let mut keys = HashSet::new();
    let mut frames = Vec::new();
    // Prefer the requested original when several records have the same content key.
    for photo in s.catalog.photo(id).into_iter().chain(s.catalog.photos().filter(|q| q.in_library())) {
        let stamp = crate::media::content_key(photo);
        if !s.signatures.contains_key(&stamp) && keys.insert(stamp.clone()) {
            let source = s.media.source_ref(photo, crate::media::SourceLevel::Thumb);
            frames.push(StackFrame { id: photo.id, stamp, source });
        }
    }
    if !frames.is_empty() {
        let cache = Arc::clone(&s.media.rendered);
        let task = s.activity.start_batch("findSimilar", "Find Similar Photos", Cancel::Flag(Arc::new(AtomicBool::new(false))));
        task.progress(0, frames.len() as u64);
        let handle = task.handle();
        if !cfg!(target_arch = "wasm32") && p.get("wait") == Some(&Value::Bool(false)) {
            let (tx, rx) = channel();
            std::thread::Builder::new()
                .name("find-similar".into())
                .spawn(move || {
                    let _ = tx.send(measure_similar(frames, &cache, &handle));
                })
                .map_err(|e| bad(C, e.to_string()))?;
            s.similar = Some(SimilarRun { id, params: p.clone(), rx, task });
            return Ok(json!({"active":true}));
        }
        s.signatures.extend(measure_similar(frames, &cache, &handle));
        if task.is_cancelled() {
            return Ok(json!({"cancelled":true}));
        }
    }
    similar_results(s, id, p)
}

fn similar_results(s: &mut Session, id: PhotoId, p: &Value) -> Result<Value> {
    const C: &str = "library.findSimilar";
    let min = p.get("similarity").and_then(Value::as_f64).unwrap_or(0.8) as f32;
    let all = s.catalog.photos().filter(|q| q.in_library()).map(|q| q.id);
    let sig = |s: &Session, id: PhotoId| {
        let key = crate::media::content_key(s.catalog.photo(id)?);
        s.signatures.get(&key).copied()
    };
    let me = sig(s, id).ok_or_else(|| super::bad(C, "can't read the photo"))?;
    let mut hits: Vec<(PhotoId, f32)> = Vec::new();
    for q in all {
        if let Some(v) = sig(s, q) {
            let sim = lcc_pipeline::cull::similarity(&me, &v);
            if sim >= min {
                hits.push((q, sim.clamp(0.0, 1.0)));
            }
        }
    }
    hits.sort_by(|a, b| b.1.total_cmp(&a.1));
    if p.get("filter").and_then(Value::as_bool).unwrap_or(true) {
        s.shelved_filter = None;
        s.filter.only = hits.iter().map(|h| h.0).collect();
        // an empty `only` means "no constraint": no hits is its own state that shows no photos
        s.filter.only_none = s.filter.only.is_empty();
    }
    Ok(json!({"photos": hits.iter().map(|(i, v)| json!({"id": i.0, "similarity": round3(*v)})).collect::<Vec<_>>()}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.rejectEyes",
            "Reject Closed and Blurry Eyes",
            [],
            None,
            "{ids?, closed?: bool (true), blurry?: bool (true), soft?: bool (false: soft eyes, the strip's amber, count as blurry too), mainOnly?: bool (true), wait?: bool}: judge the eyes of the selected photos (else all in view) as the culling strip does and reject those where a main subject (a face at least half as wide as the largest; everyone with mainOnly false) has closed or blurry (or, with soft, soft) eyes; picked photos are left alone. Runs in the background (activity row, cancellable) and flags the rejects in one undo step when done (`photo.rejectEyesPump`); `wait` runs it now → {done, photos} or {done, rejected, closedEyes, blurryEyes, noFaces, looked, failed, cancelled}",
            always,
            crate::eye_cull::reject_eyes
        ),
        cmd!(
            "photo.rejectEyesPump",
            "Reject Closed and Blurry Eyes: Take Results",
            [],
            None,
            "{}: cheap every frame: when a Reject Closed and Blurry Eyes run has finished, flag its rejects (one undo step) and return its summary once → {active, done, rejected, closedEyes, blurryEyes, …}",
            always,
            crate::eye_cull::pump
        ),
        cmd!(
            "eyes.analyze",
            "Find Eyes Ahead",
            [],
            None,
            "{path?: folder (its browsed or library photos), subfolders?: bool (true), ids?, wait?: bool, lanes?: 1..8 (photos side by side: 1 in the background, with wait an eighth of the threads up to 4), status?: bool, cancel?: bool}: find the eyes of many photos ahead of culling (those in folder `path`, else `ids`, else the selection, else all in view) and keep each result in the preview cache, so the eye focus strip shows them at once, also after a restart; photos kept there already are skipped. Runs in the background (activity row, cancellable, waits while the photo on screen is being made); `wait` runs it now; `status` reports the last run; `cancel` stops it → {active, done, photos, kept, analyzed, failed, cancelled, ms?, lanes?}",
            always,
            crate::eye_prep::analyze
        ),
        cmd!(
            "library.findSimilar",
            "Find Similar Photos",
            ["Library"],
            None,
            "{id?, similarity?: 0..1 (0.8), filter?: bool (true), wait?: bool (true), pump?: bool}: wait false starts a cancellable native scan on cache misses; poll with pump true while active. Finds photos that look like the active one (composition and tones), most similar first; filters the view to them (Clear Filters to go back) → {photos: [{id, similarity}]}",
            always,
            find_similar
        ),
        cmd!(
            query "photo.analyze",
            "Assisted Culling",
            [],
            None,
            "{ids?, scope?: auto|selection|view|folder|collection|catalog, path?, subfolders?: bool, collection?: id, rescan?: bool (false: reuse cached scores), resetOverrides?: bool, subjectFocus?: 0..100 (35), eyeFocus?: 0..100 (35), requireEyesOpen?: bool (true), mainOnly?: bool (true), detectMisfires?: bool (true), misfireSensitivity?: 0..100 (50), detectExposure?: bool (true), exposureSensitivity?: 0..100 (50), detectDocuments?: bool (true), documentSensitivity?: 0..100 (50), selectMin?: 0..100 (60), rejectBelow?: 0..100, pickBest?: bool, applyRatings?: bool, applyFlags?: bool, selectLabel?, reviewLabel?, rejectLabel?, selectCollection?, reviewCollection?, rejectCollection?, documentCollection?, moveFromCollection?, burstGap?: seconds 0..86400 (10), similarity?: 0..1 (0.93), ignoreTimestamp?: bool (false), stackBursts?: bool (false), collapsed?: bool (true), wait?: bool, cancel?: bool, status?: bool}: evaluate photos for face-aware subject focus, eye focus & open/closed/uncertain eyes (never guessed from a stored face box; reports `eyesUnavailable` when the face model is missing/unusable/fails), misfires, under/overexposure, documents/receipts, and burst similarity; caches per-photo reports in the catalog and optionally stacks bursts or applies flags/ratings/labels/collections in one undo step; decodes uncached photos in the background (activity row, cancellable; cancelling keeps measured photos; pumped via `photo.analyzePump`), completes immediately when all targets are already cached, and `wait: true` runs to completion now",
            always,
            analyze
        ),
        cmd!(
            query "photo.analyzePump",
            "Assisted Culling: Take Results",
            [],
            None,
            "{}: cheap every frame: moves a background Assisted Culling scan along and returns its progress {active, done, photos, cached, measured, remaining, cancelled}; the frame it ends, writes all finished scores in one undo step and answers its summary once",
            always,
            analyze_pump
        ),
        cmd!(
            "cull.reevaluate",
            "Re-evaluate Assisted Culling",
            [],
            None,
            "{ids?, scope?, path?, subfolders?, collection?, subjectFocus?, eyeFocus?, requireEyesOpen?, mainOnly?, detectMisfires?, misfireSensitivity?, detectExposure?, exposureSensitivity?, detectDocuments?, documentSensitivity?, selectMin?, resetOverrides?: bool}: re-evaluate Assisted Culling Select/Review/Reject badges immediately from cached catalog scores without re-decoding image files; preserves manual overrides unless `resetOverrides: true` → {updated, unchanged, unscanned, counts}",
            always,
            reevaluate
        ),
        cmd!(
            "photo.clearAnalysis",
            "Clear Analysis Results",
            ["Library"],
            None,
            "{ids?, scope?: selection|view|folder|collection|catalog, path?, subfolders?: bool, collection?: id, what?: all|quality|culling (all)}: remove the stored Image Quality Scanner and/or Assisted Culling results (scores, factors, verdict, suggested stars and flag, culling report) from `ids`, else `scope`, else the selected photos; flags, ratings, labels and stacks a run wrote stay; one undo step → {cleared, unchanged}",
            always,
            clear_analysis
        ),
        cmd!(
            "cull.setBadge",
            "Set Assisted Culling Badge",
            [],
            None,
            "{ids?, scope?: selection|view|folder|collection|catalog, path?, subfolders?, collection?, badge: select|reject|clear|auto}: manually override the Assisted Culling badge on `ids`, else the photos of `scope`, else the selected photos (Mark as Select, Mark as Reject, Clear Badge, or restore automatic evaluation); one undo step → {changed, badge}",
            always,
            set_badge
        ),
        cmd!(
            query "cull.stackBursts",
            "Stack Similar Bursts",
            ["Library"],
            None,
            "{ids?, scope?, path?, subfolders?, collection?, burstGap?: 0..86400 (10), similarity?: 0..1 (0.93), ignoreTimestamp?: bool (false), collapsed?: bool (true), pickBest?: bool (false), wait?: bool, cancel?: bool, status?: bool}: group rapid-fire bursts or visually similar photos into catalog stacks with the highest-ranked candidate on top, reusing cached signatures immediately; photos lacking a cached signature are decoded in the background (activity row, cancellable; cancelling keeps decoded signatures without writing partial stacks; pumped via `cull.stackBurstsPump`), and `wait: true` runs to completion now; one undo step → {active, done, cancelled, groups, stacks, stacked, picked, cached, measured, failed}",
            always,
            stack_bursts
        ),
        cmd!(
            query "cull.stackBurstsPump",
            "Stack Similar Bursts: Take Results",
            [],
            None,
            "{}: cheap every frame: moves a background burst-stacking run along and returns its progress {active, done, photos, cached, measured, remaining, cancelled}; the frame it ends, writes catalog stacks in one undo step and answers its summary once",
            always,
            stack_bursts_pump
        ),
        cmd!(
            "cull.apply",
            "Apply Assisted Culling Badges",
            [],
            None,
            "{ids?, scope?, path?, subfolders?, collection?, overwrite?: bool (false), applyFlags?: bool, selectFlag?, reviewFlag?, rejectFlag?, applyRatings?: bool, useSuggestedStars?: bool, selectStars?: 0..5, reviewStars?: 0..5, rejectStars?: 0..5, selectLabel?, reviewLabel?, rejectLabel?, selectCollection?: id, reviewCollection?: id, rejectCollection?: id, documentCollection?: id, moveFromCollection?: id}: apply Assisted Culling badges in bulk to Pick Flags, Star Ratings, Color Labels, and/or regular collections (optionally moving out of `moveFromCollection`); one undo step → {flagged, rated, labeled, addedToCollections, removedFromCollection, skippedUnscanned, skippedNonLibrary}",
            always,
            apply_cull
        ),
        cmd!(
            query "cull.report",
            "Assisted Culling Report",
            [],
            None,
            "{id?} or {ids?, scope?, path?, subfolders?, collection?}: inspect the cached Assisted Culling scores, per-face focus/eye breakdown, active reject reasons, and manual override state",
            always,
            get_report
        ),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use lcc_catalog::{ColorLabel, CullBadge, Flag, PhotoId};

    use super::{EyesGap, EyesGapRun, note_eyes};
    use crate::Session;

    /// A face model that fails on photos: the first message is kept and every failed photo is counted; photos it
    /// handled (a face with eyes, or none) add nothing, and no model adds nothing here (the run counts those itself).
    #[test]
    fn a_failing_face_model_is_counted_by_photo_and_keeps_its_first_message() {
        let mut gap = None;
        assert_eq!(note_eyes(Some(Ok(Some(0.8))), &mut gap), Some(0.8));
        assert_eq!(note_eyes(Some(Ok(None)), &mut gap), None, "no face is not a failure");
        assert_eq!(note_eyes(None, &mut gap), None, "no model is not a failure of the model");
        assert!(gap.is_none(), "nothing went wrong yet");
        assert_eq!(note_eyes(Some(Err("first".into())), &mut gap), None);
        assert_eq!(note_eyes(Some(Ok(Some(0.4))), &mut gap), Some(0.4), "a later photo it handles still has its eyes");
        assert_eq!(note_eyes(Some(Err("second".into())), &mut gap), None);
        assert_eq!(note_eyes(Some(Err("third".into())), &mut gap), None);
        let EyesGapRun { reason, message, photos } = gap.expect("failures are reported");
        assert_eq!((reason, message.as_str(), photos), (EyesGap::DetectFailed, "first", 3));
    }

    /// A photo with no score (a measure was not a number) has no suggested stars and no flag, so
    /// `applyRatings` / `applyFlags` have nothing to write; a score suggests both.
    #[test]
    fn no_score_suggests_neither_stars_nor_a_flag() {
        assert_eq!(super::suggestion(None), (None, 0));
        assert_eq!(super::suggestion(Some(0.9)), (Some(5), 1));
        assert_eq!(super::suggestion(Some(0.1)), (Some(1), 2));
        assert_eq!(super::suggestion(Some(0.5)), (Some(3), 0));
    }

    /// A year or a month alone has no time to find a burst by; a full time does.
    #[test]
    fn a_year_or_month_alone_has_no_burst_time() {
        assert_eq!(super::secs("1983"), None);
        assert_eq!(super::secs("1983-04"), None);
        assert_eq!(super::secs("1983-04-01T00:00:00"), Some(418_003_200));
    }

    /// `photo.clearAnalysis` (issue #1769): `quality` keeps culling's measures, `culling` keeps the scan and its sharpness,
    /// `all` leaves nothing; flags stay, the clear is one undo step, and a bad `what` is an error, not a guess.
    #[test]
    fn clear_analysis_removes_what_it_is_asked_and_undoes_in_one_step() {
        use lcc_catalog::{Analysis, Op, QualityScan, QualityVerdict};
        let mut s = Session::with_demo();
        let id = *s.visible_cloned().first().unwrap();
        let scan = QualityScan {
            sharpness: 28.4,
            noise: 84.2,
            exposure: 96.9,
            compression: Some(100.0),
            score: 71.9,
            verdict: QualityVerdict::Accepted,
            ..Default::default()
        };
        let both =
            Analysis { sharpness: 40.0, cull_score: Some(0.8), suggested: Some(5), aesthetic: Some(6.5), quality: Some(scan), ..Default::default() };
        s.catalog.apply(Op::SetAnalysis { id, analysis: Some(both) }).unwrap();
        s.execute("photo.flag", &json!({"ids": [id.0], "flag": "pick"})).unwrap();

        let r = s.execute("photo.clearAnalysis", &json!({"ids": [id.0], "what": "quality"})).unwrap();
        assert_eq!(r["cleared"].as_u64(), Some(1));
        let a = s.catalog.photo(id).unwrap().analysis.unwrap();
        assert_eq!((a.quality, a.cull_score, a.suggested), (None, Some(0.8), Some(5)));

        s.catalog.apply(Op::SetAnalysis { id, analysis: Some(both) }).unwrap();
        s.execute("photo.clearAnalysis", &json!({"ids": [id.0], "what": "culling"})).unwrap();
        let a = s.catalog.photo(id).unwrap().analysis.unwrap();
        assert_eq!((a.quality, a.cull_score, a.suggested, a.aesthetic, a.sharpness), (Some(scan), None, None, None, 28.4));
        assert!(s.catalog.photo(id).unwrap().cull_report.is_none());

        // a quality-only record is gone entirely once its scan is cleared
        s.execute("photo.clearAnalysis", &json!({"ids": [id.0], "what": "quality"})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().analysis, None);

        s.catalog.apply(Op::SetAnalysis { id, analysis: Some(both) }).unwrap();
        s.execute("photo.clearAnalysis", &json!({"ids": [id.0]})).unwrap();
        let p = s.catalog.photo(id).unwrap();
        assert_eq!((p.analysis, p.flag), (None, Flag::Pick), "the results go, the flag stays");
        // the AI aesthetic score is not a scan result: it stays
        let with_ai = Analysis { ai_aesthetic: Some(7.0), ..both };
        s.catalog.apply(Op::SetAnalysis { id, analysis: Some(with_ai) }).unwrap();
        s.execute("photo.clearAnalysis", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().analysis, Some(Analysis { ai_aesthetic: Some(7.0), ..Analysis::default() }));
        s.undo_step().unwrap();
        s.catalog.apply(Op::SetAnalysis { id, analysis: Some(both) }).unwrap();
        s.execute("photo.clearAnalysis", &json!({"ids": [id.0]})).unwrap();
        s.undo_step().unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().analysis, Some(both), "one undo brings everything back");

        let again = s.execute("photo.clearAnalysis", &json!({"ids": [id.0], "what": "quality"})).unwrap();
        s.execute("photo.clearAnalysis", &json!({"ids": [id.0], "what": "all"})).unwrap();
        let nothing = s.execute("photo.clearAnalysis", &json!({"ids": [id.0]})).unwrap();
        assert_eq!((again["cleared"].as_u64(), nothing["cleared"].as_u64(), nothing["unchanged"].as_u64()), (Some(1), Some(0), Some(1)));
        assert!(s.execute("photo.clearAnalysis", &json!({"ids": [id.0], "what": "everything"})).is_err());
        assert!(s.execute("photo.clearAnalysis", &json!({"ids": ["x"]})).is_err());
        assert!(s.execute("photo.clearAnalysis", &json!({"ids": [u64::MAX]})).is_ok(), "an unknown photo is skipped");
    }

    #[test]
    fn caching_reevaluation_overrides_and_batch_apply_work() {
        let mut s = Session::with_demo();
        let vis = s.visible_cloned();
        assert!(vis.len() >= 3);
        let ids: Vec<u64> = vis.iter().take(3).map(|i| i.0).collect();
        // The demo library ships with pre-populated ratings and flags (`demo.rs`); start from
        // cleared marks so `cull.apply` overwrite guards are exercised against a known baseline.
        s.execute("photo.flag", &json!({"ids": ids, "flag": "none"})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 0})).unwrap();
        s.execute("photo.label", &json!({"ids": ids, "label": null})).unwrap();

        // First scan measures pixels and caches CullReport without altering ratings/flags/labels
        let r1 = s.execute("photo.analyze", &json!({"ids": ids, "wait": true})).unwrap();
        assert_eq!(r1["measured"].as_u64(), Some(3));
        assert_eq!(r1["cached"].as_u64(), Some(0));
        for &raw in &ids {
            let p = s.catalog.photo(PhotoId(raw)).unwrap();
            assert_eq!((p.flag, p.rating, p.label), (Flag::None, 0, None));
        }

        // Second scan without rescan reuses cached reports
        let r2 = s.execute("photo.analyze", &json!({"ids": ids, "wait": true})).unwrap();
        assert_eq!(r2["measured"].as_u64(), Some(0));
        assert_eq!(r2["cached"].as_u64(), Some(3));

        // Rescan forces fresh pixel measurement
        let r3 = s.execute("photo.analyze", &json!({"ids": ids, "rescan": true, "wait": true})).unwrap();
        assert_eq!(r3["measured"].as_u64(), Some(3));

        // Manual override + clear survive re-evaluation
        s.execute("cull.setBadge", &json!({"ids": [ids[0]], "badge": "select"})).unwrap();
        s.execute("cull.setBadge", &json!({"ids": [ids[1]], "badge": "reject"})).unwrap();
        s.execute("cull.setBadge", &json!({"ids": [ids[2]], "badge": "clear"})).unwrap();

        let re = s.execute("cull.reevaluate", &json!({"ids": ids, "subjectFocus": 99.0})).unwrap();
        assert_eq!(re["counts"]["select"].as_u64(), Some(1));
        assert_eq!(re["counts"]["reject"].as_u64(), Some(1));
        assert_eq!(re["counts"]["cleared"].as_u64(), Some(1));

        let p0 = s.catalog.photo(PhotoId(ids[0])).unwrap();
        assert_eq!(p0.cull_report.as_deref().and_then(|r| r.effective_badge()), Some(CullBadge::Select));

        // Create two regular collections and bulk-apply flags, stars, labels, and collection move
        let src_col = s.execute("album.create", &json!({"name": "Inbox"})).unwrap()["id"].as_u64().unwrap();
        let keep_col = s.execute("album.create", &json!({"name": "Keepers"})).unwrap()["id"].as_u64().unwrap();
        s.execute("album.addPhotos", &json!({"id": src_col, "ids": ids})).unwrap();

        // Give photo 0 a user rating first to verify default `overwrite: false` preserves it while
        // still rating unrated photo 1.
        s.execute("photo.rate", &json!({"ids": [ids[0]], "rating": 3})).unwrap();

        let applied = s
            .execute(
                "cull.apply",
                &json!({
                    "scope": "collection",
                    "collection": src_col,
                    "applyFlags": true,
                    "selectStars": 5,
                    "rejectStars": 1,
                    "selectLabel": "green",
                    "rejectLabel": "red",
                    "selectCollection": keep_col,
                    "moveFromCollection": src_col
                }),
            )
            .unwrap();
        assert_eq!(applied["addedToCollections"].as_u64(), Some(1));
        assert_eq!(applied["removedFromCollection"].as_u64(), Some(1));

        let p0 = s.catalog.photo(PhotoId(ids[0])).unwrap();
        let p1 = s.catalog.photo(PhotoId(ids[1])).unwrap();
        assert_eq!((p0.flag, p0.rating, p0.label), (Flag::Pick, 3, Some(ColorLabel::Green)));
        assert_eq!((p1.flag, p1.rating, p1.label), (Flag::Reject, 1, Some(ColorLabel::Red)));
        assert!(s.catalog.album_photos(lcc_catalog::AlbumId(keep_col)).contains(&PhotoId(ids[0])));
        assert!(!s.catalog.album_photos(lcc_catalog::AlbumId(src_col)).contains(&PhotoId(ids[0])));

        // Single undo reverts the whole batch apply
        s.execute("edit.undo", &json!({})).unwrap();
        let p0 = s.catalog.photo(PhotoId(ids[0])).unwrap();
        let p1 = s.catalog.photo(PhotoId(ids[1])).unwrap();
        assert_eq!((p0.flag, p0.rating, p0.label), (Flag::None, 3, None));
        assert_eq!((p1.flag, p1.rating, p1.label), (Flag::None, 0, None));
        assert!(s.catalog.album_photos(lcc_catalog::AlbumId(src_col)).contains(&PhotoId(ids[0])));

        // Explicit `overwrite: true` replaces existing user ratings (and undoes cleanly)
        s.execute("cull.apply", &json!({"ids": [ids[0]], "selectStars": 5, "overwrite": true})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(ids[0])).unwrap().rating, 5);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(ids[0])).unwrap().rating, 3);
    }

    #[test]
    fn report_query_and_burst_stacking_ignore_timestamp() {
        let mut s = Session::with_demo();
        let vis = s.visible_cloned();
        let first = vis[0];
        // Create a second photo sharing the same demo scene with a different timestamp
        let dup_id = s.catalog.alloc_photo_id();
        let orig = s.catalog.photo(first).unwrap().clone();
        let mut dup = lcc_catalog::Photo::new(dup_id, orig.source.clone(), "burst_dup.jpg", "demo", orig.width, orig.height, "2026-12-06T00:00:00Z");
        dup.captured = Some("2026-01-01T12:00:00".into());
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(dup) }).unwrap();

        s.execute("photo.analyze", &json!({"ids": [first.0, dup_id.0], "wait": true})).unwrap();
        // Force `dup_id` to Select and `first` to Reject so `dup_id` becomes stack top
        s.execute("cull.setBadge", &json!({"ids": [dup_id.0], "badge": "select"})).unwrap();
        s.execute("cull.setBadge", &json!({"ids": [first.0], "badge": "reject"})).unwrap();

        let params = json!({"ids": [first.0, dup_id.0], "similarity": 0.99, "ignoreTimestamp": true, "wait": true});
        let st = s.execute("cull.stackBursts", &params).unwrap();
        assert_eq!(st["stacks"].as_u64(), Some(1));
        let stack = s.catalog.stack_of(dup_id).expect("stacked");
        assert_eq!(stack.photos.first().copied(), Some(dup_id), "Select photo should sit on top of stack");

        let rep = s.execute("cull.report", &json!({"id": dup_id.0})).unwrap();
        assert_eq!(rep["badge"].as_str(), Some("select"));
        assert_eq!(rep["manual"].as_str(), Some("select"));
    }

    #[test]
    fn background_analyze_runs_with_activity_row_and_commits_once() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible_cloned().iter().take(3).map(|i| i.0).collect();
        let before_commits = s.undo.len();

        let started = s.execute("photo.analyze", &json!({"ids": ids})).unwrap();
        assert_eq!(started["started"], true);
        assert_eq!(started["done"], false);
        assert!(s.activity.running_kind(&["cullAnalyze"]).is_some(), "activity row is active while scanning");
        assert!(s.execute("photo.analyze", &json!({"ids": ids})).is_err(), "rejects concurrent scan");

        let mut summary = None;
        for _ in 0..500 {
            let step = s.execute("photo.analyzePump", &json!({})).unwrap();
            if step["done"] == true {
                summary = Some(step);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let summary = summary.expect("background analyze finishes");
        assert_eq!(summary["measured"].as_u64(), Some(3));
        assert_eq!(summary["cancelled"], false);
        assert_eq!(s.undo.len(), before_commits + 1, "single undo step for the whole background run");
        assert!(s.activity.running_kind(&["cullAnalyze"]).is_none(), "activity row clears on finish");
    }

    #[test]
    fn background_stack_bursts_runs_with_activity_row_and_supports_cancel() {
        let mut s = Session::with_demo();
        let vis = s.visible_cloned();
        let first = vis[0];
        let dup_id = s.catalog.alloc_photo_id();
        let orig = s.catalog.photo(first).unwrap().clone();
        let mut dup = lcc_catalog::Photo::new(dup_id, orig.source.clone(), "bg_dup.jpg", "demo", orig.width, orig.height, "2026-12-06T00:00:00Z");
        dup.captured = Some("2026-01-01T12:00:00".into());
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(dup) }).unwrap();

        let started = s.execute("cull.stackBursts", &json!({"ids": [first.0, dup_id.0], "similarity": 0.99, "ignoreTimestamp": true})).unwrap();
        assert_eq!(started["started"], true);
        assert_eq!(started["done"], false);
        assert!(s.activity.running_kind(&["cullStackBursts"]).is_some());

        let cancel = s.execute("cull.stackBursts", &json!({"cancel": true})).unwrap();
        assert_eq!(cancel["cancelled"], true);
        let stopped = s.execute("cull.stackBurstsPump", &json!({})).unwrap();
        assert_eq!(stopped["done"], true);
        assert_eq!(stopped["cancelled"], true);
        assert!(s.catalog.stack_of(first).is_none(), "cancelled stacking writes no partial stacks");
        assert!(s.activity.running_kind(&["cullStackBursts"]).is_none());

        // Now run to completion in the background and verify the stack is created in one commit.
        let before_commits = s.undo.len();
        let started = s.execute("cull.stackBursts", &json!({"ids": [first.0, dup_id.0], "similarity": 0.99, "ignoreTimestamp": true})).unwrap();
        let summary = if started["done"] == true {
            started
        } else {
            let mut done = None;
            for _ in 0..500 {
                let step = s.execute("cull.stackBurstsPump", &json!({})).unwrap();
                if step["done"] == true {
                    done = Some(step);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            done.expect("background stack bursts finishes")
        };
        assert_eq!(summary["stacks"].as_u64(), Some(1));
        assert_eq!(s.undo.len(), before_commits + 1);
    }

    /// A badge goes on the photos the caller names, by `ids` or by `scope`; only a call that names neither acts on the
    /// selection. `photo.analyze` and `cull.apply` read `scope` the same way.
    #[test]
    fn a_badge_with_a_scope_goes_on_the_scope_not_the_selection() {
        let mut s = Session::with_demo();
        let vis = s.visible_cloned();
        assert!(vis.len() >= 3);
        s.execute("photo.clearAnalysis", &json!({"scope": "catalog"})).unwrap();
        s.execute("library.select", &json!({"ids": [vis[0].0], "active": vis[0].0})).unwrap();
        let badged = |s: &Session| -> Vec<PhotoId> {
            s.catalog.photos().filter(|p| p.cull_report.as_deref().is_some_and(|r| r.manual.is_some())).map(|p| p.id).collect()
        };
        let folder = std::env::temp_dir().join("lcc-badge-no-such-folder").display().to_string();
        let r = s.execute("cull.setBadge", &json!({"badge": "reject", "scope": "folder", "path": folder})).unwrap();
        assert_eq!((r["changed"].as_u64(), badged(&s).len()), (Some(0), 0), "an empty scope badged the selection: {r}");
        let in_library = s.catalog.photos().filter(|p| p.in_library()).count();
        let r = s.execute("cull.setBadge", &json!({"badge": "reject", "scope": "catalog"})).unwrap();
        assert_eq!((r["changed"].as_u64(), badged(&s).len()), (Some(in_library as u64), in_library), "{r}");
        s.execute("photo.clearAnalysis", &json!({"scope": "catalog"})).unwrap();
        // named ids are the target whatever the scope says, and no scope is the selection
        s.execute("cull.setBadge", &json!({"badge": "select", "ids": [vis[1].0], "scope": "catalog"})).unwrap();
        assert_eq!(badged(&s), [vis[1]]);
        s.execute("photo.clearAnalysis", &json!({"scope": "catalog"})).unwrap();
        s.execute("cull.setBadge", &json!({"badge": "select", "id": vis[2].0, "scope": "catalog"})).unwrap();
        assert_eq!(badged(&s), [vis[2]]);
        s.execute("photo.clearAnalysis", &json!({"scope": "catalog"})).unwrap();
        s.execute("cull.setBadge", &json!({"badge": "select"})).unwrap();
        assert_eq!(badged(&s), [vis[0]]);
        assert!(s.execute("cull.setBadge", &json!({"badge": "select", "scope": "moon"})).is_err());
    }

    /// `rejectBelow` is a sharpness from 0 to 100, checked like the thresholds beside it: anything else is refused, never
    /// read as "no cut" or cut to a number that rejects every photo.
    #[test]
    fn reject_below_is_from_0_to_100() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0].0;
        for bad in [json!(-0.1), json!(100.1), json!(1e12), json!("50"), json!(true)] {
            let r = s.execute("photo.analyze", &json!({"ids": [id], "wait": true, "rejectBelow": bad}));
            assert!(r.as_ref().is_err_and(|e| e.to_string().contains("rejectBelow")), "{bad}: {r:?}");
        }
        for good in [json!(0), json!(100), json!(null)] {
            s.execute("photo.analyze", &json!({"ids": [id], "wait": true, "rejectBelow": good})).unwrap();
        }
    }
}
