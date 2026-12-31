use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use lcc_engine::activity::{Cancel, TaskGuard};
use lcc_engine::export::{AfterExport, Destination, ExportOptions, PreparedExport, run_batch_cancellable, set_video_hooks};
use serde_json::{Value, json};

use crate::{CommandError, LccApp};

pub struct ExportTask {
    pub total: usize,

    pub progress: Arc<Mutex<(usize, String)>>,
    pub cancel: Arc<AtomicBool>,

    rx: Receiver<Result<(Vec<Value>, Option<Value>, bool), String>>,

    guard: TaskGuard,

    pub plugin_destination: Option<Value>,

    limit_from: Option<u8>,
}

impl ExportTask {
    pub(crate) fn new(
        total: usize,
        progress: Arc<Mutex<(usize, String)>>,
        cancel: Arc<AtomicBool>,
        rx: Receiver<Result<(Vec<Value>, Option<Value>, bool), String>>,
        guard: TaskGuard,
    ) -> Self {
        Self { total, progress, cancel, rx, guard, plugin_destination: None, limit_from: None }
    }

    pub fn status(&self) -> Value {
        let (done, current) = self.progress.lock().map(|g| g.clone()).unwrap_or_default();
        json!({"total": self.total, "done": done, "current": current})
    }
}

pub struct Queued {
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,

    after: Option<AfterExport>,
    then: Option<Then>,
    cancel: Arc<AtomicBool>,

    row: TaskGuard,

    pub plugin_destination: Option<Value>,
}

pub fn start(
    app: &mut LccApp,
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    after: Option<AfterExport>,
) -> Result<Value, String> {
    start_then(app, items, opts, to, after, None)
}

pub type Then = Box<dyn FnOnce(&[Value]) -> Option<Value> + Send>;

pub fn start_then(
    app: &mut LccApp,
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    after: Option<AfterExport>,
    then: Option<Then>,
) -> Result<Value, String> {
    if app.export.is_some() {
        app.services.write_shared.as_ref().ok_or("no background writer")?;
        let total = items.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let label = crate::i18n::tr_format!("Waiting to export {total} photo{}", if total == 1 { "" } else { "s" }, total = total);
        let row = app.session.activity.start("export", &label, Cancel::Flag(cancel.clone()));
        row.progress(0, total as u64);
        app.export_queue.push_back(Queued { items, opts, to, after, then, cancel, row, plugin_destination: None });
        return Ok(json!({"background": true, "total": total, "queued": app.export_queue.len()}));
    }
    start_now(app, items, opts, to, after, then)
}

fn start_next(app: &mut LccApp, ctx: &egui::Context) {
    app.export_queue.retain(|q| !q.cancel.load(Ordering::Relaxed));
    while let Some(q) = app.export_queue.front() {
        #[cfg(not(target_arch = "wasm32"))]
        let photos_busy = q.opts.add_to_photos && app.session.apple_photos_imports.running().is_some();
        #[cfg(target_arch = "wasm32")]
        let photos_busy = false;
        if photos_busy {
            q.row.detail(crate::i18n::tr("waiting for Apple Photos"));
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        let Some(Queued { mut items, opts, to, after, then, plugin_destination, .. }) = app.export_queue.pop_front() else { return };
        let guard = Arc::new(app.session.original_guard());
        for item in &mut items {
            item.use_guard(guard.clone());
        }
        // and their privacy choices as the library has them now (FX-243)
        lcc_engine::export::refresh_privacy_all(&mut items, &app.session);
        match start_now(app, items, opts, to, after, then) {
            Ok(_) => {
                if let Some(t) = app.export.as_mut() {
                    t.plugin_destination = plugin_destination;
                }
                return;
            }
            Err(e) => {
                app.toast_error(ctx, crate::i18n::tr_format!("A waiting export could not start: {e}", e = crate::command_error::in_language(&e)))
            }
        }
    }
}

fn start_now(
    app: &mut LccApp,
    mut items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    after: Option<AfterExport>,
    then: Option<Then>,
) -> Result<Value, String> {
    let after = match after {
        Some(after) => after,
        None => app.session.after_export(&opts)?,
    };
    let write = app.services.write_shared.clone().ok_or("no background writer")?;
    let total = items.len();
    let limit_from = opts.limit_kb.map(|_| opts.quality);
    let progress = Arc::new(Mutex::new((0, String::new())));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let (p, c) = (progress.clone(), cancel.clone());

    let guard = app.session.activity.start_batch("export", "Exporting", Cancel::Flag(cancel.clone()));
    guard.reports_itself();
    guard.progress(0, total as u64);
    let row = guard.handle();

    if items.iter().any(PreparedExport::is_video) {
        let r = row.clone();
        let progress: lcc_engine::export_video::VideoProgress =
            Arc::new(move |name: &str, x: f64| r.detail(&format!("{name} {:.0}%", x.clamp(0.0, 1.0) * 100.0)));
        set_video_hooks(&mut items, &lcc_engine::export_video::VideoHooks { cancel: cancel.clone(), progress: Some(progress) });
    }

    let adding = crate::i18n::tr("Adding to Apple Photos…").to_string();
    let work = move || {
        let mut w = |path: &str, bytes: &[u8]| write(path, bytes);

        let flag = Some(c.clone());
        let r = run_batch_cancellable(
            items,
            &opts,
            &to,
            &mut w,
            &|path| std::path::Path::new(path).exists(),
            false,
            &mut |done, name| {
                if let Ok(mut g) = p.lock() {
                    *g = (done, name.to_string());
                }
                !c.load(Ordering::Relaxed)
            },
            flag,
        );
        let r = r.map(|files| {
            if !after.is_none() {
                row.set_cancellable(false);
                if let Ok(mut g) = p.lock() {
                    g.1 = adding;
                }
            }
            let cancelled = c.load(Ordering::Relaxed);
            let photos = after.run(&files, cancelled);
            let mut files = files;
            if !cancelled && let Some(then) = then {
                files.extend(then(&files));
            }
            (files, photos, cancelled)
        });
        let _ = tx.send(r);
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("export".into()).spawn(work).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    app.export = Some(ExportTask { total, progress, cancel, rx, guard, plugin_destination: None, limit_from });
    Ok(json!({"background": true, "total": total}))
}

/// What a finished sheet reports to the finished-export notice: the command's own reply (one place
/// names its keys, warnings included), marked so the notice knows it is a sheet.
fn sheet_reply(doc: &lcc_engine::creations::ContactSheetPdf, path: &str) -> Value {
    let mut reply = doc.reply(path);
    if let Some(o) = reply.as_object_mut() {
        o.insert("contactSheet".into(), json!(true));
    }
    reply
}

pub fn start_contact_sheet(app: &mut LccApp, params: &Value) -> Result<Value, CommandError> {
    if app.export.is_some() {
        return Err(lcc_brand::msgid("an export is already running").into());
    }
    let path = params.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or("missing path")?.to_string();
    app.session.check_write_target(&path)?;
    let guard = app.session.original_guard();
    let prepared = lcc_engine::creations::prepare_contact_sheet(&mut app.session, params)?;
    let total = prepared.len();
    let write = app.services.write_shared.clone();
    let progress = Arc::new(Mutex::new((0, String::new())));
    let cancel = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancel.clone());
    let (tx, rx) = channel();
    // (the row exists before the worker, which says on it when memory runs short and it waits)
    let row = app.session.activity.start("export", "Exporting contact sheet", Cancel::Flag(cancel.clone()));
    let handle = row.handle();
    let work = move || {
        let say = |note: lcc_engine::pressure_watch::Note| handle.detail(note.text());
        let stopped = || c.load(Ordering::Relaxed);
        let watch = lcc_engine::pressure_watch::Watch::with_row(&say, &stopped);
        let result = prepared
            .run_watched(
                &|done| {
                    if let Ok(mut g) = p.lock() {
                        g.0 = done;
                    }
                    !c.load(Ordering::Relaxed)
                },
                &watch,
            )
            .and_then(|doc| {
                // (the renders are done: a note left from the last look at memory is stale)
                watch.clear();
                if c.load(Ordering::Relaxed) {
                    return Err("Contact sheet cancelled".into());
                }
                guard.check(std::path::Path::new(&path))?;
                match write {
                    Some(write) => write(&path, &doc.bytes)?,
                    None => lcc_engine::export::write_file(&path, &doc.bytes)?,
                }
                Ok(vec![sheet_reply(&doc, &path)])
            });

        let _ = tx.send(result.map(|files| (files, None, c.load(Ordering::Relaxed))));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("contact-sheet".into()).spawn(work).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    row.progress(0, total as u64);
    app.export = Some(ExportTask { total, progress, cancel, rx, guard: row, plugin_destination: None, limit_from: None });
    Ok(json!({"background": true, "total": total}))
}

/// What the poll puts on the task's row as its detail: the photo being made, if one is named.
fn detail_to_show(current: &str) -> Option<&str> {
    Some(current).filter(|c| !c.is_empty())
}

pub fn apple_photos_note(outcome: &Value) -> String {
    let error = outcome.get("error").and_then(Value::as_str);
    // an error with `imported`: a later batch failed after Photos had added earlier ones, so it
    // leads with what was added, the error in brackets as a warning is
    if let Some(e) = error
        && outcome.get("imported").is_none()
    {
        return crate::i18n::tr_format!("not added to Apple Photos: {e}", e = e);
    }
    if let Some(why) = outcome.get("skipped").and_then(Value::as_str) {
        if outcome.get("cancelled").and_then(Value::as_bool) == Some(true) {
            return crate::i18n::tr("not added to Apple Photos (cancelled)").to_string();
        }
        return crate::i18n::tr_format!("not added to Apple Photos: {e}", e = why);
    }
    let n = outcome.get("imported").and_then(Value::as_u64).unwrap_or(0);
    let mut m = match outcome.get("album").and_then(Value::as_str) {
        Some(album) => crate::i18n::tr_format!("{n} added to Apple Photos album “{album}”", n = n, album = album),
        None => crate::i18n::tr_format!("{n} added to Apple Photos", n = n),
    };
    if let Some(w) = error.or_else(|| outcome.get("warning").and_then(Value::as_str)) {
        m += &format!(" ({w})");
    }
    m
}

#[cfg(not(target_arch = "wasm32"))]
pub fn poll_photos(app: &mut LccApp, ctx: &egui::Context) {
    let jobs = app.session.apple_photos_imports.all();
    if jobs.iter().any(|j| !j.finished()) {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    for job in jobs {
        if job.take_announcement() {
            let outcome = job.json();
            let msg = apple_photos_note(&outcome);
            if outcome.get("error").is_some() {
                app.toast_error(ctx, msg);
            } else {
                app.toast(ctx, msg);
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn poll_photos(_: &mut LccApp, _: &egui::Context) {}

const LOW_LIMIT_QUALITY: u64 = 40;

pub fn limit_quality_note(files: &[Value], requested: u8) -> Option<String> {
    let q = files.iter().filter_map(|f| f.get("quality").and_then(Value::as_u64)).filter(|&q| q < u64::from(requested)).min()?;
    Some(if q < LOW_LIMIT_QUALITY {
        crate::i18n::tr_format!("JPEG quality {q} to fit the size limit (a smaller size or a larger limit keeps more quality)", q = q)
    } else {
        crate::i18n::tr_format!("JPEG quality {q} to fit the size limit", q = q)
    })
}

pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    let Some(task) = &app.export else {
        if !app.export_queue.is_empty() {
            start_next(app, ctx);
        }
        return;
    };
    match task.rx.try_recv() {
        Ok(r) => {
            let cancelled = matches!(&r, Ok((_, _, true)));
            let total = task.total;
            let limit_from = task.limit_from;

            if let Ok((files, _, _)) = &r {
                task.guard.progress(files.len() as u64, total as u64);
                for f in files.iter().filter(|f| f.get("error").is_some()) {
                    let name = f.get("file").and_then(Value::as_str).unwrap_or("");
                    let why = f["error"].as_str().unwrap_or("error");
                    // (kept as template and values, so that the activity list can show the reason translated)
                    task.guard.count_failed(&lcc_engine::said::message("{name}: {why}", &[("name", &name), ("why", &why)]));
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            let destination = task.plugin_destination.clone();
            app.export = None;
            if let Ok((files, _, _)) = &r {
                lcc_engine::export::mark_exported(&mut app.session, files);
            }

            let mut photos_failed = matches!(&r, Ok((_, Some(p), _)) if p.get("error").is_some());
            let export_failed = r.is_err();
            let msg = match r {
                Ok((files, photos, _)) => {
                    let sheet = files.first().filter(|f| f["contactSheet"] == true);
                    use lcc_engine::export::FileOutcome;
                    let ok = files.iter().filter(|f| matches!(FileOutcome::of(f), FileOutcome::Written { .. })).count();
                    let failed: Vec<&Value> = files.iter().filter(|f| matches!(FileOutcome::of(f), FileOutcome::Failed { .. })).collect();
                    let skipped = files.iter().filter(|f| matches!(FileOutcome::of(f), FileOutcome::Skipped { .. })).count();
                    let mut m =
                        crate::i18n::tr_format!("Exported {ok} of {total} photo{}", if total == 1 { "" } else { "s" }, ok = ok, total = total);
                    let timelapse = files.first().filter(|f| f["timelapse"] == true);
                    if let Some(t) = timelapse {
                        m = crate::i18n::tr_format!(
                            "Exported timelapse: {photos} photos, {frames} frames",
                            photos = t["photos"].as_u64().unwrap_or(0),
                            frames = t["frames"].as_u64().unwrap_or(0)
                        );
                    }
                    if let Some(sheet) = sheet {
                        m = format!("Exported contact sheet: {} photos, {} pages", sheet["photos"], sheet["pages"]);
                    }
                    if let Some(pdf) = files.first().filter(|f| f["print"] == true) {
                        m = format!("Printed to PDF: {} photos, {} pages", pdf["photos"], pdf["pages"]);
                    }
                    if skipped > 0 {
                        m += &crate::i18n::tr_format!(" · {skipped} skipped (file exists)", skipped = skipped);
                    }
                    if let Some(first) = failed.first() {
                        m += &crate::i18n::tr_format!(
                            " · {} failed: {}",
                            failed.len(),
                            crate::command_error::in_language(first["error"].as_str().unwrap_or("error"))
                        );
                    }

                    m += &warnings_note(&lcc_engine::export_warnings::warnings_of_all(&files));

                    if let Some(e) = files.iter().rev().find_map(|f| f.get("email")) {
                        m = crate::email_photo::note(e);
                        if let Some(first) = failed.first() {
                            m += &crate::i18n::tr_format!(
                                " · {} failed: {}",
                                failed.len(),
                                crate::command_error::in_language(first["error"].as_str().unwrap_or("error"))
                            );
                        }
                        photos_failed |= e.get("folder").is_some();
                    }
                    if let Some(note) = limit_from.and_then(|q| limit_quality_note(&files, q)) {
                        m += " · ";
                        m += &note;
                    }
                    if cancelled {
                        m += " · cancelled";
                    }
                    if let Some(photos) = &photos {
                        m += " · ";
                        m += &apple_photos_note(photos);
                    }
                    app.last_export_result = Some(json!({"files": files, "cancelled": cancelled, "applePhotos": photos}));

                    #[cfg(not(target_arch = "wasm32"))]
                    if sheet.is_none() && timelapse.is_none() {
                        crate::panels::plugins::after_export(app, ctx, &files, destination.as_ref());
                    }
                    m
                }
                Err(e) => e,
            };
            if photos_failed || export_failed {
                app.toast_error(ctx, msg);
            } else {
                app.toast(ctx, msg);
            }

            start_next(app, ctx);
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            let (done, current) = task.progress.lock().map(|g| g.clone()).unwrap_or_default();
            task.guard.progress(done as u64, task.total as u64);
            // (a task that names no photo, a contact sheet, leaves the row's text to its worker: a memory note)
            if let Some(text) = detail_to_show(&current) {
                task.guard.detail(text);
            }

            app.export_queue.retain(|q| !q.cancel.load(Ordering::Relaxed));
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            app.export = None;
            app.toast_error(ctx, crate::i18n::tr("Export stopped unexpectedly"));
            start_next(app, ctx);
        }
    }
}

/// What a finished job's notice adds about its warnings: how many, and the first (an app notice is a line, not a list: the
/// whole set is in the result the command returns, which the command line prints in full). The one note every app front
/// end uses for an export's warnings (the export queue, Edit In, Edit External, Render to DNG, the web gallery, a publish
/// run, a book), read from the result by [`lcc_engine::export_warnings::warnings_of`]. Empty when there are none.
pub(crate) fn warnings_note(warnings: &[String]) -> String {
    match warnings.first() {
        Some(first) => {
            let n = warnings.len();
            format!(" · {}", crate::i18n::tr_format!("{n} warning{}: {first}", if n == 1 { "" } else { "s" }, n = n, first = first))
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod contact_sheet_tests {
    use super::*;
    use crate::pick::{PickKind, PickRequest};
    use crate::state::Dialog;
    use std::time::{Duration, Instant};

    #[test]
    fn contact_sheet_menu_dialog_picker_and_background_export() {
        let asked = Arc::new(Mutex::new(Vec::<PickRequest>::new()));
        let requests = asked.clone();
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let written = bytes.clone();
        let services = crate::Services {
            picker: Some(Box::new(move |req| {
                requests.lock().unwrap().push(req);
                let (tx, rx) = channel();
                tx.send(Ok(vec!["Contact Sheet.pdf".into()])).unwrap();
                Ok(rx)
            })),
            write_shared: Some(Arc::new(move |path, data| {
                assert_eq!(path, "Contact Sheet.pdf");
                *written.lock().unwrap() = data.to_vec();
                Ok(())
            })),
            ..Default::default()
        };

        let demo = lcc_engine::Session::with_demo();
        let id = demo.active().unwrap();
        let mut photo = (**demo.catalog.photo(id).unwrap()).clone();
        photo.width = 96;
        photo.height = 64;
        let mut session = lcc_engine::Session::new();
        session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
        let mut app = LccApp::new(session, services);
        app.run("dialog.contactSheet", json!({})).unwrap();
        let Some(Dialog::ContactSheet { options }) = app.ui.dialog.as_mut() else { panic!("no contact sheet settings") };
        options.paper = "letter".into();
        options.landscape = true;
        let dialog = app.ui.dialog.take().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut app, &dialog).unwrap();
        assert_eq!(app.pending_picks.len(), 1);
        let ctx = egui::Context::default();
        crate::pick::poll(&mut app, &ctx);
        assert!(app.pending_picks.is_empty());
        assert!(app.export.is_some(), "picker did not start export: {:?}", app.ui.toasts);

        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            poll(&mut app, &ctx);
            if app.export.is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "export did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = app.last_export_result.as_ref().unwrap_or_else(|| panic!("export failed: {:?}", app.ui.toasts));
        let req = asked.lock().unwrap();
        assert_eq!(req[0].kind, PickKind::Save);
        assert_eq!(req[0].filter.as_ref().unwrap().1, &["pdf"]);
        assert_eq!(req[0].file_name.as_deref(), Some("Contact Sheet.pdf"));
        let b = bytes.lock().unwrap();
        assert!(b.starts_with(b"%PDF-"));
        // US Letter turned landscape, through the Print module's page setup
        let text = String::from_utf8_lossy(&b);
        let media = text.split("/MediaBox [").nth(1).unwrap_or_default();
        assert!(media.starts_with("0 0 792 612"), "{}", media.get(..40).unwrap_or(media));
        assert_eq!(result["files"][0]["photos"], 1);
        // the reply is the command's own (`ContactSheetPdf::reply`) with the sheet marker, and says there were no warnings
        let sheet = &result["files"][0];
        assert_eq!(sheet["warnings"], json!([]), "the sheet's warnings are reported: {result}");
        let mut keys: Vec<&str> = sheet.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["bytes", "contactSheet", "pages", "path", "photos", "warnings"]);
        assert_eq!((sheet["path"].as_str(), sheet["bytes"].as_u64()), (Some("Contact Sheet.pdf"), Some(b.len() as u64)));
    }

    /// A sheet that finished with warnings says so in the notice: how many, and the first.
    #[test]
    fn a_contact_sheet_with_warnings_says_so_when_it_finishes() {
        let sheet = |warnings: &[&str]| {
            let doc = lcc_engine::creations::ContactSheetPdf::new(b"%PDF-".to_vec(), 1, 3, warnings.iter().map(|w| w.to_string()).collect());
            let reply = sheet_reply(&doc, "Sheet.pdf");
            assert_eq!(reply["warnings"], json!(warnings), "the reply carries the warnings");
            let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
            let (tx, rx) = channel();
            tx.send(Ok((vec![reply], None, false))).unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let guard = app.session.activity.start("export", "Exporting contact sheet", Cancel::Flag(cancel.clone()));
            app.export = Some(ExportTask::new(3, Arc::new(Mutex::new((0, String::new()))), cancel, rx, guard));
            poll(&mut app, &egui::Context::default());
            assert!(app.export.is_none());
            app.ui.toast().map(|t| t.text.clone()).unwrap_or_default()
        };
        let none = sheet(&[]);
        assert!(none.starts_with("Exported contact sheet: 3 photos, 1 pages") && !none.contains("warning"), "{none}");
        let one = sheet(&["photo 7: not prepared"]);
        assert!(one.ends_with(" · 1 warning: photo 7: not prepared"), "{one}");
        let two = sheet(&["photo 7: not prepared", "photo 9: not prepared"]);
        assert!(two.ends_with(" · 2 warnings: photo 7: not prepared"), "{two}");
    }

    /// `app.contactSheet` completes the name it is given to a `.pdf`, whichever way the name arrives:
    /// the save dialog's answer (the real route: `pick::poll` runs the command again with the answer
    /// in `path`) or a path in the call. The file written is the completed name. The headless
    /// `export.contactSheet` still refuses a name that is not a `.pdf`.
    #[test]
    fn app_contact_sheet_completes_a_bare_name_by_either_route() {
        let one_photo = |services: crate::Services| {
            let demo = lcc_engine::Session::with_demo();
            let id = demo.active().unwrap();
            let mut photo = (**demo.catalog.photo(id).unwrap()).clone();
            photo.width = 96;
            photo.height = 64;
            let mut session = lcc_engine::Session::new();
            session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
            LccApp::new(session, services)
        };
        let written = Arc::new(Mutex::new(Vec::<String>::new()));
        let finish = |app: &mut LccApp| {
            let ctx = egui::Context::default();
            let deadline = Instant::now() + Duration::from_secs(300);
            while app.export.is_some() {
                poll(app, &ctx);
                assert!(Instant::now() < deadline, "export did not finish");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let log = written.clone();
        let writer: Arc<dyn Fn(&str, &[u8]) -> Result<(), String> + Send + Sync> = Arc::new(move |path, _| {
            log.lock().unwrap().push(path.to_string());
            Ok(())
        });

        // route 1: a save dialog that answers with a bare name (no .pdf), then pick::poll re-runs the command
        let answers = ["Sheet", "Sheet.PDF", "v1.2"];
        for answer in answers {
            let picker: crate::pick::Picker = Box::new(move |_| {
                let (tx, rx) = channel();
                tx.send(Ok(vec![answer.to_string()])).unwrap();
                Ok(rx)
            });
            let mut app = one_photo(crate::Services { picker: Some(picker), write_shared: Some(writer.clone()), ..Default::default() });
            assert_eq!(app.run("app.contactSheet", json!({})).unwrap(), Value::Null, "the dialog is open");
            assert!(app.export.is_none() && app.pending_picks.len() == 1);
            crate::pick::poll(&mut app, &egui::Context::default());
            assert!(app.export.is_some(), "the answer started the export: {:?}", app.ui.toasts);
            finish(&mut app);
        }
        // route 2: no dialog (a script, or a build without one), the name in the call
        for path in ["Script", "Script.pdf"] {
            let mut app = one_photo(crate::Services { write_shared: Some(writer.clone()), ..Default::default() });
            app.run("app.contactSheet", json!({"path": path})).unwrap();
            finish(&mut app);
        }
        // a blank name is not completed to a hidden `.pdf`: it is refused as missing
        let mut app = one_photo(crate::Services { write_shared: Some(writer.clone()), ..Default::default() });
        for blank in ["", "  "] {
            let e = app.run("app.contactSheet", json!({"path": blank})).unwrap_err();
            assert!(e.contains("missing path"), "{blank:?}: {e}");
        }
        assert!(app.export.is_none());
        assert_eq!(*written.lock().unwrap(), ["Sheet.pdf", "Sheet.PDF", "v1.2.pdf", "Script.pdf", "Script.pdf"]);

        // the headless command keeps its rule
        let e = app.session.execute("export.contactSheet", &json!({"path": "Sheet"})).unwrap_err().to_string();
        assert!(e.contains("give a path ending in .pdf"), "{e}");
    }

    #[test]
    fn contact_sheet_export_shows_a_row_and_its_cross_stops_it() {
        let mut app =
            LccApp::new(lcc_engine::Session::with_demo(), crate::Services { write_shared: Some(Arc::new(|_, _| Ok(()))), ..Default::default() });
        let ids: Vec<_> = app.session.catalog.photos().take(24).map(|p| p.id.0).collect();
        start_contact_sheet(&mut app, &json!({"path": "Sheet.pdf", "ids": ids})).unwrap();
        let rows = app.session.activity.list();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].total), ("export", "Exporting contact sheet", 24));
        assert!(rows[0].cancellable);
        app.session.activity.cancel(rows[0].id).unwrap();
        assert!(app.export.as_ref().unwrap().cancel.load(Ordering::Relaxed), "the stack's ✕ stops the sheet");
        let task = app.export.take().unwrap();
        assert!(task.rx.recv_timeout(Duration::from_secs(20)).unwrap().is_err(), "a stopped sheet is not written");
        drop(task);
        assert!(app.session.activity.list().is_empty(), "the row goes with the export");
    }

    #[test]
    fn cancelled_contact_sheet_never_calls_writer() {
        let mut app = LccApp::new(
            lcc_engine::Session::with_demo(),
            crate::Services { write_shared: Some(Arc::new(|_, _| panic!("cancelled export wrote a file"))), ..Default::default() },
        );
        let ids: Vec<_> = app.session.catalog.photos().take(24).map(|p| p.id.0).collect();
        start_contact_sheet(&mut app, &json!({"path": "Cancelled.pdf", "ids": ids})).unwrap();
        app.export.as_ref().unwrap().cancel.store(true, Ordering::Relaxed);
        let task = app.export.take().unwrap();
        assert!(task.rx.recv_timeout(Duration::from_secs(20)).unwrap().is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A contact sheet names no photo, and its row's text is the worker's memory note: the poll must not wipe it each frame.
    #[test]
    fn the_poll_leaves_a_rows_note_alone_when_no_photo_is_named() {
        assert_eq!(detail_to_show(""), None);
        assert_eq!(detail_to_show("IMG_0001.NEF"), Some("IMG_0001.NEF"));
        // (pinned: a name of only a space is a name)
        assert_eq!(detail_to_show(" "), Some(" "));
    }

    #[test]
    fn a_size_limit_quality_is_reported_only_when_it_lowered_something() {
        assert_eq!(limit_quality_note(&[json!({"path": "a.jpg"}), json!({"path": "b.jpg", "quality": 90})], 90), None);
        let files = [json!({"path": "a.jpg", "quality": 72}), json!({"error": "disk full"}), json!({"path": "b.jpg", "quality": 12})];
        assert!(limit_quality_note(&files, 90).is_some_and(|n| n.contains("12")));
    }

    #[test]
    fn apple_photos_outcomes_read_well() {
        assert_eq!(apple_photos_note(&json!({"imported": 3, "requested": 3, "ids": [], "album": null})), "3 added to Apple Photos");
        assert_eq!(apple_photos_note(&json!({"imported": 1, "album": "Trip"})), "1 added to Apple Photos album “Trip”");
        let partial = apple_photos_note(&json!({"imported": 1, "requested": 2, "warning": "Photos added 1 of 2 files"}));
        assert_eq!(partial, "1 added to Apple Photos (Photos added 1 of 2 files)");
        let denied = apple_photos_note(
            &json!({"error": "The app isn't allowed to control Photos. Allow it in System Settings › Privacy & Security › Automation"}),
        );
        assert!(denied.starts_with("not added to Apple Photos: ") && denied.contains("Automation"), "{denied}");
        // a later batch failed: what was added is not headed "not added"
        let partly = apple_photos_note(&json!({"error": "Photos stopped", "imported": 200, "ids": [], "filesSent": 200, "album": "Trip"}));
        assert_eq!(partly, "200 added to Apple Photos album “Trip” (Photos stopped)");
        assert_eq!(apple_photos_note(&json!({"skipped": "the export was cancelled", "cancelled": true})), "not added to Apple Photos (cancelled)");
        assert_eq!(apple_photos_note(&json!({"skipped": "the export wrote no files"})), "not added to Apple Photos: the export wrote no files");

        assert_eq!(apple_photos_note(&json!({"skipped": "Export abgebrochen", "cancelled": true})), "not added to Apple Photos (cancelled)");
        assert_eq!(
            apple_photos_note(&json!({"skipped": "an earlier, cancelled request is still running"})),
            "not added to Apple Photos: an earlier, cancelled request is still running"
        );
    }
}

#[cfg(test)]
mod worker_died_tests {
    use super::*;

    #[test]
    fn an_export_whose_worker_died_says_so_as_an_error() {
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        let cancel = Arc::new(AtomicBool::new(false));
        let guard = app.session.activity.start("export", "Exporting", Cancel::Flag(cancel.clone()));
        app.export = Some(ExportTask::new(1, Arc::new(Mutex::new((0, String::new()))), cancel, rx, guard));
        poll(&mut app, &ctx);
        assert!(app.export.is_none());
        assert!(matches!(app.ui.toast().map(|t| t.kind), Some(crate::ToastKind::Error)), "a failure is an error message: {:?}", app.ui.toasts);
    }
}

#[cfg(test)]
mod warnings_tests {
    use super::warnings_note;
    use lcc_engine::export_warnings::{warnings_of, warnings_of_all, with_warnings};
    use serde_json::{Value, json};

    /// One export's warnings, however many its renders left out: how many, and the first, in the app's own words.
    #[test]
    fn the_note_of_warnings_is_their_count_and_the_first() {
        let note = |w: &[&str]| warnings_note(&w.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert_eq!(note(&[]), "");
        assert_eq!(note(&["a"]), " · 1 warning: a");
        assert_eq!(note(&["a", "b"]), " · 2 warnings: a");
        assert_eq!(note(&["", "b"]), " · 2 warnings: ", "an empty first warning is still counted");
    }

    /// One export's whole set of warnings reaches every front end of the app, each reading it from its result the one way
    /// ([`lcc_engine::export_warnings`]): the export queue's notice, Edit In, Edit External, Render to DNG, the web gallery
    /// and a publish run all say there were three and name the first. (The apps show a count and the first, a line being
    /// all a notice holds; the whole list is in the result, `lcc-cli`'s `render` prints every one, pinned there by
    /// `render_prints_every_warning`, and the engine's own commands put the same list in the same key, pinned by
    /// `every_export_command_puts_the_renders_warnings_in_its_result`.) Each notice is built by the function that
    /// builds it for the app, from a result of the shape its command returns.
    #[test]
    fn one_exports_whole_warning_set_reaches_every_app_front_end() {
        let set = ["a.jpg: cut", "b.jpg: metadata left out", "c.jpg: image size"].map(String::from);
        let result = |extra: Value| {
            let mut r = with_warnings(
                json!({"path": "/p/a-Edit.tif", "copies": [{"path": "/p/a-Edit.tif"}], "failed": [], "published": [], "removed": []}),
                &set,
            );
            r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            r
        };
        // the export queue: warnings sit on the files, each with its own
        let files = [with_warnings(json!({"photo": 1}), &set[..2]), with_warnings(json!({"photo": 2}), &set[2..])];
        let in_files = warnings_note(&warnings_of_all(&files));
        let r = result(json!({}));
        let notices = [
            ("the export queue", in_files),
            ("Edit In", crate::edit_in::warnings_notice(&r).expect("a notice")),
            ("Edit External", crate::menus::edit_external_notice(&["/p/a-Edit.tif"], &warnings_of(&r))),
            ("Render to DNG", crate::render_dng_task::finished_message(&r, 1, false)),
            ("the web gallery", crate::web_module::result_text(Ok(json!({"files": 3, "photos": 1, "warnings": set})))),
            ("a publish run", crate::panels::publish::result_message(&r).0),
        ];
        for (front, notice) in notices {
            assert!(notice.contains(" · 3 warnings: a.jpg: cut"), "{front}: {notice}");
            assert!(!notice.contains("metadata left out"), "{front} shows the first and the count, not a half list: {notice}");
        }
        assert_eq!(warnings_of(&r), set, "the result keeps all of them for whoever reads it whole");
    }
}
