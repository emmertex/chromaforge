//! What a catalog import asks the person, and what it tells when it has ended: the dialogs of
//! [`ImportQuestion`], of an import that stopped, and the words of the results.
//!
//! A question holds the command that was run and what it said: an answer runs it again with the answer added, so the engine
//! asks and decides, and the dialog only shows.

use crate::widgets::FollowFocus as _;
use lcc_catalog::imports::{FailKind, ImportKind};
use lcc_engine::import_question::{ImportQuestion, StartOverCounts, UnfinishedImport, UnfinishedState};
use lcc_engine::lightroom_import::{FORGET, IMPORT, START_OVER};
use serde_json::{Value, json};

use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::json_ext::JsonExt as _;
use crate::lightroom_import::MAX_LINES;
use crate::state::Dialog;
use crate::theme::Tokens;

pub(crate) fn dialog(app: &LccApp, question: ImportQuestion, counting: bool, command: &str, params: Value) -> Dialog {
    let review = crate::lightroom_review::Review::of(&question, app.session.library_generation());
    Dialog::LightroomQuestion { question: Box::new(question), counting, command: command.to_string(), params, review }
}

pub(crate) fn is_up(dialog: Option<&Dialog>) -> bool {
    matches!(dialog, Some(Dialog::LightroomQuestion { .. }))
}

/// Take the question off the screen: it was answered, or nobody waits for it any more.
pub(crate) fn close(app: &mut LccApp) {
    if is_up(app.ui.dialog.as_ref()) {
        app.ui.dialog = None;
    }
}

pub(crate) fn title(question: &ImportQuestion) -> &'static str {
    match question {
        ImportQuestion::Unfinished { .. } => "Unfinished Import",
        ImportQuestion::SourceChanged { .. } => "Catalog Changed Since the Import Began",
        ImportQuestion::Discard { .. } => "Take Back the Import?",
        ImportQuestion::Import { .. } => "Import Lightroom Catalog",
        ImportQuestion::Labels { .. } => "Review Before Import",
        ImportQuestion::NotLive { .. } => "Is This Catalog Open Elsewhere?",
    }
}

pub(crate) fn ok_label(question: &ImportQuestion, command: &str) -> &'static str {
    match question {
        ImportQuestion::Discard { .. } if command == IMPORT => "Take Back and Import Again",
        ImportQuestion::Discard { .. } => "Take Back",
        ImportQuestion::Import { .. } | ImportQuestion::Labels { .. } => "Import",
        _ => "Continue",
    }
}

pub(crate) fn cancel_label(question: &ImportQuestion) -> &'static str {
    match question {
        ImportQuestion::Unfinished { .. } => "Not Now",
        ImportQuestion::Labels { .. } => "Cancel Import",
        _ => "Cancel",
    }
}

/// The answer can be yes now.
pub(crate) fn can_confirm(question: &ImportQuestion, counting: bool) -> bool {
    match question {
        ImportQuestion::Unfinished { source, imports } => goes_on(source, imports).is_some(),
        _ => !counting,
    }
}

/// The import that Continue goes on with: the one of the catalog that was asked for, else the oldest that can.
fn goes_on<'a>(source: &str, imports: &'a [UnfinishedImport]) -> Option<&'a UnfinishedImport> {
    let mut can = imports.iter().filter(|i| i.can_go_on());
    can.clone().find(|i| i.is_of(source)).or_else(|| can.next())
}

/// `params` with one more of them.
fn with(params: &Value, key: &str, value: Value) -> Value {
    let mut params = params.as_object().cloned().unwrap_or_default();
    params.insert(key.to_string(), value);
    Value::Object(params)
}

/// What an unfinished import can be answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Continue,
    /// Take it back, and import the catalog again when that is what was asked for.
    TakeBack,
    Keep,
}

/// The command for an answer. `params`: what the import that met the unfinished one said.
fn command_for(answer: Answer, import: &UnfinishedImport, source: &str, params: &Value) -> (&'static str, Value) {
    let id = json!({"import": import.import});
    let of_it = if import.is_of(source) { params.clone() } else { json!({"path": import.source}) };
    match (answer, import.kind) {
        (Answer::Keep, _) => (FORGET, id),
        // (one that is continued goes on as it began: the engine refuses another `updateExisting`)
        (Answer::Continue, ImportKind::Import) => {
            // (nor are its label names asked about again: it has the answers)
            let of_it = lcc_engine::lightroom_import::without_label_answers(&of_it);
            let mut params = with(&of_it, "onInterrupted", json!("continue"));
            if let Some(p) = params.as_object_mut() {
                p.remove("updateExisting");
            }
            (IMPORT, params)
        }
        (Answer::TakeBack, _) if import.is_of(source) => (IMPORT, with(&of_it, "onInterrupted", json!("startOver"))),
        (Answer::TakeBack, _) | (Answer::Continue, ImportKind::StartOver) => (START_OVER, id),
    }
}

/// Answer the question of unfinished imports for one of them.
fn answer(app: &mut LccApp, dialog: &Dialog, import: &UnfinishedImport, answer: Answer) -> Result<Value, String> {
    let Dialog::LightroomQuestion { question, command, params, .. } = dialog else { return Ok(Value::Null) };
    let ImportQuestion::Unfinished { source, .. } = &**question else { return Ok(Value::Null) };
    let (run, with) = command_for(answer, import, source, params);
    let reply = app.run(run, with)?;
    // (a question of its own, such as a library that may be open elsewhere, is up now)
    if answer != Answer::Keep || reply.get("asked").is_some() {
        return Ok(reply);
    }
    let left = unfinished(app);
    if left.is_empty() && !command.is_empty() {
        // what was asked for has nothing in its way any more
        return app.run(command, params.clone());
    }
    app.ui.dialog = (!left.is_empty()).then(|| {
        let question = ImportQuestion::Unfinished { source: source.clone(), imports: left };
        self::dialog(app, question, false, command, params.clone())
    });
    Ok(reply)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn unfinished(app: &LccApp) -> Vec<UnfinishedImport> {
    lcc_engine::lightroom_import::unfinished(&app.session)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn unfinished(_app: &LccApp) -> Vec<UnfinishedImport> {
    Vec::new()
}

/// A library that opens with an import that is not finished says so once: its photos may be incomplete, and the originals are
/// not read before it is over.
pub(crate) fn offer_unfinished(app: &mut LccApp) {
    let library = app.session.library_generation();
    // (a reopen after an error is told of first, and closes what is open)
    let first = app.lightroom.is_some() || app.session.tear_waits() || crate::keyboard::answer_waiting(app);
    if app.unfinished_offered == Some(library) || !app.catalog_ready() || first {
        return;
    }
    app.unfinished_offered = Some(library);
    let imports = unfinished(app);
    if !imports.is_empty() {
        app.ui.dialog = Some(dialog(app, ImportQuestion::Unfinished { source: String::new(), imports }, false, "", Value::Null));
    }
}

/// The dialog's confirm button.
pub(crate) fn confirm(app: &mut LccApp, dialog: &Dialog) -> Result<Value, String> {
    if let Some(answered) = crate::lightroom_review::confirm(app, dialog) {
        return answered;
    }
    let Dialog::LightroomQuestion { question, counting, command, params, .. } = dialog else { return Ok(Value::Null) };
    if !can_confirm(question, *counting) {
        return Err("what the import did is still being counted, or there is nothing to continue".into());
    }
    if let ImportQuestion::Unfinished { source, imports } = &**question {
        let Some(import) = goes_on(source, imports) else { return Ok(Value::Null) };
        return answer(app, dialog, import, Answer::Continue);
    }
    match question.yes() {
        Some(yes) => app.run(command, with(params, yes, json!(true))),
        None => Ok(Value::Null),
    }
}

// ---- the bodies

fn note(ui: &mut egui::Ui, text: &str) {
    let dim = Tokens::get(ui.ctx()).text_dim;
    ui.add(egui::Label::new(egui::RichText::new(text).color(dim)).wrap());
}

fn line(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(text).wrap());
}

/// A path: it can be copied, and breaks where it must.
fn path(ui: &mut egui::Ui, text: &str) {
    let dim = Tokens::get(ui.ctx()).text_dim;
    ui.add(egui::Label::new(egui::RichText::new(text).color(dim)).wrap_mode(egui::TextWrapMode::Wrap).selectable(true));
}

/// The catalog's file name. (A damaged record of an import can have lost it.)
fn file_name(source: &str) -> String {
    if source.is_empty() {
        return tr("A catalog whose name can't be read").to_string();
    }
    source.rsplit(['/', '\\']).next().unwrap_or(source).to_string()
}

fn state_text(import: &UnfinishedImport) -> &'static str {
    match (import.kind, import.state) {
        (_, UnfinishedState::Damaged) => tr("Its record is damaged: it can only be kept as it is."),
        (ImportKind::StartOver, _) => tr("It was being taken back, and that is not finished."),
        (_, UnfinishedState::Interrupted) => tr("It was interrupted."),
        (_, UnfinishedState::Cancelled) => tr("It was cancelled."),
        (_, UnfinishedState::Failed) => match import.failure {
            Some(FailKind::DiskFull) => tr("It stopped because the drive was full."),
            Some(FailKind::LogWriteFailed) => tr("It stopped because this catalog could not be saved."),
            Some(FailKind::RecordRejected) => tr("It stopped at a record that could not be imported."),
            _ => tr("It was stopped by an error."),
        },
    }
}

/// The dialog's content, where a button of it answers at once.
pub(crate) fn body(app: &mut LccApp, ui: &mut egui::Ui, dialog: &mut Dialog) -> Option<Result<Value, String>> {
    if let Dialog::LightroomQuestion { question, review: Some(review), .. } = dialog {
        crate::lightroom_review::body(app, ui, question, review);
        return None;
    }
    let dialog = &*dialog;
    let Dialog::LightroomQuestion { question, counting, command, .. } = dialog else { return None };
    match &**question {
        ImportQuestion::Unfinished { source, imports } => return unfinished_body(app, ui, dialog, source, imports),
        ImportQuestion::SourceChanged { source, .. } => {
            line(ui, &tr_format!("“{catalog}” has changed since its import began.", catalog = file_name(source)));
            path(ui, source);
            note(
                ui,
                tr(
                    "Continuing does not pick up changes made there to photos that are imported already, and may miss photos added since. Importing the catalog again afterwards brings both.",
                ),
            );
        }
        ImportQuestion::Discard { source, counts, .. } => {
            line(ui, &tr_format!("Everything the import of “{catalog}” did in this catalog is undone.", catalog = file_name(source)));
            if *counting {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    note(ui, tr("Counting what would be taken back…"));
                });
            } else {
                for text in discard_lines(counts) {
                    line(ui, &text);
                }
            }
            note(ui, tr("No file of a photo is deleted."));
            if command == IMPORT {
                note(ui, tr("The catalog is then imported again from the beginning."));
            }
        }
        ImportQuestion::Import { source, update_existing, source_photos, library_photos, space } => {
            line(ui, &tr_format!("“{catalog}” has {photos} photos.", catalog = file_name(source), photos = source_photos));
            if *update_existing && *library_photos > 0 {
                line(
                    ui,
                    &tr_format!(
                        "The settings and metadata of photos that are already in this catalog ({photos} photos) are replaced by those of the Lightroom catalog.",
                        photos = library_photos
                    ),
                );
            }
            let needed = crate::i18n::file_size(space.needed_bytes);
            match space.free_bytes {
                Some(free) if space.short => {
                    line(
                        ui,
                        &tr_format!(
                            "The import may need about {needed}, and the drive of this catalog has {free} free.",
                            needed = needed,
                            free = crate::i18n::file_size(free)
                        ),
                    );
                    note(ui, tr("If the drive fills up, the import stops and nothing is lost: free some space and continue."));
                }
                _ => note(ui, &tr_format!("This catalog may grow by about {needed}.", needed = needed)),
            }
        }
        // (its window is made above)
        ImportQuestion::Labels { .. } => {}
        ImportQuestion::NotLive { library } => {
            line(ui, tr("The drive of this catalog can't lock it, so {app} can't tell whether it is open in another window or on another computer."));
            path(ui, library);
            note(ui, tr("Make sure that nothing else has it open before you continue."));
        }
    }
    None
}

fn unfinished_body(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    dialog: &Dialog,
    source: &str,
    imports: &[UnfinishedImport],
) -> Option<Result<Value, String>> {
    line(
        ui,
        tr("An import into this catalog is not finished. Until it is, no other can begin, and the originals of the imported photos are not read."),
    );
    let mut chosen = None;
    egui::ScrollArea::vertical().id_salt("lightroom_unfinished").max_height(280.0).show_following(ui, |ui| {
        for (n, import) in imports.iter().enumerate() {
            ui.add_space(6.0);
            ui.add(egui::Label::new(egui::RichText::new(file_name(&import.source)).strong()).wrap());
            if !import.source.is_empty() {
                path(ui, &import.source);
            }
            line(ui, state_text(import));
            ui.horizontal_wrapped(|ui| {
                let mut button = |ui: &mut egui::Ui, id: &str, label: &str, hint: &str, what: Answer| {
                    let r = crate::widgets::text_button(ui, &format!("{id}-{n}"), label, false).on_hover_text(hint);
                    if r.clicked() {
                        chosen = Some((import, what));
                    }
                };
                // (with one import, Continue is the dialog's own button)
                if imports.len() > 1 && import.can_go_on() {
                    button(ui, "lightroomContinue", "Continue", tr("Goes on where it stopped."), Answer::Continue);
                }
                if import.can_be_taken_back() {
                    if import.is_of(source) {
                        button(
                            ui,
                            "lightroomStartOver",
                            "Start Over…",
                            tr("Takes back what it did, then imports the catalog again."),
                            Answer::TakeBack,
                        );
                    } else {
                        button(ui, "lightroomTakeBack", "Take Back…", tr("Removes what it brought into this catalog."), Answer::TakeBack);
                    }
                }
                if import.can_be_forgotten() {
                    let hint = tr("Keeps the photos it brought in. It can't be continued or taken back afterwards.");
                    button(ui, "lightroomKeep", "Keep as It Is", hint, Answer::Keep);
                }
            });
        }
    });
    let (import, what) = chosen?;
    Some(answer(app, dialog, import, what))
}

/// What taking an import back does, one line for each thing that happens.
fn discard_lines(c: &StartOverCounts) -> Vec<String> {
    let mut lines = vec![tr_format!("Photos removed from this catalog: {count}.", count = c.photos_to_remove)];
    let mut say = |n: u64, text: String| {
        if n > 0 {
            lines.push(text);
        }
    };
    let n = c.photos_to_remove_changed_since;
    say(n, tr_format!("Of those, changed since the import, and those changes are lost: {count}.", count = n));
    let n = c.photos_to_remove_linked;
    say(n, tr_format!("Of those, linked to a publish service or server; the links are lost, and nothing is removed there: {count}.", count = n));
    let n = c.photos_to_restore;
    say(n, tr_format!("Photos that go back to what they were before the import: {count}.", count = n));
    let n = c.photos_kept_changed_since;
    say(n, tr_format!("Updated photos that have changed since, which stay as they are now: {count}.", count = n));
    let n = c.albums_to_remove;
    say(n, tr_format!("Collections and collection sets removed: {count}.", count = n));
    let n = c.albums_to_remove_with_other_photos;
    say(n, tr_format!("Of those, collections that also hold other photos (the photos stay): {count}.", count = n));
    say(
        c.albums_to_remove,
        tr("Removed collections take later changes to their names and rules with them; those changes are not counted.").to_string(),
    );
    let n = c.albums_kept;
    say(n, tr_format!("Collections and collection sets kept, because something inside them stays: {count}.", count = n));
    let n = c.stacks_to_remove;
    say(n, tr_format!("Stacks removed: {count}.", count = n));
    let n = c.other_albums_holding_removed;
    say(n, tr_format!("Your own collections that lose photos: {count}.", count = n));
    let n = c.other_stacks_holding_removed;
    say(n, tr_format!("Your own stacks that lose photos: {count}.", count = n));
    let n = c.other_copies_of_removed;
    say(n, tr_format!("Your own virtual copies of photos that are removed: {count}.", count = n));
    lines
}

// ---- the results

fn count(value: &Value, key: &str) -> u64 {
    value.field(key).as_u64().unwrap_or(0)
}

pub(crate) fn complete_message(report: &Value) -> String {
    let (added, updated) = (count(report, "added"), count(report, "updated"));
    if updated > 0 {
        tr_format!("Lightroom import complete: {added} photos added, {updated} updated", added = added, updated = updated)
    } else {
        tr_format!("Lightroom import complete: {imported} photos added", imported = added)
    }
}

pub(crate) fn taken_back_message(report: &Value) -> String {
    let end = report.field("result");
    let (removed, restored, kept) = (count(end, "removed"), count(end, "restored"), count(end, "keptChangedSince"));
    let mut text =
        tr_format!("Import taken back: {removed} photos removed, {restored} put back as they were", removed = removed, restored = restored);
    if kept > 0 {
        text.push_str("; ");
        text.push_str(&tr_format!("{kept} changed since then and left as they are", kept = kept));
    }
    text
}

pub(crate) fn cancelled_message(taking_back: bool) -> &'static str {
    if taking_back {
        tr("Taking the import back was cancelled. What it did so far stays done; import the catalog again to go on.")
    } else {
        tr("Import cancelled. What it brought in so far stays; import the catalog again to continue it or take it back.")
    }
}

/// The lines about photos of the catalog, whatever the end was.
fn details(report: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let mut say = |n: u64, text: String| {
        if n > 0 {
            lines.push(text);
        }
    };
    let n = count(report, "unchanged");
    say(n, tr_format!("Already in this catalog, and left as they are: {count} photos.", count = n));
    let n = count(report, "albums");
    say(n, tr_format!("Collections added: {count}.", count = n));
    let n = count(report, "albumFolders");
    say(n, tr_format!("Collection sets added: {count}.", count = n));
    let n = count(report, "smartAlbums");
    say(n, tr_format!("Smart collections added: {count}.", count = n));
    let n = count(report, "stacks");
    say(n, tr_format!("Stacks added: {count}.", count = n));
    let names = report.field("labelNames").as_array().map_or(&[][..], Vec::as_slice);
    let names: Vec<&str> = names.iter().filter_map(|n| n.field("name").as_str()).collect();
    say(names.len() as u64, tr_format!("Color label names taken on from the Lightroom catalog: {names}.", names = names.join(", ")));
    let set = report.field("labelSet").as_str();
    say(u64::from(set.is_some()), tr_format!("Color label set saved: “{name}”.", name = set.unwrap_or_default()));
    let n = count(report, "missingCount");
    say(n, tr_format!("{missing} originals are missing. Their catalog records are available; use Find Missing Photos to relink them.", missing = n));
    let n = count(report, "skipped");
    say(n, tr_format!("Photos left out or not updated: {count}.", count = n));
    let listed = |key: &str| report.field(key).as_array().map_or(0, |a| a.len() as u64);
    let n = listed("settingsWarnings").saturating_add(count(report, "settingsWarningsMore"));
    say(n, tr_format!("Photos whose saved settings could not all be read: {count}.", count = n));
    let warnings = report.field("warnings").as_array().map_or(&[][..], Vec::as_slice);
    if count(report, "exceptions") > 0
        && let Some(file) = report.field("exceptionsFile").as_str()
    {
        lines.push(tr_format!("What was left out or changed is listed in {file}", file = file));
    }
    lines.extend(warnings.iter().take(MAX_LINES).filter_map(Value::as_str).map(str::to_string));
    let more = (warnings.len().saturating_sub(MAX_LINES) as u64).saturating_add(count(report, "warningsMore"));
    if more > 0 {
        lines.push(tr_format!("{count} more warnings.", count = more));
    }
    lines
}

/// The result of an import that is complete.
pub(crate) fn result_dialog(report: &Value, summary: &str) -> Dialog {
    Dialog::LightroomResult {
        summary: summary.to_string(),
        library: report.field("library").as_str().map(str::to_string),
        details: details(report),
        first: report.field("firstPhoto").as_u64(),
        capture_one: false,
    }
}

/// Whether a stopped import's report says the library has a record of it (`ImportReport::recorded`): with one, it can be
/// continued, taken back or forgotten.
pub(crate) fn has_record(report: &Value) -> bool {
    report.field("recorded").as_bool().unwrap_or(false)
}

/// An import, or the taking back of one, that began and stopped. `command` and `params`: what was run.
pub(crate) fn stopped_dialog(report: &Value, taking_back: bool, command: &str, params: Value) -> Dialog {
    let failure = serde_json::from_value::<FailKind>(report.field("failure").clone()).ok();
    let rejected = report.get("rejected").filter(|r| r.is_object());
    // (nothing is left to go on with: all of it is done, and only the save is missing)
    let unsaved = report.field("unsaved").as_bool().unwrap_or(false);
    // (nothing to continue either when the import stopped before the library had a record of it)
    let nothing_in = !taking_back && !unsaved && !has_record(report);
    let summary = match (taking_back, failure) {
        (true, _) if unsaved => {
            tr("The import is taken back, but this catalog is not saved yet. It is saved as soon as its drive can be written.").to_string()
        }
        (false, _) if unsaved => {
            tr("The import is complete, but this catalog is not saved yet. It is saved as soon as its drive can be written.").to_string()
        }
        (_, Some(FailKind::DiskFull)) if nothing_in => tr("The drive of this catalog is full. Free some space, then import again.").to_string(),
        (_, Some(FailKind::LogWriteFailed)) if nothing_in => tr("This catalog could not be saved. Check its drive, then import again.").to_string(),
        (_, Some(FailKind::DiskFull)) => tr("The drive of this catalog is full. Free some space, then continue.").to_string(),
        (_, Some(FailKind::LogWriteFailed)) => tr("This catalog could not be saved. Check its drive, then continue.").to_string(),
        (false, Some(FailKind::RecordRejected)) => match rejected {
            Some(r) => tr_format!(
                "The import stopped at “{name}”, which could not be imported: {reason}",
                name = r.field("name").as_str().unwrap_or_default(),
                reason = r.field("reason").as_str().unwrap_or_default()
            ),
            None => tr("It stopped at a record that could not be imported.").to_string(),
        },
        (true, _) => tr("Taking the import back was stopped by an internal error. The log has the details.").to_string(),
        (false, _) => tr("The import was stopped by an internal error. The log has the details.").to_string(),
    };
    let recorded = !unsaved && (taking_back || has_record(report));
    let mut lines: Vec<String> = match (recorded, taking_back) {
        _ if unsaved => None,
        (_, true) => Some(tr("What it did so far stays done.")),
        (true, _) => Some(tr("What it brought in so far stays.")),
        (false, _) => Some(tr("Nothing was imported.")),
    }
    .map(str::to_string)
    .into_iter()
    .collect();
    if !taking_back {
        lines.extend(details(report));
    }
    // (an import that was to begin after the taking back is run again whole: it goes on with the taking back first)
    let params = if taking_back {
        params
    } else {
        // (what the other answers were about has been done)
        let mut on = json!({"path": params.field("path"), "onInterrupted": "continue"});
        for key in ["onRejected", "confirmNotLive"] {
            if let Some(said) = params.get(key) {
                on = with(&on, key, said.clone());
            }
        }
        on
    };
    Dialog::LightroomStopped {
        summary,
        details: lines,
        // (one that is taken back so that another can begin: that one still can)
        goes_on: (recorded || (unsaved && taking_back && command == IMPORT)).then(|| (command.to_string(), params)),
        rejected: rejected.map(|r| json!({"phase": r.field("phase"), "sourceId": r.field("sourceId")})),
    }
}

pub(crate) fn stopped_body(ui: &mut egui::Ui, summary: &str, details: &[String]) {
    ui.add(egui::Label::new(summary).wrap().selectable(true));
    ui.add_space(8.0);
    egui::ScrollArea::vertical().id_salt("lightroom_stopped_details").max_height(320.0).show_following(ui, |ui| {
        for detail in details {
            ui.add(egui::Label::new(detail).wrap().selectable(true));
        }
    });
}

/// Go on with an import that stopped. `leave_out_all`: also leave out every further record that cannot be imported.
pub(crate) fn go_on(app: &mut LccApp, dialog: &Dialog, leave_out_all: bool) -> Result<Value, String> {
    let Dialog::LightroomStopped { goes_on: Some((command, params)), rejected, .. } = dialog else { return Ok(Value::Null) };
    let params = match rejected {
        Some(_) if leave_out_all => with(params, "onRejected", json!("skip")),
        Some(record) => with(params, "skipRecord", record.clone()),
        None => params.clone(),
    };
    app.run(command, params)
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use lcc_engine::lightroom_import::report::{ImportReport, Status, ThisRun, Totals};

    use super::*;

    fn report() -> ImportReport {
        ImportReport {
            import: lcc_catalog::imports::ImportId(1),
            source: "/lr/a.lrcat".into(),
            status: Status::Complete,
            failure: None,
            rejected: None,
            recorded: true,
            unsaved: false,
            totals: Totals {
                added: 101,
                updated: 102,
                skipped: 103,
                albums: 104,
                album_folders: 105,
                smart_albums: 106,
                stacks: 107,
                first_photo: Some(1),
            },
            unchanged: Some(108),
            missing_count: 109,
            originals_to_read: 0,
            label_names: Vec::new(),
            label_set: Some("Trip".into()),
            settings_warnings: Vec::new(),
            settings_warnings_more: 110,
            warnings: vec!["a warning about the catalog".into()],
            warnings_more: 111,
            exceptions_file: Some("Interop/x.jsonl".into()),
            exceptions: 112,
            this_run: ThisRun::default(),
        }
    }

    /// The window reads the report by its field names: each figure of the engine's report must come out in a line.
    #[test]
    fn every_figure_of_a_report_is_told() {
        let value = serde_json::to_value(report()).unwrap();
        let text = details(&value).join("\n");
        for figure in ["“Trip”", "103", "104", "105", "106", "107", "108", "109", "110", "111", "Interop/x.jsonl", "a warning about the catalog"]
        {
            assert!(text.contains(figure), "{figure}: {text}");
        }
        let message = complete_message(&value);
        assert!(message.contains("101") && message.contains("102"), "{message}");
    }

    #[test]
    fn a_take_back_tells_its_figures() {
        let end = lcc_engine::lightroom_import::report::StartOverReport {
            import: lcc_catalog::imports::ImportId(1),
            source: "a".into(),
            status: Status::Complete,
            failure: None,
            this_run: Default::default(),
            result: Some(lcc_engine::import_run::OverFinal { removed: 201, restored: 202, kept_changed_since: 203, ..Default::default() }),
            unsaved: false,
        };
        let message = taken_back_message(&serde_json::to_value(end).unwrap());
        for figure in ["201", "202", "203"] {
            assert!(message.contains(figure), "{message}");
        }
    }

    #[test]
    fn the_question_of_a_take_back_says_which_collections_stay() {
        let lines = |kept| discard_lines(&StartOverCounts { albums_kept: kept, ..Default::default() }).join("\n");
        assert!(lines(7).contains("kept, because something inside them stays: 7"));
        assert!(!lines(0).contains("kept"));
    }

    #[test]
    fn the_question_of_a_take_back_says_what_else_is_lost_only_when_there_is_something() {
        let lines = |counts: StartOverCounts| discard_lines(&counts).join("\n");
        let none = lines(StartOverCounts::default());
        for words in ["linked to a publish service", "stacks that lose photos", "names and rules"] {
            assert!(!none.contains(words), "{words}: {none}");
        }
        let linked = lines(StartOverCounts { photos_to_remove_linked: 3, ..Default::default() });
        assert!(linked.contains("nothing is removed there: 3."), "{linked}");
        let stacks = lines(StartOverCounts { other_stacks_holding_removed: 4, ..Default::default() });
        assert!(stacks.contains("Your own stacks that lose photos: 4."), "{stacks}");
        let albums = lines(StartOverCounts { albums_to_remove: 1, ..Default::default() });
        assert!(albums.contains("changes to their names and rules"), "{albums}");
    }

    #[test]
    fn a_stop_offers_to_go_on_only_when_something_is_in() {
        let params = json!({"path": "a", "updateExisting": true, "onRejected": "skip", "confirmNotLive": true, "confirmImport": true});
        for (failure, recorded, words) in [
            (FailKind::DiskFull, false, "then import again"),
            (FailKind::DiskFull, true, "then continue"),
            (FailKind::LogWriteFailed, false, "then import again"),
            (FailKind::LogWriteFailed, true, "then continue"),
        ] {
            let report = ImportReport { status: Status::Failed, failure: Some(failure), recorded, ..report() };
            let dialog = stopped_dialog(&serde_json::to_value(report).unwrap(), false, IMPORT, params.clone());
            let Dialog::LightroomStopped { summary, goes_on, .. } = dialog else { panic!() };
            assert!(summary.contains(words), "{failure:?} {recorded}: {summary}");
            // what the answers that are still of use said is kept, the others are not said again
            let kept = json!({"path": "a", "onInterrupted": "continue", "onRejected": "skip", "confirmNotLive": true});
            assert_eq!(goes_on, recorded.then(|| (IMPORT.to_string(), kept)), "{failure:?} {recorded}");
        }
    }

    #[test]
    fn an_import_that_could_not_be_saved_is_listed_as_that() {
        let of = |failure| UnfinishedImport {
            import: lcc_catalog::imports::ImportId(1),
            source: "a".into(),
            kind: ImportKind::Import,
            state: UnfinishedState::Failed,
            failure: Some(failure),
        };
        assert!(state_text(&of(FailKind::LogWriteFailed)).contains("could not be saved"));
    }

    /// Why an import stopped is worded once for a command and once for the window: the two name the same cause.
    #[test]
    fn the_command_and_the_window_give_the_same_cause_of_a_stop() {
        use lcc_catalog::imports::FailKind;
        for kind in [FailKind::LogWriteFailed, FailKind::DiskFull, FailKind::RecordRejected, FailKind::Internal] {
            // (no catch-all arm: a new kind has to be worded in both places)
            let (command, window) = match kind {
                FailKind::LogWriteFailed => ("could not be written", "could not be saved"),
                FailKind::DiskFull => ("drive is full", "is full"),
                FailKind::RecordRejected => ("record the library refuses", "record that could not be imported"),
                FailKind::Internal => ("internal error", "internal error"),
            };
            let stopped = ImportReport { status: Status::Failed, failure: Some(kind), ..report() };
            assert!(stopped.stopped_message().contains(command), "{kind:?}: {}", stopped.stopped_message());
            let value = serde_json::to_value(&stopped).unwrap();
            let Dialog::LightroomStopped { summary, .. } = stopped_dialog(&value, false, "library.importLightroom", json!({"path": "a"})) else {
                panic!("not the dialog of a stop");
            };
            assert!(summary.contains(window), "{kind:?}: {summary}");
        }
    }

    #[test]
    fn the_label_names_an_import_set_are_named_and_nothing_is_said_of_none() {
        let mut r = report();
        let of = |r: &ImportReport| details(&serde_json::to_value(r).unwrap()).into_iter().filter(|l| l.contains("label names")).collect::<Vec<_>>();
        assert!(of(&r).is_empty());
        let name = |label, name: &str| lcc_engine::lightroom_import::report::LabelName { label, name: name.into() };
        r.label_names = vec![name(lcc_catalog::ColorLabel::Red, "Rot"), name(lcc_catalog::ColorLabel::Purple, "Lila")];
        assert_eq!(of(&r), ["Color label names taken on from the Lightroom catalog: Rot, Lila."]);
    }

    #[test]
    fn warnings_past_the_most_that_are_listed_are_counted() {
        for (listed, more, counted) in [
            (MAX_LINES - 1, 0, None),
            (MAX_LINES, 0, None),
            (MAX_LINES + 1, 0, Some("1 more warnings.")),
            (MAX_LINES + 1, 2, Some("3 more warnings.")),
            (1, 2, Some("2 more warnings.")),
        ] {
            let lines = details(&json!({"warnings": vec!["w"; listed], "warningsMore": more}));
            assert_eq!(lines.iter().filter(|l| *l == "w").count(), listed.min(MAX_LINES), "{listed} {more}");
            assert_eq!(lines.iter().find(|l| l.ends_with("more warnings.")).map(String::as_str), counted, "{listed} {more}");
        }
    }
}
