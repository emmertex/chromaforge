//! A backup of the library built beside the app: what the window shows while it runs, and what the app does when it ends.
//!
//! The quit prompt's **Back Up and Quit** starts it ([`start`]) and the prompt stays up as a card with the bytes copied so
//! far and a **Cancel**, until the backup is made, stopped or failed. Only then does the app quit: the backup no longer
//! runs in `on_exit`, after the window is gone, where nothing could show it or stop it.
//!
//! While it runs the library holds still ([`lcc_engine::Session::backup_running`]): the frame's background work (scans,
//! imports' commits, finished jobs' results) waits ([`hold`], and the polls in the layout), and a command that would
//! change the library is refused by the session, from the control channel too (which goes on answering queries). A backup is checked by reading each file back, and a file that changed meanwhile would fail it.

use lcc_engine::backup_task::{BackupEvent, BackupStatus, Phase, Reason};

use crate::LccApp;

/// What the app does when the backup ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// Nothing: the app goes on.
    Nothing,
    /// The backup was asked for by the quit prompt: made, the app quits; stopped, the prompt asks again; failed, a prompt
    /// says why and offers to try again or to quit anyway.
    Quit,
}

/// Start the backup of the open library. A backup that cannot start is handled as one that failed.
pub fn start(app: &mut LccApp, ctx: &egui::Context, after: After) {
    let reason = if after == After::Quit { Reason::Exit } else { Reason::Manual };
    match app.session.start_backup(None, reason) {
        Ok(()) => {
            app.backup_after = Some(after);
            ctx.request_repaint();
        }
        Err(e) => failed(app, ctx, after, e.to_string()),
    }
}

/// Once a frame, before the frame's logic: while a backup runs, says whether the rest of the frame's logic waits. When the
/// backup has ended, handles how it did and lets the frame run.
pub fn hold(app: &mut LccApp, ctx: &egui::Context) -> bool {
    if !app.session.backup_running() {
        // (a backup that ended some other way, such as the library closing, leaves nothing to answer)
        app.backup_after = None;
        return false;
    }
    match app.session.poll_backup() {
        None => {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            true
        }
        Some(event) => {
            let after = app.backup_after.take().unwrap_or(After::Nothing);
            ended(app, ctx, after, event);
            false
        }
    }
}

/// What to say of the user's files a backup does not hold because a link leads elsewhere; nothing when there are none.
pub(crate) fn linked_message(names: &[String]) -> Option<String> {
    (!names.is_empty()).then(|| {
        let names = names.join(", ");
        crate::i18n::tr_format!("Not in the backup, because a link leads elsewhere: {names}", names = names)
    })
}

/// What to say of the library's files a backup read through a link; nothing when there are none.
pub(crate) fn read_through_message(names: &[String]) -> Option<String> {
    (!names.is_empty()).then(|| {
        let names = names.join(", ");
        crate::i18n::tr_format!("Backed up through a link, so a restore will stop until these are real files or folders: {names}", names = names)
    })
}

/// What to say of the caches a backup left out; nothing when it holds them all.
pub(crate) fn left_out_messages(left: lcc_catalog::manifest::CachesLeftOut) -> Vec<String> {
    let mut said = Vec::new();
    if left.no_room {
        said.push(crate::i18n::tr("Backup made without the caches: not enough free space.").to_string());
    }
    if left.failed > 0 {
        said.push(crate::i18n::tr("Some cached files or folders could not be copied into the backup.").to_string());
    }
    said
}

fn ended(app: &mut LccApp, ctx: &egui::Context, after: After, event: BackupEvent) {
    match event {
        BackupEvent::Done(folder, left_out) => {
            app.toast(ctx, format!("{} {}", crate::i18n::tr("Catalog backed up to"), folder.display()));
            let mut said = left_out.map(left_out_messages).unwrap_or_default();
            said.extend(linked_message(&lcc_engine::catalog_backup_linked_left_out(&folder)));
            said.extend(read_through_message(&app.session.linked_into_backup()));
            for message in &said {
                app.toast_error(ctx, message.clone());
            }
            if after == After::Quit {
                // (made: the exit hook has nothing left to do)
                app.exit_backup = Some(false);
                if !said.is_empty() {
                    // (a message that goes with the window closing is not read: the user chooses)
                    app.quit_prompt = Some(crate::QuitPrompt::BackupIncomplete(said.join("\n")));
                } else if crate::panels::notices::may_close(app) {
                    app.ui.quit = true;
                }
            }
        }
        BackupEvent::Cancelled => {
            app.toast(ctx, crate::i18n::tr("Backup stopped").to_string());
            if after == After::Quit {
                app.quit_prompt = Some(crate::QuitPrompt::Backup(crate::panels::notices::backup_question()));
            }
        }
        BackupEvent::Failed(why) => failed(app, ctx, after, why),
    }
}

fn failed(app: &mut LccApp, ctx: &egui::Context, after: After, why: String) {
    log::error!("catalog backup failed: {why}");
    match after {
        After::Quit => {
            let text = crate::i18n::tr_format!("The backup could not be made: {why}", why = why);
            app.quit_prompt = Some(crate::QuitPrompt::BackupFailed(text));
        }
        After::Nothing => app.toast_error(ctx, why),
    }
}

/// The card shown while the backup runs; `true` when it is up (nothing else of the quit flow is drawn then). Its **Cancel**
/// stops the backup.
pub fn show(app: &mut LccApp, ctx: &egui::Context) -> bool {
    let Some(status) = app.session.backup_status() else { return false };
    let text = progress_text(&status);
    let hint = crate::i18n::tr("Stops the backup. Nothing of it is kept.");
    let buttons = [("backupCancel", "Cancel", crate::panels::notices::Choice::Cancel)];
    let shown = crate::panels::notices::card(ctx, "backing-up", "Backing up the catalog", &text, Some(hint), &buttons, status.cancelling);
    if shown.is_some() {
        app.session.cancel_backup();
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    true
}

/// What the card says: the phase and the bytes done of the total.
pub(crate) fn progress_text(status: &BackupStatus) -> String {
    let (done, total) = (crate::i18n::file_size(status.done), crate::i18n::file_size(status.total));
    match status.phase {
        Phase::Copying => crate::i18n::tr_format!("Copying {done} of {total}…", done = done, total = total),
        Phase::Checking => crate::i18n::tr_format!("Checking the copy: {done} of {total}…", done = done, total = total),
    }
}
