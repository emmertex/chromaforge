//! Things the user must not miss (issue #103): settings files that were damaged or unreadable when
//! the library opened (and host warnings such as a damaged `ui.json`), and quitting while changes
//! are only in memory or while tasks that would be cut short are running (issue #345).

use crate::dialog_window::HoldWidth as _;
use egui::vec2;

use crate::theme::Tokens;
use crate::{LccApp, QuitPrompt};

/// Collect the library's settings-file warnings (each is shown once), the no-GPU notice once the GPU device has
/// been tried, and the missing-fonts notice once.
pub fn logic(app: &mut LccApp) {
    let new = app.session.take_library_warnings();
    app.notices.extend(new);
    // one spot window at a time: what is left out while it waits stays with the engine, and is told after it
    let notices = app.session.take_notices_holding_spots(!app.spot_notices.is_empty());
    for n in &notices {
        let text = notice_text(n);
        if matches!(n, lcc_engine::notice::Notice::ModelRefused { .. }) {
            app.model_notices.push(text.clone());
        }
        if matches!(n, lcc_engine::notice::Notice::SpotTooLarge { .. }) {
            app.spot_notices.push(text.clone());
        }
        app.notices.push(text);
    }
    if let Some(problems) = app.font_problems.take() {
        app.notices.extend(font_notice(problems));
    }
    if app.gpu_notice && app.gpu_applied == Some(true) && crate::computer::gpu_ready(app) {
        app.gpu_notice = false;
        if !crate::computer::gpu_available(app) {
            app.notices.extend(gpu_notice(crate::computer::gpu_unavailable(app).as_ref(), app.ui.settings.gpu));
        }
    }
}

/// An engine notice in the user's language.
pub fn notice_text(n: &lcc_engine::notice::Notice) -> String {
    use lcc_engine::notice::Notice;
    match n {
        Notice::SettingsSetAside { file, kept } => crate::i18n::tr_format!(
            "{file} was damaged. It was moved aside as {kept}, and the settings of a new library are used.",
            file = file,
            kept = kept
        ),
        Notice::SettingsUnreadable { file, reason } => crate::i18n::tr_format!(
            "{file} couldn't be read ({reason}). The settings of a new library are used for now, and the file is not overwritten.",
            file = file,
            reason = reason
        ),
        Notice::SyncHeldFuture { device, minutes } => crate::i18n::tr_format!(
            "Changes from {device} are dated {minutes} minutes in the future, so they are held back until then. Set the clock on {device} to the right time.",
            device = device,
            minutes = minutes
        ),
        Notice::ModelRefused { model, why, folder } => model_refused(*model, why, folder),
        Notice::SpotTooLarge { photos } => {
            let text = crate::i18n::tr(
                "A healing or fill spot is too large for this computer's memory, so it is left out of the picture on screen, and the picture can't be exported or printed with your edits. Make the spot smaller, or split it into several smaller ones.",
            );
            match photos {
                Some(names) => format!("{names}: {text}"),
                None => text.to_string(),
            }
        }
    }
}

/// An installed AI model that couldn't be loaded: what stops working and how to fix it.
fn model_refused(model: lcc_engine::notice::RefusedModel, why: &str, folder: &str) -> String {
    use lcc_engine::notice::RefusedModel;
    match model {
        RefusedModel::Subject => crate::i18n::tr_format!(
            "The Subject model couldn't be loaded ({why}), so Subject and Background masks use the simpler built-in method. If its files are damaged, delete {folder} and download the model again in Settings ▸ AI Models.",
            why = why,
            folder = folder
        ),
        RefusedModel::Depth => crate::i18n::tr_format!(
            "The depth model couldn't be loaded ({why}), so Depth Range masks select nothing and Lens Blur estimates depth from the subject. If its files are damaged, delete {folder} and download the model again in Settings ▸ AI Models.",
            why = why,
            folder = folder
        ),
        RefusedModel::Scene => crate::i18n::tr_format!(
            "The sky and landscape model couldn't be loaded ({why}), so those masks use the built-in photo analysis. If its files are damaged, delete {folder} and download the model again in Settings ▸ AI Models.",
            why = why,
            folder = folder
        ),
        RefusedModel::Search => crate::i18n::tr_format!(
            "The search model in {folder} couldn't be loaded ({why}), so AI search and the features that use it don't work. If its files are damaged, remove the model in Settings ▸ AI Models and download it again.",
            why = why,
            folder = folder
        ),
    }
}

/// What to tell the user when the recent list of older versions (`recent-catalogs.json`) couldn't
/// be carried over (`why`, also in the log).
pub fn recent_catalogs_notice(why: &str) -> String {
    crate::i18n::tr_format!(
        "The recent library list of an older version couldn't be carried over ({why}). Open those libraries with File → Open Catalog…",
        why = why
    )
}

/// What to tell the user when fonts the package carries could not be read (`problems`, also in the log): which ones,
/// and that reinstalling brings them back. Text in their scripts shows as empty boxes; Latin text never needs them.
/// Nothing when every font loaded, or when they are built into the program.
pub fn font_notice(problems: &[lcc_engine::fonts::FontProblem]) -> Option<String> {
    if problems.is_empty() {
        return None;
    }
    let fonts = problems.iter().map(|problem| problem.what.as_str()).collect::<Vec<_>>().join(", ");
    Some(crate::i18n::tr_format!(
        "Some of {app}'s fonts are missing or damaged ({fonts}), so some text may show as empty boxes. Reinstall {app} to restore them.",
        fonts = fonts
    ))
}

/// What to tell the user when GPU rendering is on (`enabled`) but the GPU could not be used for `reason`: only when no
/// graphics adapter was found at all ([`lcc_engine::gpu::Unavailable::NoAdapter`], e.g. no Vulkan loader on Linux),
/// which makes every render much slower without saying so. Nothing when it was turned off (preference,
/// `<PREFIX>_GPU`), a software adapter was skipped, or it failed later; Settings ▸ Performance and Help ▸ System Info
/// show those.
pub fn gpu_notice(reason: Option<&lcc_engine::gpu::Unavailable>, enabled: bool) -> Option<String> {
    use lcc_engine::gpu::Unavailable;
    if !enabled || !matches!(reason, Some(Unavailable::NoAdapter(_))) {
        return None;
    }
    let mut text =
        crate::i18n::tr("No graphics processor found: {app} renders on the CPU, which is much slower. Details in Help → System Info.").to_string();
    if cfg!(target_os = "linux") {
        text.push(' ');
        text.push_str(crate::i18n::tr("On NixOS, start it from `nix develop`."));
    }
    Some(text)
}

/// The window may close now (`true`), or the quit prompt is shown (`false`). Running tasks that
/// can be cancelled (an import, an export…) and those that can't be stopped but must finish (moving photos, Photos
/// importing) are asked about first, then metadata that waits to be written into image files, then a backup that is due;
/// then changes that couldn't be written are retried — the log, then a snapshot of everything in memory. Tasks that
/// lose nothing when cut off ([`Cancel::Drop`](lcc_engine::activity::Cancel::Drop)) are not asked about; the log names
/// any still running as the window closes.
pub fn may_close(app: &mut LccApp) -> bool {
    // a second quit request neither asks again nor takes the write of this quit for a task it would cut short
    if matches!(app.quit_prompt, Some(QuitPrompt::Metadata(_))) {
        return false;
    }
    // a restore moves the catalog's files: the app quits when it has ended, and its card says so
    #[cfg(not(target_arch = "wasm32"))]
    if app.session.restore_running() {
        app.quit_after_restore = true;
        return false;
    }
    // the backup of this quit is being built: its card answers it
    if app.session.backup_running() {
        return false;
    }
    if app.quit_confirmed {
        return closing(app);
    }
    // a second quit request while the tasks stop doesn't restart the wait
    if app.task_drain.is_some() {
        return false;
    }
    // before the library is touched: a Cancel here keeps working with it
    if !app.quit_tasks_answered
        && let Some(text) = tasks_question(&app.session.activity)
    {
        app.quit_prompt = Some(QuitPrompt::Tasks(text));
        return false;
    }
    // metadata that waits for its image files (issue #2258); before the backup, which then holds what was written
    #[cfg(not(target_arch = "wasm32"))]
    if crate::embedded_ui::ask_before_quitting(app) {
        return false;
    }
    // a catalog backup due: asked once, as Lightroom Classic asks when it closes (the web keeps no catalog folder);
    // nothing changed since the last backup, nothing to ask
    #[cfg(not(target_arch = "wasm32"))]
    if app.exit_backup.is_none() && app.session.catalog_backup_wanted() {
        app.quit_prompt = Some(QuitPrompt::Backup(backup_question()));
        return false;
    }
    if app.session.unsaved().is_none() {
        return closing(app);
    }
    let _ = app.session.persist();
    if app.session.unsaved().is_some()
        && let Err(e) = app.session.close_library()
    {
        log::error!("quit: catalog not saved: {e}");
    }
    match app.session.unsaved() {
        None => closing(app),
        Some((n, e)) => {
            app.quit_prompt = Some(QuitPrompt::Unsaved(crate::i18n::tr_format!(
                "{n} change{} couldn't be written to disk: {e}\nIf you quit now, {} lost.",
                if n == 1 { "" } else { "s" },
                if n == 1 { "it is" } else { "they are" },
                n = n,
                e = e
            )));
            false
        }
    }
}

/// Plug-in work rows the quit prompt names apart: a job or queued-work item, a wait for a program a plug-in opened, a
/// background hook (watch folder, timer).
fn is_plugin_work(t: &lcc_engine::activity::TaskInfo) -> bool {
    matches!(t.kind, "pluginJob" | "pluginProgram" | "pluginBackground")
}

/// Plug-in whose queued work (`job.spawn`) row `t` is, if it is one.
fn queue_of(t: &lcc_engine::activity::TaskInfo) -> Option<&str> {
    t.templates.as_ref()?.names.iter().find(|(k, _)| *k == "queued").map(|(_, v)| v.as_str())
}

/// Quit-prompt names for plug-in rows: each label, but a plug-in's queued work once however many items; and whether a
/// queue has items waiting (more than the running one).
fn plugin_work_names(plugins: &[lcc_engine::activity::TaskInfo]) -> (Vec<String>, bool) {
    let mut names = Vec::new();
    let mut queues: Vec<&str> = Vec::new();
    let mut waiting = false;
    for t in plugins {
        match queue_of(t) {
            Some(q) if queues.contains(&q) => waiting = true,
            Some(q) => {
                queues.push(q);
                names.push(crate::i18n::tr_format!("queued work of {plugin}", plugin = q));
            }
            None => names.push(crate::panels::activity::label_text(t)),
        }
    }
    (names, waiting)
}

/// What leaving costs while a paid generative fill is on its way: said beside the question to quit or switch.
fn paid_work(running: &[lcc_engine::activity::TaskInfo]) -> Option<String> {
    running.iter().any(|t| matches!(t.kind, "genfill" | "genfillEdges")).then(|| {
        crate::i18n::tr(
            "A paid generative fill is still on its way: leaving now loses what has not arrived, and it may still be billed. Cancel this to wait for it.",
        )
        .to_string()
    })
}

/// What the quit prompt says about running tasks: the ones quitting stops, the plug-ins it tells to wind down, and the
/// ones it can't stop and may cut off; `None` when none is running.
pub(crate) fn tasks_question(activity: &lcc_engine::activity::Activity) -> Option<String> {
    let names = |tasks: &[lcc_engine::activity::TaskInfo]| tasks.iter().map(crate::panels::activity::label_text).collect::<Vec<_>>().join(", ");
    let (running, must) = (activity.running_cancellable(), activity.running_must_finish());
    let (plugins, running): (Vec<_>, Vec<_>) = running.into_iter().partition(is_plugin_work);
    let stops = match running.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!("1 task is still running: {names}. Quitting stops it.", names = names(&running))),
        n => Some(crate::i18n::tr_format!("{n} tasks are still running: {names}. Quitting stops them.", n = n, names = names(&running))),
    };
    let (work, queued) = plugin_work_names(&plugins);
    let told = match work.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!(
            "1 plug-in is still working: {names}. Quitting tells it the app is shutting down and gives it a few seconds to finish; what it hasn't saved by then is lost.",
            names = work.join(", ")
        )),
        n => Some(crate::i18n::tr_format!(
            "{n} plug-ins are still working: {names}. Quitting tells them the app is shutting down and gives them a few seconds to finish; what they haven't saved by then is lost.",
            n = n,
            names = work.join(", ")
        )),
    };
    // the items not started yet never run
    let lost = queued.then(|| crate::i18n::tr("Queued work that hasn't started yet is lost.").to_string());
    // the app never ends a program a plug-in opened (it may hold the user's work)
    let keeps = plugins
        .iter()
        .any(|t| t.kind == "pluginProgram")
        .then(|| crate::i18n::tr("A program a plug-in opened keeps running after the app quits.").to_string());
    let cut = match must.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!("1 task can't be stopped and may be cut off if you quit now: {names}.", names = names(&must))),
        n => Some(crate::i18n::tr_format!("{n} tasks can't be stopped and may be cut off if you quit now: {names}.", n = n, names = names(&must))),
    };
    let parts: Vec<String> = [stops, paid_work(&running), told, lost, keeps, cut].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Rows a catalog switch neither asks about nor waits for: the folder checks (a short poll, a watch setting up), which
/// belong to the catalog open and start again for the next one, and the sidecar writer, whose writes closing the
/// catalog flushes.
fn switch_ignores(t: &lcc_engine::activity::TaskInfo) -> bool {
    matches!(t.kind, "folderPoll" | "folderWatch" | "sidecars")
}

/// What Switch Anyway waits for: what Quit Anyway would, but the rows a switch ignores ([`switch_ignores`]).
pub(crate) fn switch_waits_for(activity: &lcc_engine::activity::Activity) -> Vec<lcc_engine::activity::TaskInfo> {
    activity.quit_waits_for().into_iter().filter(|t| !switch_ignores(t)).collect()
}

/// What the question before a catalog switch says about running tasks, as the quit prompt does ([`tasks_question`]):
/// the ones the switch stops, the plug-ins it tells, and the ones it can't stop and waits for; `None` when none is
/// running (the rows a switch ignores don't count).
pub(crate) fn switch_question(activity: &lcc_engine::activity::Activity) -> Option<String> {
    let names = |tasks: &[lcc_engine::activity::TaskInfo]| tasks.iter().map(crate::panels::activity::label_text).collect::<Vec<_>>().join(", ");
    let running: Vec<_> = activity.running_cancellable().into_iter().filter(|t| !switch_ignores(t)).collect();
    let must: Vec<_> = activity.running_must_finish().into_iter().filter(|t| !switch_ignores(t)).collect();
    let (plugins, running): (Vec<_>, Vec<_>) = running.into_iter().partition(is_plugin_work);
    let stops = match running.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!("1 task is still running: {names}. Closing this catalog stops it.", names = names(&running))),
        n => Some(crate::i18n::tr_format!("{n} tasks are still running: {names}. Closing this catalog stops them.", n = n, names = names(&running))),
    };
    let (work, queued) = plugin_work_names(&plugins);
    let told = match work.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!(
            "1 plug-in is still working: {names}. Closing this catalog tells it so and gives it a few seconds to finish; what it hasn't saved by then is lost.",
            names = work.join(", ")
        )),
        n => Some(crate::i18n::tr_format!(
            "{n} plug-ins are still working: {names}. Closing this catalog tells them so and gives them a few seconds to finish; what they haven't saved by then is lost.",
            n = n,
            names = work.join(", ")
        )),
    };
    let lost = queued.then(|| crate::i18n::tr("Queued work that hasn't started yet is lost.").to_string());
    let keeps = plugins
        .iter()
        .any(|t| t.kind == "pluginProgram")
        .then(|| crate::i18n::tr("A program a plug-in opened keeps running after the catalog closes.").to_string());
    let waits = match must.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!("1 task can't be stopped: {names}. The catalog closes once it has finished.", names = names(&must))),
        n => Some(crate::i18n::tr_format!(
            "{n} tasks can't be stopped: {names}. The catalog closes once they have finished.",
            n = n,
            names = names(&must)
        )),
    };
    // asked to stop already (by ✕, or a switch whose wait ended) and still running: the switch waits for them too
    let stopping: Vec<_> = activity.stopping().into_iter().filter(|t| !switch_ignores(t) && !must.iter().any(|m| m.id == t.id)).collect();
    let winding = match stopping.len() {
        0 => None,
        1 => Some(crate::i18n::tr_format!("1 task is still stopping: {names}. The catalog closes once it has stopped.", names = names(&stopping))),
        n => Some(crate::i18n::tr_format!(
            "{n} tasks are still stopping: {names}. The catalog closes once they have stopped.",
            n = n,
            names = names(&stopping)
        )),
    };
    let parts: Vec<String> = [stops, paid_work(&running), told, lost, keeps, waits, winding].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The switch Switch Anyway held runs now: the tasks have stopped (or none was running). A task that started since is
/// asked to stop too, so nothing slips into the catalog being left. Once it is over, made or not, work may start again
/// for the catalog open then. A failure (the catalog couldn't be opened: the one open before is reopened) is shown, in
/// the launch list when the switch came from it.
fn switch_now(app: &mut LccApp, ctx: &egui::Context, switch: crate::PendingSwitch) {
    app.session.activity.cancel_all_for(lcc_engine::activity::StopReason::Switch);
    app.switch_answered = true;
    // a panic in the held command must not leave later switches unasked or plug-in hooks held back
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.run(switch.command, switch.params.clone())))
        .unwrap_or_else(|_| Err("the catalog switch failed unexpectedly".into()));
    app.switch_answered = false;
    app.session.activity.switch_over();
    match r {
        // a catalog chosen in the launch list: the list's work is done
        Ok(v) if app.library_problem.is_some() && v.get("path").is_some() && v.get("opened").and_then(serde_json::Value::as_bool) != Some(false) => {
            crate::panels::library_problem::opened(app)
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("switch: {} failed: {e}", switch.command);
            if app.library_problem.is_some() && switch.command == "app.openLibrary" {
                let path = switch.params.get("path").and_then(serde_json::Value::as_str).map(str::to_string);
                crate::panels::library_problem::open_failed(app, path, e);
            } else {
                app.toast_error(ctx, e);
            }
        }
    }
}

/// What the host does about the system's quit request ([`system_quit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemQuit {
    /// Nothing yet: a quit question is up (or nothing was asked).
    Wait,
    /// Save as Cmd-Q does and end the app, then tell the system it may terminate.
    Terminate,
    /// Tell the system the app stays: the user cancelled, or a quit is already under way.
    Cancel,
}

/// The system asks the app to quit (`requested`: Dock ▸ Quit, logout, shutdown) or is still waiting for the answer
/// to an earlier request; call once a frame. A request runs the questions Cmd-Q runs ([`may_close`]); while one is
/// up the system waits, and once the app ends ([`SystemQuit::Terminate`]) or the user cancels
/// ([`SystemQuit::Cancel`]) the host answers it. A request that arrives while Quit Anyway is draining doesn't
/// restart the wait: it is refused at once. A request that has to ask brings the window forward first.
pub fn system_quit(app: &mut LccApp, ctx: &egui::Context, requested: bool) -> SystemQuit {
    if requested && !app.system_quit_owed {
        if app.task_drain.is_some() {
            return SystemQuit::Cancel;
        }
        app.system_quit_owed = true;
        if may_close(app) {
            app.system_quit_owed = false;
            return SystemQuit::Terminate;
        }
        // the question is asked in the window: a minimized or hidden one would leave the system waiting behind a
        // prompt nobody sees
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        return SystemQuit::Wait;
    }
    if !app.system_quit_owed {
        return SystemQuit::Wait;
    }
    // a question's answer ended the quit (Quit Anyway, Try Saving Again…)
    if app.ui.quit || app.quit_closing || app.app_closing {
        app.system_quit_owed = false;
        return SystemQuit::Terminate;
    }
    // no question left and no wait: the user cancelled
    if app.quit_prompt.is_none() && app.task_drain.is_none() && !app.quit_after_restore && !app.session.backup_running() {
        app.system_quit_owed = false;
        return SystemQuit::Cancel;
    }
    SystemQuit::Wait
}

/// The user called the quit off: a later quit is a new one. It doesn't log its tasks outlasting this one's wait, plug-in
/// background work restarts, and the backup and the metadata that waits are asked about again if there is reason to (an
/// answer given to this quit, such as Skip This Time or a backup already made, doesn't stand for the next).
pub(crate) fn quit_called_off(app: &mut LccApp) {
    app.quit_wait_timed_out = None;
    app.exit_backup = None;
    #[cfg(not(target_arch = "wasm32"))]
    app.catalog_ui.embedded.quit_called_off();
    app.session.activity.quit_called_off();
}

/// The window closes now: the log names the tasks still running, which end with the process (once, and
/// saying so when they outlasted the wait after Quit Anyway).
fn closing(app: &mut LccApp) -> bool {
    let when = match app.quit_wait_timed_out.take() {
        Some(t) => format!("when the {t:?} wait ended"),
        None => "as the window closed".to_string(),
    };
    log_still_running(&app.session.activity, &when);
    app.quit_closing = true;
    true
}

/// Names every task still running in the log (`when`: at what point), whether or not it can be cancelled.
pub(crate) fn log_still_running(activity: &lcc_engine::activity::Activity, when: &str) {
    for line in still_running(activity, when) {
        log::warn!("{line}");
    }
}

/// [`log_still_running`]'s lines.
pub(crate) fn still_running(activity: &lcc_engine::activity::Activity, when: &str) -> Vec<String> {
    activity.list().iter().map(|t| format!("quit: {} was still running {when}", t.label)).collect()
}

pub(crate) enum Choice {
    Retry,
    QuitAnyway,
    Cancel,
    Ok,
}

/// What the quit prompt asks when a backup is due.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn backup_question() -> String {
    crate::i18n::tr("A backup of the catalog is due. Back it up now, before {app} quits?").to_string()
}

/// A modal card: `text`, then `hint` when given, then the buttons (a spinner in their place when `busy`); which button was
/// clicked.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn card(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    text: &str,
    hint: Option<&str>,
    buttons: &[(&str, &str, Choice)],
    busy: bool,
) -> Option<usize> {
    window(ctx, id, title, text, hint, buttons, busy)
}

/// Where the backup schedule is set, as the menu bar shows it ("Disable backups in Edit ▸ Catalog Settings…"),
/// translated; `None` if the command has no menu path.
fn backup_hint() -> Option<String> {
    let (_, label, _, menu) = crate::menus::ui_commands().find(|c| c.0 == "dialog.catalogSettings")?;
    if menu.is_empty() {
        return None;
    }
    let path: Vec<&str> = menu.split('>').chain([*label]).map(crate::i18n::tr).collect();
    Some(crate::i18n::tr_format!("Disable backups in {path}", path = path.join(" ▸ ")))
}

/// One frame of the wait after Quit Anyway or Switch Anyway: the prompt stays up (it takes every click and key), swaps
/// its buttons for a spinner once the wait is noticeable, and quits (or opens the other catalog) when the tasks have
/// stopped. When the app's timer ends first, a quit goes on anyway and a switch is given up ([`switch_given_up`]).
fn drain_step(app: &mut LccApp, ctx: &egui::Context, drain: &crate::TaskDrain) {
    let what = if drain.is_switch() { "switch" } else { "quit" };
    // a plug-in past its window is given up on (its log says so), and no longer waited for
    for t in app.session.activity.abandon_lapsed() {
        log::warn!("{what}: stopped waiting for {} after the plug-in's window", t.label);
    }
    let left = if drain.is_switch() { switch_waits_for(&app.session.activity) } else { app.session.activity.quit_waits_for() };
    let elapsed = std::time::Duration::try_from_secs_f64((ctx.input(|i| i.time) - drain.started).max(0.0)).unwrap_or(std::time::Duration::ZERO);
    let timed_out = elapsed >= drain.timeout;
    if let crate::AfterDrain::Switch(switch) = &drain.then {
        if left.is_empty() {
            drain.finish();
            app.task_drain = None;
            switch_now(app, ctx, switch.clone());
        } else if timed_out {
            drain.finish();
            app.task_drain = None;
            switch_given_up(app, &left);
        } else {
            drain_card(ctx, "switch-draining", "Close this catalog while tasks are running?", &left, elapsed);
        }
        return;
    }
    if left.is_empty() || timed_out {
        drain.finish();
        // a task that started during the wait is asked to stop too: the app ends right after, and it would be cut off
        app.session.activity.cancel_all_for(lcc_engine::activity::StopReason::Shutdown);
        // (logged once, as the window closes)
        if timed_out {
            app.quit_wait_timed_out = Some(drain.timeout);
        }
        app.task_drain = None;
        // the drain ends here: the unsaved-changes question still comes first, and a later quit request goes through
        // as usual (the timer never restarts the wait)
        app.quit_prompt = None;
        // Quit Anyway answered the question about tasks: one that started during the wait doesn't raise it again
        app.quit_tasks_answered = true;
        let closes = may_close(app);
        app.quit_tasks_answered = false;
        if closes {
            app.ui.quit = true;
        }
        return;
    }
    drain_card(ctx, "quit-draining", "Quit while tasks are running?", &left, elapsed);
}

/// The card while the tasks stop: it names them, and shows a spinner once the wait has lasted
/// [`QUIT_SPINNER_AFTER`](lcc_engine::activity::QUIT_SPINNER_AFTER).
fn drain_card(ctx: &egui::Context, id: &str, title: &str, left: &[lcc_engine::activity::TaskInfo], elapsed: std::time::Duration) {
    // frames keep coming while it waits, so the window still answers the OS
    ctx.request_repaint_after(std::time::Duration::from_millis(50));
    // the card stays up from the first frame (so the dim layer doesn't flicker); the spinner joins it once the wait is noticeable
    let busy = elapsed >= lcc_engine::activity::QUIT_SPINNER_AFTER;
    let names = left.iter().map(crate::panels::activity::label_text).collect::<Vec<_>>().join(", ");
    let text = crate::i18n::tr_format!("Waiting for {names} to stop…", names = names);
    window(ctx, id, title, &text, None, &[], busy);
}

/// Switch Anyway's timer ran out with `left` still running: nothing is closed. The catalog open stays open and usable,
/// work may start again for it, the log names each task, and a notice says the catalog wasn't switched and why.
fn switch_given_up(app: &mut LccApp, left: &[lcc_engine::activity::TaskInfo]) {
    app.session.activity.switch_over();
    for t in left {
        log::warn!("switch: {} was still running when the wait ended; the catalog open stays open", t.label);
    }
    let names = left.iter().map(crate::panels::activity::label_text).collect::<Vec<_>>().join(", ");
    app.notices.push(crate::i18n::tr_format!(
        "Nothing was closed: {names} didn't stop in time, so this catalog stays open. Try again once it has finished.",
        names = names
    ));
}

/// The card's content width, and what its frame takes either side of that (`card_frame`'s side margins).
const CARD_WIDTH: f32 = 420.0;
const CARD_MARGINS: f32 = 36.0;

fn plain_window(ctx: &egui::Context, id: &str, title: &str, text: &str, hint: Option<&str>, buttons: &[(&str, &str, Choice)]) -> Option<usize> {
    window(ctx, id, title, text, hint, buttons, false)
}

/// A modal card: `text`, then `hint` (dimmer) when given, then the buttons; `busy` puts a spinner where they would be.
fn window(ctx: &egui::Context, id: &str, title: &str, text: &str, hint: Option<&str>, buttons: &[(&str, &str, Choice)], busy: bool) -> Option<usize> {
    let t = Tokens::get(ctx);
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::new((id, "dim"))).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        ui.allocate_rect(screen, egui::Sense::click_and_drag());
        ui.painter().rect_filled(screen, 0.0, egui::Color32::from_black_alpha(140));
    });
    let mut chosen = None;
    let frame = crate::dialog_frame::card_frame(ctx);
    let window_id = egui::Id::new(id);
    let shown = egui::Window::new(crate::i18n::tr(title))
        .title_bar(false)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .frame(frame)
        .held(crate::dialog_window::Kind::Question, window_id, CARD_WIDTH + CARD_MARGINS)
        // (the notices are a queue, told apart by their text; a question's text may count up while it is asked)
        .page((title, (id == "settings-notice").then_some(text)))
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            crate::dialog_frame::card_header(ui, crate::i18n::tr(title), None);
            let mut layout = crate::dialog_frame::ModalLayout::begin(ui, window_id);
            layout.body(ui, |ui| {
                // (a long path has no spaces: it breaks anywhere)
                let font = egui::TextStyle::Body.resolve(ui.style());
                let wrapped = |text: &str, color| {
                    let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat::simple(font.clone(), color));
                    job.wrap.break_anywhere = true;
                    egui::Label::new(job).wrap()
                };
                let r = ui.add(wrapped(text, t.text_label));
                crate::widgets::register(ui.ctx(), "dialog:body", r.rect);
                if let Some(hint) = hint {
                    ui.add(wrapped(hint, t.text_dim));
                }
            });
            layout.footer(ui, |ui| {
                ui.add_space(4.0);
                // (wrapping on a narrow window)
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    if busy {
                        crate::progress::spinner(ui, 16.0);
                    }
                    for (i, (bid, label, _)) in buttons.iter().enumerate() {
                        let mut key = crate::button::Button::new(label).widget(format!("button:{bid}"));
                        // the new look: keys of one height; a lone key is the default (blue)
                        if let Some(s) = crate::look::dense(ui) {
                            key = key.min_width(2.0 * s.grid.number_w).min_height(s.grid.footer_key);
                            if buttons.len() == 1 {
                                key = key.primary();
                            }
                        }
                        if key.show(ui).clicked() {
                            chosen = Some(i);
                        }
                    }
                });
            });
        });
    crate::dialog_frame::ModalLayout::finish(ctx, window_id, shown.as_ref().map(|w| w.response.rect));
    // the card is the top modal window: Esc isn't taken by a window behind it (which would close it unanswered)
    if let Some(w) = &shown {
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
    }
    chosen
}

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    // a backup being built: its card, with the bytes so far and a way to stop it, and nothing of the quit flow behind it
    #[cfg(not(target_arch = "wasm32"))]
    if crate::backup_ui::show(app, ctx) {
        return;
    }
    // a restore being made: the same card, with the bytes so far and a way to stop it until the first file moves
    #[cfg(not(target_arch = "wasm32"))]
    if crate::restore_ui::show(app, ctx) {
        return;
    }
    if let Some(drain) = app.task_drain.clone() {
        drain_step(app, ctx, &drain);
        return;
    }
    if let Some(QuitPrompt::Switch { text: asked, then }) = app.quit_prompt.clone() {
        // as the quit prompt: about the work still running when the user answers
        let stopping = !switch_waits_for(&app.session.activity).is_empty();
        let question = switch_question(&app.session.activity).or_else(|| stopping.then(|| asked.clone()));
        let label = if question.is_some() { "Switch Anyway" } else { "Continue" };
        let text = question.unwrap_or_else(|| crate::i18n::tr("The tasks have finished. Go on now?").to_string());
        app.quit_prompt = Some(QuitPrompt::Switch { text: text.clone(), then: then.clone() });
        if !app.session.activity.list().is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        let buttons = [("switchAnyway", label, Choice::QuitAnyway), ("switchCancel", "Cancel", Choice::Cancel)];
        let Some((_, _, choice)) =
            plain_window(ctx, "switch-tasks", "Close this catalog while tasks are running?", &text, None, &buttons).and_then(|i| buttons.get(i))
        else {
            return;
        };
        // Cancel: nothing was touched, the catalog, its tasks and the window stay as they were
        app.quit_prompt = None;
        if matches!(choice, Choice::QuitAnyway) {
            // the catalog window that asked (a restore's, New Catalog's) has done its part, as when nothing was running
            app.catalog_ui.dialog = None;
            // plug-ins learn their catalog is closing, not the user's ✕, and get their window to wind down
            app.session.activity.cancel_all_for(lcc_engine::activity::StopReason::Switch);
            if switch_waits_for(&app.session.activity).is_empty() {
                switch_now(app, ctx, then);
            } else {
                app.task_drain = Some(crate::TaskDrain::for_switch(ctx.input(|i| i.time), then));
                ctx.request_repaint();
            }
        }
        return;
    }
    if let Some(QuitPrompt::Tasks(asked)) = &app.quit_prompt {
        // the prompt is about the work still running when the user answers: a task that ends while it is open leaves
        // its text at once, and with none left Quit still quits. One stopped with ✕ meanwhile is still at work until it
        // ends, so the text stays as it was rather than say the tasks have finished.
        let stopping = !app.session.activity.stopping().is_empty();
        let question = tasks_question(&app.session.activity).or_else(|| stopping.then(|| asked.clone()));
        let quit = if question.is_some() { "Quit Anyway" } else { "Quit" };
        let text = question.unwrap_or_else(|| crate::i18n::tr("The tasks have finished. Quit now?").to_string());
        app.quit_prompt = Some(QuitPrompt::Tasks(text.clone()));
        // a task ending draws no frame of its own; with none left, nothing changes until the user answers
        if !app.session.activity.list().is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        let buttons = [("quitAnyway", quit, Choice::QuitAnyway), ("quitCancel", "Cancel", Choice::Cancel)];
        let Some((_, _, choice)) =
            plain_window(ctx, "quit-tasks", "Quit while tasks are running?", &text, None, &buttons).and_then(|i| buttons.get(i))
        else {
            return;
        };
        app.quit_prompt = None;
        if matches!(choice, Choice::Cancel | Choice::Ok) {
            quit_called_off(app);
        }
        if matches!(choice, Choice::QuitAnyway) {
            // plug-ins learn it is a quit, not the user's ✕, and get their window to wind down
            app.session.activity.cancel_all_for(lcc_engine::activity::StopReason::Shutdown);
            // the tasks get a short time to stop (or, those that can't, to finish) before the library closes under them
            if !app.session.activity.quit_waits_for().is_empty() {
                app.task_drain = Some(crate::TaskDrain::start(ctx.input(|i| i.time), ctx, &app.session.activity));
                ctx.request_repaint();
                return;
            }
            // unsaved changes still get their own question
            if may_close(app) {
                app.ui.quit = true;
            }
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(app.quit_prompt, Some(QuitPrompt::Metadata(_))) {
        crate::embedded_ui::quit_card(app, ctx);
        return;
    }
    if let Some(QuitPrompt::Backup(text)) = app.quit_prompt.clone() {
        let buttons = [
            ("quitBackUp", lcc_brand::msgid("Back Up and Quit"), Choice::Retry),
            ("quitSkipBackup", lcc_brand::msgid("Skip This Time"), Choice::QuitAnyway),
            ("quitCancel", "Cancel", Choice::Cancel),
        ];
        let Some((_, _, choice)) =
            plain_window(ctx, "quit-backup", "Back up the catalog?", &text, backup_hint().as_deref(), &buttons).and_then(|i| buttons.get(i))
        else {
            return;
        };
        app.quit_prompt = None;
        match choice {
            // built beside the app, here, with its card: the app quits when it is made (`backup_ui`)
            Choice::Retry => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    crate::backup_ui::start(app, ctx, crate::backup_ui::After::Quit);
                    return;
                }
            }
            Choice::QuitAnyway => app.exit_backup = Some(false),
            Choice::Cancel | Choice::Ok => {
                // this quit is over: a later one doesn't log its tasks outlasting this one's wait; plug-in background
                // work restarts
                quit_called_off(app);
                return;
            }
        }
        if may_close(app) {
            app.ui.quit = true;
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(QuitPrompt::BackupIncomplete(text)) = app.quit_prompt.clone() {
        let buttons = [("quitBackupAnyway", "Quit Anyway", Choice::QuitAnyway), ("quitCancel", "Cancel", Choice::Cancel)];
        let Some((_, _, choice)) = plain_window(ctx, "quit-backup-incomplete", "Backup", &text, None, &buttons).and_then(|i| buttons.get(i)) else {
            return;
        };
        app.quit_prompt = None;
        match choice {
            Choice::QuitAnyway => {
                if may_close(app) {
                    app.ui.quit = true;
                }
            }
            Choice::Retry | Choice::Cancel | Choice::Ok => quit_called_off(app),
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(QuitPrompt::BackupFailed(text)) = app.quit_prompt.clone() {
        let buttons = [
            ("quitBackupAgain", "Try Again", Choice::Retry),
            ("quitBackupAnyway", "Quit Anyway", Choice::QuitAnyway),
            ("quitCancel", "Cancel", Choice::Cancel),
        ];
        let Some((_, _, choice)) = plain_window(ctx, "quit-backup-failed", "The backup failed", &text, None, &buttons).and_then(|i| buttons.get(i))
        else {
            return;
        };
        app.quit_prompt = None;
        match choice {
            Choice::Retry => crate::backup_ui::start(app, ctx, crate::backup_ui::After::Quit),
            Choice::QuitAnyway => {
                // (asked about, and answered: no second backup in the exit hook)
                app.exit_backup = Some(false);
                if may_close(app) {
                    app.ui.quit = true;
                }
            }
            Choice::Cancel | Choice::Ok => {
                quit_called_off(app);
            }
        }
        return;
    }
    if let Some(QuitPrompt::Unsaved(text)) = app.quit_prompt.clone() {
        let buttons = [
            ("quitRetry", "Try Saving Again", Choice::Retry),
            ("quitAnyway", "Quit Anyway", Choice::QuitAnyway),
            ("quitCancel", "Cancel", Choice::Cancel),
        ];
        let Some((_, _, choice)) =
            plain_window(ctx, "quit-unsaved", "Quit with unsaved changes?", &text, None, &buttons).and_then(|i| buttons.get(i))
        else {
            return;
        };
        match choice {
            Choice::Retry => {
                app.quit_prompt = None;
                if may_close(app) {
                    app.ui.quit = true;
                }
            }
            Choice::QuitAnyway => {
                app.quit_prompt = None;
                app.quit_confirmed = true;
                app.ui.quit = true;
            }
            Choice::Cancel | Choice::Ok => {
                app.quit_prompt = None;
                quit_called_off(app);
            }
        }
        return;
    }
    if let Some(text) = app.notices.first().cloned() {
        let buttons = [("noticeOk", "OK", Choice::Ok)];
        // an upgrade is news, not a problem: don't title it like one
        let title = if app.model_notices.contains(&text) {
            "AI model problem"
        } else if app.spot_notices.contains(&text) {
            "Healing spot left out"
        } else if text.starts_with(lcc_engine::library::UPGRADE_NOTICE_START) {
            lcc_brand::msgid("Catalog upgraded")
        } else {
            "Settings file problem"
        };
        let shown = crate::command_error::in_language(&text);
        if plain_window(ctx, "settings-notice", title, &shown, None, &buttons).is_some() {
            app.notices.remove(0);
            app.model_notices.retain(|t| *t != text);
            app.spot_notices.retain(|t| *t != text);
            // (what was held back behind this window is asked for in the next frame)
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{font_notice, gpu_notice};

    /// Spots left out while their window waits open no second one; another spot is told about after it, and a spot
    /// told about isn't announced again.
    #[test]
    fn spots_left_out_open_one_window_at_a_time() {
        use lcc_engine::pipeline::spot_memory;
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        spot_memory::hold_notices_for_test();
        let waiting = |app: &crate::LccApp| (app.spot_notices.len(), app.notices.iter().filter(|n| app.spot_notices.contains(n)).count());
        for (photo, spot) in [(1, 10), (2, 10), (3, 11)] {
            spot_memory::left_out_elsewhere(photo, &[spot]);
            super::logic(&mut app);
        }
        assert_eq!(waiting(&app), (1, 1));
        // (as dismissing it does)
        let dismiss = |app: &mut crate::LccApp| {
            app.notices.clear();
            app.spot_notices.clear();
        };
        dismiss(&mut app);
        super::logic(&mut app);
        assert_eq!(waiting(&app), (1, 1), "the spot left out while the first window was up");
        let name = app.session.catalog.photo(lcc_catalog::PhotoId(3)).map(|p| p.file_name.clone()).unwrap_or_default();
        assert!(!name.is_empty() && app.spot_notices.iter().all(|n| n.contains(&name)), "{:?}", app.spot_notices);
        dismiss(&mut app);
        super::logic(&mut app);
        assert_eq!(waiting(&app), (0, 0), "told once");
        spot_memory::left_out_elsewhere(4, &[10]);
        super::logic(&mut app);
        assert_eq!(waiting(&app), (0, 0), "the same spot on another photo");
        spot_memory::left_out_elsewhere(4, &[12]);
        super::logic(&mut app);
        assert_eq!(waiting(&app), (1, 1), "another spot");
    }

    /// A font the package lists but couldn't read is named, with what to do; nothing to say when all loaded.
    #[test]
    fn the_font_notice_names_the_fonts_and_says_to_reinstall() {
        use lcc_engine::fonts::FontProblem;
        assert_eq!(font_notice(&[]), None, "every font loaded");
        let problems = [
            FontProblem { what: "Noto Sans Arabic Regular".into(), detail: "missing".into() },
            FontProblem { what: "NanumGothic Regular".into(), detail: "damaged".into() },
        ];
        let text = font_notice(&problems).expect("say which fonts");
        assert!(text.contains("Noto Sans Arabic Regular") && text.contains("NanumGothic Regular"), "{text}");
        assert!(text.contains("Reinstall") && text.contains(lcc_brand::DISPLAY_NAME), "{text}");
    }

    #[test]
    fn the_gpu_notice_is_only_for_a_missing_adapter() {
        use lcc_engine::gpu::Unavailable;
        let none = Unavailable::NoAdapter("no GPU adapter among Backends(VULKAN | GL) (No suitable graphics adapter found)".into());
        let text = gpu_notice(Some(&none), true).expect("no adapter: say so");
        assert!(text.starts_with("No graphics processor found") && text.contains("System Info"), "{text}");
        assert_eq!(text.contains("nix develop"), cfg!(target_os = "linux"), "{text}");
        assert_eq!(gpu_notice(Some(&none), false), None, "the preference is off");
        // the kind decides, not the words: the same text under any other kind says nothing, and a reworded
        // no-adapter reason still says it
        assert!(gpu_notice(Some(&Unavailable::NoAdapter("the graphics stack is missing".into())), true).is_some(), "a reworded reason");
        for reason in [
            Unavailable::SwitchedOffByEnvironment(format!("disabled by {}=0", lcc_brand::env_var("GPU"))),
            Unavailable::SwitchedOffByEnvironment(format!("disabled by {}=off", lcc_brand::env_var("GPU_BACKEND"))),
            Unavailable::SwitchedOffByPreference,
            Unavailable::Closing,
            Unavailable::CouldNotStart("software adapter (llvmpipe (LLVM 19.1.7, 256 bits)) skipped: the CPU pipeline is faster".into()),
            Unavailable::CouldNotStart("no GPU adapter among Backends(VULKAN) (the text, under another kind)".into()),
            Unavailable::Stopped("device lost".into()),
            Unavailable::Paused("device lost".into()),
            Unavailable::NoBrowserPath,
        ] {
            assert_eq!(gpu_notice(Some(&reason), true), None, "{reason}");
        }
        assert_eq!(gpu_notice(None, true), None, "the GPU is in use");
    }
}
