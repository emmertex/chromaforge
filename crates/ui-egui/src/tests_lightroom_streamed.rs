//! The import of a Lightroom catalog into a library in a folder as the window runs it: its activity row, its questions and
//! their answers, the ways it ends, and the originals that wait for it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lcc_catalog::fault::{self, Action, Fault};
use lcc_catalog::{Op, PhotoId};
use lcc_engine::import_question::ImportQuestion;
use lcc_engine::lightroom_import::test_support::{leave_unfinished, refuse_image};
use lcc_engine::lightroom_import::{FORGET, IMPORT, START_OVER};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

#[path = "../../engine/src/lightroom_fixture.rs"]
#[allow(dead_code)]
pub(crate) mod fixture;

const T: Duration = Duration::from_secs(60);

struct Lib {
    root: lcc_testkit::TempDir,
    h: Headless,
}

fn window(root: &Path) -> Headless {
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(root.join("lib"), false).unwrap();
    let png = |img: &lcc_raster::Rgba8| {
        lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
    };
    let services = Services {
        png: Some(Box::new(png)),
        write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
        ..Default::default()
    };
    let mut h = Headless::new(LccApp::new(session, services), [1200.0, 800.0], 1.0);
    h.settle(T);
    h
}

fn lib(tag: &str) -> Lib {
    let root = lcc_testkit::TempDir::new(&format!("lcc-ui-lrstream-{tag}"));
    let h = window(&root);
    Lib { root, h }
}

/// A picture of the window for a person to look at, when the environment asks for pictures (`<PREFIX>_TEST_SHOTS=<folder>`).
fn shot(h: &mut Headless, name: &str) {
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        h.step();
        let at = Path::new(&p).join(format!("{name}.png"));
        let r = h.request("ui.screenshot", json!({"path": at.to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
}

fn of(path: &Path, more: Value) -> Value {
    let mut p = json!({"path": path.to_string_lossy()});
    p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    p
}

fn import(h: &mut Headless, path: &Path, more: Value) -> Value {
    h.app.run(IMPORT, of(path, more)).unwrap()
}

/// Until the task has ended.
#[track_caller]
fn ends(h: &mut Headless) {
    assert!(h.step_until(T, |h| h.app.lightroom.is_none()), "{:?}", h.app.run(IMPORT, json!({})));
    h.step();
}

#[track_caller]
fn question(h: &mut Headless) -> ImportQuestion {
    let up = |h: &Headless| matches!(h.app.ui.dialog, Some(Dialog::LightroomQuestion { counting: false, .. }));
    assert!(h.step_until(T, up), "no question: {:?}, {:?}", h.app.ui.dialog, h.app.lightroom_last);
    h.step();
    h.step();
    match &h.app.ui.dialog {
        Some(Dialog::LightroomQuestion { question, .. }) => (**question).clone(),
        d => panic!("{d:?}"),
    }
}

#[track_caller]
fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn photos(h: &Headless) -> usize {
    h.app.session.catalog.photos().filter(|p| !p.deleted).count()
}

fn unfinished(h: &Headless) -> usize {
    h.app.session.unfinished_imports().len()
}

fn row(h: &Headless) -> Option<lcc_engine::activity::TaskInfo> {
    h.app.session.activity.list().into_iter().find(|r| r.kind == "lightroom")
}

fn said(h: &Headless) -> String {
    h.app.ui.toast().map(|t| t.text.to_string()).unwrap_or_default()
}

fn painted(h: &Headless) -> String {
    h.painted_text().join("\n")
}

/// A catalog half imported: stopped at its third image, which the library refuses.
fn half(l: &mut Lib, name: &str, n: i64) -> PathBuf {
    let own = lcc_catalog::Source::File { path: "/mine/own.jpg".into() };
    let id = l.h.app.session.catalog.alloc_photo_id();
    let mine = lcc_catalog::Photo::new(id, own, "own.jpg", "JPG", 30, 20, "2026-01-01T00:00:00");
    l.h.app.session.commit("Add", Op::AddPhoto { photo: Box::new(mine) }).unwrap();
    let lr = fixture::catalog(&l.root, name, n);
    refuse_image(Some(3));
    import(&mut l.h, &lr, json!({}));
    ends(&mut l.h);
    refuse_image(None);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (3, 1), "{:?}", l.h.app.lightroom_last);
    lr
}

#[test]
fn an_import_reads_lands_and_tells() {
    let mut l = lib("whole");
    let lr = fixture::catalog(&l.root, "a", 12);
    let r = import(&mut l.h, &lr, json!({}));
    assert_eq!((&r["running"], &r["kind"]), (&json!(true), &json!("import")), "{r}");
    let (mut phases, mut figures) = (Vec::new(), Vec::new());
    while l.h.app.lightroom.is_some() {
        let status = l.h.app.run(IMPORT, json!({"status": true})).unwrap();
        let row = row(&l.h).expect("its row");
        assert!(row.cancellable, "at any time");
        let phase = status["phase"].as_str().unwrap().to_string();
        let doing = match phase.as_str() {
            "reading" => "Reading Lightroom catalog…",
            "importing" => "Adding Lightroom photos…",
            other => panic!("{other}"),
        };
        assert_eq!(row.detail, doing);
        if phase == "importing" {
            // the row and the status say the same
            assert_eq!((json!(row.done), json!(row.total)), (status["done"].clone(), status["total"].clone()), "{status}");
            figures.push((row.done, row.total));
        }
        if phases.last() != Some(&phase) {
            phases.push(phase);
        }
        l.h.step();
    }
    assert_eq!(phases, ["reading", "importing"]);
    assert!(figures.is_sorted() && figures.contains(&(0, 12)) && figures.contains(&(12, 12)), "{figures:?}");
    assert!(row(&l.h).is_none(), "the row goes with the task");
    assert_eq!((photos(&l.h), unfinished(&l.h)), (12, 0));
    assert_eq!(said(&l.h), "Lightroom import complete: 12 photos added");
    let last = l.h.app.lightroom_last.clone().unwrap();
    assert_eq!((&last["status"], &last["added"], &last["missingCount"]), (&json!("complete"), &json!(12), &json!(11)), "{last}");
    l.h.step();
    let text = painted(&l.h);
    assert!(text.contains("11 originals are missing") && text.contains("Collections added: 1.") && text.contains("Show in Library"), "{text}");
    shot(&mut l.h, "complete");
    click(&mut l.h, "button:dialogOk");
    assert_eq!(l.h.app.session.active().map(|id| json!(id.0)), Some(last["firstPhoto"].clone()));
}

/// Whatever the import had to do differently is pointed to, also when it is none of the figures: here a collection whose set
/// is missing, which comes in at the top level.
#[test]
fn the_result_names_the_file_when_there_is_something_in_it() {
    let mut l = lib("noted");
    let told = |l: &mut Lib| {
        ends(&mut l.h);
        let Some(Dialog::LightroomResult { details, .. }) = &l.h.app.ui.dialog else { panic!("{:?}", l.h.app.ui.dialog) };
        details.iter().any(|line| line.starts_with("What was left out or changed is listed in "))
    };
    let plain = fixture::catalog(&l.root, "a", 2);
    import(&mut l.h, &plain, json!({}));
    assert!(!told(&mut l));
    let moved = fixture::catalog_with(&l.root, "b", 2, |tables| {
        let albums = tables.iter_mut().find(|t| t.name == "AgLibraryCollection").unwrap();
        albums.rows[1][3] = fixture::Field::Integer(99);
    });
    l.h.app.ui.dialog = None;
    import(&mut l.h, &moved, json!({}));
    assert!(told(&mut l), "{:?}", l.h.app.lightroom_last);
    assert_eq!(l.h.app.lightroom_last.as_ref().unwrap()["exceptions"], 1);
}

#[test]
fn a_cancelled_reading_leaves_nothing() {
    let mut l = lib("cancel-read");
    let lr = fixture::catalog(&l.root, "a", 5);
    import(&mut l.h, &lr, json!({}));
    let id = row(&l.h).unwrap().id;
    l.h.app.session.activity.cancel(id).unwrap();
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (0, 0));
    assert_eq!(l.h.app.lightroom_last.as_ref().unwrap()["cancelled"], true);
    assert_eq!(said(&l.h), "Lightroom import cancelled");
    assert!(l.h.app.ui.dialog.is_none());
}

#[test]
fn a_cancelled_import_stays_and_is_continued_from_its_question() {
    let mut l = lib("cancel");
    let lr = fixture::catalog(&l.root, "a", 8);
    import(&mut l.h, &lr, json!({}));
    assert!(l.h.step_until(T, |h| photos(h) > 0 || h.app.lightroom.is_none()));
    let r = l.h.app.run(IMPORT, json!({"cancel": true})).unwrap();
    assert_eq!(r["cancelled"], true, "{r}");
    ends(&mut l.h);
    assert_eq!(unfinished(&l.h), 1, "{:?}", l.h.app.lightroom_last);
    assert!(said(&l.h).starts_with("Import cancelled."), "{}", said(&l.h));
    let last = l.h.app.lightroom_last.clone().unwrap();
    assert_eq!((&last["cancelled"], &last["errorKind"]), (&json!(true), &json!("importStopped")), "{last}");
    assert!(l.h.app.ui.dialog.is_none(), "whoever cancels is not asked at once");

    let r = import(&mut l.h, &lr, json!({}));
    assert_eq!(r, json!({"asked": true, "dialog": "lightroomQuestion"}));
    assert!(matches!(question(&mut l.h), ImportQuestion::Unfinished { imports, .. } if imports.len() == 1));
    let text = painted(&l.h);
    assert!(text.contains("It was cancelled.") && text.contains("a.lrcat"), "{text}");
    shot(&mut l.h, "unfinished");
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (8, 0));
}

#[test]
fn an_update_waits_for_its_yes_with_what_was_read() {
    let mut l = lib("update");
    let lr = fixture::catalog(&l.root, "a", 4);
    import(&mut l.h, &lr, json!({"wait": true}));
    l.h.app.ui.dialog = None;
    let id = l.h.app.session.catalog.photos().next().unwrap().id;
    l.h.app.session.commit("Rate", Op::SetRating { id, rating: 1 }).unwrap();
    let rating = |h: &Headless| h.app.session.catalog.photo(id).unwrap().rating;

    // closed without an answer: no
    import(&mut l.h, &lr, json!({"updateExisting": true}));
    assert!(matches!(question(&mut l.h), ImportQuestion::Import { update_existing: true, source_photos: 4, .. }));
    let status = l.h.app.run(IMPORT, json!({"status": true})).unwrap();
    assert_eq!((&status["phase"], &status["question"]["question"]), (&json!("asking"), &json!("import")), "{status}");
    shot(&mut l.h, "update");
    click(&mut l.h, "button:dialogCancel");
    ends(&mut l.h);
    assert_eq!(rating(&l.h), 1);
    assert_eq!(l.h.app.lightroom_last.as_ref().unwrap()["cancelled"], true);

    // cancelled from its row while it asks: no, and the question goes
    import(&mut l.h, &lr, json!({"updateExisting": true}));
    question(&mut l.h);
    let row = row(&l.h).unwrap().id;
    l.h.app.session.activity.cancel(row).unwrap();
    ends(&mut l.h);
    assert!(l.h.app.ui.dialog.is_none(), "{:?}", l.h.app.ui.dialog);
    assert_eq!(rating(&l.h), 1);

    // yes: it is not read again
    import(&mut l.h, &lr, json!({"updateExisting": true}));
    question(&mut l.h);
    std::fs::remove_file(&lr).unwrap();
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!(rating(&l.h), 3, "{:?}", l.h.app.lightroom_last);
    assert_eq!(said(&l.h), "Lightroom import complete: 0 photos added, 1 updated");
}

#[test]
fn a_question_waits_for_the_dialog_that_is_up() {
    let mut l = lib("behind");
    let lr = fixture::catalog(&l.root, "a", 2);
    l.h.app.ui.dialog = Some(Dialog::About);
    import(&mut l.h, &lr, json!({"updateExisting": true}));
    let asking = |h: &Headless| h.app.lightroom.as_ref().and_then(|t| t.streamed.as_ref()?.question()).is_some();
    assert!(l.h.step_until(T, asking));
    for _ in 0..5 {
        l.h.step();
    }
    assert!(matches!(l.h.app.ui.dialog, Some(Dialog::About)) && asking(&l.h), "it neither covers it nor gives up");
    l.h.app.ui.dialog = None;
    question(&mut l.h);
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!(photos(&l.h), 2);
}

#[test]
fn starting_over_counts_asks_and_begins_again() {
    let mut l = lib("over");
    let lr = half(&mut l, "a", 6);
    assert!(matches!(l.h.app.ui.dialog, Some(Dialog::LightroomStopped { .. })));
    l.h.app.ui.dialog = None;
    import(&mut l.h, &lr, json!({}));
    question(&mut l.h);
    click(&mut l.h, "button:lightroomStartOver-0");
    let ImportQuestion::Discard { counts, .. } = question(&mut l.h) else { panic!("another question") };
    assert_eq!(counts.photos_to_remove, 2);
    let text = painted(&l.h);
    assert!(text.contains("Photos removed from this catalog: 2.") && text.contains("Take Back and Import Again"), "{text}");
    shot(&mut l.h, "discard");
    assert_eq!(photos(&l.h), 3, "nothing went yet");
    // Return is not a yes to that
    l.h.request("ui.key", json!({"key": "Enter"}), T);
    l.h.step();
    assert_eq!((photos(&l.h), unfinished(&l.h)), (3, 1));
    if l.h.app.ui.dialog.is_none() {
        import(&mut l.h, &lr, json!({"onInterrupted": "startOver"}));
        question(&mut l.h);
    }
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (7, 0), "{:?}", l.h.app.lightroom_last);
}

/// While it counts, its dialog can only be closed, which ends it.
#[test]
fn the_counting_has_a_dialog_that_cannot_be_confirmed() {
    let mut l = lib("counting");
    let lr = half(&mut l, "a", 6);
    l.h.app.ui.dialog = None;
    let r = import(&mut l.h, &lr, json!({"onInterrupted": "startOver"}));
    assert_eq!(r["kind"], "takeBack", "{r}");
    let Some(dialog @ Dialog::LightroomQuestion { counting: true, .. }) = l.h.app.ui.dialog.clone() else { panic!("{:?}", l.h.app.ui.dialog) };
    assert_eq!(l.h.app.run(IMPORT, json!({"status": true})).unwrap()["phase"], "counting");
    assert_eq!(row(&l.h).unwrap().detail, "Counting what would be taken back…");
    assert!(crate::panels::dialogs::confirm_dialog(&mut l.h.app, &dialog).unwrap_err().contains("counted"));
    assert_eq!(unfinished(&l.h), 1);
    l.h.app.ui.dialog = None;
    ends(&mut l.h);
    assert!(l.h.app.ui.dialog.is_none() && photos(&l.h) == 3);
}

#[test]
fn an_import_is_taken_back_and_another_is_kept() {
    let mut l = lib("others");
    let a = half(&mut l, "a", 6);
    l.h.app.ui.dialog = None;
    // another catalog: the unfinished one stands in the way
    let b = fixture::catalog(&l.root, "b", 2);
    import(&mut l.h, &b, json!({}));
    let ImportQuestion::Unfinished { imports, source } = question(&mut l.h) else { panic!("another question") };
    assert_eq!((imports[0].source.as_str(), source.as_str()), (&*a.to_string_lossy(), &*b.to_string_lossy()));
    click(&mut l.h, "button:lightroomTakeBack-0");
    assert!(matches!(question(&mut l.h), ImportQuestion::Discard { .. }));
    let style = crate::panels::dialogs::confirm_style(l.h.app.ui.dialog.as_ref().unwrap());
    assert_eq!(style, crate::panels::dialogs::ConfirmStyle::Plain, "what removes photos is not the highlighted button");
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (1, 0));
    assert_eq!(said(&l.h), "Import taken back: 2 photos removed, 0 put back as they were");

    // kept as it is, and what was asked for goes on by itself
    leave_unfinished(&mut l.h.app.session, &a, false).unwrap();
    let there = photos(&l.h);
    import(&mut l.h, &b, json!({}));
    question(&mut l.h);
    click(&mut l.h, "button:lightroomKeep-0");
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (there + 2, 0), "{:?}", l.h.app.lightroom_last);
}

#[test]
fn a_record_that_is_refused_is_left_out_from_the_dialog() {
    for all in [false, true] {
        let mut l = lib(&format!("refused-{all}"));
        half(&mut l, "a", 6);
        l.h.step();
        let text = painted(&l.h);
        assert!(text.contains("The import stopped at “3.ARW”") && text.contains("What it brought in so far stays."), "{text}");
        shot(&mut l.h, "stopped-refused");
        refuse_image(Some(3));
        click(&mut l.h, if all { "button:lightroomLeaveOutAll" } else { "button:dialogOk" });
        ends(&mut l.h);
        refuse_image(None);
        assert_eq!((photos(&l.h), unfinished(&l.h)), (6, 0), "{:?}", l.h.app.lightroom_last);
        let last = l.h.app.lightroom_last.clone().unwrap();
        assert_eq!((&last["skipped"], &last["thisRun"]["rejected"]), (&json!(1), &json!(1)), "{last}");
        l.h.step();
        let text = painted(&l.h);
        assert!(text.contains("Photos left out or not updated: 1.") && text.contains("What was left out or changed is listed in"), "{text}");
    }
}

#[test]
fn a_full_drive_says_so_and_goes_on_later() {
    // the points an import passes
    let points = {
        let mut l = lib("full-ref");
        let lr = fixture::catalog(&l.root, "a", 3);
        fault::start_listing();
        import(&mut l.h, &lr, json!({"wait": true}));
        fault::take_passed().into_iter().collect::<std::collections::BTreeSet<_>>()
    };
    let mut full = 0;
    for point in points {
        let mut l = lib("full");
        let lr = fixture::catalog(&l.root, "a", 3);
        fault::arm_point(point, 0, Action::Full);
        import(&mut l.h, &lr, json!({}));
        ends(&mut l.h);
        fault::disarm_points();
        let Some(Dialog::LightroomStopped { summary, goes_on, .. }) = l.h.app.ui.dialog.clone() else { continue };
        if !summary.starts_with("The drive of this catalog is full.") {
            continue;
        }
        full += 1;
        assert_eq!(goes_on.is_some(), unfinished(&l.h) == 1, "it goes on when something of it is there");
        if goes_on.is_some() && l.h.app.session.library.is_some() {
            shot(&mut l.h, "stopped-full");
            click(&mut l.h, "button:dialogOk");
            ends(&mut l.h);
            assert_eq!(unfinished(&l.h), 0, "{point}: {:?}", l.h.app.lightroom_last);
        }
    }
    assert!(full > 0, "one of them is a write");
}

#[test]
fn a_library_reopened_under_an_import_says_so_then_asks_about_it() {
    let mut l = lib("torn");
    let lr = fixture::catalog(&l.root, "a", 8);
    import(&mut l.h, &lr, json!({}));
    assert!(l.h.step_until(T, |h| photos(h) > 0 || h.app.lightroom.is_none()));
    assert!(l.h.app.lightroom.is_some());
    let _ = l.h.app.session.execute_fn("test.tear", |s| {
        let id = s.catalog.photos().next().map(|p| p.id).unwrap_or(PhotoId(1));
        fault::arm(Fault::RollbackFails);
        let _ = s.catalog.apply(Op::Batch { ops: vec![Op::SetRating { id, rating: 5 }, Op::SetRating { id: PhotoId(987_654), rating: 1 }] });
        fault::disarm();
        Ok(json!({}))
    });
    for _ in 0..10 {
        l.h.step();
    }
    assert!(l.h.app.lightroom.is_none());
    let stopped = l.h.app.torn_notice.as_ref().map(|n| n.stopped.clone()).unwrap_or_default();
    assert_eq!(stopped, [crate::torn_notice::StoppedTask::LightroomImport]);
    assert!(l.h.app.ui.dialog.is_none(), "one thing after the other: {:?}", l.h.app.ui.dialog);
    click(&mut l.h, "button:tornNoticeDismiss");
    assert!(matches!(question(&mut l.h), ImportQuestion::Unfinished { .. }));
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (8, 0), "{:?}", l.h.app.lightroom_last);
}

/// A tear while an import is still reading its catalog: the notice names the import as stopped, as for one that was
/// writing, and the task does not end first as one of "a different catalog".
#[test]
fn a_library_reopened_under_a_catalog_being_read_says_the_import_stopped() {
    let mut l = lib("torn-reading");
    let id = l.h.app.session.catalog.alloc_photo_id();
    let own = lcc_catalog::Source::File { path: "/mine/own.jpg".into() };
    let mine = lcc_catalog::Photo::new(id, own, "own.jpg", "JPG", 30, 20, "2026-01-01T00:00:00");
    l.h.app.session.commit("Add", Op::AddPhoto { photo: Box::new(mine) }).unwrap();
    let lr = fixture::catalog(&l.root, "a", 8);
    import(&mut l.h, &lr, json!({}));
    let torn = l.h.app.session.execute_fn("test.tear", |s| {
        fault::arm(Fault::RollbackFails);
        let _ = s.catalog.apply(Op::Batch { ops: vec![Op::SetRating { id, rating: 5 }, Op::SetRating { id: PhotoId(987_654), rating: 1 }] });
        fault::disarm();
        Ok(json!({}))
    });
    assert!(torn.is_err(), "the catalog was torn");
    for _ in 0..10 {
        l.h.step();
    }
    assert!(l.h.app.lightroom.is_none());
    let stopped = l.h.app.torn_notice.as_ref().map(|n| n.stopped.clone()).unwrap_or_default();
    assert_eq!(stopped, [crate::torn_notice::StoppedTask::LightroomImport], "{}", said(&l.h));
}

#[test]
fn a_library_that_opens_with_an_unfinished_import_asks_once() {
    let mut l = lib("offer");
    let lr = fixture::catalog(&l.root, "a", 5);
    import(&mut l.h, &lr, json!({}));
    assert!(l.h.step_until(T, |h| photos(h) > 0 || h.app.lightroom.is_none()));
    // the app goes away in the middle
    let Lib { root, h } = l;
    drop(h);
    let mut h = window(&root);
    let ImportQuestion::Unfinished { imports, .. } = question(&mut h) else { panic!("another question") };
    assert_eq!(imports.len(), 1);
    assert!(painted(&h).contains("It was interrupted."));
    shot(&mut h, "offered");
    click(&mut h, "button:dialogCancel");
    for _ in 0..10 {
        h.step();
    }
    assert!(h.app.ui.dialog.is_none(), "once");
    assert_eq!(unfinished(&h), 1);
    drop(h);
    let mut h = window(&root);
    question(&mut h);
    click(&mut h, "button:dialogOk");
    ends(&mut h);
    assert_eq!((photos(&h), unfinished(&h)), (5, 0));
}

/// Whoever goes on with an import before the library has asked about it, and stops it, is not asked about it after all.
#[test]
fn an_import_begun_before_the_question_is_not_asked_about() {
    let mut l = lib("offer-late");
    let lr = fixture::catalog(&l.root, "a", 8);
    leave_unfinished(&mut l.h.app.session, &lr, false).unwrap();
    l.h.app.ui.dialog = None;
    l.h.app.unfinished_offered = None;
    import(&mut l.h, &lr, json!({"onInterrupted": "continue"}));
    l.h.app.run(IMPORT, json!({"cancel": true})).unwrap();
    ends(&mut l.h);
    assert_eq!(unfinished(&l.h), 1);
    for _ in 0..10 {
        l.h.step();
    }
    assert!(l.h.app.ui.dialog.is_none(), "{:?}", l.h.app.ui.dialog);
}

#[test]
fn originals_are_read_when_the_import_is_over() {
    let mut l = lib("originals");
    let png = |path: &Path| {
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 20, 150, 255]; 64] };
        std::fs::write(path, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    };
    let lr = fixture::catalog(&l.root, "a", 3);
    let original = l.root.join("originals-a/Photos/1.ARW");
    std::fs::remove_file(&original).unwrap();
    png(&original);
    let reading = |h: &Headless| h.app.session.activity.list().iter().any(|r| r.label == crate::read_originals::LABEL);
    leave_unfinished(&mut l.h.app.session, &lr, false).unwrap();
    crate::read_originals::wake(&mut l.h.app);
    for _ in 0..30 {
        l.h.step();
        assert!(!reading(&l.h), "not while the import is unfinished");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!l.h.app.ui.originals.settled());
    l.h.app.ui.dialog = None;
    import(&mut l.h, &lr, json!({"onInterrupted": "continue"}));
    while l.h.app.lightroom.is_some() {
        assert!(!reading(&l.h), "nor while it goes on");
        l.h.step();
    }
    assert!(l.h.step_until(T, |h| h.app.ui.originals.settled()), "then it is");

    // and again after an import into a library whose originals were all read
    let more = fixture::catalog(&l.root, "b", 2);
    let original = l.root.join("originals-b/Photos/1.ARW");
    std::fs::remove_file(&original).unwrap();
    png(&original);
    import(&mut l.h, &more, json!({}));
    ends(&mut l.h);
    assert!(l.h.step_until(T, |h| h.app.ui.originals.settled()));
    let read = l.h.app.session.catalog.photos().filter(|p| p.file_name == "1.ARW" && p.width == 8).count();
    assert_eq!(read, 2);
}

/// What a command that waits is told: the question as an error, with nothing left waiting for an answer.
#[test]
fn a_command_that_waits_gets_the_question_and_the_end() {
    let mut l = lib("wait");
    let lr = fixture::catalog(&l.root, "a", 4);
    let call = |h: &mut Headless, id: &str, params: Value| h.request("command", json!({"id": id, "params": params}), T);
    let r = call(&mut l.h, IMPORT, of(&lr, json!({"updateExisting": true, "wait": true})));
    assert_eq!((&r["ok"], &r["errorKind"]), (&json!(false), &json!("needsConfirmation")), "{r}");
    assert!(l.h.app.lightroom.is_none() && l.h.app.ui.dialog.is_none() && photos(&l.h) == 0);
    let r = call(&mut l.h, IMPORT, of(&lr, json!({"updateExisting": true, "confirmImport": true, "wait": true})));
    assert_eq!((&r["ok"], &r["result"]["added"]), (&json!(true), &json!(4)), "{r}");

    let id = leave_unfinished(&mut l.h.app.session, &fixture::catalog(&l.root, "b", 3), false).unwrap().to_string();
    l.h.app.ui.dialog = None;
    let r = call(&mut l.h, START_OVER, json!({"import": id, "wait": true}));
    assert_eq!((&r["ok"], &r["errorKind"]), (&json!(false), &json!("needsConfirmation")), "{r}");
    assert!(l.h.app.lightroom.is_none() && l.h.app.ui.dialog.is_none(), "{:?}", l.h.app.ui.dialog);
    let r = call(&mut l.h, START_OVER, json!({"import": id, "confirmDiscard": true, "wait": true}));
    assert_eq!((&r["ok"], &r["result"]["status"]), (&json!(true), &json!("complete")), "{r}");
    assert_eq!(photos(&l.h), 4);
    let r = call(&mut l.h, FORGET, json!({"import": id}));
    assert_eq!(r["ok"], false, "{r}");
}

/// Another catalog can't be opened under an import, and the questions and results of one go with its catalog.
#[test]
fn a_switch_of_catalogs_waits_for_the_import_and_takes_its_dialogs_along() {
    // (it waits for the reading of source colours, which gives way to any picture on screen in the process)
    lcc_engine::sched::dont_wait_for_other_screens();
    let mut l = lib("switch");
    let lr = fixture::catalog(&l.root, "a", 8);
    let (first, second) = (l.root.join("lib"), l.root.join("second"));
    let open = |h: &mut Headless, dir: &Path| h.app.run("app.openLibrary", json!({"path": dir.to_string_lossy()}));
    // (with a task running it asks first and switches nothing)
    let switch = |h: &mut Headless, dir: &Path| {
        let idle = |h: &Headless| crate::panels::notices::switch_question(&h.app.session.activity).is_none();
        assert!(h.step_until(T, idle), "{:?}", h.app.session.activity.list());
        let reply = open(h, dir).unwrap();
        assert!(reply["photos"].is_u64(), "not switched: {reply}");
    };
    import(&mut l.h, &lr, json!({}));
    assert!(l.h.step_until(T, |h| photos(h) > 0 || h.app.lightroom.is_none()));
    assert!(open(&mut l.h, &second).unwrap_err().contains("to finish"));
    l.h.app.run(IMPORT, json!({"cancel": true})).unwrap();
    ends(&mut l.h);
    switch(&mut l.h, &second);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (0, 0));
    l.h.settle(T);
    assert!(l.h.app.ui.dialog.is_none() && l.h.app.lightroom_last.is_none());

    // the library it is of asks when it is opened again, and it alone
    switch(&mut l.h, &first);
    question(&mut l.h);
    switch(&mut l.h, &second);
    l.h.step();
    assert!(l.h.app.ui.dialog.is_none(), "{:?}", l.h.app.ui.dialog);
}

/// Who waited no longer does: the import goes on, and what it asks is asked in the window.
#[test]
fn a_wait_that_is_over_leaves_the_question_to_the_window() {
    let mut l = lib("wait-over");
    let lr = fixture::catalog(&l.root, "a", 2);
    let request = lcc_engine::lightroom_import::Request::parse(&of(&lr, json!({"updateExisting": true}))).unwrap();
    let ctx = l.h.view.ctx.clone();
    crate::lightroom_streamed::start_import(&mut l.h.app, request, &of(&lr, json!({"updateExisting": true})), true, &ctx).unwrap();
    assert!(crate::lightroom_import::wait_for(&mut l.h.app, &ctx, Duration::ZERO).is_err());
    if l.h.app.lightroom.is_none() {
        return; // (it was read before the first look, and the wait had its question)
    }
    question(&mut l.h);
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!(photos(&l.h), 2);
}

/// A question on the screen gives way to another import; a running one does not.
#[test]
fn a_second_import_replaces_a_question_and_not_a_run() {
    let mut l = lib("second");
    let (a, b) = (fixture::catalog(&l.root, "a", 3), fixture::catalog(&l.root, "b", 5));
    import(&mut l.h, &a, json!({"updateExisting": true}));
    question(&mut l.h);
    import(&mut l.h, &b, json!({}));
    assert!(l.h.app.ui.dialog.is_none());
    assert!(l.h.app.run(IMPORT, of(&a, json!({}))).is_err());
    ends(&mut l.h);
    assert_eq!(photos(&l.h), 5);
}

/// All of it is done and only the save is missing: the dialog says so, and offers nothing to go on with.
#[test]
fn an_import_that_is_done_and_not_saved_is_told_as_that() {
    let last = {
        let mut l = lib("unsaved-ref");
        let lr = fixture::catalog(&l.root, "a", 3);
        fault::start_listing();
        import(&mut l.h, &lr, json!({"wait": true}));
        fault::take_passed().iter().filter(|p| **p == "checkpoint.before-commit").count() - 1
    };
    let mut l = lib("unsaved");
    let lr = fixture::catalog(&l.root, "a", 3);
    fault::arm_point("checkpoint.before-commit", last, Action::Full);
    import(&mut l.h, &lr, json!({}));
    ends(&mut l.h);
    fault::disarm_points();
    let Some(Dialog::LightroomStopped { summary, goes_on, details, .. }) = l.h.app.ui.dialog.clone() else { panic!("{:?}", l.h.app.lightroom_last) };
    assert!(summary.starts_with("The import is complete, but this catalog is not saved yet."), "{summary}");
    assert_eq!((goes_on, unfinished(&l.h)), (None, 0));
    assert!(!details.iter().any(|line| line.contains("so far") || line.contains("Nothing was imported")), "{details:?}");
    shot(&mut l.h, "stopped-unsaved");
}

#[test]
fn a_taking_back_that_is_done_and_not_saved_goes_on_only_with_the_import_it_was_for() {
    use crate::lightroom_ask::stopped_dialog;
    let report = json!({"status": "failed", "failure": "diskFull", "unsaved": true, "result": {"removed": 3}});
    for (command, on) in [(lcc_engine::lightroom_import::START_OVER, false), (lcc_engine::lightroom_import::IMPORT, true)] {
        let Dialog::LightroomStopped { summary, goes_on, details, .. } = stopped_dialog(&report, true, command, json!({"path": "a"})) else {
            panic!("another dialog")
        };
        assert!(summary.starts_with("The import is taken back, but this catalog is not saved yet."), "{summary}");
        assert_eq!((goes_on.is_some(), details.len()), (on, 0), "{command}: {details:?}");
    }
}

/// The message counts all that was taken back, also by the runs before the one that finished it.
#[test]
fn the_message_of_a_taking_back_counts_every_run_of_it() {
    let report = json!({"thisRun": {"photosRemoved": 2}, "result": {"removed": 9, "restored": 1, "keptChangedSince": 4}});
    let text = crate::lightroom_ask::taken_back_message(&report);
    assert!(text.contains("9 photos removed, 1 put back") && text.contains("4 changed since then"), "{text}");
}

/// File ▸ Import Lightroom Catalog on the catalog of an unfinished import asks about that import: it does not offer a new
/// library beside it.
#[test]
fn the_menu_asks_about_the_unfinished_import_of_the_catalog_first() {
    let mut l = lib("menu");
    let lr = half(&mut l, "a", 6);
    l.h.app.ui.dialog = None;
    l.h.app.run("file.importLightroom", json!({"path": lr.to_string_lossy()})).unwrap();
    assert!(matches!(question(&mut l.h), ImportQuestion::Unfinished { .. }));
}

/// The command that met the unfinished import said `updateExisting`: continuing goes on as the import began.
#[test]
fn continue_from_the_question_leaves_update_existing_as_it_began() {
    let mut l = lib("continue-update");
    let lr = fixture::catalog(&l.root, "a", 4);
    leave_unfinished(&mut l.h.app.session, &lr, false).unwrap();
    l.h.app.ui.dialog = None;
    import(&mut l.h, &lr, json!({"updateExisting": true}));
    question(&mut l.h);
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (4, 0), "{:?}", l.h.app.lightroom_last);
}

#[test]
fn a_command_that_waits_leaves_no_dialog_when_the_import_stops() {
    let mut l = lib("wait-stop");
    let own = lcc_catalog::Source::File { path: "/mine/own.jpg".into() };
    let id = l.h.app.session.catalog.alloc_photo_id();
    let mine = lcc_catalog::Photo::new(id, own, "own.jpg", "JPG", 30, 20, "2026-01-01T00:00:00");
    l.h.app.session.commit("Add", Op::AddPhoto { photo: Box::new(mine) }).unwrap();
    let lr = fixture::catalog(&l.root, "a", 6);
    refuse_image(Some(3));
    let r = l.h.request("command", json!({"id": IMPORT, "params": of(&lr, json!({"wait": true}))}), T);
    refuse_image(None);
    assert_eq!((&r["ok"], &r["errorKind"]), (&json!(false), &json!("importStopped")), "{r}");
    for _ in 0..5 {
        l.h.step();
    }
    assert!(l.h.app.lightroom.is_none() && l.h.app.ui.dialog.is_none(), "{:?}", l.h.app.ui.dialog);
}

/// What was read for one library never lands in another: the library is opened again while the import waits for its yes,
/// and the yes comes before the next frame.
#[test]
fn a_yes_after_the_library_changed_does_not_land_what_was_read() {
    let mut l = lib("other-library");
    let lr = fixture::catalog(&l.root, "a", 3);
    import(&mut l.h, &lr, json!({"updateExisting": true}));
    question(&mut l.h);
    l.h.app.session.close_library().unwrap();
    l.h.app.session.open_library(l.root.join("second"), false).unwrap();
    import(&mut l.h, &lr, json!({"updateExisting": true, "confirmImport": true}));
    let status = l.h.app.run(IMPORT, json!({"status": true})).unwrap();
    assert_eq!(status["phase"], "reading", "read again for this library: {status}");
    assert_eq!(photos(&l.h), 0);
}

/// A catalog imported into `l`, its first original a real picture, and the originals not read yet.
fn unread(l: &mut Lib) -> PhotoId {
    let lr = fixture::catalog(&l.root, "a", 3);
    let original = l.root.join("originals-a/Photos/1.ARW");
    std::fs::remove_file(&original).unwrap();
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 20, 150, 255]; 64] };
    std::fs::write(&original, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    l.h.app.session.execute(IMPORT, &of(&lr, json!({}))).unwrap();
    l.h.app.session.catalog.photos().find(|p| p.file_name == "1.ARW").unwrap().id
}

/// Until a batch of originals is being read (the record of those that are away is looked at first, on its own thread).
#[track_caller]
fn starts_reading(h: &mut Headless) {
    crate::read_originals::wake(&mut h.app);
    let began = std::time::Instant::now();
    while h.app.tasks.is_empty() {
        assert!(began.elapsed() < T, "no batch is being read");
        crate::read_originals::tick(&mut h.app);
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn hash(h: &Headless, id: PhotoId) -> Option<String> {
    h.app.session.catalog.photo(id).unwrap().content_hash.clone()
}

/// A batch of originals that is being read when an import begins is not applied: the photo would count as changed since
/// the import.
#[test]
fn originals_read_while_an_import_began_are_not_applied() {
    let mut l = lib("batch-import");
    let id = unread(&mut l);
    starts_reading(&mut l.h);
    let other = fixture::catalog(&l.root, "b", 2);
    leave_unfinished(&mut l.h.app.session, &other, false).unwrap();
    assert!(crate::tasks::wait(&mut l.h.app, &egui::Context::default(), T));
    assert_eq!(hash(&l.h, id), None);
    assert!(!l.h.app.ui.originals.tried(id), "it is read once the import is over");
}

#[test]
fn originals_read_for_a_library_that_was_opened_again_are_dropped() {
    let mut l = lib("batch-library");
    let id = unread(&mut l);
    starts_reading(&mut l.h);
    l.h.app.session.close_library().unwrap();
    l.h.app.session.open_library(l.root.join("lib"), false).unwrap();
    assert!(crate::tasks::wait(&mut l.h.app, &egui::Context::default(), T));
    assert_eq!(hash(&l.h, id), None, "the same id and path, and still not this reading's to fill");
}

// ---- a worker or the process that dies

/// A panic on the thread that reads the catalog ends the task with that told, and nothing of the library changed.
#[test]
fn a_panic_while_the_catalog_is_read_is_told_and_changes_nothing() {
    let mut l = lib("panic-read");
    let lr = fixture::catalog(&l.root, "a", 4);
    crate::lightroom_streamed::PANIC_NEXT_WORKER.set(true);
    import(&mut l.h, &lr, json!({}));
    ends(&mut l.h);
    let e = l.h.app.lightroom_error.as_ref().expect("an error").message.clone();
    assert!(e.contains("reading a Lightroom catalog failed unexpectedly"), "{e}");
    assert_eq!((photos(&l.h), unfinished(&l.h)), (0, 0));
    assert!(row(&l.h).is_none());
    l.h.app.ui.dialog = None;
    import(&mut l.h, &lr, json!({}));
    ends(&mut l.h);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (4, 0), "{:?}", l.h.app.lightroom_last);
}

/// A panic on the thread that counts what a taking back would do ends the task and its dialog, and takes nothing back.
#[test]
fn a_panic_while_counting_is_told_and_takes_nothing_back() {
    let mut l = lib("panic-count");
    let lr = half(&mut l, "a", 6);
    l.h.app.ui.dialog = None;
    crate::lightroom_streamed::PANIC_NEXT_WORKER.set(true);
    import(&mut l.h, &lr, json!({"onInterrupted": "startOver"}));
    ends(&mut l.h);
    let e = l.h.app.lightroom_error.as_ref().expect("an error").message.clone();
    assert!(e.contains("counting what an import did failed unexpectedly"), "{e}");
    assert!(!matches!(l.h.app.ui.dialog, Some(Dialog::LightroomQuestion { .. })), "{:?}", l.h.app.ui.dialog);
    assert_eq!((photos(&l.h), unfinished(&l.h)), (3, 1));
    // it can be asked again
    l.h.app.ui.dialog = None;
    import(&mut l.h, &lr, json!({"onInterrupted": "startOver"}));
    let ImportQuestion::Discard { counts, .. } = question(&mut l.h) else { panic!("another question") };
    assert_eq!(counts.photos_to_remove, 2);
}

const KILLED_CHILD: &str = "tests_lightroom_streamed::child_that_ends_while_applying_originals";

/// The process ends while the window applies originals it has read, just before and just after they are written: the
/// library opens again, and the originals are read.
#[test]
fn originals_survive_the_process_ending_while_they_are_applied() {
    for point in ["originals.apply", "originals.applied"] {
        let mut l = lib(point);
        unread(&mut l);
        let Lib { root, h } = l;
        drop(h);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", KILLED_CHILD, "--ignored", "--test-threads=1"])
            .env("ORIGINALS_KILL_DIR", &*root)
            .env("ORIGINALS_KILL_POINT", point)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        // (101 is a failed test: the child got past the point)
        assert!(!status.success() && status.code() != Some(101), "{point}: {status}");
        let mut h = window(&root);
        let id = h.app.session.catalog.photos().find(|p| p.file_name == "1.ARW").unwrap().id;
        crate::read_originals::wake(&mut h.app);
        assert!(h.step_until(T, |h| hash(h, id).is_some()), "{point}");
        assert_eq!((photos(&h), unfinished(&h)), (3, 0), "{point}");
    }
}

#[test]
#[ignore = "the child of originals_survive_the_process_ending_while_they_are_applied"]
fn child_that_ends_while_applying_originals() {
    let var = |name| std::env::var(name).ok();
    let (Some(root), Some(point)) = (var("ORIGINALS_KILL_DIR"), var("ORIGINALS_KILL_POINT")) else {
        return;
    };
    // (the window applies what it read on this thread)
    fault::arm_point(&point, 0, Action::Abort);
    let mut h = window(Path::new(&root));
    crate::read_originals::wake(&mut h.app);
    h.step_until(T, |_| false);
    panic!("the process was to end at {point}");
}
