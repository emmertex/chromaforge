use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::panels::library_problem::LibraryProblem;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn unopenable_library_asks_instead_of_running_a_demo() {
    let dir = lcc_testkit::TempDir::new("lc-ui-libproblem");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 3, 9, 255]; 64] };
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    let photo = dir.join("a.png");
    std::fs::write(&photo, png).unwrap();

    let held = lcc_catalog::LibraryLock::acquire(&lib, "another program").unwrap();
    let mut session = lcc_engine::Session::new().with_fs();
    let err = session.open_library(&lib, true).unwrap_err().to_string();
    let png = |img: &lcc_raster::Rgba8| {
        lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
    };
    let mut app = LccApp::new(
        session,
        Services {
            png: Some(Box::new(png)),
            write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
            ..Default::default()
        },
    );
    app.library_problem =
        Some(LibraryProblem { pending_import: vec![photo.to_string_lossy().to_string()], ..LibraryProblem::new(lib.to_string_lossy(), err) });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.step();
    h.step();
    assert!(h.app.session.catalog.is_empty(), "no demo photos");
    for b in ["button:libraryRetry", "button:libraryChoose", "button:libraryTemporary", "button:libraryQuit"] {
        assert!(has(&h, b), "{b}");
    }
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        let r = h.request("ui.screenshot", json!({"path": std::path::Path::new(&p).join("dialog.png").to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let inspect = h.request("ui.inspect", json!({}), T);
    let p = &inspect["result"]["libraryProblem"];
    assert!(p["error"].as_str().unwrap().contains("already open in another program"), "{p}");
    assert_eq!(p["temporarySession"], false);

    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:libraryRetry"}), T)["ok"], true);
    h.step();
    assert!(h.app.session.library.is_none());
    assert!(has(&h, "button:libraryRetry"));

    let before: Vec<_> = std::fs::read_dir(&lib).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:libraryTemporary"}), T)["ok"], true);
    h.step();
    h.step();
    assert!(!has(&h, "button:libraryRetry"));
    assert!(has(&h, "indicator:temporarySession"));
    assert!(h.app.session.library.is_none());

    h.step_until(T, |h| h.app.import.is_none() && h.app.session.catalog.len() == 1);
    assert_eq!(h.app.session.catalog.len(), 1, "the command-line photo is imported into the temporary session");
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        let r = h.request("ui.screenshot", json!({"path": std::path::Path::new(&p).join("banner.png").to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.request("engine.execute", json!({"command": "photo.rate", "params": {"rating": 3}}), T);
    let after: Vec<_> = std::fs::read_dir(&lib).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(before, after, "the temporary session never writes to the library");

    drop(held);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:libraryReopen"}), T)["ok"], true);
    h.step();
    assert!(has(&h, "button:libraryRetry"));
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:libraryRetry"}), T)["ok"], true);
    h.step();
    h.step();
    assert!(h.app.session.library.is_some());
    assert!(h.app.library_problem.is_none());
    assert!(!has(&h, "indicator:temporarySession") && !has(&h, "button:libraryRetry"));
    assert!(h.app.session.catalog.is_empty(), "an opened (new) library is never seeded with demo photos here");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn old_catalog_is_upgraded_with_progress_then_opened() {
    let dir = lcc_testkit::TempDir::new("lc-ui-libupgrade");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let mut c = lcc_catalog::Catalog::new();
    for i in 0..3 {
        let id = c.alloc_photo_id();
        let p = lcc_catalog::Photo::new(
            id,
            lcc_catalog::Source::File { path: format!("/nowhere/{i}.jpg") },
            &format!("{i}.jpg"),
            "JPEG",
            8,
            8,
            "2026-01-01T00:00:00",
        );
        c.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":3,\"catalog\":{}}}\n", c.to_snapshot());
    std::fs::write(lib.join("catalog.snap"), snap).unwrap();
    assert!(lcc_engine::library::needs_migration(&lib));

    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    crate::panels::library_problem::start_upgrade(&mut app, lib.clone(), Vec::new());
    assert!(app.library_problem.as_ref().is_some_and(|p| p.upgrading));
    // it writes the catalog, so it has a row that can't be stopped, and Quit asks about it
    let rows = app.session.activity.running_must_finish();
    assert!(rows.iter().any(|r| r.label == "Upgrade catalog"), "the upgrade has an activity row: {rows:?}");
    assert!(!crate::panels::notices::may_close(&mut app), "Quit asks while the catalog is upgraded");
    let text = app.quit_prompt.as_ref().map(|p| p.text().to_string()).unwrap_or_default();
    assert!(text.contains("Upgrade catalog") && text.contains("can't be stopped"), "the prompt names it: {text}");
    app.quit_prompt = None;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t0 = std::time::Instant::now();
    while h.app.session.library.is_none() {
        assert!(t0.elapsed() < T, "the upgrade never finished: {:?}", h.app.library_problem);
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.step();
    assert!(h.app.library_problem.is_none(), "{:?}", h.app.library_problem);
    assert_eq!(h.app.session.catalog.len(), 3);
    assert!(!lcc_engine::library::needs_migration(&lib));
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_waiting_for_a_library_wait_for_a_running_import() {
    let dir = lcc_testkit::TempDir::new("lc-ui-waiting-import");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..300u32 {
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[(i % 251) as u8, (i / 251) as u8, 9, 255]; 64] };
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("{i}.png")), png).unwrap();
    }
    let late = lcc_testkit::TempFile::new("lc-ui-waiting-late", "late.png");
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[1, 2, 3, 255]; 64] };
    std::fs::write(&late, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() }), [1200.0, 900.0], 1.0);
    h.settle(Duration::from_secs(20));
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    h.app.waiting_import = vec![late.to_string_lossy().to_string()];
    h.step();
    assert!(!h.app.waiting_import.is_empty(), "kept while the import runs");
    let t0 = std::time::Instant::now();
    while t0.elapsed() < Duration::from_secs(60) && (!h.app.waiting_import.is_empty() || crate::import::running(&h.app)) {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(h.app.waiting_import.is_empty() && !crate::import::running(&h.app), "imported after the first import ended");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&late);
}

#[test]
fn catalog_opens_on_a_worker_with_a_window() {
    let dir = lcc_testkit::TempDir::new("lc-ui-libopen");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join("lib");

    let mut made = lcc_engine::Session::new().with_fs();
    made.open_library(&lib, false).unwrap();
    drop(made);
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 3, 9, 255]; 64] };
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    let photo = dir.join("a.png");
    std::fs::write(&photo, png).unwrap();

    let mut held = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    held.library_problem = Some(LibraryProblem { opening: true, ..LibraryProblem::new(lib.to_string_lossy(), "") });
    let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = {
        let release = release.clone();
        move || {
            while !release.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    crate::tasks::spawn(&mut held, "Open catalog", crate::tasks::Row::None("a stand-in that only keeps the window up"), wait, |_, _, _| {}).unwrap();
    let mut h = Headless::new(held, [1300.0, 900.0], 1.0);
    h.step();
    h.step();
    assert!(has(&h, "progress:libraryOpening"), "the opening window shows");
    let inspect = h.request("ui.inspect", json!({}), T);
    let p = &inspect["result"]["libraryProblem"];
    assert_eq!(p["opening"], true, "{p}");
    assert_eq!(p["upgrading"], false, "{p}");
    release.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(h);

    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    crate::panels::library_problem::start_open(&mut app, lib.clone(), vec![photo.to_string_lossy().to_string()], false, false);
    assert!(app.library_problem.as_ref().is_some_and(|p| p.opening));
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t0 = std::time::Instant::now();
    while h.app.session.library.is_none() {
        assert!(t0.elapsed() < T, "the open never finished: {:?}", h.app.library_problem);
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.step();
    assert!(h.app.library_problem.is_none(), "{:?}", h.app.library_problem);
    assert!(!has(&h, "progress:libraryOpening"), "the window is gone");

    h.step_until(T, |h| h.app.import.is_none() && h.app.session.catalog.len() == 1);
    assert_eq!(h.app.session.catalog.len(), 1, "the command-line photo is imported into the library");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unopenable_catalog_ends_as_the_problem_window() {
    let dir = lcc_testkit::TempDir::new("lc-ui-libopen-fail");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join("lib");
    let mut made = lcc_engine::Session::new().with_fs();
    made.open_library(&lib, false).unwrap();
    drop(made);
    let held = lcc_catalog::LibraryLock::acquire(&lib, "another program").unwrap();

    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    crate::panels::library_problem::start_open(&mut app, lib.clone(), Vec::new(), false, false);
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t0 = std::time::Instant::now();
    while h.app.library_problem.as_ref().is_none_or(|p| p.opening) {
        assert!(t0.elapsed() < T, "the open never finished");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    let p = h.app.library_problem.as_ref().unwrap();
    assert!(p.error.contains("already open in another program"), "{}", p.error);

    h.settle(Duration::from_secs(5));
    assert!(has(&h, "button:libraryRetry"), "the usual problem window");

    drop(held);
    assert!(h.click_as_user("button:libraryRetry"), "the Try Again button is on screen");
    let t0 = std::time::Instant::now();
    while h.app.library_problem.is_some() || h.app.session.library.is_none() {
        assert!(t0.elapsed() < T, "the retry never finished: {:?}", h.app.library_problem);
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stopped_open_ends_as_the_problem_window() {
    let mut app = LccApp::new(lcc_engine::Session::new(), Services::default());
    app.library_problem = Some(LibraryProblem { opening: true, ..LibraryProblem::new("/nowhere", "") });
    let mut h = Headless::new(app, [800.0, 600.0], 1.0);
    h.step();
    h.step();
    let p = h.app.library_problem.as_ref().expect("still a problem");
    assert!(!p.opening, "no longer an opening");
    assert!(!p.error.is_empty(), "says what happened: {}", p.error);
    assert!(has(&h, "button:libraryRetry"), "the usual problem window, with a way out");
    drop(h);
}

/// Issue #2244: the opening window's bar says what the open is doing (an update's copy only while one is made, else
/// the catalog's bytes and then its photo records, counted) and never leaves its range.
#[test]
fn the_opening_bar_counts_the_read_and_names_an_update_only_while_one_runs() {
    use crate::panels::library_problem::opening_bar;
    use lcc_engine::catalog::progress::{MigrationKind, MigrationPhase, MigrationProgress, OpenPhase, OpenProgress};
    let open = |phase, done, total, read_first| OpenProgress { library: "lib".into(), phase, done, total, read_first };
    let (f, text) = opening_bar(&None, Some(&open(OpenPhase::Photos, 1500, 386_186, true)), 0.0);
    let digits = text.replace([',', '\u{a0}'], "");
    assert!(digits.contains("1500") && digits.contains("386186"), "the photos read are counted: {text}");
    assert!((0.5..0.51).contains(&f), "{f}");
    let (f, text) = opening_bar(&None, Some(&open(OpenPhase::Reading, 50, 200, true)), 0.0);
    assert!(text.contains("25 %"), "{text}");
    assert_eq!(f, 0.125);
    let update = Some(MigrationProgress { library: "lib".into(), kind: MigrationKind::FormatBump, phase: MigrationPhase::Backup, done: 1, total: 2 });
    let (_, text) = opening_bar(&update, Some(&open(OpenPhase::Photos, 1, 2, false)), 0.0);
    assert!(!text.contains('/'), "an update's own progress goes first, not the read's count: {text}");
    // nothing measured yet: a sweep, whatever the clock says
    for t in [0.0, 1.3, 1e12, f64::NAN, f64::INFINITY, -5.0] {
        let (f, _) = opening_bar(&None, None, t);
        assert!((0.0..=1.0).contains(&f), "{t}: {f}");
    }
    // a store read in pieces, before its photos and after them: nothing to count, so the bar sweeps (a bar standing
    // at 0 % or at the last photo looked stopped) and says what is read
    let (a, text) = opening_bar(&None, Some(&open(OpenPhase::Reading, 0, 0, false)), 0.3);
    let (b, _) = opening_bar(&None, Some(&open(OpenPhase::Reading, 0, 0, false)), 0.9);
    assert!(a != b && !text.contains('%'), "{a} {b} {text}");
    let (a, text) = opening_bar(&None, Some(&open(OpenPhase::Rest, 0, 0, true)), 0.3);
    let (b, _) = opening_bar(&None, Some(&open(OpenPhase::Rest, 0, 0, true)), 0.9);
    assert!(a != b && !text.contains('/'), "{a} {b} {text}");
    // hostile counts
    for (d, t) in [(u64::MAX, 1), (0, 0), (1, u64::MAX)] {
        let (f, text) = opening_bar(&None, Some(&open(OpenPhase::Reading, d, t, true)), 0.0);
        assert!((0.0..=1.0).contains(&f) && !text.contains("NaN"), "{d}/{t}: {f} {text}");
    }
}

/// A background row (the ML queue's indexing starts a moment after launch) running when the launch's catalog read
/// finishes must not turn the open into a question about closing a catalog: none is open.
#[test]
fn a_task_running_at_launch_does_not_stop_the_catalog_from_opening() {
    let dir = lcc_testkit::TempDir::new("lc-ui-libopen-busy");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join("lib");
    let mut made = lcc_engine::Session::new().with_fs();
    made.open_library(&lib, false).unwrap();
    drop(made);

    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = {
        let release = release.clone();
        move || {
            while !release.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    crate::tasks::spawn(&mut app, "Indexing photos", crate::tasks::Row::Show("mlIndex", lcc_engine::activity::Cancel::Yes), wait, |_, _, _| {})
        .unwrap();
    crate::panels::library_problem::start_open(&mut app, lib.clone(), Vec::new(), false, false);
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t0 = std::time::Instant::now();
    while h.app.session.library.is_none() && h.app.library_problem.as_ref().is_none_or(|p| p.opening) {
        assert!(t0.elapsed() < T, "the open never finished");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.step();
    assert!(h.app.session.library.is_some(), "the catalog opens: {:?}", h.app.library_problem);
    assert!(h.app.library_problem.is_none(), "no problem window is left behind: {:?}", h.app.library_problem);
    assert!(h.app.quit_prompt.is_none(), "no question about closing a catalog");
    release.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the format upgrade at launch: a running row doesn't turn the open after it into a question.
#[test]
fn a_task_running_during_the_launch_upgrade_does_not_stop_the_catalog_from_opening() {
    let dir = lcc_testkit::TempDir::new("lc-ui-libupgrade-busy");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let mut c = lcc_catalog::Catalog::new();
    let id = c.alloc_photo_id();
    let p = lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: "/nowhere/0.jpg".into() }, "0.jpg", "JPEG", 8, 8, "2026-01-01T00:00:00");
    c.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":1,\"catalog\":{}}}\n", c.to_snapshot());
    std::fs::write(lib.join("catalog.snap"), snap).unwrap();
    assert!(lcc_engine::library::needs_migration(&lib));

    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = {
        let release = release.clone();
        move || {
            while !release.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    crate::tasks::spawn(&mut app, "Indexing photos", crate::tasks::Row::Show("mlIndex", lcc_engine::activity::Cancel::Yes), wait, |_, _, _| {})
        .unwrap();
    crate::panels::library_problem::start_upgrade(&mut app, lib.clone(), Vec::new());
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t0 = std::time::Instant::now();
    while h.app.session.library.is_none() && h.app.library_problem.as_ref().is_none_or(|p| p.upgrading) {
        assert!(t0.elapsed() < T, "the upgrade never finished");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.step();
    assert!(h.app.session.library.is_some(), "the catalog opens: {:?}", h.app.library_problem);
    assert!(h.app.library_problem.is_none() && h.app.quit_prompt.is_none(), "{:?}", h.app.library_problem);
    release.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Work that starts by itself (the ML indexer's pump) waits for the launch open, then runs.
#[test]
fn background_readers_wait_for_the_launch_open() {
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    assert!(app.catalog_ready(), "no problem, no catalog: nothing to wait for");
    let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = {
        let release = release.clone();
        move || {
            while !release.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    // (labelled as the real open is: a window whose open has no running task is ended as a stopped worker)
    crate::tasks::spawn(&mut app, "Open catalog", crate::tasks::Row::None("a stand-in that only keeps the window up"), wait, |_, _, _| {}).unwrap();
    app.library_problem = Some(LibraryProblem { opening: true, ..LibraryProblem::new("/nowhere", "") });
    assert!(!app.catalog_ready());
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(h.app.caches.ml_next_pump, 0.0, "the indexer's pump hasn't run while the catalog opens");
    assert!(h.app.library_problem.as_ref().is_some_and(|p| p.opening));
    // the open ends (here as a problem window): the pump runs again
    h.app.library_problem = Some(LibraryProblem::new("/nowhere", "unreadable"));
    assert!(h.app.catalog_ready(), "a problem window waiting for a choice doesn't hold work back");
    h.step();
    assert!(h.app.caches.ml_next_pump > 0.0, "the indexer's pump runs once the open is over");
    release.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The starters that act on the catalog by themselves (the faces scan, the Immich link pump, device sync, the folder
/// watch, Auto Import) wait for the launch open, then run.
#[test]
fn the_starters_that_act_on_the_catalog_wait_for_the_launch_open() {
    let dir = lcc_testkit::TempDir::new("lc-ui-starters-wait");
    let _ = std::fs::remove_dir_all(&dir);
    let watched = dir.join("watched");
    std::fs::create_dir_all(&watched).unwrap();
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    app.session.import_defaults.auto_folder = Some(watched.to_string_lossy().into_owned());
    app.session.folder_watch.poll = true;
    let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = {
        let release = release.clone();
        move || {
            while !release.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    // (labelled as the real open is: a window whose open has no running task is ended as a stopped worker)
    crate::tasks::spawn(&mut app, "Open catalog", crate::tasks::Row::None("a stand-in that only keeps the window up"), wait, |_, _, _| {}).unwrap();
    app.library_problem = Some(LibraryProblem { opening: true, ..LibraryProblem::new("/nowhere", "") });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    // (longer than the slowest timer among them: Auto Import's first listing comes 3 s after the start)
    h.step_until(Duration::from_secs(5), |_| false);
    assert!(h.app.library_problem.as_ref().is_some_and(|p| p.opening));
    // (all of them are looked at before any fails, so a broken gate says which starters it lets through)
    let mut ran_early = Vec::new();
    if h.app.caches.faces_next_pump != 0.0 {
        ran_early.push("the faces scan");
    }
    if h.app.immich.last_pump != 0.0 {
        ran_early.push("the Immich pump");
    }
    if h.app.peer_sync.started {
        ran_early.push("device sync");
    }
    if h.app.folder_poll.last.is_some() {
        ran_early.push("the folder watch");
    }
    if h.app.ui.auto_import_at != 0.0 {
        ran_early.push("Auto Import");
    }
    assert!(ran_early.is_empty(), "these ran while the catalog was opening: {ran_early:?}");

    h.app.library_problem = Some(LibraryProblem::new("/nowhere", "unreadable"));
    for _ in 0..8 {
        h.step();
    }
    assert!(h.app.caches.faces_next_pump > 0.0, "the faces scan runs once the open is over");
    assert!(h.app.immich.last_pump > 0.0, "the Immich pump runs once the open is over");
    assert!(h.app.peer_sync.started, "device sync starts once the open is over");
    assert!(h.app.folder_poll.last.is_some(), "the folder watch polls once the open is over");
    // (its first listing comes 3 s of the app's clock after the start)
    assert!(h.step_until(Duration::from_secs(10), |h| h.app.ui.auto_import_at > 0.0), "Auto Import lists the watched folder once the open is over");
    release.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
