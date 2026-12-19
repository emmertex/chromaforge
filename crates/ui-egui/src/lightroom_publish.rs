//! Import Lightroom Publish Services in the app: the catalog is read on a worker thread (seconds on a large catalog,
//! which froze the window when the command ran in place), with a row in the activity stack that can stop the read.
//! What was read is applied back here through the session's command wrapper, unless another library was opened
//! meanwhile. Agents get the engine's report with `wait: true`, which runs the command in place.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lcc_engine::lightroom_publish as engine;
use serde_json::{Value, json};

use crate::LccApp;
use crate::pick::{PickRequest, Picked};

/// The activity row's label while the catalog is read.
pub const LABEL: &str = engine::LABEL;

/// `library.importLightroomPublish` from the app → `{background: true, path}` once the read has started. `None` hands
/// the command to the engine (`wait: true`). Without `path` it asks for the catalog first.
pub fn command(app: &mut LccApp, p: &Value) -> Option<Result<Value, String>> {
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let mut p = p.clone();
    if p.get("path").and_then(Value::as_str).is_none_or(|x| x.trim().is_empty()) {
        let req = PickRequest::file(crate::i18n::tr("Import Lightroom Publish Services"), crate::i18n::tr("Lightroom Classic Catalog"), &["lrcat"]);
        let picked =
            crate::pick::ask(app, engine::COMMAND, &p, "path", req, |s| s.pick_lightroom_catalog.as_mut().and_then(|f| f()).map(|x| vec![x]));
        match picked {
            Picked::Now(v) => match v.into_iter().next() {
                Some(path) => {
                    if let Some(o) = p.as_object_mut() {
                        o.insert("path".into(), json!(path));
                    } else {
                        p = json!({"path": path});
                    }
                }
                None => return Some(Ok(Value::Null)),
            },
            // asked: the command comes back with `path` once one is chosen
            Picked::Later => return Some(Ok(Value::Null)),
            // no file dialog here (agents, tests): the engine refuses the missing `path`
            Picked::Unavailable => return None,
        }
    }
    Some(start(app, p))
}

fn start(app: &mut LccApp, p: Value) -> Result<Value, String> {
    if crate::lightroom_import::is_running(app) {
        return Err("a Lightroom catalog task is already running".into());
    }
    let path: PathBuf = engine::check(&app.session, &p).map_err(|e| e.to_string())?;
    let library = app.session.library_generation();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopped = cancel.clone();
    let read = path.clone();
    let work = move |task: lcc_engine::activity::TaskHandle| {
        let (total, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        // the row counts the tables read, from a watcher that ends with the read
        let finished = Arc::new(AtomicBool::new(false));
        let watcher = {
            let (total, done, finished, task) = (total.clone(), done.clone(), finished.clone(), task.clone());
            std::thread::Builder::new().name("lc-lightroom-publish-progress".into()).spawn(move || {
                while !finished.load(Ordering::Relaxed) {
                    task.progress(done.load(Ordering::Relaxed) as u64, total.load(Ordering::Relaxed) as u64);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            })
        };
        let r = lcc_engine::guard::catch("Lightroom publish import", || engine::prepare(&read, &flag, &total, &done)).and_then(|r| r);
        finished.store(true, Ordering::Relaxed);
        if let Ok(w) = watcher {
            let _ = w.join();
        }
        r
    };
    let done = move |app: &mut LccApp, ctx: &egui::Context, read: Result<engine::Prepared, String>| {
        if app.session.library_generation() != library {
            return;
        }
        let prepared = match read {
            Ok(prepared) => prepared,
            Err(_) if stopped.load(Ordering::Relaxed) => return app.toast(ctx, crate::i18n::tr("Lightroom import cancelled")),
            Err(e) => return app.toast_error(ctx, crate::i18n::tr_format!("Lightroom publish import failed: {e}", e = e)),
        };
        match app.session.execute_fn(engine::COMMAND, |s| engine::apply(s, &p, prepared)) {
            Ok(report) => {
                let message = message(&report);
                app.toast(ctx, message);
            }
            Err(e) => app.toast_error(ctx, crate::i18n::tr_format!("Lightroom publish import failed: {e}", e = e.to_string())),
        }
    };
    crate::tasks::spawn_tracked(app, LABEL, engine::KIND, cancel, work, done)?;
    Ok(json!({"background": true, "path": path}))
}

/// What the import did, in the UI language; its warnings go to the log (the command's report lists them too).
fn message(report: &Value) -> String {
    let services = report["services"].as_array().map(Vec::as_slice).unwrap_or_default();
    let warnings = report["warnings"].as_array().map(Vec::as_slice).unwrap_or_default();
    for w in warnings.iter().filter_map(Value::as_str) {
        log::warn!("Lightroom publish import: {w}");
    }
    let message = if report["dryRun"].as_bool() == Some(true) {
        let count = services.iter().filter(|s| s.get("skipped").is_none()).count();
        let photos: u64 = services.iter().filter(|s| s.get("skipped").is_none()).filter_map(|s| s["inLibrary"].as_u64()).sum();
        crate::i18n::tr_format!(
            "Lightroom publish services checked: {services} to import, {photos} photos already published",
            services = count,
            photos = photos
        )
    } else {
        let made: Vec<&Value> = services.iter().filter_map(|s| s.get("service")).collect();
        let photos: u64 = made.iter().flat_map(|m| m["collections"].as_array().into_iter().flatten()).filter_map(|c| c["published"].as_u64()).sum();
        crate::i18n::tr_format!(
            "Lightroom publish services imported: {services}, {photos} photos already published",
            services = made.len(),
            photos = photos
        )
    };
    if warnings.is_empty() {
        message
    } else {
        format!("{message}{}", crate::i18n::tr_format!(" ({n} warnings, listed in the log)", n = warnings.len()))
    }
}
