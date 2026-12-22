//! What changes a photo record's `fp` (`lcc_catalog::record::fp`) and what does not, through the app's own code paths.
//!
//! An import stores the `fp` of each photo it added or updated and compares it with the live record later, to tell a
//! photo the user changed since from one that the app only touched. The record holds `develop` outside that comparison
//! because the app rewrites it by itself: the writers below are the ones the design names, each run through the real
//! function that lands its result (not an op written by hand), and the ones that are a user's action, which must change
//! the hash.

use std::sync::Arc;

use lcc_catalog::record::fp;
use lcc_catalog::{HistoryStep, Op, PhotoId, Source};
use lcc_develop::{AnalysisFrame, DevelopSettings, SegMask, SkinAnalysis, SkinFace, Upright};
use lcc_geom::Orientation;
use serde_json::json;

use crate::Session;
use crate::media::SourceLevel;

fn hash(s: &Session, id: PhotoId) -> u64 {
    fp(s.catalog.photo(id).unwrap()).unwrap()
}

fn develop(s: &Session, id: PhotoId) -> Arc<DevelopSettings> {
    s.catalog.photo(id).unwrap().develop.clone()
}

/// The active demo photo, as an import leaves a photo that has edits: `edited` set and one History step.
fn imported(s: &mut Session, settings: DevelopSettings) -> PhotoId {
    let id = s.active().unwrap();
    let settings = Arc::new(settings);
    let edited = Some("2026-01-01T00:00:00".to_string());
    s.apply_unrecorded(Op::SetDevelop { id, settings: settings.clone(), label: "Import".into(), edited }).unwrap();
    s.apply_unrecorded(Op::SetHistory { id, history: vec![HistoryStep { label: "Import".into(), settings, batch: None }] }).unwrap();
    s.apply_unrecorded(Op::SetRating { id, rating: 3 }).unwrap();
    id
}

/// White posts on a dark wall, rolled by `roll` degrees, as photo `id`'s source.
fn posts(s: &mut Session, id: PhotoId, roll: f64) {
    let (w, h) = (600usize, 400usize);
    let (sn, cs) = roll.to_radians().sin_cos();
    let img = lcc_raster::Rgb32f::from_fn(w, h, |x, y| {
        let (dx, dy) = (x as f64 - 300.0, y as f64 - 200.0);
        let u = dx * cs + dy * sn;
        if (u + 1000.0).rem_euclid(110.0) < 22.0 { [0.9; 3] } else { [0.08; 3] }
    });
    let img = Arc::new(img);
    s.media.insert(id, SourceLevel::Thumb, img.clone());
    s.media.insert(id, SourceLevel::Preview, img);
}

// ---- the automatic writers: the hash stays

#[test]
fn the_background_upright_analysis_leaves_fp_alone_and_a_users_click_changes_it() {
    // an imported photo whose settings ask for Upright (Lightroom's mode) and hold no correction yet
    let mut d = DevelopSettings::default();
    d.geometry.upright = Upright::Vertical;
    let mut s = Session::with_demo();
    let id = imported(&mut s, d);
    posts(&mut s, id, 2.0);
    let before = hash(&s, id);
    assert!(develop(&s, id).geometry.upright_transform.is_none());
    // what runs after a commit that left the photo with the mode and no correction: the real analysis and landing
    let settings = develop(&s, id);
    let edited = s.catalog.photo(id).unwrap().edited.clone();
    let undo = s.undo.len();
    s.upright_after(&Op::SetDevelop { id, settings, label: "Import".into(), edited });
    assert!(develop(&s, id).geometry.upright_transform.is_some(), "the analysis landed in `develop`");
    assert_eq!(s.undo.len(), undo, "and is no undo step");
    assert_eq!(hash(&s, id), before, "background Upright: `develop` changed, the record did not");
    // the same through the background worker, polled
    let mut s = Session::with_demo();
    s.upright_jobs.background = true;
    let mut d = DevelopSettings::default();
    d.geometry.upright = Upright::Vertical;
    let id = imported(&mut s, d);
    posts(&mut s, id, -3.0);
    let before = hash(&s, id);
    let (settings, edited) = (develop(&s, id), s.catalog.photo(id).unwrap().edited.clone());
    s.upright_after(&Op::SetDevelop { id, settings, label: "Import".into(), edited });
    let t0 = std::time::Instant::now();
    while s.upright_jobs.pending() > 0 {
        s.upright_poll();
        assert!(t0.elapsed().as_secs() < 60, "the analysis finishes");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(develop(&s, id).geometry.upright_transform.is_some());
    assert_eq!(hash(&s, id), before, "worker Upright: the same");
    // a user's click on Upright is an edit: `edited` now, a History step
    let mut s = Session::with_demo();
    let id = imported(&mut s, DevelopSettings::default());
    posts(&mut s, id, 2.0);
    let before = hash(&s, id);
    s.execute("geometry.upright", &json!({"mode": "vertical"})).unwrap();
    assert_ne!(hash(&s, id), before, "the user's Upright click changes the record");
}

fn skin_found(d: &DevelopSettings) -> SkinAnalysis {
    let side = 64;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f64 / side as f64, (i / side) as f64 / side as f64);
            if (x - 0.5).hypot(y - 0.5) < 0.3 { 12.0 } else { -12.0 }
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

fn teeth_found() -> lcc_develop::RetouchAnalysis {
    let side = 64;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f64 / side as f64, (i / side) as f64 / side as f64);
            if (x - 0.5).hypot(y - 0.5) < 0.2 { 12.0 } else { -12.0 }
        })
        .collect();
    lcc_develop::RetouchAnalysis {
        orientation: Orientation::Normal,
        frame: AnalysisFrame::Photo,
        masks: vec![lcc_develop::RetouchMask { part: lcc_develop::RetouchPart::Teeth, person: 0, seg: Some(SegMask::from_logits(side, &logits)) }],
    }
}

#[test]
fn find_skin_and_find_retouch_parts_leave_fp_alone() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("skin.smooth", &json!({})).unwrap();
    s.execute("retouch.set", &json!({"section": "teeth", "whiten": 40})).unwrap();
    let before = hash(&s, id);
    let history = s.catalog.photo(id).unwrap().history.clone();
    // the landing of what the models found, as `skin.find`, the background scan and Auto Find do it
    let a = skin_found(&develop(&s, id));
    s.store_skin_analysis(id, &a).unwrap();
    assert!(develop(&s, id).skin_analysis.is_some(), "the analysis is in `develop`");
    assert_eq!(hash(&s, id), before, "Find Skin");
    s.store_retouch_analysis(id, &teeth_found()).unwrap();
    assert!(develop(&s, id).retouch_analysis.is_some());
    assert_eq!(hash(&s, id), before, "Find Retouch Parts");
    assert_eq!(s.catalog.photo(id).unwrap().history, history, "and no History step holds a copy");
    // `skin.find` and `retouch.find` first forget what was found, also without a change of the record
    let mut d = (*develop(&s, id)).clone();
    d.skin_analysis = None;
    let edited = s.catalog.photo(id).unwrap().edited.clone();
    s.apply_unrecorded(Op::SetDevelop { id, settings: Arc::new(d), label: "Find Skin".into(), edited }).unwrap();
    assert_eq!(hash(&s, id), before, "forgetting what was found");
}

#[test]
fn merged_background_results_leave_fp_alone_unless_told_to_touch_the_date_or_a_history_step_holds_it() {
    let patch = |d: &mut DevelopSettings| {
        if d.light.highlights != 0.0 {
            return false;
        }
        d.light.highlights = -33.0;
        true
    };
    // the photo's History does not hold the field the result fills: only `develop` takes it
    let mut s = Session::with_demo();
    let mut d = DevelopSettings::default();
    d.light.highlights = 1.0; // (in the one step, so that the patch finds nothing to do there)
    let id = imported(&mut s, d.clone());
    let mut cur = d;
    cur.light.highlights = 0.0;
    s.apply_unrecorded(Op::SetDevelop { id, settings: Arc::new(cur), label: "Edit".into(), edited: Some("2026-01-01T00:00:00".into()) }).unwrap();
    let before = hash(&s, id);
    assert!(s.merge_background(id, "AI Masks", false, &patch).unwrap());
    assert_eq!(develop(&s, id).light.highlights, -33.0);
    assert_eq!(hash(&s, id), before, "merged into `develop` only");
    // told to touch the date (an AI mask's selection): `edited` is now, so the record changed
    let mut s2 = Session::with_demo();
    let id2 = imported(&mut s2, DevelopSettings::default());
    let before2 = hash(&s2, id2);
    assert!(s2.merge_background(id2, "AI Masks", true, &patch).unwrap());
    assert_ne!(hash(&s2, id2), before2, "touch_edited: the photo counts as edited now");
    // FINDING: `merge_background` also puts the result into every History step that holds the same thing, and `history`
    // is a compared field: a photo whose History steps hold what the result fills reads as changed
    let mut s3 = Session::with_demo();
    let id3 = imported(&mut s3, DevelopSettings::default());
    let before3 = hash(&s3, id3);
    assert!(s3.merge_background(id3, "AI Masks", false, &patch).unwrap());
    assert_ne!(s3.catalog.photo(id3).unwrap().history, vec![], "(the step was patched too)");
    assert_ne!(hash(&s3, id3), before3, "a merged result that lands in History changes the record");
    // `merge_derived` (the skin and retouch results) never writes History
    let mut s4 = Session::with_demo();
    let id4 = imported(&mut s4, DevelopSettings::default());
    let before4 = hash(&s4, id4);
    assert!(s4.merge_derived(id4, "Find Skin", &patch).unwrap());
    assert_eq!(hash(&s4, id4), before4, "merge_derived leaves History out");
}

// ---- the lens refresh

fn lens() -> lcc_develop::EmbeddedLens {
    lcc_develop::EmbeddedLens {
        warp: Some(lcc_develop::EmbeddedWarp { planes: [[1.0, -0.1, 0.03, 0.0, 0.0, 0.0]; 3], ..Default::default() }),
        vignette: None,
        stages: Default::default(),
        on_by_default: false,
    }
}

fn nef(s: &mut Session) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let mut p = lcc_catalog::Photo::new(id, Source::File { path: "/x/a.dng".into() }, "a.dng", "DNG", 8, 6, "2026-10-06T00:00:00");
    p.rating = 2;
    p.meta.keywords = vec!["pier".into()];
    s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

#[test]
fn the_lens_refresh_leaves_fp_alone_and_dropping_a_wrong_stand_in_changes_it() {
    // a photo that gains lens data and is still as imported: the correction is turned on in `develop`, as import would
    let mut s = Session::new();
    let id = nef(&mut s);
    let before = hash(&s, id);
    let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
    let ops = crate::cmd::convert::lens_ops(id, s.catalog.photo(id).unwrap(), &info);
    assert!(ops.iter().any(|op| matches!(op, Op::SetDevelop { .. })), "the switch is turned on: {ops:?}");
    s.apply_unrecorded(Op::Batch { ops }).unwrap();
    assert!(s.catalog.photo(id).unwrap().embedded_lens.is_some() && develop(&s, id).optics.lens_profile);
    assert_eq!(hash(&s, id), before, "the lens refresh");
    // a stand-in that the file does not bear out is dropped everywhere the switch was copied: History is rewritten
    let mut s = Session::new();
    let id = nef(&mut s);
    let mut on = DevelopSettings::default();
    on.optics.lens_profile = true;
    let on = Arc::new(on);
    s.apply_unrecorded(Op::SetEmbeddedLens { id, lens: Some(Box::new(crate::files::unread_camera_lens())) }).unwrap();
    s.apply_unrecorded(Op::SetDevelop { id, settings: on.clone(), label: "Import".into(), edited: None }).unwrap();
    s.apply_unrecorded(Op::SetHistory { id, history: vec![HistoryStep { label: "Import".into(), settings: on, batch: None }] }).unwrap();
    let before = hash(&s, id);
    let info = crate::media::ProbeInfo { embedded_lens: None, ..Default::default() };
    let ops = crate::cmd::convert::lens_ops(id, s.catalog.photo(id).unwrap(), &info);
    assert!(ops.iter().any(|op| matches!(op, Op::SetHistory { .. })), "{ops:?}");
    s.apply_unrecorded(Op::Batch { ops }).unwrap();
    assert!(!develop(&s, id).optics.lens_profile);
    assert_ne!(hash(&s, id), before, "drop_stand_in_ops rewrites History: the photo reads as changed (the safe direction)");
}

// ---- the user's actions that take `edited` from elsewhere

#[test]
fn set_copy_as_original_changes_the_hash_of_both_photos() {
    let mut s = Session::with_demo();
    let master = imported(&mut s, DevelopSettings::default());
    s.execute("photo.virtualCopy", &json!({"ids": [master.0]})).unwrap();
    let copy = s.active().unwrap();
    assert_ne!(copy, master);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
    let (m0, c0) = (hash(&s, master), hash(&s, copy));
    s.execute("photo.setCopyAsOriginal", &json!({"id": copy.0})).unwrap();
    assert_ne!(hash(&s, master), m0, "the master carries the copy's edit now");
    assert_ne!(hash(&s, copy), c0, "and the copy the master's");
}

// ---- an edit undone

#[test]
fn an_edit_undone_back_to_the_imported_state_compares_equal_and_a_history_step_does_not() {
    let mut s = Session::with_demo();
    let id = imported(&mut s, DevelopSettings::default());
    let before = hash(&s, id);
    let ph = |s: &Session| {
        let p = s.catalog.photo(id).unwrap();
        (p.edited.clone(), p.history.len(), p.history_cursor)
    };
    let imported_state = ph(&s);
    assert_eq!(imported_state, (Some("2026-01-01T00:00:00".to_string()), 1, None));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.8})).unwrap();
    assert_ne!(hash(&s, id), before, "an edit changes the record");
    assert_ne!(ph(&s), imported_state);
    // Undo: `develop`, `edited` and the History are put back by the op's inverse
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(ph(&s), imported_state, "edited, history and the cursor are as imported");
    assert_eq!(hash(&s, id), before, "so the record compares equal");
    // going back through the History panel instead leaves the steps listed and the cursor on one of them
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.8})).unwrap();
    s.execute("history.previous", &json!({})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.history_cursor, Some(0), "History keeps the later step and the cursor says where the photo is");
    assert_eq!(p.history.len(), 2);
    assert_ne!(hash(&s, id), before, "which is not the imported record: it reads as changed (the safe direction)");
}

// ---- after the writer, a restore (the whole path: pack, change, merge, replace)

#[test]
fn a_photo_only_the_app_touched_is_restored_and_one_the_user_edited_is_found_changed() {
    let mut d = DevelopSettings::default();
    d.geometry.upright = Upright::Vertical;
    let mut s = Session::with_demo();
    let id = imported(&mut s, d);
    posts(&mut s, id, 2.0);
    let stored_fp = hash(&s, id);
    let before_image = (**s.catalog.photo(id).unwrap()).clone();
    // the app's own analysis lands
    let (settings, edited) = (develop(&s, id), s.catalog.photo(id).unwrap().edited.clone());
    s.upright_after(&Op::SetDevelop { id, settings, label: "Import".into(), edited });
    assert_eq!(hash(&s, id), stored_fp, "not changed since");
    // a restore puts the before-image back through remove and add: `develop` is the before-image's, without the analysis
    let current = (**s.catalog.photo(id).unwrap()).clone();
    let merged = lcc_catalog::record::restored(&before_image, &current).unwrap();
    let op = s.catalog.replace_photo_ops(merged).unwrap();
    s.apply_unrecorded(op).unwrap();
    assert_eq!(**s.catalog.photo(id).unwrap(), before_image);
    // the user then edits: changed since
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.3})).unwrap();
    assert_ne!(hash(&s, id), stored_fp);
}

// ---- automatic versions

#[test]
fn an_automatic_version_leaves_fp_alone_and_one_the_user_renamed_or_updated_changes_it() {
    let new_session = || {
        let mut s = Session::with_demo();
        let mut d = DevelopSettings::default();
        d.light.exposure = 0.4;
        let id = imported(&mut s, d);
        s.catalog.photo(id).map(|_| ()).unwrap();
        // the user changes the settings and leaves the photo: the app keeps an automatic version of the edited state
        s.apply_unrecorded(Op::SetDevelop {
            id,
            settings: Arc::new({
                let mut e = DevelopSettings::default();
                e.light.exposure = 0.6;
                e
            }),
            label: "Edit".into(),
            edited: Some("2026-01-01T00:00:00".into()),
        })
        .unwrap();
        (s, id)
    };
    // leaving the photo adds the automatic version (the real function): not a change of the record
    let (mut s, id) = new_session();
    let before = hash(&s, id);
    s.auto_version(id);
    let versions = s.catalog.photo(id).unwrap().versions.clone();
    assert_eq!(versions.len(), 1);
    assert!(versions[0].auto, "an automatic version");
    assert_eq!(hash(&s, id), before, "looking at an imported photo and moving on is not a change");
    // the user renames it (the real command): it is theirs now, and the record changed
    s.execute("version.rename", &json!({"index": 0, "name": "Mine"})).unwrap();
    assert!(!s.catalog.photo(id).unwrap().versions[0].auto);
    assert_ne!(hash(&s, id), before, "a renamed automatic version counts");
    // the user brings it up to date with the current settings (the real command)
    let (mut s, id) = new_session();
    let before = hash(&s, id);
    s.auto_version(id);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.9})).unwrap();
    let mid = hash(&s, id);
    s.execute("version.update", &json!({"index": 0})).unwrap();
    assert!(!s.catalog.photo(id).unwrap().versions[0].auto);
    assert_ne!(hash(&s, id), mid, "an updated automatic version counts");
    assert_ne!(mid, before);
}
