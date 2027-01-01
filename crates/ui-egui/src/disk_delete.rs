//! Delete from Disk in the app (`photo.deleteFromDisk`, and `library.deleteRejected` with `files: recycle`): the
//! files go to the system trash on a worker, with a row in the activity stack that can stop it between batches, and
//! the photos whose files went leave the library back here, in one undo step (issue #1588, entry 8: run in place, a
//! large delete froze the window, one Finder call per file on macOS). Agents get the engine's report with
//! `wait: true`, which runs the command in place.

use lcc_engine::cmd::library::{BROWSED_NO_DELETE, rejected_in_view, select_after_deletion};
use lcc_engine::disk_delete as engine;
use serde_json::{Value, json};

use crate::LccApp;

/// The activity row's label, as the engine's in-place run shows it.
const LABEL: &str = lcc_brand::msgid("Deleting from disk");

/// Said when the library changed while its files were going to the trash. Opening another catalog waits for the
/// row to end (Switch Anyway), and the row ends only once the photos have left, so this is a last guard.
const OTHER_LIBRARY: &str = "Delete from Disk finished after another library was opened: the files are in the system trash, and their photos are still in the library they came from";

/// Said when the worker died part way: the photos whose files went have left the library, the rest stay.
const DIED: &str = "Delete from Disk stopped unexpectedly: the photos whose files went to the system trash left the library, the others stay";

/// `photo.deleteFromDisk` / `library.deleteRejected` from the app → `{background: true, files}` once the trashing has
/// started. `None` hands the command to the engine (`wait: true`, Delete Rejected that keeps the files, a refusal the
/// engine words).
pub fn command(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) || p.get("confirm").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let rejected = id == "library.deleteRejected";
    let params = if rejected {
        if p.get("files").and_then(Value::as_str) != Some("recycle") {
            return None;
        }
        let ids = rejected_in_view(&mut app.session);
        if ids.is_empty() {
            return None;
        }
        json!({"ids": ids, "confirm": true})
    } else {
        match app.session.targets(p) {
            Ok(t) if t.iter().any(|id| app.session.catalog.photo(*id).is_some_and(|ph| ph.local)) => {
                let e = lcc_engine::EngineError::BadParams { cmd: "photo.deleteFromDisk".into(), msg: BROWSED_NO_DELETE.into() };
                return Some(Err(e.to_string()));
            }
            Ok(_) => p.clone(),
            Err(_) => return None,
        }
    };
    let job = match engine::prepare(&mut app.session, &params) {
        Ok(job) => job,
        Err(e) => return Some(Err(e.to_string())),
    };
    let files = job.files();
    let before = app.session.visible_cloned();
    let before_died = before.clone();
    let library = app.session.library_generation();
    // what went to the trash, written as it goes: a worker that dies part way still says which photos to take out
    let record = std::sync::Arc::new(std::sync::Mutex::new(engine::Outcome::default()));
    let (record_done, record_died) = (record.clone(), record.clone());
    let work = move |task: lcc_engine::activity::TaskHandle| engine::trash_files_into(job, &task, &record);
    let done = move |app: &mut LccApp, ctx: &egui::Context, ()| {
        let out = std::mem::take(&mut *record_done.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let Some(r) = apply(app, ctx, library, &before, out) else { return };
        match r {
            Ok(r) => {
                if rejected {
                    let n = r.get("deleted").and_then(Value::as_u64).unwrap_or(0);
                    app.toast(ctx, crate::i18n::tr_format!("{n} rejected photos moved to the trash", n = n));
                }
                // some files stayed (a locked file, a share): say so (issue #1588)
                if let Some(partial) = r.get("message").and_then(Value::as_str).map(str::to_string) {
                    app.toast_error(ctx, partial);
                }
            }
            Err(e) => app.toast_error(ctx, e.to_string()),
        }
    };
    let died = move |app: &mut LccApp, ctx: &egui::Context, message: String| {
        log::error!("Delete from Disk: the worker died: {message}");
        let out = std::mem::take(&mut *record_died.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if apply(app, ctx, library, &before_died, out).is_some() {
            app.toast_error(ctx, crate::i18n::tr(DIED));
        }
    };
    let row = (engine::KIND, lcc_engine::activity::Cancel::Yes, lcc_engine::activity::Unit::Count);
    if let Err(e) = crate::tasks::spawn_with_handle_died(app, LABEL, row, work, done, died) {
        return Some(Err(e));
    }
    Some(Ok(json!({"background": true, "files": files})))
}

/// Takes the photos whose files went out of the library, in one undo step (`None`: another library is open now,
/// and it was said).
fn apply(
    app: &mut LccApp,
    ctx: &egui::Context,
    library: u64,
    before: &[lcc_catalog::PhotoId],
    out: engine::Outcome,
) -> Option<Result<Value, lcc_engine::EngineError>> {
    if app.session.library_generation() != library {
        log::warn!("{OTHER_LIBRARY}");
        app.toast_error(ctx, crate::i18n::tr(OTHER_LIBRARY));
        return None;
    }
    Some(app.session.execute_fn("photo.deleteFromDisk", |s| {
        let r = engine::finish(s, out)?;
        select_after_deletion(s, before);
        Ok(r)
    }))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::json;

    use crate::LccApp;

    /// Delete Rejected ▸ Move to Trash answers at once, the files go to the trash on a worker in one
    /// call, and the photos leave the library when it is done (issue #1588, entry 8).
    #[test]
    fn delete_rejected_moves_the_files_in_the_background_in_one_call() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-delete-background");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let mut paths = Vec::new();
        for i in 0..3u8 {
            let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120 + i * 40, 150, 255]; 64] };
            let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            let p = src.join(format!("p{i}.png"));
            std::fs::write(&p, png).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let calls = Arc::new(Mutex::new(Vec::<Vec<PathBuf>>::new()));
        let (seen, bin) = (calls.clone(), dir.join("bin"));
        // never the system trash: the files move to the test folder's bin
        session.trash = Some(Arc::new(move |files: &[PathBuf]| {
            seen.lock().unwrap().push(files.to_vec());
            std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
            for f in files {
                std::fs::rename(f, bin.join(f.file_name().ok_or("no name")?)).map_err(|e| e.to_string())?;
            }
            Ok(())
        }));
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        let ids: Vec<u64> =
            h.app.run("library.import", json!({"paths": paths})).unwrap()["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
        h.settle(Duration::from_secs(120));
        h.app.run("photo.flag", json!({"ids": ids, "flag": "reject"})).unwrap();

        let r = h.app.run("library.deleteRejected", json!({"files": "recycle", "confirm": true})).unwrap();
        assert_eq!(r["background"], true, "{r}");
        assert_eq!(r["files"], 3, "{r}");
        let again = h.app.run("photo.deleteFromDisk", json!({"ids": ids, "confirm": true}));
        let running = h.app.session.activity.list().iter().any(|t| t.kind == "deleteFromDisk");
        assert!(!running || again.is_err(), "a second delete waits for the first: {again:?}");

        let until = std::time::Instant::now() + Duration::from_secs(60);
        while ids.iter().any(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(*id)).is_some()) && std::time::Instant::now() < until {
            h.step();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ids.iter().all(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(*id)).is_none()), "the photos left the library");
        assert_eq!(calls.lock().unwrap().iter().map(Vec::len).collect::<Vec<_>>(), vec![3], "one call for the three files");
        assert!(std::fs::read_dir(&src).unwrap().next().is_none());
        // one undo step brings them back
        h.app.run("edit.undo", json!({})).unwrap();
        assert!(ids.iter().all(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(*id)).is_some()));
    }

    /// An app over a library in `dir` with `n` flagged-rejected photos in `dir/src` (tiny PNGs), whose trash is
    /// `trash`.
    fn rejected_photos(dir: &std::path::Path, n: usize, trash: lcc_engine::disk_delete::TrashFn) -> (crate::headless::Headless, Vec<u64>) {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let mut paths = Vec::new();
        for i in 0..n {
            let shade = u8::try_from(i % 200).unwrap();
            let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, shade, 150, 255]; 64] };
            let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            let p = src.join(format!("p{i:03}.png"));
            std::fs::write(&p, png).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        session.trash = Some(trash);
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        let ids: Vec<u64> =
            h.app.run("library.import", json!({"paths": paths})).unwrap()["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
        assert_eq!(ids.len(), n);
        h.settle(Duration::from_secs(120));
        h.app.run("photo.flag", json!({"ids": ids, "flag": "reject"})).unwrap();
        (h, ids)
    }

    /// Steps the app until the delete's activity row is gone (at most a minute).
    fn until_done(h: &mut crate::headless::Headless) {
        let until = std::time::Instant::now() + Duration::from_secs(60);
        while h.app.session.activity.list().iter().any(|t| t.kind == lcc_engine::disk_delete::KIND) && std::time::Instant::now() < until {
            h.step();
            std::thread::sleep(Duration::from_millis(20));
        }
        for _ in 0..3 {
            h.step();
        }
    }

    /// Moves `files` into `bin` (never the system trash).
    fn into_bin(bin: &std::path::Path, files: &[PathBuf]) -> Result<(), String> {
        std::fs::create_dir_all(bin).map_err(|e| e.to_string())?;
        for f in files {
            std::fs::rename(f, bin.join(f.file_name().ok_or("no name")?)).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Review of #2454: a worker that dies after its first batch went still takes that batch's photos out of the
    /// library (one undo step), keeps the rest, and says so.
    #[test]
    fn a_worker_that_dies_part_way_takes_out_only_the_photos_whose_files_went() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-delete-dies");
        let (bin, calls) = (dir.join("bin"), Arc::new(Mutex::new(0usize)));
        let seen = calls.clone();
        let trash: lcc_engine::disk_delete::TrashFn = Arc::new(move |files: &[PathBuf]| {
            let n = {
                let mut c = seen.lock().unwrap();
                *c += 1;
                *c
            };
            assert!(n < 2, "the trash panicked (test)");
            into_bin(&bin, files)
        });
        let n = lcc_engine::disk_delete::TRASH_BATCH + 1;
        let (mut h, ids) = rejected_photos(&dir, n, trash);
        let r = h.app.run("library.deleteRejected", json!({"files": "recycle", "confirm": true})).unwrap();
        assert_eq!(r["background"], true, "{r}");
        until_done(&mut h);
        let left = ids.iter().filter(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(**id)).is_some()).count();
        assert_eq!(left, 1, "the first batch's photos left; the one whose file never went stays");
        assert_eq!(std::fs::read_dir(dir.join("src")).unwrap().count(), 1);
        assert!(h.painted_text().join("\n").contains("stopped unexpectedly"), "said so");
        h.app.run("edit.undo", json!({})).unwrap();
        assert!(ids.iter().all(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(*id)).is_some()), "one undo step");
    }

    /// Review of #2454: opening another catalog during a delete asks first; Switch Anyway stops it between batches
    /// and waits, and the photos whose files went leave the first catalog before it closes.
    #[test]
    fn a_switch_during_a_delete_waits_and_the_photos_leave_the_first_catalog() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-delete-switch");
        let bin = dir.join("bin");
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let open_gate = gate.clone();
        // the first call waits for the test to let it go, as a slow share would
        let trash: lcc_engine::disk_delete::TrashFn = Arc::new(move |files: &[PathBuf]| {
            let until = std::time::Instant::now() + Duration::from_secs(30);
            while !gate.load(std::sync::atomic::Ordering::Acquire) && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            into_bin(&bin, files)
        });
        let (mut h, ids) = rejected_photos(&dir, 3, trash);
        h.app.run("library.deleteRejected", json!({"files": "recycle", "confirm": true})).unwrap();
        let r = h.app.run("app.openLibrary", json!({"path": dir.join("second").to_string_lossy()})).unwrap();
        assert_eq!(r["asking"], true, "a running delete asks first: {r}");
        h.step();
        h.step();
        assert_eq!(h.request("ui.clickWidget", json!({"id": "button:switchAnyway"}), Duration::from_secs(60))["ok"], true);
        for _ in 0..4 {
            h.step();
        }
        assert!(h.app.session.library.as_ref().is_some_and(|l| l.dir.ends_with("lib")), "the first catalog stays open meanwhile");
        open_gate.store(true, std::sync::atomic::Ordering::Release);
        until_done(&mut h);
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.session.library.as_ref().is_some_and(|l| l.dir.ends_with("second")), "then the switch was made");
        assert!(!h.painted_text().join("\n").contains("after another library was opened"), "no late delete");
        assert_eq!(std::fs::read_dir(dir.join("src")).unwrap().count(), 0, "the batch under way finished");
        // back in the first catalog: the photos left it
        h.app.run("app.openLibrary", json!({"path": dir.join("lib").to_string_lossy()})).unwrap();
        for _ in 0..3 {
            h.step();
        }
        assert!(ids.iter().all(|id| h.app.session.catalog.photo(lcc_catalog::PhotoId(*id)).is_none()), "the photos left the first catalog");
    }
}
