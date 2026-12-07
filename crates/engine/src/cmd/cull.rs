//! Assisted culling: score photos for focus and clipping, group similar shots taken close
//! together (bursts) and mark the sharpest of each group; optionally reject blurry ones and pick
//! each group's best. Also writes classical aesthetic, eyes-open (when faces are known) and a
//! combined cull score. Scores are kept on the photos (rules / smart albums: `sharpness`,
//! `bestOfGroup`, `clipped`, `eyesOpen`, `aesthetic`, `cullScore`).

use lcc_catalog::{Analysis, Flag, Op, PhotoId};
use lcc_raster::Rgb32f;
use serde_json::{Value, json};

use super::{CommandSpec, always, cmd};
use crate::{Result, Session};

/// Seconds between shots of the same burst at most (default of `burstGap`).
const BURST_GAP: f64 = 10.0;
/// Signature similarity for "the same scene" (default of `similarity`).
const SAME: f64 = 0.93;
/// The longest `burstGap` accepted: a day.
const MAX_GAP: f64 = 86_400.0;

fn secs(iso: &str) -> Option<i64> {
    // a year or a month alone has no time to find a burst by
    let d = lcc_meta::DateTime::parse_iso(iso).filter(lcc_meta::DateTime::is_full)?;
    Some(d.unix_seconds())
}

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
    /// The photos it cost the eyes of: every photo of the run when there is no usable model, those the model failed on
    /// for [`EyesGap::DetectFailed`].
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

/// Eyes-open from the face model's landmarks: `Ok(None)` when the model found no face (or no
/// landmarks) in the picture, `Err` with the model's own message when it failed. Never a guess from
/// a stored face box: an eye position made up from fractions of a box is not a measurement, and
/// storing it as one would weigh into the cull score as if it were.
fn eyes_open_for(src: &Rgb32f, det: &super::face_detect::Finder) -> std::result::Result<Option<f32>, String> {
    let rgb: Vec<u8> = src
        .data
        .iter()
        .flat_map(|c| {
            [0, 1, 2].map(|i| (lcc_color::transfer::linear_to_srgb(c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0)) * 255.0).round() as u8)
        })
        .collect();
    let faces = det.detect(&rgb, src.width, src.height, false)?;
    Ok(faces.first().and_then(|first| lcc_pipeline::cull::eyes_open(src, &first.landmarks)))
}

/// The suggested stars and flag (0 none, 1 pick, 2 reject) for a cull score. No score, no
/// suggestion: a photo whose measures are not numbers is neither one star nor a reject.
fn suggestion(score: Option<f32>) -> (Option<u8>, u8) {
    (score.and_then(lcc_pipeline::cull::suggested_stars), score.map_or(0, lcc_pipeline::cull::suggested_flag))
}

fn analyze(s: &mut Session, p: &Value) -> Result<Value> {
    let ids: Vec<PhotoId> = if p.get("ids").is_some() || s.selection.ids.len() > 1 { s.targets(p)? } else { s.visible_cloned() };
    // a photo listed twice is one photo, not a burst of two look-alikes (first occurrence kept)
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<PhotoId> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
    let reject_below = p.get("rejectBelow").and_then(Value::as_f64).map(|v| v as f32);
    let pick_best = p.get("pickBest").and_then(Value::as_bool).unwrap_or(false);
    let apply_ratings = p.get("applyRatings").and_then(Value::as_bool).unwrap_or(false);
    let apply_flags = p.get("applyFlags").and_then(Value::as_bool).unwrap_or(false);
    let (gap, same) = burst_params(p)?;
    // measure (thumbnail-level sources: fast, and enough for focus at 512 px)
    use super::face_detect::NoDetector;
    // (a missing or broken face model is reported with the answer, not hidden: culling still runs, without eyes)
    let (detector, mut eyes_gap) = match super::face_detect::detector(s) {
        Ok(d) => (Some(d), None),
        Err(NoDetector::NotInstalled(message)) => (None, Some(EyesGapRun { reason: EyesGap::ModelNotInstalled, message, photos: 0 })),
        Err(NoDetector::Unusable(message)) => (None, Some(EyesGapRun { reason: EyesGap::ModelUnusable, message, photos: 0 })),
    };
    let mut rows: Vec<(PhotoId, Option<i64>, f32, f32, [f32; 64], Option<f32>, f32)> = Vec::new();
    let mut failed = Vec::new();
    for id in ids {
        match s.source_now(id, crate::media::SourceLevel::Thumb) {
            Ok(src) => {
                let photo = s.catalog.photo(id);
                let t = photo.and_then(|p| p.captured.as_deref().and_then(secs));
                use lcc_pipeline::cull;
                let eyes = note_eyes(detector.as_deref().map(|det| eyes_open_for(&src, det)), &mut eyes_gap);
                rows.push((id, t, cull::sharpness(&src), cull::clipped(&src), cull::signature(&src), eyes, cull::aesthetic(&src)));
            }
            Err(e) => failed.push(json!([id.0, e])),
        }
    }
    // with no model, no photo's eyes were measured
    if let Some(gap) = eyes_gap.as_mut().filter(|g| g.reason != EyesGap::DetectFailed) {
        gap.photos = rows.len();
    }
    // bursts: consecutive (by capture time) look-alike shots
    rows.sort_by_key(|r| (r.1.unwrap_or(i64::MAX), r.0));
    let mut group_of: Vec<Option<u32>> = vec![None; rows.len()];
    let mut next = 1u32;
    for i in 1..rows.len() {
        let (a, b) = (&rows[i - 1], &rows[i]);
        let close = matches!((a.1, b.1), (Some(x), Some(y)) if (y.saturating_sub(x)).unsigned_abs() as f64 <= gap);
        if close && lcc_pipeline::cull::similarity(&a.4, &b.4) >= same {
            let g = *group_of[i - 1].get_or_insert_with(|| {
                next += 1;
                next - 1
            });
            group_of[i] = Some(g);
        }
    }
    let mut best: std::collections::HashMap<u32, (usize, f32)> = Default::default();
    for (i, g) in group_of.iter().enumerate() {
        if let Some(g) = g {
            let e = best.entry(*g).or_insert((i, -1.0));
            if rows[i].2 > e.1 {
                *e = (i, rows[i].2);
            }
        }
    }
    let mut ops = Vec::new();
    let (mut rejected, mut picked) = (0, 0);
    let (mut rated, mut flagged) = (0, 0);
    let mut out = Vec::new();
    for (i, (id, _, sharp, clip, _, eyes, aesthetic)) in rows.iter().enumerate() {
        let g = group_of[i];
        let is_best = g.is_some_and(|g| best.get(&g).is_some_and(|b| b.0 == i));
        let score = lcc_pipeline::cull::cull_score(*sharp, *clip, is_best, g.is_some(), *eyes, *aesthetic);
        // what the measures say the photo deserves: bulk culling's starting point, never written
        // over a rating or flag the user set themselves
        let (stars, suggest) = suggestion(score);
        ops.push(Op::SetAnalysis {
            id: *id,
            analysis: Some(Analysis {
                sharpness: *sharp,
                clipped: *clip,
                group: g,
                best: is_best,
                eyes_open: *eyes,
                aesthetic: Some(*aesthetic),
                cull_score: score,
                suggested: stars,
                // (a quality scan's own verdict and score are left as they were: culling does not
                // measure them, and must not throw them away)
                quality: s.catalog.photo(*id).and_then(|p| p.analysis).and_then(|a| a.quality),
            }),
        });
        let photo = s.catalog.photo(*id);
        let flag = photo.map(|p| p.flag).unwrap_or_default();
        if reject_below.is_some_and(|t| *sharp < t) && flag != Flag::Reject {
            ops.push(Op::SetFlag { id: *id, flag: Flag::Reject });
            rejected += 1;
        } else if pick_best && is_best && flag == Flag::None {
            ops.push(Op::SetFlag { id: *id, flag: Flag::Pick });
            picked += 1;
        }
        if let Some(stars) = stars
            && apply_ratings
            && photo.is_some_and(|p| p.rating == 0)
        {
            ops.push(Op::SetRating { id: *id, rating: stars });
            rated += 1;
        }
        if apply_flags && flag == Flag::None && suggest != 0 {
            ops.push(Op::SetFlag { id: *id, flag: if suggest == 2 { Flag::Reject } else { Flag::Pick } });
            flagged += 1;
        }
        out.push(json!({
            "id": id.0,
            "sharpness": (sharp * 10.0).round() / 10.0,
            "clipped": clip,
            "group": g,
            "best": is_best,
            "eyesOpen": eyes,
            "aesthetic": (aesthetic * 10.0).round() / 10.0,
            "cullScore": score.map(|v| (v * 1000.0).round() / 1000.0),
            "suggestedStars": stars,
            "suggestedFlag": match suggest {
                1 => "pick",
                2 => "reject",
                _ => "",
            },
        }));
    }
    if !ops.is_empty() {
        s.commit("Assisted Culling", Op::Batch { ops })?;
    }
    // why eyes-open is missing, when something other than "no face in the photo" is the reason
    let eyes_unavailable = eyes_gap.map(|g| json!({"reason": g.reason.as_str(), "message": g.message, "photos": g.photos}));
    Ok(json!({
        "photos": out, "groups": best.len(), "rejected": rejected, "picked": picked, "rated": rated, "flagged": flagged, "failed": failed,
        "eyesUnavailable": eyes_unavailable,
    }))
}

/// `burstGap` (seconds, 0..=a day) and `similarity` (0..=1) of `photo.analyze`, refused before
/// anything is measured when they are not numbers in range.
fn burst_params(p: &Value) -> Result<(f64, f32)> {
    const C: &str = "photo.analyze";
    let num = |key: &str, d: f64, max: f64| -> Result<f64> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(d),
            Some(v) => match v.as_f64() {
                Some(x) if x.is_finite() && (0.0..=max).contains(&x) => Ok(x),
                _ => Err(super::bad(C, format!("`{key}` must be a number from 0 to {max}"))),
            },
        }
    };
    Ok((num("burstGap", BURST_GAP, MAX_GAP)?, num("similarity", SAME, 1.0)? as f32))
}

/// Find Similar: photos that look like `id` (signatures from thumbnail-level sources, cached by
/// content), most similar first; the view is filtered to them.
/// Cache the signatures of `ids` that are not cached yet (by content key). The thumbnail-level sources are decoded
/// side by side, each once, a few photos at a time ([`Session::sources_now`] holds them all until it returns);
/// a photo that can't be read gets none and is tried again by the caller (upstream #3613).
fn compute_signatures(s: &mut Session, ids: impl Iterator<Item = PhotoId>) {
    let mut keys = std::collections::HashSet::new();
    let mut todo = Vec::new();
    for id in ids {
        let Some(p) = s.catalog.photo(id) else { continue };
        let key = crate::media::content_key(p);
        if s.signatures.contains_key(&key) || !keys.insert(key) {
            continue;
        }
        todo.push(id);
    }
    let batch = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_mul(2).max(4);
    for chunk in todo.chunks(batch) {
        for (id, loaded) in s.sources_now(chunk, crate::media::SourceLevel::Thumb) {
            let (Ok((image, _)), Some(key)) = (loaded, s.catalog.photo(id).map(|p| crate::media::content_key(p))) else { continue };
            s.signatures.insert(key, lcc_pipeline::cull::signature(&image));
        }
    }
}

fn find_similar(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findSimilar";
    let id = s.photo_or_active(p, C)?;
    let min = p.get("similarity").and_then(Value::as_f64).unwrap_or(0.8) as f32;
    let all: Vec<PhotoId> = s.catalog.photos().filter(|q| q.in_library()).map(|q| q.id).collect();
    compute_signatures(s, std::iter::once(id).chain(all.iter().copied()));
    let sig = |s: &mut Session, id: PhotoId| -> Option<[f32; 64]> {
        let key = s.catalog.photo(id).map(|p| crate::media::content_key(p))?;
        if let Some(v) = s.signatures.get(&key) {
            return Some(*v);
        }
        let src = s.source_now(id, crate::media::SourceLevel::Thumb).ok()?;
        let v = lcc_pipeline::cull::signature(&src);
        s.signatures.insert(key, v);
        Some(v)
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
    Ok(json!({"photos": hits.iter().map(|(i, v)| json!({"id": i.0, "similarity": (v * 1000.0).round() / 1000.0})).collect::<Vec<_>>()}))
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
            "{id?, similarity?: 0..1 (0.8), filter?: bool (true)}: photos that look like the active one (composition and tones), most similar first; filters the view to them (Clear Filters to go back) → {photos: [{id, similarity}]}",
            always,
            find_similar
        ),
        cmd!(
            "photo.analyze",
            "Assisted Culling",
            [],
            None,
            "{ids?, rejectBelow?: sharpness 0..100, pickBest?: bool, applyRatings?: bool, applyFlags?: bool, burstGap?: seconds 0..86400 (10), similarity?: 0..1 (0.93)}: score the selected photos (else all in view) for focus (0..100), clipping, classical aesthetic and eyes-open when the face model is installed and finds a face (otherwise `eyesOpen` is null and `eyesUnavailable` says why); group look-alike shots (signature similarity at least `similarity`) taken at most `burstGap` seconds apart and mark the sharpest of each; suggest 1–5 stars (none when a measure is not a number) and a Pick / Reject flag from the scores (issue #489: focus, exposure and quality together), and with `applyRatings` / `applyFlags` write them onto photos the user has not rated or flagged themselves; optionally reject blurry photos and pick each group's best; one undo step → {photos: [{id, sharpness, clipped, group, best, eyesOpen: number | null, aesthetic, cullScore: number | null, suggestedStars: number | null, suggestedFlag: pick | reject | \"\"}], groups, rejected, picked, rated, flagged, failed, eyesUnavailable: null | {reason: modelNotInstalled|modelUnusable|detectFailed, message, photos} (null when the eyes were measured or no photo had a face; `photos`: those whose eyes went unmeasured)}",
            always,
            analyze
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::{EyesGap, EyesGapRun, note_eyes};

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
}
