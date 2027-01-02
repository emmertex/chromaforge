//! Restoring the catalog from a backup: the window that chooses the backup and shows the plan, the card while it runs, and what
//! the app does when it ends.
//!
//! The restore runs beside the session ([`lcc_engine::Session::start_restore`]): the library is closed (saved, its lock handed
//! to the task), the backup is staged, checked and moved in on a thread of its own, and the library is opened again by
//! [`hold`] when the task ends. While it runs the session holds no library, so the frame's logic waits ([`hold`]) and the card
//! ([`show`]) has the only buttons: **Cancel**, until the first file moves.

use crate::widgets::FollowFocus as _;
use lcc_engine::restore_task::{RestoreEvent, RestorePhase, RestoreStatus};
use serde_json::{Value, json};

use crate::LccApp;
use crate::catalog_ui::CatalogDialog;
use crate::json_ext::JsonExt;

/// What the window holds: the backups, which is chosen, the plan of restoring it, and whether the caches are cut down (or set aside).
#[derive(Clone, Debug, PartialEq)]
pub struct Chosen {
    /// The folder of the catalog, when it is not the open one (one that will not open).
    pub library: Option<String>,
    /// Where backups are looked for, and how many there can't be used (with why the first can't).
    pub folder: String,
    pub unusable: usize,
    pub why_unusable: String,
    pub backups: Vec<Value>,
    pub selected: usize,
    pub plan: Option<Result<Value, String>>,
    pub keep_caches: bool,
}

/// The library open now is not the one the interface was showing (a restore, an undo of one, a finish or a roll back): what the
/// interface held of the other is dropped.
pub fn library_replaced(app: &mut LccApp) {
    crate::lightroom_import::forget_library(app);
    app.renderer.forget_all();
    app.ui.reference = None;
    app.ui.compare = None;
}

/// A restore, an undo of one, a finish or a roll back puts another catalog under the interface, so it waits for what a
/// switch of catalogs waits for: an import's remaining batches would be committed into the restored catalog.
fn can_replace(app: &LccApp) -> Result<(), String> {
    crate::panels::settings::can_switch_library(app)
}

/// Before replacing the catalog open now: `Some(reply)` when tasks that closing it would cut short are running, as a
/// switch of catalogs asks (`panels::settings::ask_before_switch`); `command` runs again once they have stopped. With
/// no catalog open (a restore offered by the window of one that won't open) there is nothing to ask about.
fn ask_before_replacing(app: &mut LccApp, command: &str, p: &Value) -> Option<Value> {
    app.session.library.as_ref()?;
    let command: &'static str = match command {
        "catalog.restore" => "catalog.restore",
        "catalog.restoreUndo" => "catalog.restoreUndo",
        "catalog.restoreFinish" => "catalog.restoreFinish",
        "catalog.restoreRollback" => "catalog.restoreRollback",
        "catalog.restoreStart" => "catalog.restoreStart",
        _ => return None,
    };
    crate::panels::settings::ask_before_switch(app, command, p.clone())
}

/// The commands that replace the open library, run through the session with the interface told when they have.
pub fn run_replacing(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    // (`catalog.restore` without `confirm` only shows the plan)
    let changes = id != "catalog.restore" || p.field("confirm").as_bool().unwrap_or(false);
    if changes {
        can_replace(app)?;
        if let Some(asking) = ask_before_replacing(app, id, p) {
            return Ok(asking);
        }
    }
    let r = app.session.execute(id, p).map_err(|e| e.to_string());
    match &r {
        Ok(_) if changes => library_replaced(app),
        Err(why) => offer_recovery(app, why),
        Ok(_) => {}
    }
    r
}

/// Where a restore or an undo left the library closed, the window that offers to finish it or roll it back is put up: the
/// message alone would leave the user with no catalog and nothing to do about it.
fn offer_recovery(app: &mut LccApp, why: &str) {
    let Some(dir) = app.session.restore_stopped().map(|d| d.to_string_lossy().into_owned()) else { return };
    library_replaced(app);
    app.catalog_ui.dialog = None;
    app.library_problem = Some(crate::panels::library_problem::LibraryProblem::new(dir, why.to_string()));
}

/// The plan of restoring from `backup` ([`lcc_engine::Session`]'s `catalog.restore` without `confirm`: nothing is staged).
fn plan_of(app: &mut LccApp, library: Option<&str>, backup: &str) -> Result<Value, String> {
    let mut params = serde_json::Map::from_iter([("backup".to_string(), Value::from(backup))]);
    if let Some(dir) = library {
        params.insert("library".into(), dir.into());
    }
    app.session.execute("catalog.restore", &Value::Object(params)).map_err(|e| e.to_string())
}

/// Open the window on the backups of the open library, or of the one in `library` when it is not open, the newest chosen.
pub fn open_dialog(app: &mut LccApp, library: Option<String>) -> Result<Value, String> {
    let params = library.as_ref().map_or_else(|| json!({}), |dir| json!({"library": dir}));
    let listed = app.session.execute("catalog.backups", &params).map_err(|e| e.to_string())?;
    let all = listed.field("backups").as_array().cloned().unwrap_or_default();
    let (unusable, backups): (Vec<Value>, Vec<Value>) = all.into_iter().partition(|b| !b.field("problem").is_null());
    let why_unusable = unusable.first().and_then(|b| b.field("problem").as_str()).unwrap_or_default().to_string();
    let plan = backups.first().and_then(|b| b.field("path").as_str()).map(|p| plan_of(app, library.as_deref(), p));
    app.catalog_ui.dialog = Some(CatalogDialog::RestoreCatalog(Chosen {
        library,
        folder: listed.field("folder").as_str().unwrap_or_default().to_string(),
        unusable: unusable.len(),
        why_unusable,
        backups,
        selected: 0,
        plan,
        keep_caches: true,
    }));
    Ok(Value::Null)
}

fn when(b: &Value) -> String {
    b.field("created")
        .as_i64()
        .and_then(lcc_catalog::dates::local)
        .map(|t| t.get(..16).unwrap_or(&t).replace('T', " "))
        .unwrap_or_else(|| b.field("name").as_str().unwrap_or_default().to_string())
}

/// The window's body: the backups to choose from, what restoring the chosen one does, and the choice about the caches.
pub fn body(app: &mut LccApp, ui: &mut egui::Ui, t: &crate::theme::Tokens, c: &mut Chosen) {
    let dim = |s: &str| egui::RichText::new(crate::i18n::tr(s)).color(t.text_dim);
    if c.backups.is_empty() {
        ui.label(crate::i18n::tr_format!("No backup to restore from was found in {folder}.", folder = c.folder.as_str()));
        if c.unusable > 0 {
            ui.label(crate::i18n::tr_format!("{n} backups there can't be used: {why}", n = c.unusable, why = c.why_unusable.as_str()));
        }
        return;
    }
    ui.label(egui::RichText::new(crate::i18n::tr("Choose the backup to restore:")).strong());
    let mut picked = None;
    let list_h = crate::panels::dialogs::list_height(ui, 150.0);
    egui::ScrollArea::vertical().max_height(list_h).min_scrolled_height(list_h).show_following(ui, |ui| {
        for (i, b) in c.backups.iter().enumerate() {
            let before_upgrade = b.field("kind") == "beforeUpgrade";
            let label = if before_upgrade { crate::i18n::tr_format!("{when} (before an upgrade)", when = when(b)) } else { when(b) };
            let r = ui.radio(c.selected == i, label);
            crate::widgets::register(ui.ctx(), format!("radio:restoreBackup{i}"), r.rect);
            if r.clicked() && c.selected != i {
                picked = Some(i);
            }
        }
    });
    if let Some(i) = picked {
        c.selected = i;
        c.plan = c.backups.get(i).and_then(|b| b.field("path").as_str()).map(|p| plan_of(app, c.library.as_deref(), p));
    }
    match &c.plan {
        Some(Err(e)) => {
            ui.label(egui::RichText::new(e.as_str()).color(egui::Color32::from_rgb(230, 90, 80)));
        }
        Some(Ok(plan)) => {
            let items = plan.field("items").as_array().cloned().unwrap_or_default();
            let count = |a: &str| items.iter().filter(|i| i.field("action") == a).count();
            let from_backup = count("replace") + count("add");
            // (a cache the backup doesn't hold stays, cut down, unless the caches are set aside)
            let kept = c.keep_caches && plan.field("relation") != "contradicted";
            let aside = items.iter().filter(|i| i.field("action") == "setAside" && !(kept && i.field("cache").as_bool() == Some(true))).count();
            ui.label(crate::i18n::tr_format!(
                "{n} files come from the backup; {m} of the catalog's are set aside.",
                n = from_backup,
                m = count("replace") + aside
            ));
            if plan.field("cachesNotRestored").field("backupIncomplete").as_bool() == Some(true) {
                ui.label(dim("This backup does not hold all of the caches."));
            }
            if plan.field("verified").as_bool() == Some(false) {
                ui.label(dim("This backup has no checksums, so it is restored as it is."));
            }
            if plan.field("relation") == "contradicted" {
                ui.label(
                    egui::RichText::new(crate::i18n::tr(
                        "This backup is of another catalog's history: the catalog's caches are set aside, not kept.",
                    ))
                    .color(egui::Color32::from_rgb(230, 160, 60)),
                );
            } else {
                ui.checkbox(&mut c.keep_caches, crate::i18n::tr("Keep the caches that still match the backup's photos"));
            }
            // (a copy made before the first upgrade does not say where its catalog stood, so there is nothing to undo against)
            if plan.field("undoable").as_bool() == Some(false) {
                ui.label(dim("What the catalog has now is set aside in a folder beside it and nothing is deleted. A restore of a backup from before an upgrade can't be undone."));
            } else {
                ui.label(dim("What the catalog has now is set aside in a folder beside it, nothing is deleted, and the restore can be undone from Catalog Settings."));
            }
        }
        None => {}
    }
}

/// The keys at the window's foot: Restore for a backup that can be restored.
pub fn foot(ui: &mut egui::Ui, c: &Chosen, close: &mut bool, action: &mut Option<(String, Value)>) {
    if c.backups.is_empty() {
        *close |= crate::catalog_ui::buttons(ui, "Close", "button:restoreClose", close);
        return;
    }
    let chosen_path = c.backups.get(c.selected).and_then(|b| b.field("path").as_str()).unwrap_or_default().to_string();
    let can = matches!(c.plan, Some(Ok(_)));
    ui.add_space(4.0);
    let mut go = false;
    ui.horizontal(|ui| {
        let r = ui.button(crate::i18n::tr("Cancel"));
        crate::widgets::register(ui.ctx(), "button:restoreCancel", r.rect);
        if r.clicked() {
            *close = true;
        }
        ui.add_enabled_ui(can, |ui| {
            let r = ui.button(egui::RichText::new(crate::i18n::tr("Restore")).strong());
            crate::widgets::register(ui.ctx(), "button:restoreConfirm", r.rect);
            go = r.clicked();
        });
    });
    if go {
        let mut params = serde_json::Map::from_iter([
            ("backup".to_string(), Value::from(chosen_path)),
            ("keepCaches".to_string(), Value::from(c.keep_caches)),
            ("confirm".to_string(), Value::from(true)),
        ]);
        if let Some(dir) = &c.library {
            params.insert("library".into(), dir.clone().into());
        }
        // (what was shown is what runs: a library that moved on since is shown again)
        if let Some(digest) = c.plan.as_ref().and_then(|p| p.as_ref().ok()).and_then(|p| p.field("digest").as_str()) {
            params.insert("expect".into(), digest.into());
        }
        *action = Some(("catalog.restoreStart".into(), Value::Object(params)));
    }
}

/// `catalog.restoreStart` (a UI command: the one thing the window's Restore button runs): start the restore beside the session.
pub fn start(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let backup = p.field("backup").as_str().filter(|b| !b.is_empty()).ok_or("missing `backup`")?;
    if p.field("confirm").as_bool() != Some(true) {
        return Err("`confirm: true` is needed: it replaces the catalog. `catalog.restore` without it shows what would change".into());
    }
    can_replace(app)?;
    let named = p.field("library").as_str().filter(|d| !d.is_empty());
    if let Some(named) = named
        && app.session.catalog_dir().is_some_and(|open| open != std::path::Path::new(named))
    {
        return Err("another catalog is open now; the plan shown was not of this one. Open the window again".into());
    }
    if let Some(asking) = ask_before_replacing(app, "catalog.restoreStart", p) {
        return Ok(asking);
    }
    let library = named.filter(|_| app.session.library.is_none());
    if let Some(expect) = p.field("expect").as_str() {
        let plan = plan_of(app, library, backup)?;
        if plan.field("digest").as_str() != Some(expect) {
            return Err("the restore is not the one that was shown; nothing was changed. Open the window again".into());
        }
    }
    let policy = if p.field("keepCaches").as_bool().unwrap_or(true) {
        lcc_catalog::restore_caches::CachePolicy::Auto
    } else {
        lcc_catalog::restore_caches::CachePolicy::SetAside
    };
    let backup = std::path::Path::new(backup);
    match library {
        Some(dir) => app.session.start_restore_closed(std::path::Path::new(dir), backup, policy),
        None => app.session.start_restore(backup, policy),
    }
    .map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

/// Once a frame, before the frame's logic: while a restore runs, the rest of the frame waits (the session holds no library). When
/// it has ended, handles how it did and lets the frame run.
pub fn hold(app: &mut LccApp, ctx: &egui::Context) -> bool {
    if !app.session.restore_running() {
        return false;
    }
    match app.session.poll_restore() {
        None => {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            true
        }
        Some(event) => {
            let quit = std::mem::take(&mut app.quit_after_restore) && matches!(event, RestoreEvent::Done(_) | RestoreEvent::Cancelled);
            ended(app, ctx, event);
            // (a quit asked for while it ran goes ahead; one that failed stays open to say so)
            if quit && crate::panels::notices::may_close(app) {
                app.ui.quit = true;
            }
            false
        }
    }
}

fn ended(app: &mut LccApp, ctx: &egui::Context, event: RestoreEvent) {
    match event {
        RestoreEvent::Done(done) => {
            library_replaced(app);
            let n = done.rescan_photos.unwrap_or(0);
            let set_aside = done.caches_set_aside || done.caches.iter().any(|c| c.fate == lcc_catalog::restore_caches::CacheFate::Unloadable);
            let text = if !done.undoable {
                crate::i18n::tr("Catalog restored.").to_string()
            } else if set_aside {
                crate::i18n::tr("Catalog restored. Photos will be searched for faces again as needed. Undo it in Catalog Settings.").to_string()
            } else if n > 0 {
                crate::i18n::tr_format!("Catalog restored. {n} photos will be searched for faces again. Undo it in Catalog Settings.", n = n)
            } else {
                crate::i18n::tr("Catalog restored. Undo it in Catalog Settings.").to_string()
            };
            app.toast(ctx, text);
            if done.caches_not_restored.no_room || done.caches_not_restored.skipped > 0 {
                app.toast_error(ctx, crate::i18n::tr("Some caches were not restored from the backup.").to_string());
            }
        }
        RestoreEvent::Cancelled => app.toast(ctx, crate::i18n::tr("Restore stopped").to_string()),
        RestoreEvent::Failed(why) => {
            log::error!("catalog restore failed: {why}");
            app.toast_error(ctx, why);
        }
        RestoreEvent::Stopped { dir, why } => {
            log::error!("catalog restore stopped: {why}");
            // the library is closed: its window says what was left and offers to finish or roll back
            library_replaced(app);
            app.library_problem = Some(crate::panels::library_problem::LibraryProblem::new(dir.to_string_lossy().into_owned(), why));
        }
    }
}

/// The card shown while the restore runs; `true` when it is up. Its **Cancel** stops the restore, until the first file moves.
pub fn show(app: &mut LccApp, ctx: &egui::Context) -> bool {
    let Some(status) = app.session.restore_status() else { return false };
    let text = progress_text(&status);
    let hint = crate::i18n::tr(if app.quit_after_restore {
        "Quitting when the restore has finished."
    } else if status.can_cancel {
        "Stops the restore. The catalog stays as it is."
    } else {
        "The restore can't be stopped now."
    });
    let buttons = [("restoreCancel", "Cancel", crate::panels::notices::Choice::Cancel)];
    let shown =
        crate::panels::notices::card(ctx, "restoring", "Restoring the catalog", &text, Some(hint), &buttons, status.cancelling || !status.can_cancel);
    if shown.is_some() {
        app.session.cancel_restore();
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    true
}

pub(crate) fn progress_text(status: &RestoreStatus) -> String {
    let (done, total) = (crate::i18n::file_size(status.done), crate::i18n::file_size(status.total));
    match status.phase {
        RestorePhase::Staging => crate::i18n::tr_format!("Copying {done} of {total}…", done = done, total = total),
        RestorePhase::Reworking => crate::i18n::tr("Checking what the catalog keeps…").to_string(),
        RestorePhase::Moving => crate::i18n::tr("Moving the files into place…").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the app does with each way a restore ends without one: stopped by the user or refused, it says so; left with
    /// the library closed (files half moved, or the restored catalog won't open), it puts up the window that offers to
    /// finish or roll back.
    #[test]
    fn only_a_restore_that_left_the_catalog_closed_puts_up_the_problem_window() {
        let mut app = LccApp::new(lcc_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        ended(&mut app, &ctx, RestoreEvent::Cancelled);
        ended(&mut app, &ctx, RestoreEvent::Failed("the backup is damaged".into()));
        assert!(app.library_problem.is_none(), "{:?}", app.library_problem);
        assert!(app.ui.toasts.iter().any(|t| t.text == crate::i18n::tr("Restore stopped")), "{:?}", app.ui.toasts);
        assert!(app.ui.toasts.iter().any(|t| t.kind == crate::ToastKind::Error && t.text.contains("damaged")), "{:?}", app.ui.toasts);
        let dir = std::path::PathBuf::from("half-restored");
        ended(&mut app, &ctx, RestoreEvent::Stopped { dir, why: "it will not open".into() });
        let problem = app.library_problem.as_ref().expect("the window of a catalog left closed");
        assert_eq!((problem.path.as_str(), problem.error.as_str()), ("half-restored", "it will not open"));
    }
}
