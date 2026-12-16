//! Restoring the catalog from a backup: the window that chooses the backup and shows the plan, the card while it runs, and what
//! the app does when it ends.
//!
//! The restore runs beside the session ([`lcc_engine::Session::start_restore`]): the library is closed (saved, its lock handed
//! to the task), the backup is staged, checked and moved in on a thread of its own, and the library is opened again by
//! [`hold`] when the task ends. While it runs the session holds no library, so the frame's logic waits ([`hold`]) and the card
//! ([`show`]) has the only buttons: **Cancel**, until the first file moves.

use lcc_engine::restore_task::{RestoreEvent, RestorePhase, RestoreStatus};
use serde_json::{Value, json};

use crate::LccApp;
use crate::catalog_ui::CatalogDialog;
use crate::json_ext::JsonExt;

/// What the window holds: the backups, which is chosen, the plan of restoring it, and whether the caches are cut down (or set aside).
#[derive(Clone, Debug, PartialEq)]
pub struct Chosen {
    pub backups: Vec<Value>,
    pub selected: usize,
    pub plan: Option<Result<Value, String>>,
    pub keep_caches: bool,
}

/// The library open now is not the one the interface was showing (a restore, an undo of one, a finish or a roll back): what the
/// interface held of the other is dropped.
pub fn library_replaced(app: &mut LccApp) {
    app.lightroom_last = None;
    app.lightroom_result = None;
    app.renderer.forget_all();
    app.ui.reference = None;
    app.ui.compare = None;
}

/// A restore, an undo of one, a finish or a roll back puts another catalog under the interface, so it waits for what a
/// switch of catalogs waits for: an import's remaining batches would be committed into the restored catalog.
fn can_replace(app: &LccApp) -> Result<(), String> {
    crate::panels::settings::can_switch_library(app)
}

/// The commands that replace the open library, run through the session with the interface told when they have.
pub fn run_replacing(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    // (`catalog.restore` without `confirm` only shows the plan)
    let changes = id != "catalog.restore" || p.field("confirm").as_bool().unwrap_or(false);
    if changes {
        can_replace(app)?;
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
fn plan_of(app: &mut LccApp, backup: &str) -> Result<Value, String> {
    app.session.execute("catalog.restore", &json!({"backup": backup})).map_err(|e| e.to_string())
}

/// Open the window on the open library's backups, the newest chosen.
pub fn open_dialog(app: &mut LccApp) -> Result<Value, String> {
    let listed = app.session.execute("catalog.backups", &json!({})).map_err(|e| e.to_string())?;
    let backups: Vec<Value> =
        listed.field("backups").as_array().cloned().unwrap_or_default().into_iter().filter(|b| b.field("problem").is_null()).collect();
    let plan = backups.first().and_then(|b| b.field("path").as_str()).map(|p| plan_of(app, p));
    app.catalog_ui.dialog = Some(CatalogDialog::RestoreCatalog(Chosen { backups, selected: 0, plan, keep_caches: true }));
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
pub fn body(app: &mut LccApp, ui: &mut egui::Ui, t: &crate::theme::Tokens, c: &mut Chosen, close: &mut bool, action: &mut Option<(String, Value)>) {
    ui.set_width(460.0);
    let dim = |s: &str| egui::RichText::new(crate::i18n::tr(s)).color(t.text_dim);
    if c.backups.is_empty() {
        ui.label(dim("This catalog has no backups to restore from."));
        if crate::catalog_ui::buttons(ui, "Close", "button:restoreClose", close) {
            *close = true;
        }
        return;
    }
    ui.label(egui::RichText::new(crate::i18n::tr("Choose the backup to restore:")).strong());
    let mut picked = None;
    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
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
        c.plan = c.backups.get(i).and_then(|b| b.field("path").as_str()).map(|p| plan_of(app, p));
    }
    let chosen_path = c.backups.get(c.selected).and_then(|b| b.field("path").as_str()).unwrap_or_default().to_string();
    let mut can = false;
    match &c.plan {
        Some(Err(e)) => {
            ui.label(egui::RichText::new(e.as_str()).color(egui::Color32::from_rgb(230, 90, 80)));
        }
        Some(Ok(plan)) => {
            can = true;
            let items = plan.field("items").as_array().cloned().unwrap_or_default();
            let count = |a: &str| items.iter().filter(|i| i.field("action") == a).count();
            let from_backup = count("replace") + count("add");
            ui.label(crate::i18n::tr_format!(
                "{n} files come from the backup; {m} of the catalog's are set aside.",
                n = from_backup,
                m = count("replace") + count("setAside")
            ));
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
            ui.label(dim("What the catalog has now is set aside in a folder beside it, nothing is deleted, and the restore can be undone from Catalog Settings."));
        }
        None => {}
    }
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
        *action = Some(("catalog.restoreStart".into(), json!({"backup": chosen_path, "keepCaches": c.keep_caches})));
    }
}

/// `catalog.restoreStart` (a UI command: the one thing the window's Restore button runs): start the restore beside the session.
pub fn start(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let backup = p.field("backup").as_str().filter(|b| !b.is_empty()).ok_or("missing `backup`")?;
    can_replace(app)?;
    let policy = if p.field("keepCaches").as_bool().unwrap_or(true) {
        lcc_catalog::restore_caches::CachePolicy::Auto
    } else {
        lcc_catalog::restore_caches::CachePolicy::SetAside
    };
    app.session.start_restore(std::path::Path::new(backup), policy).map_err(|e| e.to_string())?;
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
            ended(app, ctx, event);
            false
        }
    }
}

fn ended(app: &mut LccApp, ctx: &egui::Context, event: RestoreEvent) {
    match event {
        RestoreEvent::Done(done) => {
            library_replaced(app);
            let n = done.rescan_photos.unwrap_or(0);
            let text = if n > 0 {
                crate::i18n::tr_format!("Catalog restored. {n} photos will be searched for faces again. Undo it in Catalog Settings.", n = n)
            } else {
                crate::i18n::tr("Catalog restored. Undo it in Catalog Settings.").to_string()
            };
            app.toast(ctx, text);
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
    let hint =
        crate::i18n::tr(if status.can_cancel { "Stops the restore. The catalog stays as it is." } else { "The restore can't be stopped now." });
    let buttons = [("restoreCancel", "Cancel", crate::panels::notices::Choice::Cancel)];
    let shown =
        crate::panels::notices::card(ctx, "restoring", "Restoring the catalog", &text, Some(hint), &buttons, status.cancelling || !status.can_cancel);
    if shown.is_some() {
        app.session.cancel_restore();
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    true
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

pub(crate) fn progress_text(status: &RestoreStatus) -> String {
    let (done, total) = (size(status.done), size(status.total));
    match status.phase {
        RestorePhase::Staging => crate::i18n::tr_format!("Copying {done} of {total}…", done = done, total = total),
        RestorePhase::Reworking => crate::i18n::tr("Checking what the catalog keeps…").to_string(),
        RestorePhase::Moving => crate::i18n::tr("Moving the files into place…").to_string(),
    }
}
