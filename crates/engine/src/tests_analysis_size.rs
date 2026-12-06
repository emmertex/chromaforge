//! What the models find about a photo (a Smooth Skin or Retouch analysis, a few hundred KB) is kept once per photo, never
//! copied into its History steps or Versions: 50 steps meant 50 copies in every record written (3.5 MB a record), and a
//! 748-photo library grew from 106 MB to 852 MB in 25 minutes while the skin was found for every photo.

use std::sync::Arc;

use lcc_catalog::{HistoryStep, Op, PhotoId};
use lcc_develop::{AnalysisFrame, SegMask, SkinAnalysis, SkinFace, controls};
use serde_json::json;

use crate::Session;

/// A demo session without any AI models (an empty models folder), Smooth Skin on for the active photo.
fn skin_session() -> (Session, PhotoId, std::path::PathBuf) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("lc-analysis-size-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(dir.clone());
    let id = s.active().unwrap();
    s.execute("skin.set", &json!({"amount": 40, "area": "face"})).unwrap();
    (s, id, dir)
}

/// An analysis for the photo's Smooth Skin that does not compress (noise): its size is the point.
fn noisy_analysis(s: &Session, id: PhotoId) -> SkinAnalysis {
    let d = s.develop_of(id).unwrap();
    let side = 192;
    let mut x = 0x9e37_79b9_u32;
    let logits: Vec<f32> = (0..side * side)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as f32 / 255.0 * 24.0 - 12.0
        })
        .collect();
    SkinAnalysis {
        area: d.skin.area,
        person: d.skin.person,
        orientation: d.orientation,
        frame: AnalysisFrame::Photo,
        seg: SegMask::from_logits(side, &logits),
        faces: vec![SkinFace { x: 0.5, y: 0.5, eyes: 0.1 }],
    }
}

/// Give the photo `n` History steps (each its own exposure), as a long editing session leaves it.
fn long_history(s: &mut Session, id: PhotoId, n: usize) {
    let d = s.develop_of(id).unwrap();
    let steps: Vec<HistoryStep> = (0..n)
        .map(|i| {
            let mut x = (*d).clone();
            controls::set(&mut x, "light.exposure", i as f64 / 100.0);
            HistoryStep { label: format!("Step {i}"), settings: Arc::new(x), batch: None }
        })
        .collect();
    s.apply_unrecorded(Op::SetHistory { id, history: steps }).unwrap();
}

/// The bytes the ops logged since `from` take in the catalog's op log.
fn logged_bytes(s: &Session, from: usize) -> usize {
    s.pending_log.iter().skip(from).map(|op| serde_json::to_vec(op).unwrap().len()).sum()
}

#[test]
fn fifty_history_steps_and_one_skin_result_write_one_analysis_not_fifty() {
    let (mut s, id, dir) = skin_session();
    long_history(&mut s, id, 50);
    let a = noisy_analysis(&s, id);
    let one = serde_json::to_vec(&a).unwrap().len();
    assert!(one > 20_000, "the stand-in is big enough to measure ({one} B)");
    let from = s.pending_log.len();
    s.store_skin_analysis(id, &a).unwrap();
    let written = logged_bytes(&s, from);
    assert!(written > one / 2, "the settings take it ({written} B written for {one} B)");
    assert!(written < one + one / 2, "one copy goes to the log, not one per History step ({written} B written for {one} B)");
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.skin_analysis.as_ref(), Some(&a));
    assert_eq!(p.history.len(), 50);
    assert!(p.history.iter().all(|st| !st.settings.holds_analyses()), "no step holds a copy");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_edit_pushes_a_step_without_the_analysis_and_the_photo_keeps_it() {
    let (mut s, id, dir) = skin_session();
    let a = noisy_analysis(&s, id);
    s.store_skin_analysis(id, &a).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.skin_analysis.as_ref(), Some(&a), "the photo keeps what was found");
    let last = p.history.last().unwrap();
    assert_eq!(controls::get(&last.settings, "light.exposure"), Some(0.5));
    assert!(!last.settings.holds_analyses(), "its newest step holds none");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn going_to_a_history_step_keeps_the_skin_found_while_it_still_fits() {
    let (mut s, id, dir) = skin_session();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let a = noisy_analysis(&s, id);
    s.store_skin_analysis(id, &a).unwrap();
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 20.0})).unwrap();
    let steps = s.catalog.photo(id).unwrap().history.len();
    assert!(steps >= 2);
    s.execute("history.restore", &json!({"index": steps - 2})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(controls::get(&p.develop, "light.contrast"), Some(0.0), "the earlier step's settings");
    assert_eq!(p.develop.skin_analysis.as_ref(), Some(&a), "the skin found for this photo is still there");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_automatic_version_keeps_no_analysis_and_is_not_repeated_for_it() {
    let (mut s, id, dir) = skin_session();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let a = noisy_analysis(&s, id);
    s.store_skin_analysis(id, &a).unwrap();
    s.auto_version(id);
    let versions = s.catalog.photo(id).unwrap().versions.clone();
    assert_eq!(versions.len(), 1);
    assert!(versions.iter().all(|v| !v.settings.holds_analyses()));
    s.auto_version(id);
    assert_eq!(s.catalog.photo(id).unwrap().versions.len(), 1, "the same look is not kept twice for an analysis");
    let _ = std::fs::remove_dir_all(&dir);
}
