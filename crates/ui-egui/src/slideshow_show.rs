//! The Slideshow module's commands beyond its panels (#2065): the impromptu slideshow
//! (`view.slideshow`, the photos in view full screen from any module), the full-screen show and
//! its keys, `slideshow.export` / `slideshow.exportStatus` (one export path for the toolbar, the
//! command line and agents), `slideshow.renderSlide`, template files (import, export, rename) and
//! the one-time move of the retired slideshow settings into the module.
//!
//! Everything plays and renders through `lcc-classic-slideshow` with the module's settings.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lcc_catalog::PhotoId;
use lcc_classic_slideshow::legacy::{self, Note, OldSections, Place};
use lcc_classic_slideshow::request::{self, ExportRequest, ExportRun, HostWords, Kind};
use lcc_classic_slideshow::settings::{find_template, normalized_template_name};
use lcc_classic_slideshow::{Settings, Template};
use lcc_engine::slideshow_legacy::{LegacySource, STORE_SOURCE_KEY};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::command_error::CommandError;
use crate::slideshow_ui::{Playing, all_templates, free_template_name, now, photos, plate_text, state_json, stop, template_name_in_use};

/// The folder template files migrated from the retired settings are put in.
pub const IMPORTED_FOLDER: &str = "Imported";
/// The user template the retired library settings become.
pub const EARLIER_SETTINGS: &str = "Earlier Slideshow Settings";
/// Most user templates the module keeps (imports, saves and the move of the retired templates
/// stop here). It is the number of files the retired folder is read for (`legacy::MAX_FILES`), so
/// everything that folder brings fits.
pub const MAX_USER_TEMPLATES: usize = legacy::MAX_FILES;

/// A slideshow is playing full screen (the module's Play, or the impromptu show).
pub fn full_screen_playing(app: &LccApp) -> bool {
    app.ui.slides.playing.as_ref().is_some_and(|p| p.full)
}

/// `view.slideshow {interval?, seed?, ids?}`: the photos in view (or `ids`) full screen with the
/// Slideshow module's settings, from the active photo on, wherever the app is.
pub fn impromptu(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    // the earlier settings are the module's settings once brought over: this show uses them too
    migrate_legacy(app);
    let mut settings = app.ui.slides.settings.clone();
    // `interval`, or its alias `slideSecs` (a null `interval` is not given)
    let given = p.get("interval").filter(|v| !v.is_null()).or_else(|| p.get("slideSecs"));
    match given {
        None | Some(Value::Null) => {}
        Some(v) => {
            let secs = v
                .as_f64()
                .filter(|x| x.is_finite() && *x > 0.0)
                .ok_or_else(|| format!("view.slideshow: `interval` must be a number of seconds, not {v}"))?;
            settings = settings.patched(&json!({"playback": {"slideSecs": secs}}))?;
        }
    }
    let seed = match p.get("seed") {
        None | Some(Value::Null) => (now(app).abs() * 1000.0) as u64 ^ 0x5eed_5eed,
        Some(v) => v.as_u64().ok_or_else(|| format!("view.slideshow: `seed` must be a whole number, not {v}"))?,
    };
    let mut ids = match request::ids_param(p).map_err(|e| format!("view.slideshow: {e}"))? {
        Some(ids) => {
            // a photo that is not in the catalog is named, as `slideshow.export` names it
            if let Some(missing) = ids.iter().find(|i| app.session.catalog.photo(**i).is_none()) {
                return Err(format!("no photo {}", missing.0));
            }
            ids
        }
        None => app.session.visible_cloned(),
    };
    // from the selected photo on, as the reference app does (a shuffled show starts anywhere)
    if !settings.playback.random
        && let Some(k) = app.session.active().and_then(|a| ids.iter().position(|x| *x == a))
    {
        ids.rotate_left(k);
    }
    let r = play_ids(app, ids, &settings, seed, true)?;
    app.end_midi_interaction();
    if let Err(e) = app.session.end_interaction() {
        log::warn!("view.slideshow: the edit in progress could not be committed: {e}");
    }
    Ok(r)
}

/// Start playing `ids` (the module's Play and Preview, and the impromptu show).
pub(crate) fn play_ids(app: &mut LccApp, ids: Vec<PhotoId>, s: &Settings, seed: u64, full: bool) -> Result<Value, String> {
    if ids.is_empty() {
        return Err("no photos to show".into());
    }
    let music = if s.music.enabled && s.music.fit_to_music { Some(lcc_classic_slideshow::music::total_duration(&s.music.tracks).0) } else { None };
    let plan = lcc_classic_slideshow::timeline::Plan::new(ids.len(), s, seed, music);
    stop(app);
    let warning = crate::slideshow_ui::start_music(app, s.playback.repeat);
    let n = plan.segments.len();
    let photos = ids.len();
    app.ui.slides.playing = Some(Playing { plan, photos: ids, start: now(app), paused_at: None, full });
    Ok(json!({"slides": n, "photos": photos, "full": full, "seed": seed, "music": warning}))
}

/// The show's keys while one plays, ahead of the app's shortcuts: Space pauses, ←/→ step, Esc ends.
pub fn keys(app: &mut LccApp, ctx: &egui::Context) {
    if app.ui.slides.playing.is_some() {
        crate::slideshow_ui::play_keys(app, ctx);
    }
}

/// Draw a full-screen show over everything (any module).
pub fn frame(app: &mut LccApp, ctx: &egui::Context) {
    if full_screen_playing(app) {
        crate::slideshow_ui::full_screen_show(app, ctx);
    }
}

// ---------------------------------------------------------------------------------------- export

/// What the module's listings say that depends on this host ([`HostWords`]); the rest of the
/// `slideshow.export` and `slideshow.renderSlide` listings is the one every host shares
/// (`lcc_classic_slideshow::request::export_params_doc`), so they cannot drift from the parsers.
pub(crate) const HOST_WORDS: HostWords<'static> = HostWords {
    ids: "the module's photos: its Use setting, or the open saved slideshow's",
    templates: "built-in or yours",
    wait: "bool (true: run here and reply when done; otherwise in the background, see slideshow.exportStatus)",
    reply: "{format, dir, slides, frames, width, height, warning, taskId, background} or with wait {format, dir, frames, files, replaced, stale, warning}",
};

/// What each of the module's commands that takes parameters says it takes, for the command listing
/// (`engine.commands`, `--connect` agents). The two export commands' text is the shared one (the
/// headless host's listing is made by the same functions with its own [`HostWords`], `lcc-mcp`'s
/// `slideshow.rs`); a test checks every command listed here is registered and the other way round.
pub(crate) fn params_doc(id: &str) -> Option<String> {
    Some(match id {
        "slideshow.export" => request::export_params_doc(&HOST_WORDS),
        "slideshow.exportJpeg" | "slideshow.exportPdf" | "slideshow.exportVideo" => {
            "{dir?: the folder (a folder dialog asks when neither dir nor path is given), and every other parameter of slideshow.export except format (size is the long side in pixels for all three, a video's too); format? only repeats what the command makes, except for exportVideo, where format?: \"h264\"|\"prores\" is the codec (not together with a different codec)}: slideshow.export with the format fixed → as slideshow.export".into()
        }
        "slideshow.exportStatus" => {
            "{} → the last slideshow export that started: {taskId, format, dir, running, done, total, cancelled, result? | error?} | {running: false}".into()
        }
        "slideshow.renderSlide" => request::slide_params_doc(&HOST_WORDS),
        "slideshow.get" => "{} → the module's state: {settings, template, templates, templateFolders, saved, open, usePhotos, photos, playing, earlierSettingsNotes (what the earlier settings had that did not come over, as text), earlierSettingsIssues (the same, typed), savedPending (old saved slideshows not yet in the catalog)}".into(),
        "slideshow.set" => format!(
            "{{playback?, layout?, options?, overlays?, backdrop?, titles?, music? (changes to the module's settings, merged: an unknown key, or more than {} text lines, {} music tracks or a text over {} characters, is refused), usePhotos?: \"all\"|\"selected\"|\"flagged\"}} → the module's state",
            lcc_classic_slideshow::settings::MAX_TEXT_OVERLAYS,
            lcc_classic_slideshow::settings::MAX_TRACKS,
            lcc_classic_slideshow::settings::MAX_OVERLAY_CHARS
        ),
        "slideshow.applyTemplate" => "{name: a template (built-in or yours; the exact name, else in any case; two of a name are refused)}: the module's settings become the template's → the module's state".into(),
        "slideshow.deleteTemplate" => "{name: one of your templates (found as applyTemplate finds it; a built-in one cannot be deleted)} → the module's state".into(),
        "slideshow.saveTemplate" => format!(
            "{{name, folder?, replace?: true to overwrite the settings of your template of that name (otherwise a name that is taken, in any case, is refused; a built-in name always is; at most {MAX_USER_TEMPLATES} templates)}}: the module's settings as a user template"
        ),
        "slideshow.importTemplate" => "{path: a template .json file} → the module's state with {imported, renamed, notes: what the file had that does not carry over}".into(),
        "slideshow.exportTemplate" => "{name: a template (built-in or yours, found as applyTemplate finds it), path: the .json file to write} → {name, path}".into(),
        "slideshow.renameTemplate" => "{name: one of your templates, to: the new name (not one any template has, in any case; a case-only change is fine)} → the module's state".into(),
        "view.slideshow" => "{interval?: seconds a slide shows (alias slideSecs), seed?: whole number (the shuffle), ids?: photo ids (default the photos in view)}: the photos full screen with the module's settings, from the active photo on, wherever the app is → {slides, photos, full, seed, music}".into(),
        _ => return None,
    })
}

/// The activity row's label for an export of `kind`.
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Jpeg => lcc_brand::msgid("Exporting JPEG slideshow"),
        Kind::Pdf => lcc_brand::msgid("Exporting PDF slideshow"),
        Kind::Video(_) => lcc_brand::msgid("Exporting slideshow video"),
    }
}

/// The export's progress callback: `step` (an activity row's), and in tests a worker that dies on its
/// first step, to prove the busy flag and the row do not outlive it.
fn progress_step<'a>(dies: bool, step: &'a dyn Fn(u64, u64, &str)) -> impl Fn(usize, usize, &str) + 'a {
    move |k, n, l| {
        #[cfg(test)]
        if dies {
            std::panic::resume_unwind(Box::new("the export worker died (test)"));
        }
        let _ = dies;
        step(k as u64, n as u64, l);
    }
}

/// Start (or with `wait`, run here) the export `req` asks for, with the module's photos and
/// settings unless it names its own. One export at a time. A worker that panics ends the run with an
/// error (`ExportRun::run` records it like any other) and, were it to die outside the run, the task's
/// died step ([`crate::tasks::spawn_tracked_id`]) frees the next export: neither the busy flag nor the
/// activity row outlives it.
pub(crate) fn start_export(app: &mut LccApp, req: &ExportRequest) -> Result<Value, CommandError> {
    if app.ui.slides.export_busy || app.ui.slides.export_run.as_ref().is_some_and(|r| r.running()) {
        return Err("a slideshow export is already running (activity.cancel stops it)".into());
    }
    let ids = match &req.ids {
        Some(ids) => {
            if let Some(missing) = ids.iter().find(|i| app.session.catalog.photo(**i).is_none()) {
                return Err(format!("no photo {}", missing.0).into());
            }
            ids.clone()
        }
        None => photos(app),
    };
    let settings = req.settings(&app.ui.slides.settings, &all_templates(app))?;
    let plate = plate_text(app);
    let default_name = app.ui.slides.open.clone().unwrap_or_else(|| "Slideshow".into());
    // (the library's originals are guarded inside prepare and run: no host has its own copy of that check)
    let job = req.prepare(&mut app.session, &ids, &settings, &plate, &default_name).map_err(|e| {
        // (a memory refusal keeps its figures, for the dialog that shows them)
        CommandError::from(e.into_engine(lcc_classic_slideshow::export::MEMORY_WHAT, lcc_classic_slideshow::export::MEMORY_SHRINK))
    })?;
    let frames = job.len();
    let warning = job.warning().map(str::to_string);
    // (a movie's size is rounded down to even, as the movie is made)
    let (w, h) = req.size.pixels(&settings);
    let (w, h) = if matches!(req.kind, Kind::Video(_)) { (w & !1, h & !1) } else { (w, h) };
    let cancel = Arc::new(AtomicBool::new(false));
    let kind = req.kind;
    #[cfg(test)]
    let dies = app.tasks.worker_dies;
    #[cfg(not(test))]
    let dies = false;
    let mut reply = json!({"format": kind.id(), "dir": req.dir.display().to_string(), "slides": ids.len(), "frames": frames,
        "width": w, "height": h, "warning": warning});
    if req.wait {
        let guard = app.session.activity.start("export", label(kind), lcc_engine::activity::Cancel::Flag(cancel.clone()));
        let run = Arc::new(ExportRun::new(guard.id(), kind, &req.dir, frames, cancel));
        app.ui.slides.export_run = Some(run.clone());
        let r = {
            let step = |k: u64, n: u64, l: &str| {
                guard.progress(k, n);
                guard.detail(l);
            };
            let progress = progress_step(dies, &step);
            run.run(job, &progress)
        };
        drop(guard);
        return r.map_err(CommandError::from);
    }
    // the run is shared by the worker and exportStatus; the row's id is set once it exists
    let run = Arc::new(ExportRun::new(0, kind, &req.dir, frames, cancel.clone()));
    let worker = run.clone();
    let dir = req.dir.display().to_string();
    let started = crate::tasks::spawn_tracked_id(
        app,
        label(kind),
        "export",
        cancel,
        move |handle| {
            let step = |k: u64, n: u64, l: &str| {
                handle.progress(k, n);
                handle.detail(l);
            };
            let progress = progress_step(dies, &step);
            worker.run(job, &progress)
        },
        move |app, ctx, outcome: Result<Value, String>| {
            app.ui.slides.export_busy = false;
            match outcome {
                Ok(v) => {
                    let n = v.get("files").and_then(Value::as_array).map_or(0, Vec::len);
                    let msg = match kind {
                        Kind::Pdf => crate::i18n::tr_format!("PDF in {dir}", dir = dir),
                        Kind::Video(_) => crate::i18n::tr_format!("Video in {dir}", dir = dir),
                        Kind::Jpeg => crate::i18n::tr_format!("{n} JPEGs in {dir}", n = n, dir = dir),
                    };
                    app.ui.slides.export_status = Some(msg.clone());
                    // what the export says went wrong without stopping it (unreadable music: a silent movie) is in
                    // the message the user reads, not only in the start reply that a menu's export never shows
                    let shown = match v.get("warning").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty()) {
                        Some(w) => crate::i18n::tr_format!("{message} ({warning})", message = msg, warning = w),
                        None => msg,
                    };
                    app.toast(ctx, shown);
                }
                Err(e) => {
                    app.ui.slides.export_status = Some(e.clone());
                    app.toast_error(ctx, e);
                }
            }
        },
        // a worker that died outside the run (which records its own panics) never reaches the step above
        |app, ctx, why| {
            app.ui.slides.export_busy = false;
            // the run it started would report "running" for good
            app.ui.slides.export_run = None;
            app.ui.slides.export_status = Some(why.clone());
            app.toast_error(ctx, why);
        },
    );
    let task = started?;
    // (only a started export is busy: a spawn that failed leaves no busy flag and no stale status)
    app.ui.slides.export_busy = true;
    app.ui.slides.export_status = Some(crate::i18n::tr("Exporting…").to_string());
    run.set_task_id(task);
    app.ui.slides.export_run = Some(run);
    set(&mut reply, "taskId", json!(task));
    set(&mut reply, "background", json!(true));
    Ok(reply)
}

/// `slideshow.exportStatus`: the last export, or `{running: false}`.
pub(crate) fn export_status(app: &LccApp) -> Value {
    match &app.ui.slides.export_run {
        Some(r) => r.json(),
        None => json!({"running": false}),
    }
}

// ----------------------------------------------------------------------------------- render slide

/// `slideshow.renderSlide`: one slide (or a title screen) composed as export composes it, as a PNG.
pub(crate) fn render_slide(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let req = request::parse_slide(p)?;
    // the module's settings, or a template's, and the request's changes: the one resolver the export and the headless host use
    let settings = req.settings(&app.ui.slides.settings, &all_templates(app))?;
    let plate = plate_text(app);
    let active = app.session.active();
    request::render_slide_reply(&mut app.session, &req, &settings, active, &plate)
}

// -------------------------------------------------------------------------------------- templates

/// Add `t` as a user template (renamed when its name is taken, in any case, by a built-in or one of
/// yours) → the name it got.
fn add_template(app: &mut LccApp, mut t: Template) -> Result<String, String> {
    if app.ui.slides.templates.len() >= MAX_USER_TEMPLATES {
        return Err(format!("at most {MAX_USER_TEMPLATES} user templates"));
    }
    let wanted = normalized_template_name(&t.name).ok_or("missing template name")?;
    t.name = free_template_name(app, &wanted);
    t.settings = t.settings.sanitized();
    let name = t.name.clone();
    app.ui.slides.templates.push(t);
    crate::slideshow_ui::tidy_folders(app);
    Ok(name)
}

/// The catalog photo `id`'s file, for a retired setting that named a photo (a template's background).
fn file_of(catalog: &lcc_catalog::Catalog, id: u64) -> Option<String> {
    legacy::catalog_photo_file(catalog, id)
}

/// `slideshow.importTemplate {path}`: a template file (exported here, or one the retired settings saved).
/// `notes`: what the file had that does not carry over, in the user's language.
pub(crate) fn import_template(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).ok_or("missing `path` (a template .json file)")?;
    let imported = legacy::read_template_noted(std::path::Path::new(path), &|id| file_of(&app.session.catalog, id))?;
    let asked = imported.template.name.clone();
    let name = add_template(app, imported.template)?;
    let notes: Vec<String> = imported.notes.iter().map(|n| note_line(&name, n)).collect();
    let mut out = state_json(app);
    set(&mut out, "renamed", json!(name != asked));
    set(&mut out, "imported", json!(name));
    set(&mut out, "notes", json!(notes));
    Ok(out)
}

/// `slideshow.exportTemplate {name, path}`: a template (built-in or user) as a `.json` file.
pub(crate) fn export_template(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let name = crate::slideshow_ui::name_param(p)?;
    let path = p.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).ok_or("missing `path` (the .json file to write)")?;
    // (the lookup `applyTemplate` and a request's `template` use)
    let all = all_templates(app);
    let t = find_template(&all, &name)?;
    app.session.check_write_target(path)?;
    let bytes = serde_json::to_vec_pretty(t).map_err(|e| e.to_string())?;
    lcc_engine::export::write_file(path, &bytes)?;
    Ok(json!({"name": t.name, "path": path}))
}

/// `slideshow.renameTemplate {name, to}`: a user template's new name (not one taken).
pub(crate) fn rename_template(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let name = crate::slideshow_ui::name_param(p)?;
    // (the one name rule: control characters go before the name is checked, a name of only those is no name)
    let to = p.get("to").and_then(Value::as_str).and_then(normalized_template_name).ok_or("missing `to` (the new name)")?;
    let at = crate::slideshow_ui::user_template_index(app, &name)?.ok_or_else(|| format!("no user template named {name}"))?;
    let current = app.ui.slides.templates.get(at).map(|t| t.name.clone()).ok_or("the template is gone")?;
    // (a case-only change of its own name is no clash with itself)
    if template_name_in_use(app, &to, Some(&current)) {
        return Err(format!("a template named {to} already exists"));
    }
    if let Some(t) = app.ui.slides.templates.get_mut(at) {
        t.name = to.clone();
    }
    if lcc_classic_slideshow::settings::template_names_match(&app.ui.slides.template, &current) {
        app.ui.slides.template = to;
    }
    Ok(state_json(app))
}

// -------------------------------------------------------------------------------------- migration

/// Whether a library (or a demo session's photos) is loaded: the retired settings name photos by
/// id, so they are read only once there is a catalog to find them in, never before.
pub(crate) fn library_ready(app: &LccApp) -> bool {
    app.session.library.is_some() || !app.session.catalog.is_empty()
}

/// What names the library open now in `legacy_migrated_libraries` (its folder; an unsaved session's is
/// empty): the key [`lcc_engine::Session::legacy_slideshow_sources`] gives its own sections.
pub(crate) fn library_key(app: &LccApp) -> Option<String> {
    library_ready(app).then(|| app.session.library.as_ref().map(|l| l.dir.display().to_string()).unwrap_or_default())
}

/// How many libraries are remembered as brought over, each with all of its marks (one a section, or
/// an earlier build's one for the whole library). Past this the oldest library is forgotten whole,
/// never one section of it (a library opened again with one section unmarked would bring just that
/// one over, as a second, partly default template). The app store's marks are not counted and never forgotten.
const MAX_REMEMBERED_LIBRARIES: usize = 256;
/// Most issues of "not brought over" kept for the user (the rest are counted: [`LegacyIssue::More`]).
const MAX_REPORT_LINES: usize = 200;

/// One thing the move of the retired settings could not bring over or keep, typed: worded in the user's
/// language when it is shown ([`issue_text`]), kept across restarts, and given to agents as it is
/// (`slideshow.get`'s `earlierSettingsIssues`). A closed list: nothing reads the words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LegacyIssue {
    /// Something in the old settings of the template `template` that has no counterpart here.
    Note { template: String, note: Note },
    /// The earlier templates folder could not be listed (why).
    FolderNotListed(String),
    /// The earlier templates folder is so big only its first entries were looked at.
    FolderScanTruncated,
    /// This many entries of the earlier templates folder could not be read.
    FolderUnreadable(usize),
    /// This many template files were past the number read.
    FolderOverCap(usize),
    /// A template file was left out (its path and why).
    FolderFile(String),
    /// The earlier settings were not kept as a template (why).
    SettingsNotKept(String),
    /// This many earlier templates were left out: no room for more user templates.
    NoRoom(usize),
    /// This many more issues than the list holds were left out of it.
    More(usize),
}

/// The issues a folder read has, typed.
fn folder_issues(r: &legacy::FolderRead) -> Vec<LegacyIssue> {
    let mut out = Vec::new();
    out.extend(r.list_error.iter().cloned().map(LegacyIssue::FolderNotListed));
    if r.scan_truncated {
        out.push(LegacyIssue::FolderScanTruncated);
    }
    if r.unreadable_entries > 0 {
        out.push(LegacyIssue::FolderUnreadable(r.unreadable_entries));
    }
    if r.files_over_cap > 0 {
        out.push(LegacyIssue::FolderOverCap(r.files_over_cap));
    }
    out.extend(r.problems.iter().cloned().map(LegacyIssue::FolderFile));
    out
}

/// An issue, in the user's language (every note and folder line is matched here, never read as text).
pub(crate) fn issue_text(issue: &LegacyIssue) -> String {
    match issue {
        LegacyIssue::Note { template, note } => note_line(template, note),
        LegacyIssue::FolderNotListed(e) => crate::i18n::tr_format!("The earlier templates folder could not be listed: {e}", e = e),
        LegacyIssue::FolderScanTruncated => crate::i18n::tr("Only the first entries of the earlier templates folder were looked at").to_string(),
        LegacyIssue::FolderUnreadable(n) => crate::i18n::tr_format!("{n} entries of the earlier templates folder could not be read", n = n),
        LegacyIssue::FolderOverCap(n) => crate::i18n::tr_format!("{n} earlier template files were left out (the first ones were read)", n = n),
        LegacyIssue::FolderFile(p) => crate::i18n::tr_format!("An earlier template file was left out: {problem}", problem = p),
        LegacyIssue::SettingsNotKept(e) => crate::i18n::tr_format!("The earlier slideshow settings were not kept as a template: {e}", e = e),
        LegacyIssue::NoRoom(n) => crate::i18n::tr_format!("{n} earlier templates were left out: there is no room for more user templates", n = n),
        LegacyIssue::More(n) => crate::i18n::tr_format!("{n} more are not listed here (the log has them)", n = n),
    }
}

/// Read a saved list of issues back, leaving out what this version does not know (a newer one's kind):
/// one unreadable entry must not cost the whole state file.
pub(crate) fn lenient_issues<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<LegacyIssue>, D::Error> {
    let Value::Array(items) = Value::deserialize(d)? else { return Ok(Vec::new()) };
    let total = items.len();
    let kept: Vec<LegacyIssue> = items.into_iter().filter_map(|v| serde_json::from_value(v).ok()).take(MAX_REPORT_LINES + 1).collect();
    if kept.len() < total.min(MAX_REPORT_LINES + 1) {
        log::warn!("slideshow: {} saved notes about the earlier settings could not be read and were left out", total - kept.len());
    }
    Ok(kept)
}

/// Add `new` to the module's report of what did not come over, keeping at most [`MAX_REPORT_LINES`] and
/// counting the rest ([`LegacyIssue::More`], last).
fn add_to_report(slides: &mut crate::slideshow_ui::SlideshowState, mut new: Vec<LegacyIssue>) {
    let mut more = match slides.legacy_report.last() {
        Some(LegacyIssue::More(n)) => {
            let n = *n;
            slides.legacy_report.pop();
            n
        }
        _ => 0,
    };
    slides.legacy_report.append(&mut new);
    if slides.legacy_report.len() > MAX_REPORT_LINES {
        more += slides.legacy_report.len() - MAX_REPORT_LINES;
        slides.legacy_report.truncate(MAX_REPORT_LINES);
    }
    if more > 0 {
        slides.legacy_report.push(LegacyIssue::More(more));
    }
}

#[cfg(test)]
pub(crate) fn add_to_report_for_test(slides: &mut crate::slideshow_ui::SlideshowState, new: Vec<LegacyIssue>) {
    add_to_report(slides, new);
}

/// A text overlay's or the watermark's place, in the user's language.
fn place_text(p: Place) -> String {
    match p {
        Place::Text(n) => crate::i18n::tr_format!("text overlay {n}", n = n),
        Place::Watermark => crate::i18n::tr("the watermark").to_string(),
    }
}

/// One thing in the old settings that did not carry over, worded for the user (the module's
/// `Note` is a closed list: it is matched here, never read as text).
pub(crate) fn note_text(note: &Note) -> String {
    let tr = |s: &'static str| crate::i18n::tr(s).to_string();
    match note {
        Note::PlateColor => tr("the identity plate's colour is not kept"),
        Note::PlateBehind => tr("the identity plate is no longer drawn behind the photo"),
        Note::PlateImage => tr("the identity plate picture is not kept (its text is drawn)"),
        Note::RatingPlace => tr("the rating stars' position is not kept"),
        Note::TextShadowStrength { text } => {
            crate::i18n::tr_format!("{place}: the shadow's strength is not kept", place = place_text(Place::Text(*text)))
        }
        Note::WatermarkImage => tr("the watermark picture is not kept"),
        Note::WatermarkStyling => tr("the watermark's own styling is not kept"),
        Note::TemplateDescription => tr("the template's description is not kept"),
        Note::BackgroundImage { photo } => {
            crate::i18n::tr_format!("the background picture (photo {photo}) is not a file of this library", photo = photo)
        }
        Note::DateFormat { place, format } => {
            crate::i18n::tr_format!(
                "{place}: the date format {pattern} is not kept ({token} is always YYYY-MM-DD)",
                place = place_text(*place),
                pattern = format,
                token = "{Date}"
            )
        }
        Note::NameKeepsExtension { place } => crate::i18n::tr_format!("{place}: the file name now shows its extension", place = place_text(*place)),
        Note::NoCounterpart { place, tag } => {
            crate::i18n::tr_format!(
                "{place}: {token} is not a token here and shows as typed",
                place = place_text(*place),
                token = format!("{{{tag}}}")
            )
        }
    }
}

/// `note` for the template `name`, as a line.
fn note_line(name: &str, note: &Note) -> String {
    crate::i18n::tr_format!("“{name}”: {note}", name = name, note = note_text(note))
}

/// The four retired sections, by the names a source and a mark use.
const SECTIONS: [&str; 4] = ["playback", "layout", "overlays", "titles"];

/// A source's section by name.
fn section_of<'a>(l: &'a lcc_engine::slideshow_legacy::LegacySlideshow, name: &str) -> Option<&'a Value> {
    match name {
        "playback" => l.playback.as_ref(),
        "layout" => l.layout.as_ref(),
        "overlays" => l.overlays.as_ref(),
        "titles" => l.titles.as_ref(),
        _ => None,
    }
}

/// What remembers that one section of a source has been brought over. (The app store's sections grow
/// as libraries are opened: one that a library adds later is a section not brought over yet, so a
/// source is not marked as a whole; an earlier build's mark, the bare key, does cover all of a source.)
fn section_mark(key: &str, section: &str) -> String {
    format!("{key}\u{1f}{section}")
}

/// Whether `key` (a whole source, as an earlier build marked it) or its `section` has been brought over.
fn is_marked(app: &LccApp, key: &str, section: &str) -> bool {
    let marks = &app.ui.slides.legacy_migrated_libraries;
    marks.iter().any(|k| k == key) || marks.contains(&section_mark(key, section))
}

/// The source a mark is of: the key before a section's name, or all of an earlier build's mark.
fn mark_key(mark: &str) -> &str {
    mark.rsplit_once('\u{1f}').map_or(mark, |(key, _)| key)
}

/// Remember `mark`. Past [`MAX_REMEMBERED_LIBRARIES`] libraries the oldest one's marks are forgotten,
/// all of them together (the app store's never are: its sections are every library's).
fn remember(app: &mut LccApp, mark: String) {
    let list = &mut app.ui.slides.legacy_migrated_libraries;
    if list.contains(&mark) {
        return;
    }
    list.push(mark);
    let libraries: std::collections::HashSet<&str> = list.iter().map(|m| mark_key(m)).filter(|k| *k != STORE_SOURCE_KEY).collect();
    if libraries.len() > MAX_REMEMBERED_LIBRARIES
        && let Some(oldest) = list.iter().map(|m| mark_key(m)).find(|k| *k != STORE_SOURCE_KEY).map(str::to_string)
    {
        list.retain(|m| mark_key(m) != oldest);
    }
}

/// Decide, once, how the marks of an earlier build count under the keys of this one. An earlier build
/// marked a library by its folder, and what it brought over was the sections the session held, which
/// on the app store are the store's: so the store's sections count as brought over when any library
/// was marked (the ones it gets later still come over). The first build marked nothing per library,
/// only that its one move had run (for the library open then): so what the first library seen now has
/// counts as done.
fn decide_marks(app: &mut LccApp, sources: &[LegacySource]) {
    if app.ui.slides.legacy_sources_keyed {
        return;
    }
    app.ui.slides.legacy_sources_keyed = true;
    let earlier_build_marked_libraries = !app.ui.slides.legacy_migrated_libraries.is_empty();
    if !earlier_build_marked_libraries && !app.ui.slides.legacy_migrated {
        return;
    }
    for src in sources.iter().filter(|s| !earlier_build_marked_libraries || s.key == STORE_SOURCE_KEY) {
        for name in SECTIONS.iter().filter(|n| section_of(&src.sections, n).is_some()) {
            remember(app, section_mark(&src.key, name));
        }
    }
}

/// What a source's earlier settings are called as a template: [`EARLIER_SETTINGS`], and for a library's own
/// sections that differ from the store's the library's folder name too, so the two can be told apart.
fn source_template_name(src: &LegacySource, store_is_a_source: bool) -> String {
    let folder = std::path::Path::new(&src.key).file_name().map(|n| n.to_string_lossy().to_string()).filter(|_| !src.key.is_empty());
    match folder {
        Some(f) if src.key != STORE_SOURCE_KEY && store_is_a_source => normalized_template_name(&format!("{EARLIER_SETTINGS} ({f})")),
        _ => None,
    }
    .unwrap_or_else(|| EARLIER_SETTINGS.to_string())
}

/// What the retired slideshow settings left (the app store's or the open library's playback,
/// layout, overlays and titles; `<settings>/slideshow-templates/*.json`) becomes user templates in the
/// "Imported" folder; the earlier settings of the first place found also become the module's settings
/// while those were never changed. The old files are left as they are.
///
/// Runs from every way into the Slideshow (its commands, opening the module, `view.slideshow`),
/// and never before a library is loaded (the old settings name photos by id). Each place the
/// settings were found in ([`lcc_engine::Session::legacy_slideshow_sources`]: the app store, which
/// every library on it shares, and a library's own file) is brought over once, remembered by its key
/// (`legacy_migrated_libraries`); the template folder, which belongs to the app, once. What did not
/// carry over (the module has no equivalent) or could not be read is kept
/// ([`LegacyIssue`], across restarts) and shown to the user: a message, the module's template column and
/// `slideshow.get` (`earlierSettingsNotes`, `earlierSettingsIssues`), and logged. Nothing here is fatal.
pub(crate) fn migrate_legacy(app: &mut LccApp) {
    if library_key(app).is_none() {
        return;
    }
    let folder_due = !app.ui.slides.legacy_migrated;
    // (this runs every frame the module is drawn: a library already looked at, with nothing left, is not looked at again)
    let generation = app.session.library_generation();
    if !folder_due && app.ui.slides.legacy_checked == Some(generation) {
        return;
    }
    let sources = app.session.legacy_slideshow_sources();
    decide_marks(app, &sources);
    // the sections of each source that have not been brought over yet
    let due: Vec<(&LegacySource, Vec<&'static str>)> = sources
        .iter()
        .map(|src| {
            (src, SECTIONS.iter().copied().filter(|n| section_of(&src.sections, n).is_some() && !is_marked(app, &src.key, n)).collect::<Vec<_>>())
        })
        .filter(|(_, names)| !names.is_empty())
        .collect();
    app.ui.slides.legacy_checked = Some(generation);
    if due.is_empty() && !folder_due {
        return;
    }
    for (src, names) in &due {
        for name in names {
            remember(app, section_mark(&src.key, name));
        }
    }
    app.ui.slides.legacy_migrated = true;
    let store_is_a_source = sources.iter().any(|s| s.key == STORE_SOURCE_KEY);
    let templates_dir = app.session.legacy_slideshow.templates_dir.clone();
    // read first (the photo lookup borrows the catalog), then add
    let (earlier, folder) = {
        let catalog = &app.session.catalog;
        let photo_file = |id: u64| file_of(catalog, id);
        let earlier: Vec<(String, Settings, Vec<Note>)> = due
            .iter()
            .filter_map(|(src, names)| {
                let l = &src.sections;
                let take = |name: &str| names.contains(&name).then(|| section_of(l, name)).flatten();
                let sections = OldSections { playback: take("playback"), layout: take("layout"), overlays: take("overlays"), titles: take("titles") };
                (!sections.is_empty()).then(|| {
                    let (settings, notes) = legacy::settings_from_noted(&sections, &photo_file);
                    (source_template_name(src, store_is_a_source), settings, notes)
                })
            })
            .collect();
        let folder = templates_dir.as_deref().filter(|_| folder_due).map(|dir| legacy::read_template_folder_noted(dir, &photo_file));
        (earlier, folder)
    };
    let mut added = Vec::new();
    let mut report: Vec<LegacyIssue> = Vec::new();
    for (wanted, settings, notes) in earlier {
        // the module's own settings become the earlier ones while they were never changed (the first place that has some)
        // (settings saved before text codes were numbered still count as never changed)
        let numbered = Settings { text_codes: Default::default(), ..app.ui.slides.settings.clone() };
        if numbered == Settings::default() {
            app.ui.slides.settings = settings.clone();
        }
        match add_template(app, Template { name: wanted.clone(), folder: Some(IMPORTED_FOLDER.into()), settings }) {
            Ok(n) => {
                report.extend(notes.into_iter().map(|note| LegacyIssue::Note { template: n.clone(), note }));
                added.push(n);
            }
            Err(e) => {
                report.extend(notes.into_iter().map(|note| LegacyIssue::Note { template: wanted.clone(), note }));
                report.push(LegacyIssue::SettingsNotKept(e));
            }
        }
    }
    if let Some(read) = folder {
        report.extend(folder_issues(&read));
        for log_line in read.problem_lines(templates_dir.as_deref().unwrap_or(std::path::Path::new(""))) {
            log::warn!("slideshow: an earlier template was left out: {log_line}");
        }
        let mut templates = read.templates.into_iter();
        for imported in templates.by_ref() {
            let legacy::Imported { mut template, notes } = imported;
            template.folder = Some(IMPORTED_FOLDER.into());
            match add_template(app, template) {
                Ok(n) => {
                    report.extend(notes.into_iter().map(|note| LegacyIssue::Note { template: n.clone(), note }));
                    added.push(n);
                }
                Err(e) => {
                    // no room for this one nor the rest: say how many were left out
                    let rest = templates.count() + 1;
                    log::warn!("slideshow: earlier templates were left out: {e}");
                    report.push(LegacyIssue::NoRoom(rest));
                    break;
                }
            }
        }
    }
    if added.is_empty() {
        log::info!("slideshow: no earlier slideshow settings or templates to bring over");
    } else {
        log::info!("slideshow: brought over earlier slideshow settings as templates in {IMPORTED_FOLDER}: {}", added.join(", "));
    }
    if !report.is_empty() {
        for issue in &report {
            log::warn!("slideshow: earlier settings: {}", issue_text(issue));
        }
        let n = report.len();
        add_to_report(&mut app.ui.slides, report);
        let text = crate::i18n::tr_format!(
            "Some earlier slideshow settings could not be brought over ({n}): the Slideshow module's template list has the details",
            n = n
        );
        let at = now(app);
        app.ui.show_toast(crate::Toast::new(crate::ToastKind::Message, text, at));
    }
}

/// `v[key] = value` for a reply object (a reply that is not one is left alone).
fn set(v: &mut Value, key: &str, value: Value) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.into(), value);
    }
}
