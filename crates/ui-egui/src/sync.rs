use std::sync::Arc;
use std::sync::atomic::Ordering;

use lcc_engine::activity::{Cancel, TaskGuard};
use lcc_engine::sync::{FolderChanges, SyncChoice, SyncCommit, SyncInput, SyncJob, SyncProgress, SyncStep, scan_with};
use serde_json::{Value, json};

use crate::LccApp;
use crate::state::{Dialog, SyncCounts};
use crate::theme::Tokens;

pub struct SyncTask {
    path: String,

    name: String,
    progress: Arc<SyncProgress>,
    rx: std::sync::mpsc::Receiver<FolderChanges>,

    guard: TaskGuard,
}

pub(crate) fn scan_row(progress: &SyncProgress, name: &str) -> (u64, u64, String) {
    match progress.listing() {
        Some((folders, files)) => (0, 0, format!("{} · {name}", listing_text(folders, files))),
        None => {
            let (done, total) = progress.counts();
            (done as u64, total as u64, name.to_string())
        }
    }
}

fn listing_text(folders: usize, files: usize) -> String {
    crate::i18n::tr_format!("Listing folders (folders: {folders}, files: {files})", folders = folders, files = files)
}

pub fn open(app: &mut LccApp, path: &str, name: &str, disk: bool) -> Result<(), String> {
    cancel(app);
    let input = SyncInput::new(&mut app.session, path, disk).map_err(|e| e.to_string())?;
    let progress = Arc::new(SyncProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let p = progress.clone();
    let job = move || {
        let _ = tx.send(scan_with(input, &p));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    let guard = app.session.activity.start("sync", "Looking for changes", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    app.sync = Some(SyncTask { path: path.to_string(), name: name.to_string(), progress, rx, guard });
    let d = SyncChoice::default();
    app.ui.dialog = Some(Dialog::SynchronizeFolder {
        path: path.to_string(),
        name: name.to_string(),
        disk,
        counts: None,
        import_new: d.import_new,

        import_duplicates: app.session.import_defaults.import_duplicates,
        relink_moved: d.relink_moved,
        remove_missing: d.remove_missing,
        read_metadata: d.read_metadata,
    });
    Ok(())
}

fn cancel(app: &mut LccApp) {
    if let Some(t) = app.sync.take() {
        t.progress.files.cancel.store(true, Ordering::Relaxed);
    }
    if std::mem::take(&mut app.sync_owns_changes) {
        app.session.folder_changes = None;
    }
}

pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    let open_for = match &app.ui.dialog {
        Some(Dialog::SynchronizeFolder { path, .. }) => Some(path.clone()),
        _ => None,
    };
    let Some(open_for) = open_for else {
        if app.sync.is_some() || app.sync_owns_changes {
            cancel(app);
        }
        return;
    };
    let Some(task) = app.sync.as_ref() else { return };
    if task.path != open_for {
        cancel(app);
        return;
    }
    if task.guard.is_cancelled() {
        cancel(app);
        app.ui.dialog = None;
        return;
    }
    let (done, total, detail) = scan_row(&task.progress, &task.name);
    task.guard.progress(done, total);
    task.guard.detail(&detail);
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    let changes = match task.rx.try_recv() {
        Ok(c) => c,
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(_) => {
            app.sync = None;
            app.ui.dialog = None;
            app.toast_error(ctx, crate::i18n::tr("Scan failed"));
            return;
        }
    };
    app.sync = None;
    let c = SyncCounts {
        offline: changes.offline,
        new: changes.new.len(),
        duplicates: changes.duplicates.len(),
        copies: changes.importable_duplicates(&app.session.catalog).len(),
        unreadable: changes.unreadable.len(),
        missing: changes.missing.len(),
        metadata: changes.metadata.len(),
        moved: changes.moved.len(),
    };
    app.session.folder_changes = Some(changes);
    app.sync_owns_changes = true;
    if let Some(Dialog::SynchronizeFolder { counts, .. }) = &mut app.ui.dialog {
        *counts = Some(c);
    }
}

enum ScanStage {
    Listing(usize, usize),
    Checking(usize, usize),
}

fn progress(app: &LccApp) -> Option<ScanStage> {
    app.sync.as_ref().map(|t| match t.progress.listing() {
        Some((folders, files)) => ScanStage::Listing(folders, files),
        None => {
            let (done, total) = t.progress.counts();
            ScanStage::Checking(done, total)
        }
    })
}

pub fn body(app: &LccApp, ui: &mut egui::Ui, dlg: &mut Dialog) {
    let Dialog::SynchronizeFolder { path, name, counts, import_new, import_duplicates, relink_moved, remove_missing, read_metadata, .. } = dlg else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(420.0);
    ui.label(crate::i18n::tr("Bring the catalog up to date with this folder and the folders inside it:"));
    ui.label(egui::RichText::new(name.as_str()).strong());
    ui.label(egui::RichText::new(path.as_str()).color(t.text_dim));
    ui.add_space(6.0);
    let Some(c) = counts.as_ref() else {
        ui.horizontal(|ui| {
            crate::progress::spinner(ui, 14.0);
            match progress(app) {
                Some(ScanStage::Listing(folders, files)) => ui.label(listing_text(folders, files)),
                Some(ScanStage::Checking(done, total)) if total > 0 => ui.label(format!("{} {done} / {total}", crate::i18n::tr("Scanning…"))),
                _ => ui.label(crate::i18n::tr("Scanning…")),
            }
        });
        return;
    };
    if c.offline {
        ui.label(crate::i18n::tr("This folder isn't there: it was moved or renamed, or its disk isn't connected."));
        return;
    }
    let choice = |ui: &mut egui::Ui, on: &mut bool, n: usize, text: String, widget: &str| {
        let r = ui.add_enabled(n > 0, egui::Checkbox::new(on, text));
        crate::widgets::register(ui.ctx(), widget, r.rect);
    };
    let count = |text: &str, n: usize| format!("{} ({n})", crate::i18n::tr(text));
    let dim = |ui: &mut egui::Ui, s: &str| ui.label(egui::RichText::new(s).color(t.text_dim));

    let skipped = |ui: &mut egui::Ui, dups: usize| {
        if dups > 0 {
            dim(ui, &count("Skipped: files already in the catalog elsewhere", dups));
        }
        if c.unreadable > 0 {
            dim(ui, &count("Skipped: files that can't be read", c.unreadable));
        }
    };
    if c.up_to_date() {
        ui.label(crate::i18n::tr("The catalog is up to date with this folder."));
        skipped(ui, c.duplicates);
        return;
    }

    let incoming = c.new.saturating_add(if *import_duplicates { c.copies } else { 0 });
    choice(ui, import_new, incoming, count("Import new photos", incoming), "syncImportNew");
    if c.copies > 0 {
        ui.indent("syncSkipDuplicatesIndent", |ui| {
            let mut skip = !*import_duplicates;
            let r = ui.add_enabled(*import_new, egui::Checkbox::new(&mut skip, count("Don't import files already in the catalog", c.copies)));
            crate::widgets::register(ui, "syncSkipDuplicates", r.rect);
            let r = r.on_hover_text(crate::i18n::tr("A file with the same content as a photo of the catalog, under another name or in another folder. Untick to bring such files in as photos of their own. Remembered for the next Synchronize."));
            if r.changed() {
                *import_duplicates = !skip;
            }
        });
    }
    choice(ui, relink_moved, c.moved, count("Relink photos whose file was renamed or moved", c.moved), "syncRelinkMoved");
    choice(ui, remove_missing, c.missing, count("Remove missing photos from the catalog", c.missing), "syncRemoveMissing");
    choice(ui, read_metadata, c.metadata, count("Read metadata updates from XMP sidecars", c.metadata), "syncReadMetadata");
    ui.add_space(6.0);
    if c.nothing_to_do(true, *import_duplicates) {
        dim(ui, crate::i18n::tr("The catalog is up to date with this folder."));
    }
    if c.missing > 0 {
        dim(ui, crate::i18n::tr("Missing photos move to Recently Deleted and can be restored; no file on disk is touched."));
    }
    if c.metadata > 0 {
        dim(ui, crate::i18n::tr("Reading a sidecar replaces the photo's rating, labels, metadata and edits with what it says."));
    }
    skipped(ui, if *import_duplicates { c.duplicates.saturating_sub(c.copies) } else { c.duplicates });
}

pub fn confirm(app: &mut LccApp, dlg: &Dialog) -> Result<Value, String> {
    let Dialog::SynchronizeFolder {
        path,
        name,
        disk,
        counts: Some(counts),
        import_new,
        import_duplicates,
        relink_moved,
        remove_missing,
        read_metadata,
        ..
    } = dlg
    else {
        return Err("the folder is still being scanned".into());
    };

    if counts.nothing_to_do(*import_new, *import_duplicates) {
        remember_import_duplicates(app, *import_duplicates);
        return Ok(json!({"upToDate": true}));
    }
    if app.sync_run.is_some() {
        return Err(crate::i18n::tr("A folder is already being synchronized").to_string());
    }

    if app.import.is_some() {
        return Err(crate::i18n::tr("Wait for the import to finish").to_string());
    }
    remember_import_duplicates(app, *import_duplicates);
    let choice = SyncChoice {
        import_new: *import_new,
        import_duplicates: *import_duplicates,
        relink_moved: *relink_moved,
        remove_missing: *remove_missing,
        read_metadata: *read_metadata,
        // (the dialog shows the person's own choices: a ticked box reads every update, an unticked one none; the command's
        // automatic read is not run here)
        auto_read: false,
    };
    app.sync_owns_changes = false;
    let started = match app.session.take_folder_changes(path) {
        Some(changes) => SyncJob::start(&mut app.session, changes, choice).map_err(|e| e.to_string()),
        None => Err(format!("{path} changed since it was scanned: scan again")),
    };
    let (work, commit) = match started {
        Ok(halves) => halves,
        Err(e) => {
            if open(app, path, name, *disk).is_ok()
                && let Some(Dialog::SynchronizeFolder {
                    import_new: i,
                    import_duplicates: u,
                    relink_moved: l,
                    remove_missing: m,
                    read_metadata: x,
                    ..
                }) = &mut app.ui.dialog
            {
                (*i, *u, *l, *m, *x) = (*import_new, *import_duplicates, *relink_moved, *remove_missing, *read_metadata);
            }
            return Err(e);
        }
    };
    start_run(app, name.clone(), work, commit);
    Ok(json!({"started": true}))
}

pub(crate) fn start_run(app: &mut LccApp, name: String, work: lcc_engine::sync::SyncWork, commit: SyncCommit) {
    let progress = Arc::new(SyncProgress::default());
    let crashed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let (p, c) = (progress.clone(), crashed.clone());
    let job = move || {
        if lcc_engine::guard::catch("synchronize", || work.run(&p, |step| tx.send(step).is_ok())).is_err() {
            c.store(true, Ordering::Relaxed);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    let guard = app.session.activity.start("sync", "Synchronizing folder", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(&name);
    app.sync_run = Some(SyncRun { name, progress, crashed, rx, commit: Some(commit), stopping: false, not_saved: Vec::new(), guard });
}

fn remember_import_duplicates(app: &mut LccApp, import_duplicates: bool) {
    if import_duplicates != app.session.import_defaults.import_duplicates
        && let Err(e) = app.run("library.preferences", json!({"import": {"importDuplicates": import_duplicates}}))
    {
        log::warn!("synchronize: the choice about files already in the catalog was not saved: {e}");
    }
}

pub struct SyncRun {
    name: String,
    progress: Arc<SyncProgress>,

    crashed: Arc<std::sync::atomic::AtomicBool>,
    rx: std::sync::mpsc::Receiver<SyncStep>,

    not_saved: Vec<String>,
    commit: Option<SyncCommit>,

    stopping: bool,

    guard: TaskGuard,
}

impl SyncRun {
    pub fn counts(&self) -> (usize, usize) {
        self.progress.counts()
    }

    pub fn cancel(&mut self) {
        self.stopping = true;
        self.progress.files.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for SyncRun {
    fn drop(&mut self) {
        self.progress.files.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
pub(crate) fn ending_run(app: &mut LccApp, name: &str, (done, total): (usize, usize)) -> std::sync::mpsc::Sender<SyncStep> {
    let progress = Arc::new(SyncProgress::default());
    progress.to_check.store(total, Ordering::Relaxed);
    progress.checked.store(done, Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    let guard = app.session.activity.start("sync", "Synchronizing folder", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    let Ok((_, commit)) = SyncJob::start(&mut app.session, FolderChanges::default(), SyncChoice::default()) else { return tx };
    app.sync_run = Some(SyncRun {
        name: name.to_string(),
        progress,
        crashed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        rx,
        commit: Some(commit),
        stopping: false,
        not_saved: Vec::new(),
        guard,
    });
    tx
}

pub fn poll_run(app: &mut LccApp, ctx: &egui::Context) {
    let Some(run) = app.sync_run.as_mut() else { return };
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    if run.guard.is_cancelled() {
        run.stopping = true;
    }
    let (done, total) = run.counts();
    run.guard.progress(done as u64, total as u64);
    let mut steps = Vec::new();
    let finished = loop {
        match run.rx.try_recv() {
            Ok(step) => steps.push(step),
            Err(std::sync::mpsc::TryRecvError::Empty) => break false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break true,
        }
    };
    let Some(mut commit) = run.commit.take() else { return };
    let mut not_saved = Vec::new();
    for step in steps {
        if let Err(e) = app.session.execute_fn("folder.synchronize", |s| {
            commit.apply(s, step);
            Ok(Value::Null)
        }) {
            not_saved.push(e.to_string());
        }
    }
    let Some(run) = app.sync_run.as_mut() else { return };
    run.not_saved.extend(not_saved);
    if !finished {
        run.commit = Some(commit);
        return;
    }

    let (done, total) = run.counts();
    let (name, stopped, crashed, mut not_saved) =
        (run.name.clone(), run.stopping && done < total, run.crashed.load(Ordering::Relaxed), std::mem::take(&mut run.not_saved));
    app.sync_run = None;
    let mut report = None;
    if let Err(e) = app.session.execute_fn("folder.synchronize", |s| {
        report = Some(commit.finish(s));
        Ok(Value::Null)
    }) {
        not_saved.push(e.to_string());
    }
    let r = report.unwrap_or_default();
    for (path, e) in &r.failed {
        log::warn!("synchronize {name}: {path}: {e}");
    }
    for e in &not_saved {
        log::warn!("synchronize {name}: not saved: {e}");
    }
    // what a new file's import or a sidecar read could not carry over whole is kept as an import's is (File ▸ More Imports ▸
    // Import Warnings…; added to the last report, not replacing it), logged, and counted in the toast
    let warned = (!r.warnings.is_empty()).then(|| crate::import_report::record_sync(app, r.imported, &r.warnings));
    let mut parts: Vec<String> =
        [("Imported", r.imported), ("Relinked", r.relinked), ("Removed", r.removed), ("Metadata read", r.read), ("Failed", r.failed.len())]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(what, n)| format!("{} {n}", crate::i18n::tr(what)))
            .collect();

    if crashed {
        parts.insert(0, crate::i18n::tr("Stopped by an error (see the log)").to_string());
    } else if stopped {
        parts.insert(0, crate::i18n::tr("Stopped").to_string());
    }
    parts.extend(warned);
    parts.extend(crate::menus::waiting_note(&serde_json::json!({"noLongerWaiting": r.no_longer_waiting})));
    // (left as conflicts: the folder is not "up to date" while their sidecars say something else)
    let conflicts = r.conflicts.as_ref().map_or(0, Vec::len);
    if conflicts > 0 {
        parts.push(crate::i18n::tr_format!(
            "XMP sidecars that say something other than the catalog: {count}. Those photos are marked as metadata conflicts.",
            count = conflicts
        ));
    }
    if let Some(e) = not_saved.first() {
        parts.push(format!("{}: {e}", crate::i18n::tr("Not saved")));
    }
    let text = if parts.is_empty() { crate::i18n::tr("The catalog is up to date with this folder.").to_string() } else { parts.join(" · ") };
    if not_saved.is_empty() && !crashed {
        app.toast(ctx, format!("{name}: {text}"));
    } else {
        app.toast_error(ctx, format!("{name}: {text}"));
    }
}

#[cfg(test)]
mod worker_died_tests {
    use super::*;

    #[test]
    fn a_scan_whose_worker_died_says_so_as_an_error() {
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let (tx, rx) = std::sync::mpsc::channel::<FolderChanges>();
        drop(tx);
        let progress = Arc::new(SyncProgress::default());
        let guard = app.session.activity.start("sync", "Looking for changes", Cancel::Flag(progress.files.cancel.clone()));
        app.sync = Some(SyncTask { path: "/folder".into(), name: "folder".into(), progress, rx, guard });
        let d = SyncChoice::default();
        app.ui.dialog = Some(Dialog::SynchronizeFolder {
            path: "/folder".into(),
            name: "folder".into(),
            disk: false,
            counts: None,
            import_new: d.import_new,
            import_duplicates: false,
            relink_moved: d.relink_moved,
            remove_missing: d.remove_missing,
            read_metadata: d.read_metadata,
        });
        poll(&mut app, &ctx);
        assert!(app.sync.is_none());
        assert!(matches!(app.ui.toast().map(|t| t.kind), Some(crate::ToastKind::Error)), "a failure is an error message: {:?}", app.ui.toasts);
    }
}
