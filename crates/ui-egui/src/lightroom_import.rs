use crate::json_ext::JsonExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

#[cfg(not(target_arch = "wasm32"))]
use lcc_engine::activity::Cancel;
use lcc_engine::activity::TaskGuard;
use lcc_engine::lightroom_job::{LightroomProgress, LightroomStep};
use serde_json::{Value, json};

use crate::{CommandError, LccApp};

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum Kind {
    Inspect,
    Import,
    /// An unfinished import is taken back out of the library.
    TakeBack,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum Message {
    Inspected(Result<Value, String>),
    Prepared(Result<Box<lcc_engine::lightroom_job::PreparedLightroom>, String>),
    Finalized(Result<(), String>),
}

pub(crate) fn is_capture_one(path: &std::path::Path) -> bool {
    lcc_engine::capture_one_catalog::is_capture_one(path)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Reading,
    Committing,
    Finalizing,
}

pub struct LightroomTask {
    pub(crate) kind: Kind,
    pub(crate) path: PathBuf,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) progress: LightroomProgress,
    rx: mpsc::Receiver<Message>,
    phase: Phase,
    cancelled: bool,
    pub(crate) guard: TaskGuard,

    capture_one: bool,
    /// An import that lands in parts, or the taking back of one: stepped by [`crate::lightroom_streamed`]. `None`: the task is
    /// made in one step, here.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) streamed: Option<Box<crate::lightroom_streamed::Streamed>>,
}

impl Kind {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn word(self) -> &'static str {
        match self {
            Kind::Inspect => "inspect",
            Kind::Import => "import",
            Kind::TakeBack => "takeBack",
        }
    }
}

impl LightroomTask {
    /// A task that is stepped by [`crate::lightroom_streamed`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn streamed(
        s: &lcc_engine::Session,
        kind: Kind,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
        progress: LightroomProgress,
        streamed: Box<crate::lightroom_streamed::Streamed>,
    ) -> Self {
        // (it has a channel of its own)
        let mut task = Self::new(s, kind, path, cancel, progress, mpsc::channel().1);
        task.streamed = Some(streamed);
        task
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn new(
        s: &lcc_engine::Session,
        kind: Kind,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
        progress: LightroomProgress,
        rx: mpsc::Receiver<Message>,
    ) -> Self {
        let capture_one = is_capture_one(&path);
        let label = match (kind, capture_one) {
            (Kind::Inspect, false) => "Reading Lightroom catalog",
            (Kind::Import, false) => "Importing Lightroom catalog",
            (Kind::TakeBack, _) => "Taking back a Lightroom import",
            (Kind::Inspect, true) => "Reading Capture One catalog",
            (Kind::Import, true) => "Importing Capture One catalog",
        };
        let guard = s.activity.start("lightroom", label, Cancel::Flag(cancel.clone()));
        let task = Self { kind, path, cancel, progress, rx, phase: Phase::Reading, cancelled: false, guard, capture_one, streamed: None };
        task.refresh();
        task
    }

    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.guard.set_cancellable(phase == Phase::Reading);
        self.refresh();
    }

    fn refresh(&self) {
        let (step, done, total) = self.progress.step();
        let c1 = self.capture_one;
        let detail = match (self.phase, self.kind, step) {
            (Phase::Reading, Kind::Inspect | Kind::TakeBack, _) => "",
            (Phase::Reading, Kind::Import, LightroomStep::Catalog) => {
                crate::i18n::tr(if c1 { "Reading Capture One catalog…" } else { "Reading Lightroom catalog…" })
            }
            (Phase::Reading, Kind::Import, LightroomStep::ReadPhotos) => crate::i18n::tr("Reading photos…"),
            (Phase::Reading, Kind::Import, LightroomStep::AddPhotos) => crate::i18n::tr("Adding photos…"),
            (Phase::Committing, ..) => crate::i18n::tr(if c1 { "Adding Capture One photos…" } else { "Adding Lightroom photos…" }),
            (Phase::Finalizing, ..) => crate::i18n::tr(if c1 { "Saving Capture One import index…" } else { "Saving Lightroom import index…" }),
        };
        if self.phase == Phase::Reading {
            self.guard.progress(done as u64, total as u64);
        } else {
            self.guard.progress(0, 0);
        }
        self.guard.detail(detail);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn status(&self) -> Value {
        if let Some(streamed) = &self.streamed {
            return crate::lightroom_streamed::status(self, streamed);
        }
        let kind = self.kind.word();
        let phase = match self.phase {
            Phase::Reading => "reading",
            Phase::Committing => "committing",
            Phase::Finalizing => "finalizing",
        };
        let (step, done, total) = self.progress.step();
        let step = match step {
            LightroomStep::Catalog => "catalog",
            LightroomStep::ReadPhotos => "readPhotos",
            LightroomStep::AddPhotos => "addPhotos",
        };
        json!({
            "running": true,
            "kind": kind,
            "path": self.path,
            "phase": phase,
            "step": step,
            "done": done,
            "total": total,
            "fraction": self.progress.fraction(),
            "cancelled": self.cancelled || self.cancel.load(Ordering::Relaxed),
        })
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn cancel(&mut self) {
        self.cancelled = true;
        self.cancel.store(true, Ordering::Relaxed);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled || self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for LightroomTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_arch = "wasm32")]
fn unsupported_wasm() -> Result<Value, String> {
    Err("Lightroom catalog import is unavailable in browser builds; open the catalog in the native app".into())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn stall_import(app: &mut LccApp) -> Box<dyn std::any::Any> {
    let (tx, rx) = mpsc::channel::<Message>();
    let task = LightroomTask::new(
        &app.session,
        Kind::Import,
        PathBuf::from("catalog.lrcat"),
        Arc::new(AtomicBool::new(false)),
        LightroomProgress::default(),
        rx,
    );
    app.lightroom = Some(task);
    Box::new(tx)
}

pub fn is_running(app: &LccApp) -> bool {
    app.lightroom.is_some()
}

/// Another library is open: what was imported into the one before is not told of any more, and a question about it is not
/// answered in this one.
pub(crate) fn forget_library(app: &mut LccApp) {
    use crate::state::Dialog;
    app.lightroom_last = None;
    app.lightroom_error = None;
    app.lightroom_result = None;
    if matches!(app.ui.dialog, Some(Dialog::LightroomResult { .. } | Dialog::LightroomQuestion { .. } | Dialog::LightroomStopped { .. })) {
        app.ui.dialog = None;
    }
}

/// The engine opened the library again after an internal error: the Lightroom task (reading, preparing or finishing) ends
/// and is never committed into the reopened library. Whether there was one. What it prepared is rolled back by the worker
/// when it finds nobody to receive it ([`spawn_prepare`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stop_for_reopen(app: &mut LccApp) -> bool {
    let Some(mut task) = app.lightroom.take() else { return false };
    task.cancel();
    app.lightroom_last = None;
    app.lightroom_error = None;
    true
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn busy(_: &LccApp) -> Result<(), String> {
    unsupported_wasm().map(|_| ())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn busy(app: &LccApp) -> Result<(), String> {
    if app.lightroom.is_some() {
        return Err("a Lightroom catalog task is already running".into());
    }
    busy_besides_import(app)
}

/// Whether anything but a Lightroom import keeps one from starting.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn busy_besides_import(app: &LccApp) -> Result<(), String> {
    if app.tasks.is_running(crate::lightroom_publish::LABEL) {
        return Err("a Lightroom catalog task is already running".into());
    }
    if app.import.is_some() || app.scan.is_some() {
        return Err("an import is running".into());
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_inspect(
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    progress: LightroomProgress,
    tx: mpsc::Sender<Message>,
    ctx: egui::Context,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("lc-lightroom-inspect".into())
        .spawn(move || {
            let result = lcc_engine::guard::catch("Lightroom inspect", || {
                lcc_engine::lightroom_catalog::read_with_progress(&path, &cancel, &progress.catalog_total, &progress.catalog_done)
            })
            .and_then(|r| r.map(inspect_report));
            let _ = tx.send(Message::Inspected(result));
            ctx.request_repaint();
        })
        .map(|_| ())
        .map_err(|e| format!("could not start Lightroom inspect: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_prepare(
    mut job: lcc_engine::lightroom_job::LightroomJob,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<Message>,
    ctx: egui::Context,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("lc-lightroom-import".into())
        .spawn(move || {
            let result =
                lcc_engine::guard::catch("Lightroom import", || job.prepare(&cancel)).and_then(|r| r.map(Box::new).map_err(|e| e.to_string()));
            if let Err(mpsc::SendError(Message::Prepared(Ok(prepared)))) = tx.send(Message::Prepared(result)) {
                prepared.rollback();
            }
            ctx.request_repaint();
        })
        .map(|_| ())
        .map_err(|e| format!("could not start Lightroom import: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_finalize(
    finalization: lcc_engine::lightroom_job::LightroomArchiveFinalization,
    tx: mpsc::Sender<Message>,
    ctx: egui::Context,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("lc-lightroom-finalize".into())
        .spawn(move || {
            let result =
                lcc_engine::guard::catch("Lightroom archive finalization", || finalization.finish()).and_then(|r| r.map_err(|e| e.to_string()));
            let _ = tx.send(Message::Finalized(result));
            ctx.request_repaint();
        })
        .map(|_| ())
        .map_err(|e| format!("could not start Lightroom archive finalization: {e}"))
}

#[cfg(target_arch = "wasm32")]
fn spawn_finalize(
    _finalization: lcc_engine::lightroom_job::LightroomArchiveFinalization,
    _tx: mpsc::Sender<Message>,
    _ctx: egui::Context,
) -> Result<(), String> {
    unsupported_wasm().map(|_| ())
}

#[cfg(not(target_arch = "wasm32"))]
fn inspect_report(data: lcc_engine::lightroom_catalog::CatalogImport) -> Value {
    json!({
        "photos": data.photos.len(),
        "collections": data.collections.iter().filter(|r| r.get("systemOnly").and_then(Value::as_f64).unwrap_or(0.0) == 0.0).count(),
        "missing": data.photos.iter().filter(|p| !p.original_is_file()).map(|p| &p.path).collect::<Vec<_>>(),
        "warnings": data.warnings,
        "skipped": data.skipped,
    })
}

/// Add the catalog imported and the library it went into to a result.
pub(crate) fn say_where(app: &LccApp, task: &LightroomTask, value: &mut Value) {
    if let Some(o) = value.as_object_mut() {
        o.entry("path").or_insert_with(|| json!(task.path));
        if let Some(library) = app.session.library.as_ref().filter(|l| l.on_disk) {
            o.entry("library").or_insert_with(|| json!(library.dir.to_string_lossy()));
        }
    }
}

pub(crate) fn terminal(app: &mut LccApp, ctx: &egui::Context, task: &LightroomTask, mut value: Value) {
    let kind = task.kind;
    say_where(app, task, &mut value);
    let message = if task.capture_one { capture_one_message(kind, &value) } else { lightroom_message(kind, &value) };
    if matches!(kind, Kind::Import) && value.get("cancelled") != Some(&Value::Bool(true)) {
        app.lightroom_result = Some(result_dialog(&value, &message, task.capture_one));
        show_result(app);
    }
    // a caller that waits gets a failure as one, as from the command without a window (one already typed is kept)
    if app.lightroom_error.is_none() {
        let cancelled =
            || (value.get("cancelled") == Some(&Value::Bool(true))).then(|| CommandError::new("cancelled", lcc_engine::ErrorKind::Cancelled));
        app.lightroom_error = value.get("error").and_then(Value::as_str).map(|e| CommandError::from(e.to_string())).or_else(cancelled);
    }
    app.lightroom_last = Some(value);
    app.lightroom = None;
    app.toast(ctx, message);
}

fn lightroom_message(kind: Kind, value: &Value) -> String {
    if let Some(e) = value.get("error").and_then(Value::as_str) {
        let warning = value.get("indexWarning").and_then(Value::as_str).map_or(String::new(), |w| format!("; index warning: {w}"));
        if matches!(kind, Kind::Inspect) {
            crate::i18n::tr_format!("Lightroom inspection failed: {e}{warning}", e = e, warning = warning)
        } else {
            crate::i18n::tr_format!("Lightroom import failed: {e}{warning}", e = e, warning = warning)
        }
    } else if value.get("cancelled").and_then(Value::as_bool).unwrap_or(false) {
        crate::i18n::tr(if matches!(kind, Kind::Inspect) { "Lightroom inspection cancelled" } else { "Lightroom import cancelled" }).into()
    } else if matches!(kind, Kind::Inspect) {
        let photos = value["photos"].as_u64().unwrap_or(0);
        let collections = value["collections"].as_u64().unwrap_or(0);
        let missing = value["missing"].as_array().map_or(0, Vec::len);
        crate::i18n::tr_format!(
            "Lightroom catalog inspected: {photos} photos, {collections} collections, {missing} missing",
            photos = photos,
            collections = collections,
            missing = missing
        )
    } else {
        let report = value.get("report").unwrap_or(value);
        let imported = report["imported"].as_u64().unwrap_or(0);
        let failed = report["failed"].as_array().map_or(0, Vec::len);
        let warning = value.get("indexWarning").and_then(Value::as_str);
        if let Some(warning) = warning {
            crate::i18n::tr_format!(
                "Lightroom import complete: {imported} photos added; index warning: {warning}",
                imported = imported,
                warning = warning
            )
        } else if failed == 0 {
            crate::i18n::tr_format!("Lightroom import complete: {imported} photos added", imported = imported)
        } else {
            crate::i18n::tr_format!("Lightroom import complete: {imported} photos added, {failed} failed", imported = imported, failed = failed)
        }
    }
}

fn capture_one_message(kind: Kind, value: &Value) -> String {
    if let Some(e) = value.get("error").and_then(Value::as_str) {
        let warning = value.get("indexWarning").and_then(Value::as_str).map_or(String::new(), |w| format!("; index warning: {w}"));
        if matches!(kind, Kind::Inspect) {
            crate::i18n::tr_format!("Capture One inspection failed: {e}{warning}", e = e, warning = warning)
        } else {
            crate::i18n::tr_format!("Capture One import failed: {e}{warning}", e = e, warning = warning)
        }
    } else if value.get("cancelled").and_then(Value::as_bool).unwrap_or(false) {
        crate::i18n::tr(if matches!(kind, Kind::Inspect) { "Capture One inspection cancelled" } else { "Capture One import cancelled" }).into()
    } else if matches!(kind, Kind::Inspect) {
        let photos = value["photos"].as_u64().unwrap_or(0);
        let collections = value["collections"].as_u64().unwrap_or(0);
        let missing = value["missing"].as_array().map_or(0, Vec::len);
        crate::i18n::tr_format!(
            "Capture One catalog inspected: {photos} photos, {collections} collections, {missing} missing",
            photos = photos,
            collections = collections,
            missing = missing
        )
    } else {
        let report = value.get("report").unwrap_or(value);
        let imported = report["imported"].as_u64().unwrap_or(0);
        let failed = report["failed"].as_array().map_or(0, Vec::len);
        let warning = value.get("indexWarning").and_then(Value::as_str);
        if let Some(warning) = warning {
            crate::i18n::tr_format!(
                "Capture One import complete: {imported} photos added; index warning: {warning}",
                imported = imported,
                warning = warning
            )
        } else if failed == 0 {
            crate::i18n::tr_format!("Capture One import complete: {imported} photos added", imported = imported)
        } else {
            crate::i18n::tr_format!("Capture One import complete: {imported} photos added, {failed} failed", imported = imported, failed = failed)
        }
    }
}

pub(crate) fn show_result(app: &mut LccApp) {
    if app.ui.dialog.is_none() {
        app.ui.dialog = app.lightroom_result.take();
    }
}

pub(crate) const MAX_LINES: usize = 10_000;

fn result_dialog(value: &Value, summary: &str, capture_one: bool) -> crate::state::Dialog {
    let report = value.get("report").unwrap_or(value);
    let mut details = Vec::new();
    if let Some(photos) = report["photos"].as_u64() {
        details.push(crate::i18n::tr_format!(
            "{photos} catalog records processed; {collections} collections.",
            photos = photos,
            collections = report["collections"].as_u64().unwrap_or(0)
        ));
    }
    if let Some(failures) = report["failed"].as_array() {
        details.extend(
            failures.iter().take(MAX_LINES).map(|failure| format!("{}: {}", failure[0].as_str().unwrap_or(""), failure[1].as_str().unwrap_or(""))),
        );
        if failures.len() > MAX_LINES {
            details.push(crate::i18n::tr_format!("{count} more failures.", count = failures.len() - MAX_LINES));
        }
    }
    let missing = report["missing"].as_array().map_or(0, Vec::len);
    if missing > 0 {
        details.push(crate::i18n::tr_format!(
            "{missing} originals are missing. Their catalog records are available; use Find Missing Photos to relink them.",
            missing = missing
        ));
    }

    let skipped = report["skipped"].as_array().map_or(0, Vec::len);
    if skipped > 0 {
        details.push(crate::i18n::tr_format!(
            "{skipped} catalog images were not imported because their records in the catalog are incomplete.",
            skipped = skipped
        ));
    }
    let kept = report["preservedExistingEdits"].as_u64().unwrap_or(0);
    if kept > 0 {
        details.push(crate::i18n::tr_format!("{count} photos kept what this library already had where the catalog says otherwise.", count = kept));
    }
    if let Some(warning) = value.get("indexWarning").and_then(Value::as_str) {
        details.push(warning.to_string());
    }
    if let Some(warnings) = report["warnings"].as_array() {
        details.extend(warnings.iter().take(MAX_LINES).filter_map(Value::as_str).map(str::to_string));
        if warnings.len() > MAX_LINES {
            details.push(crate::i18n::tr_format!("{count} more warnings.", count = warnings.len() - MAX_LINES));
        }
    }
    let first = value.get("error").is_none().then(|| report["mapping"].as_object()?.values().filter_map(Value::as_u64).min()).flatten();
    crate::state::Dialog::LightroomResult {
        summary: summary.to_string(),
        library: report["library"].as_str().or_else(|| value["library"].as_str()).map(str::to_string),
        details,
        first,
        capture_one,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn start_inspect(app: &mut LccApp, path: PathBuf, ctx: &egui::Context) -> Result<Value, String> {
    busy(app)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = LightroomProgress::default();
    let (tx, rx) = mpsc::channel();
    spawn_inspect(path.clone(), cancel.clone(), progress.clone(), tx, ctx.clone())?;
    app.lightroom_last = None;
    app.lightroom_error = None;
    app.lightroom = Some(LightroomTask::new(&app.session, Kind::Inspect, path.clone(), cancel, progress, rx));
    Ok(json!({"running": true, "kind": "inspect", "path": path}))
}

/// An import in one step (Capture One, or a library that is not in a folder).
#[cfg(not(target_arch = "wasm32"))]
fn start_import(app: &mut LccApp, path: PathBuf, update_existing: bool, later: bool, ctx: &egui::Context) -> Result<Value, CommandError> {
    busy(app)?;

    let job = lcc_engine::lightroom_job::LightroomJob::new(&mut app.session, path.clone(), update_existing)?.read_originals_later(later);
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = job.progress();
    let (tx, rx) = mpsc::channel();
    spawn_prepare(job, cancel.clone(), tx, ctx.clone())?;
    app.lightroom_last = None;
    app.lightroom_error = None;
    app.lightroom = Some(LightroomTask::new(&app.session, Kind::Import, path.clone(), cancel, progress, rx));
    Ok(json!({"running": true, "kind": "import", "path": path}))
}

/// The commands of a catalog import: `library.inspectLightroom`, `library.importLightroom`, `library.startOverImport` and
/// `library.forgetImport`.
pub fn command(app: &mut LccApp, id: &str, p: &Value, ctx: &egui::Context) -> Result<Value, CommandError> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, id, p, ctx);
        return unsupported_wasm().map_err(CommandError::from);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::lightroom_streamed as streamed;
        use lcc_engine::lightroom_import::{FORGET, Route, START_OVER, route};
        let flag = |key| p.get(key).and_then(Value::as_bool).unwrap_or(false);
        let path = p.get("path").and_then(Value::as_str).map(PathBuf::from);
        let (wait, names) = (flag("wait"), path.is_some() || matches!(id, START_OVER | FORGET));
        // (`wait` alone doesn't ask for the status: a misspelled `path` beside it must not read as a finished import)
        if !names && !(flag("status") || flag("cancel")) {
            return Err("missing `path`".into());
        }
        if flag("status") || !names {
            if flag("cancel")
                && let Some(task) = app.lightroom.as_mut()
            {
                task.cancel();
            }
            if wait && app.lightroom.is_some() {
                return wait_for(app, ctx, WAIT);
            }
            return Ok(app.lightroom.as_ref().map(LightroomTask::status).or_else(|| app.lightroom_last.clone()).unwrap_or(Value::Null));
        }
        let started = match (id, path) {
            (START_OVER, _) => streamed::start_taking_back(app, p, wait, ctx)?,
            (FORGET, _) => return streamed::forget(app, p),
            ("library.inspectLightroom", Some(path)) => start_inspect(app, path, ctx)?,
            (_, Some(path)) => match route(&app.session, p)? {
                // (the app reads a Lightroom catalog's originals afterwards unless the call says otherwise; the job
                // reads a Capture One catalog's with the import whatever it says)
                (request, Route::OneStep) => {
                    let later = p.get("readOriginalsLater").and_then(Value::as_bool).unwrap_or(true);
                    start_import(app, path, request.update_existing.unwrap_or(false), later, ctx)?
                }
                (request, Route::Streamed) => streamed::start_import(app, request, p, wait, ctx)?,
            },
            (_, None) => return Err("missing `path`".into()),
        };
        if wait { wait_for(app, ctx, WAIT) } else { Ok(started) }
    }
}

/// How long `wait` waits. An import that has not ended by then goes on.
#[cfg(not(target_arch = "wasm32"))]
const WAIT: std::time::Duration = std::time::Duration::from_secs(600);

pub fn tick(app: &mut LccApp, ctx: &egui::Context) {
    show_result(app);
    let Some(mut task) = app.lightroom.take() else { return };
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(streamed) = task.streamed.take() {
        crate::lightroom_streamed::tick(app, ctx, task, streamed);
        return;
    }
    let message = match task.rx.try_recv() {
        Ok(m) => m,
        Err(mpsc::TryRecvError::Empty) => {
            task.refresh();
            app.lightroom = Some(task);
            return;
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            terminal(app, ctx, &task, json!({"error": "Lightroom worker stopped unexpectedly"}));
            return;
        }
    };

    match message {
        Message::Inspected(result) => match result {
            Ok(report) if !task.cancel.load(Ordering::Relaxed) => terminal(app, ctx, &task, report),
            Ok(_) => terminal(app, ctx, &task, json!({"cancelled": true})),
            Err(_) if task.cancel.load(Ordering::Relaxed) => terminal(app, ctx, &task, json!({"cancelled": true})),
            Err(e) => terminal(app, ctx, &task, json!({"error": e})),
        },
        Message::Prepared(result) => {
            let prepared = match result {
                Ok(p) => p,
                Err(_) if task.cancel.load(Ordering::Relaxed) => {
                    terminal(app, ctx, &task, json!({"cancelled": true}));
                    return;
                }
                Err(e) => {
                    terminal(app, ctx, &task, json!({"error": e}));
                    return;
                }
            };
            if task.cancel.load(Ordering::Relaxed) || prepared.is_cancelled() || !prepared.token().matches(&app.session) {
                prepared.rollback();
                terminal(
                    app,
                    ctx,
                    &task,
                    if task.cancel.load(Ordering::Relaxed) {
                        json!({"cancelled": true})
                    } else {
                        json!({"error": "Lightroom import belongs to a different open catalog"})
                    },
                );
                return;
            }
            task.enter(Phase::Committing);
            let mut finalization = None;
            let mut report = None;
            let committed = app.session.execute_fn(lcc_engine::lightroom_import::IMPORT, |s| {
                let completion = lcc_engine::lightroom_job::commit_prepared(s, *prepared)?;
                report = Some(completion.report.clone());
                finalization = Some(completion.finalization);
                Ok(completion.report)
            });
            // (the catalog was left half changed and the library opened again: this import is not in it, so the archive and
            // the index it would finish are not written, and the originals are not read for it)
            if let Err(e @ lcc_engine::EngineError::LibraryTorn { .. }) = &committed {
                terminal(app, ctx, &task, json!({"error": e.to_string()}));
                return;
            }
            let report = report.unwrap_or(Value::Null);
            if report.get("originalsToRead").and_then(Value::as_u64).is_some_and(|n| n > 0) {
                crate::read_originals::wake(app);
            }
            task.enter(Phase::Finalizing);
            let (tx, rx) = mpsc::channel();
            let commit_error = committed.as_ref().err().map(ToString::to_string);
            let Some(finalization) = finalization else {
                terminal(app, ctx, &task, json!({"error": commit_error.clone().unwrap_or_else(|| "Lightroom import did not commit".into())}));
                return;
            };
            if let Err(e) = spawn_finalize(finalization, tx, ctx.clone()) {
                let mut result = json!({"report": report, "indexWarning": e});
                if let Some(error) = commit_error {
                    *result.field_mut("error") = json!(error);
                }
                terminal(app, ctx, &task, result);
                return;
            }
            task.rx = rx;
            task.cancelled = false;
            let mut pending = json!({"running": true, "kind": "import", "report": report});
            if let Some(error) = commit_error {
                *pending.field_mut("error") = json!(error);
            }
            app.lightroom_last = Some(pending);
            app.lightroom = Some(task);
        }
        Message::Finalized(result) => {
            let pending = app.lightroom_last.take().unwrap_or(Value::Null);
            let report = pending.get("report").cloned().unwrap_or(Value::Null);
            match result {
                Ok(()) if pending.get("error").is_none() => terminal(app, ctx, &task, report),
                Ok(()) => terminal(app, ctx, &task, json!({"report": report, "error": pending.field("error").clone()})),
                Err(e) => {
                    let mut value = json!({"report": report, "indexWarning": e});
                    if let Some(error) = pending.get("error") {
                        *value.field_mut("error") = error.clone();
                    }
                    terminal(app, ctx, &task, value);
                }
            }
        }
    }
    ctx.request_repaint();
}

/// Go on with the task until it has ended or asks something: its result, or the error (typed for a streamed import; the
/// others say `error` in the result). A question is an error too: the task ends with it, unless a dialog asks it.
#[cfg(not(target_arch = "wasm32"))]
pub fn wait_for(app: &mut LccApp, ctx: &egui::Context, timeout: std::time::Duration) -> Result<Value, CommandError> {
    let start = std::time::Instant::now();
    while app.lightroom.is_some() {
        // (no frame runs meanwhile: a backup, which the import waits for, is finished here)
        if !crate::backup_ui::hold(app, ctx) {
            tick(app, ctx);
        }
        if let Some((asks, held)) = app.lightroom.as_ref().and_then(|t| t.streamed.as_ref()).and_then(|s| Some((s.question()?.clone(), s))) {
            if held.is_waited_for() {
                app.lightroom = None;
            }
            return Err(asks.ask().into());
        }
        if start.elapsed() >= timeout {
            // it goes on, and what it may still ask is for the person at the window
            if let Some(streamed) = app.lightroom.as_mut().and_then(|t| t.streamed.as_mut()) {
                streamed.nobody_waits();
            }
            return Err("timed out waiting for Lightroom task".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    match app.lightroom_error.clone() {
        Some(e) => Err(e),
        None => Ok(app.lightroom_last.clone().unwrap_or(Value::Null)),
    }
}

#[cfg(target_arch = "wasm32")]
pub fn wait_for(_app: &mut LccApp, _ctx: &egui::Context, _timeout: std::time::Duration) -> Result<Value, CommandError> {
    unsupported_wasm().map_err(CommandError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_engine::lightroom_catalog::CatalogImport;

    fn fake_import(h: &crate::headless::Headless) -> (LightroomTask, mpsc::Sender<Message>, Arc<AtomicBool>, LightroomProgress) {
        let (tx, rx) = mpsc::channel();
        let (cancel, progress) = (Arc::new(AtomicBool::new(false)), LightroomProgress::default());
        let task = LightroomTask::new(&h.app.session, Kind::Import, "fixture.lrcat".into(), cancel.clone(), progress.clone(), rx);
        (task, tx, cancel, progress)
    }

    fn demo() -> crate::headless::Headless {
        let app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);

        h.settle(std::time::Duration::from_secs(20));
        h
    }

    #[test]
    fn an_import_prepared_for_another_library_is_not_committed() {
        let dir = lcc_testkit::TempDir::new("c1-other-library");
        std::fs::create_dir_all(&dir).unwrap();
        let catalog = dir.join("Example.cocatalogdb");
        std::fs::write(&catalog, include_bytes!("../../../docs/manual-site/scripts/fixtures/capture-one/Example.cocatalogdb")).unwrap();
        let mut h = demo();
        let mut job = lcc_engine::lightroom_job::LightroomJob::new(&mut h.app.session, catalog, false).unwrap();
        let prepared = job.prepare(&Arc::new(AtomicBool::new(false))).unwrap();
        assert!(prepared.photo_count() > 0);
        // another library is opened while the catalog is being read
        h.app.session = lcc_engine::Session::with_demo();
        let photos = h.app.session.catalog.len();
        let (task, tx, _, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        tx.send(Message::Prepared(Ok(Box::new(prepared)))).unwrap();
        h.step();
        assert_eq!(h.app.session.catalog.len(), photos, "nothing was added to the library that is open now");
        let last = h.app.lightroom_last.clone().unwrap_or_default();
        assert!(last["error"].as_str().is_some_and(|e| e.contains("different open catalog")), "{last}");
    }

    #[test]
    fn lightroom_row_cancels_the_read_not_the_commit_and_cancel_is_the_flag_not_the_words() {
        let mut h = demo();
        let (task, tx, cancel, progress) = fake_import(&h);
        h.app.lightroom = Some(task);
        progress.catalog_total.store(10, Ordering::Relaxed);
        progress.catalog_done.store(3, Ordering::Relaxed);
        h.step();
        let rows = h.app.session.activity.list();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].kind, rows[0].label.as_str()), ("lightroom", "Importing Lightroom catalog"));
        assert_eq!((rows[0].done, rows[0].total), (3, 10));
        assert!(rows[0].cancellable, "reading the catalog can stop");
        h.app.lightroom.as_mut().unwrap().enter(Phase::Committing);
        let row = h.app.session.activity.list().remove(0);
        assert!(!row.cancellable, "once photos are being added it runs to the end");
        assert!(h.app.session.activity.cancel(row.id).is_err());
        assert!(!cancel.load(Ordering::Relaxed));
        tx.send(Message::Finalized(Ok(()))).unwrap();
        h.step();
        assert!(h.app.lightroom.is_none());
        assert!(h.app.session.activity.list().is_empty(), "the row goes with the task");

        let (task, tx, cancel, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        h.step();
        let id = h.app.session.activity.list()[0].id;
        h.app.session.activity.cancel(id).unwrap();
        assert!(cancel.load(Ordering::Relaxed), "the worker sees the stack's ✕");
        tx.send(Message::Prepared(Err("cancelled".into()))).unwrap();
        h.step();
        assert!(h.app.lightroom.is_none());
        assert_eq!(h.app.lightroom_last, Some(serde_json::json!({"cancelled": true, "path": "fixture.lrcat"})));
        assert!(h.app.session.activity.list().is_empty());

        let (task, tx, cancel, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        cancel.store(true, Ordering::Relaxed);
        tx.send(Message::Prepared(Err("Lightroom-Import abgebrochen".into()))).unwrap();
        h.step();
        assert_eq!(h.app.lightroom_last, Some(serde_json::json!({"cancelled": true, "path": "fixture.lrcat"})));

        for message in
            [Message::Prepared(Err("the drive was ejected: copy cancelled by the system".into())), Message::Inspected(Err("cancelled".into()))]
        {
            let (task, tx, _, _) = fake_import(&h);
            h.app.lightroom = Some(task);
            tx.send(message).unwrap();
            h.step();
            let last = h.app.lightroom_last.clone().unwrap_or_default();
            assert!(last.get("cancelled").is_none() && last["error"].as_str().is_some_and(|e| e.contains("cancelled")), "{last}");
        }
    }

    #[test]
    fn a_call_without_a_path_is_refused_unless_it_asks_for_the_status() {
        let mut h = demo();
        let ctx = h.view.ctx.clone();
        for id in ["library.importLightroom", "library.inspectLightroom"] {
            for p in [json!({}), json!({"paht": "fixture.lrcat"}), json!({"updateExisting": true})] {
                let refused = command(&mut h.app, id, &p, &ctx);
                assert!(refused.as_ref().is_err_and(|e| e.to_string().contains("missing `path`")), "{id} {p}: {refused:?}");
            }
        }
        let refused = command(&mut h.app, "library.importLightroom", &json!({"paht": "fixture.lrcat", "wait": true}), &ctx);
        assert!(refused.is_err(), "{refused:?}");
        for p in [json!({"status": true}), json!({"cancel": true}), json!({"status": true, "wait": true})] {
            assert_eq!(command(&mut h.app, "library.importLightroom", &p, &ctx).unwrap(), Value::Null, "{p}");
        }
    }

    fn app_forget_error(h: &mut crate::headless::Headless) {
        h.app.lightroom_error = None;
    }

    #[test]
    fn a_waited_for_import_that_fails_is_an_error() {
        let mut h = demo();
        let ctx = h.view.ctx.clone();
        let (task, tx, _, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        tx.send(Message::Prepared(Err("the catalog is damaged".into()))).unwrap();
        let waited = wait_for(&mut h.app, &ctx, std::time::Duration::from_secs(20));
        assert!(waited.as_ref().is_err_and(|e| e.to_string().contains("damaged")), "{waited:?}");
        // a cancelled one keeps its kind
        app_forget_error(&mut h);
        let (task, tx, cancel, _) = fake_import(&h);
        h.app.lightroom = Some(task);
        cancel.store(true, Ordering::Relaxed);
        tx.send(Message::Prepared(Err("stopped".into()))).unwrap();
        let waited = wait_for(&mut h.app, &ctx, std::time::Duration::from_secs(20));
        assert!(waited.as_ref().is_err_and(|e| e.kind == lcc_engine::ErrorKind::Cancelled), "{waited:?}");
    }

    #[test]
    fn the_result_says_how_many_photos_kept_what_the_library_had() {
        let details = |kept: u64| match result_dialog(&json!({"imported": 0, "preservedExistingEdits": kept}), "done", false) {
            crate::state::Dialog::LightroomResult { details, .. } => details.join("\n"),
            _ => String::new(),
        };
        assert!(details(3).contains("3 photos kept what this library already had"), "{}", details(3));
        assert!(!details(0).contains("kept"), "{}", details(0));
    }

    #[test]
    fn a_capture_one_import_says_capture_one() {
        let dir = lcc_testkit::TempDir::new("c1-import-words");
        let mut h = demo();
        std::fs::create_dir_all(&dir).unwrap();
        let catalog = dir.join("Capture One.cocatalogdb");
        std::fs::write(&catalog, b"").unwrap();
        assert!(is_capture_one(&catalog) && !is_capture_one(std::path::Path::new("fixture.lrcat")));
        let (_tx, rx) = mpsc::channel();
        let task =
            LightroomTask::new(&h.app.session, Kind::Import, catalog.clone(), Arc::new(AtomicBool::new(false)), LightroomProgress::default(), rx);
        h.app.lightroom = Some(task);
        h.step();
        assert_eq!(h.app.session.activity.list()[0].label, "Importing Capture One catalog");
        let task = h.app.lightroom.take().unwrap();
        terminal(&mut h.app, &h.view.ctx, &task, json!({"photos": 2, "imported": 2, "collections": 1, "library": "C:/Pictures/Photo Library"}));
        let toast = h.app.ui.toast().unwrap().text.to_string();
        assert!(toast.contains("Capture One import complete") && !toast.contains("Lightroom"), "{toast}");
        assert!(
            matches!(&h.app.ui.dialog, Some(crate::state::Dialog::LightroomResult { capture_one: true, summary, .. }) if !summary.contains("Lightroom")),
            "{:?}",
            h.app.ui.dialog.is_some()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_catalog_picker_offers_both_kinds_and_each_on_its_own() {
        let req =
            crate::pick::PickRequest::file("t", "both", &["lrcat", "cocatalogdb"]).with_filter("lr", &["lrcat"]).with_filter("c1", &["cocatalogdb"]);
        let names: Vec<&str> = req.filters().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["both", "lr", "c1"]);

        assert_eq!(req.filter.as_ref().map(|(_, e)| *e), Some(&["lrcat", "cocatalogdb"][..]));
    }

    #[test]
    fn lightroom_result_stays_readable_and_shows_photos_hidden_by_a_filter() {
        let mut h = demo();
        let id = h.app.session.catalog.photos().next().unwrap().id.0;
        h.app.session.source = lcc_engine::LibrarySource::Picks;
        h.app.session.filter.text = "no-photo-has-this-name".into();
        h.app.session.filter.only = vec![lcc_catalog::PhotoId(u64::MAX)];
        h.app.session.filter.labels = vec![lcc_catalog::ColorLabel::Red];
        h.app.session.filter.rule_set = Some(lcc_catalog::RuleSet {
            mode: lcc_catalog::rules::Match::All,
            rules: vec![lcc_catalog::rules::Rule::Field { field: "rating".into(), op: "is".into(), value: json!(5) }],
        });
        let (task, _tx, _, _) = fake_import(&h);
        let value = json!({"photos": 1, "imported": 1, "collections": 0, "missing": ["D:/Photos/a.NEF"], "mapping": {"1": id}, "library": "C:/Pictures/Photo Library"});
        terminal(&mut h.app, &h.view.ctx, &task, value);
        assert!(h.app.ui.toast().unwrap().text.contains("1 photos added"));
        h.step();
        h.step();
        let text = h.painted_text().join(" ");
        assert!(text.contains("Destination catalog"), "{text}");
        assert!(text.contains("C:/Pictures/Photo Library"), "{text}");
        assert!(text.contains("1 originals are missing"), "{text}");
        assert!(text.contains("Show in Library"), "{text}");

        h.app.ui.toasts.clear();
        h.step();
        assert!(h.app.ui.dialog.is_some());
        let dialog = h.app.ui.dialog.clone().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut h.app, &dialog).unwrap();
        assert_eq!(h.app.session.source, lcc_engine::LibrarySource::All);
        assert_eq!(h.app.session.filter, lcc_catalog::Filter::default());
        assert_eq!(h.app.session.selection.active.map(|p| p.0), Some(id));
        assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
        assert!(!h.app.session.visible().is_empty());
    }

    #[test]
    fn lightroom_failure_waits_for_an_open_dialog_and_stays_readable_without_a_success_action() {
        let mut h = demo();
        h.app.ui.dialog = Some(crate::state::Dialog::About);
        let (task, _tx, _, _) = fake_import(&h);
        terminal(&mut h.app, &h.view.ctx, &task, json!({"error": "catalog or WAL exceeds 1 GiB import limit"}));
        assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::About)));
        assert!(h.app.lightroom_result.is_some());
        h.app.ui.dialog = None;
        tick(&mut h.app, &h.view.ctx);
        assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::LightroomResult { first: None, .. })));
        assert!(h.app.lightroom_result.is_none());
        h.step();
        h.step();
        assert!(h.painted_text().join(" ").contains("exceeds 1 GiB import limit"));
        assert!(!h.app.widgets.iter().any(|(id, _)| id == "button:dialogCancel"));
    }

    #[test]
    fn skipped_images_are_one_line() {
        let value = json!({"report": {"photos": 3, "collections": 0, "warnings": ["w1", "w2"], "skipped": [
            {"image": 7, "reason": "missingFile"},
            {"image": 8, "reason": "missingRoot"},
            {"image": 9, "reason": "masterSkipped"},
        ]}});
        crate::i18n::set_language(crate::i18n::Locale::En);
        let crate::state::Dialog::LightroomResult { details: en, .. } = result_dialog(&value, "done", false) else {
            panic!("not a Lightroom result")
        };
        assert_eq!(en.len(), 4, "{en:?}");
        assert_eq!(en[1], "3 catalog images were not imported because their records in the catalog are incomplete.");
        assert_eq!(&en[2..], ["w1", "w2"]);
    }

    #[test]
    fn skipped_images_do_not_take_the_warning_slots() {
        let warnings: Vec<_> = (0..10).map(|i| format!("w{i}")).collect();
        let skipped: Vec<_> = (0..500).map(|i| json!({"image": i, "reason": "missingFile"})).collect();
        let value = json!({"report": {"warnings": warnings, "skipped": skipped}});
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", false) else { panic!("not a Lightroom result") };

        assert_eq!(details.len(), 11, "{details:?}");
        assert!(details[0].starts_with("500 catalog images were not imported"));
        assert_eq!(&details[1..], warnings.as_slice());
    }

    #[test]
    fn result_lists_every_warning_and_failure() {
        let warnings: Vec<_> = (0..90).map(|i| format!("w{i}")).collect();
        let failed: Vec<_> = (0..12).map(|i| json!([format!("f{i}.nef"), "unreadable"])).collect();
        let value = json!({"report": {"warnings": warnings, "failed": failed}});
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&value, "done", false) else { panic!("not a Lightroom result") };
        assert!(warnings.iter().all(|w| details.contains(w)), "{details:?}");
        assert!((0..12).all(|i| details.iter().any(|d| d.starts_with(&format!("f{i}.nef")))));
        let huge: Vec<_> = (0..MAX_LINES + 5).map(|i| json!(format!("w{i}"))).collect();
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&json!({"report": {"warnings": huge}}), "done", false) else {
            panic!("not a Lightroom result")
        };
        assert_eq!(details.len(), MAX_LINES + 1);

        let huge: Vec<_> = (0..MAX_LINES + 3).map(|i| json!([format!("f{i}.nef"), "unreadable"])).collect();
        let crate::state::Dialog::LightroomResult { details, .. } = result_dialog(&json!({"report": {"failed": huge}}), "done", false) else {
            panic!("not a Lightroom result")
        };
        assert!(!details.iter().any(|d| d.starts_with(&format!("f{MAX_LINES}.nef"))));
        assert!(details.last().is_some_and(|d| d.contains('3')), "{:?}", details.last());
    }

    #[test]
    fn inspect_report_keeps_empty_catalog_shape() {
        let report = inspect_report(CatalogImport {
            kind: Default::default(),
            develop_read: false,
            source: "synthetic.lrcat".into(),
            photos: Vec::new(),
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            stacks: Vec::new(),
            warnings: vec!["warning".into()],
            skipped: Vec::new(),
            folder_labels: Vec::new(),
            collection_labels: Vec::new(),
            not_media: Vec::new(),
        });
        assert_eq!(report["photos"], 0);
        assert_eq!(report["collections"], 0);
        assert_eq!(report["missing"], serde_json::json!([]));
        assert_eq!(report["warnings"], serde_json::json!(["warning"]));
    }
}
