//! What the window does when the engine opened the library again, or closed it, because an internal error left the
//! catalog in memory half changed ([`lcc_engine::torn`]).
//!
//! The reopen happens inside the engine (at the end of a command, or in the frame loop once a backup has ended), so nothing
//! in the window knows of it. The session holds one value for it, which [`pump`] takes once a frame: it tells the interface
//! that the library under it was replaced (the pictures of records that were lost), stops the tasks that were working on
//! the old one, and shows either the notice that must be dismissed ([`show`]) or, for a library left closed, the problem
//! window ([`crate::panels::library_problem`]).
//!
//! Dismissing the notice is the user's action: commands cannot be told apart from the app's own on timers, so a second
//! tear before it is dismissed leaves the library closed instead of opening it again for ever.

use egui::{Align2, RichText};
use lcc_engine::torn::LeftClosedWhy;

use crate::LccApp;
use crate::i18n::tr;
use crate::theme::Tokens;
use crate::widgets::register;

/// A task that was working on the library when it was opened again, and was stopped: it does not go on into the new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoppedTask {
    /// The eager import (`library.import`: its remaining batches would have been committed into the reopened library).
    Import,
    /// A folder scan for the import review or the Local view.
    FolderScan,
    /// The Lightroom catalog import.
    LightroomImport,
}

impl StoppedTask {
    fn name(self) -> String {
        match self {
            StoppedTask::Import => tr("the import"),
            StoppedTask::FolderScan => tr("the folder scan"),
            StoppedTask::LightroomImport => tr("the Lightroom catalog import"),
        }
        .to_string()
    }
}

/// The notice of a reopen, shown until it is dismissed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TornNotice {
    /// The tasks the reopen stopped.
    pub stopped: Vec<StoppedTask>,
}

/// A task of the app saw the library change under it and stopped: said in the notice (now, or when it appears).
pub fn task_stopped(app: &mut LccApp, task: StoppedTask) {
    let list = match app.torn_notice.as_mut() {
        Some(n) => &mut n.stopped,
        None => &mut app.torn_stopped,
    };
    if !list.contains(&task) {
        list.push(task);
    }
}

/// Once a frame: take what the engine's reopen left, if it left anything. (The browser build never reopens a library by
/// itself: it has no folder to open it from.)
#[cfg(target_arch = "wasm32")]
pub fn pump(_app: &mut LccApp, _ctx: &egui::Context) {}

/// Once a frame: take what the engine's reopen left, if it left anything.
#[cfg(not(target_arch = "wasm32"))]
pub fn pump(app: &mut LccApp, _ctx: &egui::Context) {
    use lcc_engine::torn::TornEnd;
    let Some(end) = app.session.take_torn_end() else { return };
    crate::restore_ui::library_replaced(app);
    // (what the interface held open was about the old library's records)
    app.catalog_ui.dialog = None;
    app.ui.dialog = None;
    stop_tasks(app);
    match end {
        TornEnd::Reopened => {
            app.library_problem = None;
            let stopped = std::mem::take(&mut app.torn_stopped);
            app.torn_notice = Some(TornNotice { stopped });
        }
        TornEnd::LeftClosed(why) => {
            app.torn_notice = None;
            app.torn_stopped.clear();
            let dir = app.session.restore_stopped().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            app.library_problem = Some(crate::panels::library_problem::LibraryProblem::torn(dir, why));
        }
    }
}

/// The tasks that hold the old library end: a task that waits for a switch of libraries to finish (`can_switch_library`)
/// cannot wait for an automatic reopen, and its remaining batches must never be committed into the new library.
#[cfg(not(target_arch = "wasm32"))]
fn stop_tasks(app: &mut LccApp) {
    if app.import.take().map(|t| t.stop()).is_some() {
        task_stopped(app, StoppedTask::Import);
    }
    if app.scan.take().map(|t| t.stop()).is_some() || app.review_pending.take().is_some() {
        task_stopped(app, StoppedTask::FolderScan);
    }
    if crate::lightroom_import::stop_for_reopen(app) {
        task_stopped(app, StoppedTask::LightroomImport);
    }
}

/// The user dismissed the notice.
pub fn dismiss(app: &mut LccApp) {
    app.torn_notice = None;
    app.session.dismiss_torn_notice();
}

/// The notice is up.
pub fn open(app: &LccApp) -> bool {
    app.torn_notice.is_some()
}

/// Draw the notice (a modal, until dismissed).
pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    let Some(notice) = app.torn_notice.clone() else { return };
    let t = Tokens::get(ctx);
    let mut dismissed = false;
    let id = egui::Id::new("torn-notice");
    let frame = crate::dialog_frame::card_frame(ctx);
    let shown = egui::Window::new(tr("Catalog opened again"))
        .id(id)
        .title_bar(false)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(false)
        .frame(frame)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .default_width(440.0)
        .show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.0).clamp(240.0, 420.0));
            ui.spacing_mut().item_spacing.y = 8.0;
            crate::dialog_frame::card_header(ui, tr("Catalog opened again"), None);
            ui.add(
                egui::Label::new(
                    RichText::new(tr("An internal error left the catalog in memory half changed, so {app} did not save it and opened the catalog again from what is on disk."))
                        .color(t.text),
                )
                .wrap(),
            );
            ui.add(egui::Label::new(RichText::new(tr("Your most recent changes may be lost, and Undo was cleared.")).color(t.text)).wrap());
            if !notice.stopped.is_empty() {
                let tasks = notice.stopped.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ");
                ui.add(
                    egui::Label::new(
                        RichText::new(crate::i18n::tr_format!("Stopped, and not carried on into the reopened catalog: {tasks}", tasks = tasks.as_str()))
                            .color(t.text_dim),
                    )
                    .wrap(),
                );
            }
            ui.add_space(4.0);
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let button = crate::button::Button::new("OK").kind(crate::button::Kind::Primary).widget("button:tornNoticeDismiss").show(ui);
                if button.clicked() {
                    dismissed = true;
                }
            });
        });
    if let Some(w) = &shown {
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
        register(ctx, "dialog:title", w.response.rect);
    }
    if dismissed {
        dismiss(app);
    }
}

/// Why a library was left closed, in the window's words (the problem window's box).
pub fn closed_reason(why: LeftClosedWhy) -> String {
    match why {
        LeftClosedWhy::SecondTear => tr("The catalog was torn again before the first notice was dismissed."),
        LeftClosedWhy::ReopenFailed => tr("The catalog could not be opened again from what is on disk."),
    }
    .to_string()
}
