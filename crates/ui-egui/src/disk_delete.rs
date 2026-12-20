//! Delete from Disk in the app (`photo.deleteFromDisk`, and `library.deleteRejected` with `files: recycle`): the
//! files go to the system trash on a worker, with a row in the activity stack that can stop it between batches, and
//! the photos whose files went leave the library back here, in one undo step (issue #1588, entry 8: run in place, a
//! large delete froze the window, one Finder call per file on macOS). Agents get the engine's report with
//! `wait: true`, which runs the command in place.

use lcc_engine::cmd::library::{BROWSED_NO_DELETE, rejected_in_view, select_after_deletion};
use lcc_engine::disk_delete as engine;
use serde_json::{Value, json};

use crate::LccApp;

/// The activity row's kind and label, as the engine's in-place run shows them.
const KIND: &str = "deleteFromDisk";
const LABEL: &str = "Deleting from disk";

/// Said when the library changed while its files were going to the trash.
const OTHER_LIBRARY: &str = "Delete from Disk finished after another library was opened: the files are in the system trash, and their photos are still in the library they came from";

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
    if app.session.activity.list().iter().any(|t| t.kind == KIND) {
        return Some(Err("Delete from Disk is still moving files to the system trash: wait for it to finish".into()));
    }
    let job = match engine::prepare(&mut app.session, &params) {
        Ok(job) => job,
        Err(e) => return Some(Err(e.to_string())),
    };
    let files = job.files();
    let before = app.session.visible_cloned();
    let library = app.session.library_generation();
    let work = move |task: lcc_engine::activity::TaskHandle| engine::trash_files(job, &task);
    let done = move |app: &mut LccApp, ctx: &egui::Context, out: engine::Outcome| {
        if app.session.library_generation() != library {
            log::warn!("{OTHER_LIBRARY}");
            return app.toast_error(ctx, OTHER_LIBRARY);
        }
        let r = app.session.execute_fn("photo.deleteFromDisk", |s| {
            let r = engine::finish(s, out)?;
            select_after_deletion(s, &before);
            Ok(r)
        });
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
    let row = (KIND, lcc_engine::activity::Cancel::Yes, lcc_engine::activity::Unit::Count);
    if let Err(e) = crate::tasks::spawn_with_handle(app, LABEL, row, work, done) {
        return Some(Err(e));
    }
    Some(Ok(json!({"background": true, "files": files})))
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
}
