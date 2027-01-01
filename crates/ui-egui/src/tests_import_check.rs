//! The import review opens from the file list and checks the files in the background
//! ([`crate::import_check`]): what that must never get wrong.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::import::ImportDialog;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-import-check-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card")).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_png(path: &str, width: usize, seed: u8) {
    let data: Vec<[u8; 4]> = (0..width * 16).map(|i| [(i % width * 9) as u8, (i / width * 13) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width, height: 16, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A catalog with `a.png`, and a card with a copy of it and a new photo. Whole reads of the card
/// wait while the returned gate is shut, so a test meets the check running.
fn card(dir: &Scratch) -> (Headless, Arc<AtomicBool>) {
    write_png(&dir.path("a.png"), 24, 1);
    std::fs::copy(dir.path("a.png"), dir.path("card/a-copy.png")).unwrap();
    write_png(&dir.path("card/c.png"), 40, 3);
    let mut session = lcc_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [dir.path("a.png")]})).unwrap();
    let shut = Arc::new(AtomicBool::new(true));
    let (gate, inner) = (shut.clone(), session.media.file_probe.clone().unwrap());
    session.media.file_probe = Some(Arc::new(move |path: &str| {
        while gate.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        inner(path)
    }));
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    h.app.run("file.addPhotos", json!({"paths": [dir.path("card")]})).unwrap();
    assert!(h.step_until(T, |h| review(h).is_some()), "the review opens while the check waits");
    (h, shut)
}

fn review(h: &Headless) -> Option<&ImportDialog> {
    match &h.app.ui.dialog {
        Some(Dialog::Import { opts }) => Some(opts),
        _ => None,
    }
}

#[test]
fn importing_early_skips_the_real_duplicate_and_imports_the_new_photo() {
    let dir = Scratch::new("early");
    let (mut h, shut) = card(&dir);
    let d = review(&h).unwrap().clone();
    assert!(d.candidates.iter().all(|c| c.duplicate.is_none()) && d.checked == [true, true], "nothing is known yet: all ticked");
    crate::import::start(&mut h.app, &d).unwrap();
    h.app.ui.dialog = None;
    shut.store(false, Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    let mut names: Vec<String> = h.app.session.catalog.photos().map(|p| p.file_name.clone()).collect();
    names.sort();
    assert_eq!(names, ["a.png", "c.png"]);
    let report = h.app.import_report.as_ref().expect("a report lists what was skipped");
    let skipped: Vec<&std::path::Path> =
        report.groups.iter().filter(|g| g.kind == crate::import_report::Kind::Duplicate).flat_map(|g| &g.photos).map(|p| p.0.as_ref()).collect();
    assert_eq!(skipped, [std::path::Path::new(&dir.path("card/a-copy.png"))]);
}

#[test]
fn a_confirmed_duplicate_is_unticked_and_marked() {
    let dir = Scratch::new("confirm");
    let (mut h, shut) = card(&dir);
    let rows = |h: &Headless| h.app.session.activity.list().iter().filter(|t| t.label == "Scanning folder").count();
    assert_eq!(rows(&h), 1, "the running check has a row in the activity stack");
    shut.store(false, Ordering::Relaxed);
    assert!(h.step_until(T, |h| !crate::import_check::busy(&h.app)));
    h.step();
    assert_eq!(rows(&h), 0, "and none once it has finished");
    // the mark names the file: German has another word for the Duplicate command
    h.app.ui.language = crate::i18n::Locale::De;
    h.step();
    let painted = h.painted_text();
    h.app.ui.language = crate::i18n::Locale::En;
    h.step();
    assert!(painted.iter().any(|t| t == "Duplikat"), "{painted:?}");
    let d = review(&h).unwrap();
    let by_name: Vec<_> = d.candidates.iter().zip(&d.checked).map(|(c, on)| (c.name.as_str(), c.duplicate.as_deref(), *on)).collect();
    assert_eq!(by_name, [("a-copy.png", Some("content"), false), ("c.png", None, true)]);
    // already marked before Import was pressed: not handed to the import, and no report for it
    let d = d.clone();
    crate::import::start(&mut h.app, &d).unwrap();
    h.app.ui.dialog = None;
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    assert!(h.app.import_report.is_none(), "no report");
}

/// Another library opened while the check runs: nothing of it reaches the new one.
#[test]
fn results_of_another_library_are_dropped() {
    let dir = Scratch::new("switch");
    let (mut h, shut) = card(&dir);
    h.app.session.open_library(dir.0.join("other"), false).unwrap();
    shut.store(false, Ordering::Relaxed);
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(10));
        h.step();
    }
    assert!(h.app.import_check.is_none(), "the check is gone");
    assert!(h.app.session.import_probes.is_empty(), "and left nothing behind");
}

/// Decision: a box the user ticked loses its tick only when the file is a confirmed duplicate; one
/// the user unticked stays unticked, whatever "Don't Import Suspected Duplicates" does.
#[test]
fn boxes_set_by_hand_survive_the_check() {
    let candidate = |n: &str| lcc_engine::import::ImportCandidate { path: n.into(), name: n.into(), ..Default::default() };
    let mut d = ImportDialog::new(["a", "b", "c", "d"].map(candidate).to_vec());
    d.click(0, false); // unticked by hand
    d.click(1, false);
    d.click(1, false); // ticked by hand
    for i in 0..3 {
        d.confirm_duplicate(i, None, false);
    }
    assert_eq!(d.checked, [false, false, false, true]);
    d.set_skip_duplicates(false);
    assert_eq!(d.checked, [false, true, true, true], "importing duplicates again ticks them, not the unticked one");
    d.set_skip_duplicates(true);
    assert_eq!(d.checked, [false, false, false, true]);
}

/// The card taken out while the files are read: the review keeps answering, says how many files
/// were not checked, and marks none of them.
#[test]
fn a_source_that_disappears_during_the_check_sets_no_marks() {
    let dir = Scratch::new("gone");
    let (mut h, shut) = card(&dir);
    // wait for the check to reach the read the gate holds
    assert!(h.step_until(T, |h| crate::import_check::progress(&h.app).is_some_and(|p| p.full_total == 1)));
    std::fs::remove_dir_all(dir.path("card")).unwrap();
    for _ in 0..5 {
        h.step();
    }
    shut.store(false, Ordering::Relaxed);
    assert!(h.step_until(T, |h| !crate::import_check::busy(&h.app)));
    h.step();
    let d = review(&h).expect("the review stays open");
    assert_eq!(d.checked, [true, true]);
    assert!(d.candidates.iter().all(|c| c.duplicate.is_none()), "nothing is marked");
    let painted = h.painted_text().join("\n");
    assert!(painted.contains("The source is no longer available. Not checked: 1 files."), "{painted}");
}

/// A card with four photos the library knows and one new one (`n.png`). `k1` and `k2` were added
/// from the card itself, so the review opens knowing they are in Recently Deleted; `u1` and `u2`
/// were moved there, so only the check (held back by the shut gate) can tell. "Leave them" is
/// chosen. Returns the ids of `k1`, `k2`, `u1`, `u2`.
fn deleted_card(dir: &Scratch) -> (Headless, Arc<AtomicBool>, [u64; 4]) {
    std::fs::create_dir_all(dir.path("old")).unwrap();
    let from = ["card/k1.png", "card/k2.png", "old/u1.png", "old/u2.png"].map(|p| dir.path(p));
    let mut session = lcc_engine::Session::new().with_fs();
    let ids = [0, 1, 2, 3].map(|i| {
        write_png(&from[i], 24 + 8 * i, i as u8 + 1);
        let r = session.execute("library.import", &json!({"paths": [from[i]]})).unwrap();
        r["imported"][0].as_u64().unwrap()
    });
    session.execute("photo.delete", &json!({"ids": ids})).unwrap();
    std::fs::rename(&from[2], dir.path("card/u1.png")).unwrap();
    std::fs::rename(&from[3], dir.path("card/u2.png")).unwrap();
    write_png(&dir.path("card/n.png"), 72, 9);
    let shut = Arc::new(AtomicBool::new(true));
    let (gate, inner) = (shut.clone(), session.media.file_probe.clone().unwrap());
    session.media.file_probe = Some(Arc::new(move |path: &str| {
        while gate.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        inner(path)
    }));
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    h.app.run("file.addPhotos", json!({"paths": [dir.path("card")]})).unwrap();
    assert!(h.step_until(T, |h| review(h).is_some()), "the review opens while the check waits");
    let d = dialog(&mut h);
    assert_eq!(names(d), ["k1.png", "k2.png", "n.png", "u1.png", "u2.png"]);
    assert_eq!(d.trashed, [true, true, false, false, false], "only the card's own records are known yet");
    d.set_on_deleted("");
    assert_eq!(d.checked, [false, false, true, true, true]);
    (h, shut, ids)
}

fn dialog(h: &mut Headless) -> &mut ImportDialog {
    match &mut h.app.ui.dialog {
        Some(Dialog::Import { opts }) => opts,
        _ => panic!("no import review"),
    }
}

fn names(d: &ImportDialog) -> Vec<&str> {
    d.candidates.iter().map(|c| c.name.as_str()).collect()
}

/// Press Import, let the reads go, and say which of `ids` are still in Recently Deleted.
fn import_and_still_deleted(h: &mut Headless, shut: &AtomicBool, ids: [u64; 4]) -> [bool; 4] {
    let d = dialog(h).clone();
    crate::import::start(&mut h.app, &d).unwrap();
    h.app.ui.dialog = None;
    shut.store(false, Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.import.is_none()));
    assert!(h.app.session.catalog.photos().any(|p| p.file_name == "n.png" && !p.deleted), "the new photo came in");
    ids.map(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().deleted)
}

#[test]
fn early_import_restores_only_the_deleted_photo_that_was_ticked() {
    let dir = Scratch::new("restore-one");
    let (mut h, shut, ids) = deleted_card(&dir);
    dialog(&mut h).click(0, false);
    assert_eq!(import_and_still_deleted(&mut h, &shut, ids), [false, true, true, true]);
}

#[test]
fn early_import_after_the_type_toggle_restores_nothing() {
    let dir = Scratch::new("restore-type");
    let (mut h, shut, ids) = deleted_card(&dir);
    let d = dialog(&mut h);
    d.check_type("PNG", false);
    d.check_type("PNG", true);
    assert_eq!(d.checked, [false, false, true, true, true]);
    let changed = d.touched.keys().copied().collect::<Vec<_>>();
    assert_eq!(import_and_still_deleted(&mut h, &shut, ids), [true, true, true, true]);
    assert_eq!(changed, [2, 3, 4], "only the boxes it changed");
}

#[test]
fn a_tick_set_before_a_photo_was_known_deleted_does_not_restore_it() {
    for wait_for_check in [false, true] {
        let dir = Scratch::new(if wait_for_check { "tick-late" } else { "tick-early" });
        let (mut h, shut, ids) = deleted_card(&dir);
        let d = dialog(&mut h);
        d.click(3, false);
        d.click(3, false);
        assert!(d.checked[3]);
        if wait_for_check {
            shut.store(false, Ordering::Relaxed);
            assert!(h.step_until(T, |h| !crate::import_check::busy(&h.app)));
            assert_eq!(dialog(&mut h).checked, [false, false, true, false, false], "found deleted: unticked");
        }
        assert_eq!(import_and_still_deleted(&mut h, &shut, ids), [true, true, true, true], "waited: {wait_for_check}");
    }
}

/// Check All, Shift-click and changing the choice, on files known to be deleted.
#[test]
fn only_ticks_on_known_deleted_files_are_restores() {
    let candidate = |n: &str| lcc_engine::import::ImportCandidate { path: n.into(), name: n.into(), ..Default::default() };
    let mut d = ImportDialog::new(["a", "b", "c"].map(candidate).to_vec());
    d.set_trashed(vec![false, true, false]);
    d.set_on_deleted("");
    d.click(0, false);
    d.click(2, true); // unticks a to c
    d.click(0, false);
    d.click(2, true); // ticks a to c: b is picked with the rest, as after a finished scan
    assert_eq!(d.restore.iter().copied().collect::<Vec<_>>(), [1]);
    d.check_all();
    assert!(d.restore.is_empty() && d.checked == [true, false, true]);
    d.click(1, false);
    d.set_on_deleted("restore");
    d.set_on_deleted("");
    assert!(d.restore.is_empty() && d.checked == [true, false, true]);
}

/// A panic in the check's reads: the check still ends, with its progress line and activity row.
#[test]
fn a_panic_in_the_check_ends_it() {
    let dir = Scratch::new("panic");
    write_png(&dir.path("a.png"), 24, 1);
    std::fs::copy(dir.path("a.png"), dir.path("card/a-copy.png")).unwrap();
    let mut session = lcc_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [dir.path("a.png")]})).unwrap();
    session.media.file_probe = Some(Arc::new(|_: &str| panic!("a read that panics (test)")));
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    h.app.run("file.addPhotos", json!({"paths": [dir.path("card")]})).unwrap();
    assert!(h.step_until(T, |h| review(h).is_some()));
    assert!(h.step_until(T, |h| !crate::import_check::busy(&h.app)), "the check ends");
    h.step();
    assert_eq!(h.app.session.activity.list().iter().filter(|t| t.label == "Scanning folder").count(), 0);
    let painted = h.painted_text().join("\n");
    assert!(!painted.contains("Checking for duplicates") && !painted.contains("Duplicates found during import"), "{painted}");
    let d = review(&h).expect("the review stays open");
    assert!(d.checked == [true] && d.candidates[0].duplicate.is_none(), "the file is not marked");
}
