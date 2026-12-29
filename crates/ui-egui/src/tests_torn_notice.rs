//! What the window does when the engine opens the library again, or closes it, after an internal error left the catalog in
//! memory half changed: the notice that must be dismissed, the problem window of a library left closed, and the tasks that
//! were working on the library, which end and never commit into the reopened one.

use std::time::Duration;

use lcc_catalog::fault::{self, Fault};
use lcc_catalog::{Op, PhotoId};
use lcc_engine::torn::{LeftClosedWhy, TornState};
use serde_json::json;

use crate::headless::Headless;
use crate::torn_notice::StoppedTask;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn png(path: &std::path::Path, shade: u8) {
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, shade, 150, 255]; 64] };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A picture of the window for a person to look at, when the environment asks for pictures (`<PREFIX>_TEST_SHOTS=<folder>`).
fn shot(h: &mut Headless, name: &str) {
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        let at = std::path::Path::new(&p).join(name);
        let r = h.request("ui.screenshot", json!({"path": at.to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
}

/// An app on a library in a folder, `n` photos imported from `dir/src`.
fn app_with_photos(dir: &std::path::Path, n: u8) -> Headless {
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let paths: Vec<String> = (0..n)
        .map(|i| {
            let p = src.join(format!("p{i:03}.png"));
            png(&p, i);
            p.to_string_lossy().into_owned()
        })
        .collect();
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(dir.join("lib"), false).unwrap();
    let png = |img: &lcc_raster::Rgba8| {
        lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
    };
    let services = Services {
        png: Some(Box::new(png)),
        write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
        ..Default::default()
    };
    let mut h = Headless::new(LccApp::new(session, services), [1200.0, 800.0], 1.0);
    h.app.run("library.import", json!({"paths": paths})).unwrap();
    h.settle(T);
    h
}

/// A command that tears the catalog (its batch fails and cannot be taken back), as `lcc_catalog::fault` makes it.
fn tear(h: &mut Headless) -> lcc_engine::EngineError {
    h.app
        .session
        .execute_fn("test.tear", |s| {
            let id = s.catalog.photos().next().map(|p| p.id).unwrap_or(PhotoId(1));
            fault::arm(Fault::RollbackFails);
            let _ = s.catalog.apply(Op::Batch { ops: vec![Op::SetRating { id, rating: 5 }, Op::SetRating { id: PhotoId(987_654), rating: 1 }] });
            fault::disarm();
            Ok(json!({}))
        })
        .unwrap_err()
}

fn state(e: &lcc_engine::EngineError) -> TornState {
    match e {
        lcc_engine::EngineError::LibraryTorn { state, .. } => *state,
        other => panic!("{other:?}"),
    }
}

fn dismiss(h: &mut Headless) {
    // (the button is laid out by the frame before the one that takes the click)
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:tornNoticeDismiss"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.torn_notice.is_none(), "the button dismissed the notice");
    assert!(!h.app.session.torn_notice_unseen(), "and the session knows");
}

#[test]
fn a_reopen_shows_a_notice_that_stays_until_it_is_dismissed() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-torn-notice");
    let mut h = app_with_photos(&dir, 3);
    let before = h.app.session.catalog.len();
    assert_eq!(state(&tear(&mut h)), TornState::Reopened);
    // (the window takes it in its next frame)
    assert!(h.app.torn_notice.is_none(), "nothing has taken it yet");
    h.step();
    h.step();
    assert!(h.app.torn_notice.is_some() && crate::keyboard::modal_open(&h.app));
    let said = h.painted_text().join("\n");
    assert!(said.contains("did not save it"), "{said}");
    assert!(h.app.session.torn_notice_unseen());
    shot(&mut h, "torn-notice.png");
    assert_eq!(h.app.session.catalog.len(), before, "the library is open again, with what was saved");
    // Esc does not dismiss it
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.torn_notice.is_some(), "it must be dismissed with its button");
    dismiss(&mut h);
    assert!(h.app.torn_notice.is_none() && !h.app.session.torn_notice_unseen());
}

/// The boundary of the second tear, through the window: before the dismissal the library is left closed and the problem window
/// says so; after it, a tear reopens again.
#[test]
fn a_second_tear_before_the_dismissal_closes_the_library_and_after_it_reopens() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-torn-second");
    let mut h = app_with_photos(&dir, 2);
    tear(&mut h);
    h.step();
    h.step();
    // (an app timer's command between the two is not the user's action)
    h.app.session.execute("catalog.info", &json!({})).unwrap();
    let second = tear(&mut h);
    assert_eq!(state(&second), TornState::LeftClosed);
    h.step();
    h.step();
    assert!(h.app.session.library.is_none());
    let problem = h.app.library_problem.as_ref().expect("the problem window");
    assert_eq!(problem.torn, Some(LeftClosedWhy::SecondTear));
    assert_eq!(problem.kind().id(), "tornClosed");
    assert!(h.app.torn_notice.is_none(), "the problem window, not the notice");
    let said = h.painted_text().join("\n");
    assert!(said.contains("closed after an internal error"), "{said}");
    shot(&mut h, "torn-closed.png");
    // Try Again opens it from disk
    let r = h.request("ui.clickWidget", json!({"id": "button:libraryRetry"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(h.app.session.library.is_some() && h.app.library_problem.is_none());

    // after the dismissal: a tear reopens
    let dir_b = lcc_testkit::TempDir::new("lcc-ui-torn-second-b");
    let mut h = app_with_photos(&dir_b, 2);
    tear(&mut h);
    h.step();
    h.step();
    dismiss(&mut h);
    assert_eq!(state(&tear(&mut h)), TornState::Reopened);
    h.step();
    h.step();
    assert!(h.app.session.library.is_some() && h.app.torn_notice.is_some());
}

/// An eager import running when the library is opened again ends: what it readied is never committed into the new library.
#[test]
fn an_import_running_at_a_reopen_stops_and_commits_nothing_into_the_new_library() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-torn-import");
    let mut h = app_with_photos(&dir, 1);
    let more = dir.join("more");
    std::fs::create_dir_all(&more).unwrap();
    for i in 0..120u8 {
        png(&more.join(format!("m{i:03}.png")), i.wrapping_mul(2));
    }
    crate::import::start_paths_for_test(&mut h.app, vec![more.to_string_lossy().into_owned()]);
    // one batch in, at least
    assert!(h.step_until(T, |h| h.app.session.catalog.len() > 1 || h.app.import.is_none()));
    assert!(h.app.import.is_some(), "the import is still running");
    assert_eq!(state(&tear(&mut h)), TornState::Reopened);
    let at_reopen = h.app.session.catalog.len();
    for _ in 0..40 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(h.app.import.is_none(), "the import ended");
    assert_eq!(h.app.session.catalog.len(), at_reopen, "nothing more was committed into the reopened library");
    assert_eq!(h.app.torn_notice.as_ref().map(|n| n.stopped.clone()), Some(vec![StoppedTask::Import]));
    assert!(h.painted_text().join("\n").contains("the import"));
    shot(&mut h, "torn-notice-stopped.png");
}

#[test]
fn a_folder_scan_and_a_lightroom_task_at_a_reopen_are_stopped() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-torn-scan");
    let mut h = app_with_photos(&dir, 1);
    let more = dir.join("more");
    std::fs::create_dir_all(&more).unwrap();
    png(&more.join("m.png"), 7);
    crate::import::open(&mut h.app, vec![more.to_string_lossy().into_owned()]).unwrap();
    let _stall = crate::lightroom_import::stall_import(&mut h.app);
    assert!(h.app.scan.is_some() && h.app.lightroom.is_some());
    tear(&mut h);
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(h.app.scan.is_none() && h.app.lightroom.is_none());
    assert!(!matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })), "no review of a scan of the old library");
    let stopped = h.app.torn_notice.as_ref().map(|n| n.stopped.clone()).unwrap_or_default();
    assert!(stopped.contains(&StoppedTask::FolderScan) && stopped.contains(&StoppedTask::LightroomImport), "{stopped:?}");
}

/// What the window held open about the library that was torn (dialogs, the reference and compare views) is gone when it
/// is opened again.
#[test]
fn a_reopen_drops_what_the_window_held_of_the_old_library() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-torn-reset");
    let mut h = app_with_photos(&dir, 3);
    h.app.lightroom_last = Some(json!({"imported": 1}));
    h.app.ui.reference = Some(1);
    h.app.ui.compare = Some((1, 2));
    h.app.ui.dialog = Some(crate::state::Dialog::About);
    h.app.catalog_ui.dialog = Some(crate::catalog_ui::CatalogDialog::NewCatalog { parent: "/p".into(), name: "n".into() });
    assert_eq!(state(&tear(&mut h)), TornState::Reopened);
    h.step();
    h.step();
    assert!(h.app.torn_notice.is_some());
    assert!(h.app.ui.dialog.is_none() && h.app.catalog_ui.dialog.is_none(), "{:?}", h.app.ui.dialog);
    assert_eq!((h.app.ui.reference, h.app.ui.compare), (None, None));
    assert_eq!(h.app.lightroom_last, None);
}
