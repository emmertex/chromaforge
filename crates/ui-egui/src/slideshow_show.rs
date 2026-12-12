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
use lcc_classic_slideshow::request::{self, ExportRequest, ExportRun, Kind};
use lcc_classic_slideshow::{Settings, Template, builtin_templates};
use serde_json::{Value, json};

use crate::LccApp;
use crate::slideshow_ui::{Playing, all_templates, now, photos, plate_text, state_json, stop};

/// The folder template files migrated from the retired settings are put in.
pub const IMPORTED_FOLDER: &str = "Imported";
/// The user template the retired library settings become.
pub const EARLIER_SETTINGS: &str = "Earlier Slideshow Settings";
/// Most user templates the module keeps (imports, saves and the move of the retired templates
/// stop here). Not the retired folder's own cap on files read (`legacy::MAX_FILES`), though the
/// number is the same today.
pub const MAX_USER_TEMPLATES: usize = 1000;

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

/// What each of the module's export commands takes, for the command listing (`engine.commands`,
/// `--connect` agents). The keys are the ones `request::parse_export` / `parse_slide` accept (a
/// test checks the text names every one of them); the headless host lists the same commands with
/// its own text (`lcc-mcp`'s `slideshow.rs`), which differs in where photos and templates come from.
pub(crate) fn params_doc(id: &str) -> Option<&'static str> {
    Some(match id {
        "slideshow.export" => {
            "{format: \"pdf\"|\"jpeg\"|\"video\", path: the .pdf / .mp4 / .mov file, or for jpeg the folder | dir + name?, size?: long side in pixels (16–8192, default 1920; a video's 64–4096 and at most 4096×2304 pixels, rounded down to even; the other side from the slide aspect, 16:9 for Screen) | width? + height?, quality?: 1–100 (default 90), fps?: 1–60 (video, default 30), codec?: \"h264\" (MP4 with the music as AAC, default) | \"prores\" (MOV with PCM sound), container?: \"mp4\"|\"mov\" (the codec by its file type), ids?: photo ids (default the module's photos: its Use setting, or the open saved slideshow's), template?: a template name (built-in or yours), settings?: changes in slideshow.set's form (playback, layout, options, overlays, backdrop, titles, music), wait?: bool (true: run here and reply when done; otherwise in the background, see slideshow.exportStatus)}: the photos' slides with intro/ending screens, fades, pan and zoom and the mixed music → {format, dir, slides, frames, width, height, warning, taskId, background} or with wait {format, dir, frames, files, warning}"
        }
        "slideshow.exportJpeg" | "slideshow.exportPdf" | "slideshow.exportVideo" => {
            "{dir?: the folder (a folder dialog asks when neither dir nor path is given), and every other parameter of slideshow.export except format (size is the long side in pixels for all three, a video's too; for exportVideo, format?: \"h264\"|\"prores\" is the codec)}: slideshow.export with the format fixed → as slideshow.export"
        }
        "slideshow.exportStatus" => {
            "{} → the last slideshow export that started: {taskId, format, dir, running, done, total, cancelled, result? | error?} | {running: false}"
        }
        "slideshow.renderSlide" => {
            "{id?: photo (default the active one) | title?: \"intro\"|\"ending\", size? | width? + height? (default 1280 long), template?, settings?, path?: write the PNG here}: one slide composed as export composes it → {id | title, width, height, path | png (base64)}"
        }
        "slideshow.saveTemplate" => {
            "{name, folder?, replace?: true to overwrite the settings of a template of that name (otherwise a name that is taken is refused)}: the module's settings as a user template"
        }
        "slideshow.importTemplate" => {
            "{path: a template .json file} → the module's state with {imported, renamed, notes: what the file had that does not carry over}"
        }
        _ => return None,
    })
}

/// The activity row's label for an export of `kind`.
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Jpeg => "Exporting JPEG slideshow",
        Kind::Pdf => "Exporting PDF slideshow",
        Kind::Video(_) => "Exporting slideshow video",
    }
}

/// How an export's worker ended: with the run's own outcome, or by dying (a panic in a renderer
/// or encoder), which the run never recorded.
enum Ended {
    Finished(Result<Value, String>),
    Died(String),
}

/// The message for an export whose worker died.
fn died_message(why: &str) -> String {
    crate::i18n::tr_format!("The slideshow export stopped unexpectedly: {e}", e = why)
}

/// Start (or with `wait`, run here) the export `req` asks for, with the module's photos and
/// settings unless it names its own. One export at a time. A worker that panics ends the export
/// with an error and frees the next one (`export_busy`, the activity row), never leaving either held.
pub(crate) fn start_export(app: &mut LccApp, req: &ExportRequest) -> Result<Value, String> {
    if app.ui.slides.export_busy || app.ui.slides.export_run.as_ref().is_some_and(|r| r.running()) {
        return Err("a slideshow export is already running (activity.cancel stops it)".into());
    }
    let ids = match &req.ids {
        Some(ids) => {
            if let Some(missing) = ids.iter().find(|i| app.session.catalog.photo(**i).is_none()) {
                return Err(format!("no photo {}", missing.0));
            }
            ids.clone()
        }
        None => photos(app),
    };
    let settings = req.settings(&app.ui.slides.settings, &all_templates(app))?;
    let plate = plate_text(app);
    let default_name = app.ui.slides.open.clone().unwrap_or_else(|| "Slideshow".into());
    // (the library's originals are guarded inside prepare and run: no host has its own copy of that check)
    let job = req.prepare(&mut app.session, &ids, &settings, &plate, &default_name)?;
    let frames = job.len();
    let warning = job.warning().map(str::to_string);
    // (a movie's size is rounded down to even, as the movie is made)
    let (w, h) = req.size.pixels(&settings);
    let (w, h) = if matches!(req.kind, Kind::Video(_)) { (w & !1, h & !1) } else { (w, h) };
    let cancel = Arc::new(AtomicBool::new(false));
    let kind = req.kind;
    app.ui.slides.export_died = None;
    #[cfg(test)]
    let dies = app.tasks.worker_dies;
    let mut reply = json!({"format": kind.id(), "dir": req.dir.display().to_string(), "slides": ids.len(), "frames": frames,
        "width": w, "height": h, "warning": warning});
    if req.wait {
        let guard = app.session.activity.start("export", label(kind), lcc_engine::activity::Cancel::Flag(cancel.clone()));
        let run = Arc::new(ExportRun::new(guard.id(), kind, &req.dir, frames, cancel));
        app.ui.slides.export_run = Some(run.clone());
        let ended = crate::tasks::guarded(
            || {
                #[cfg(test)]
                if dies {
                    std::panic::resume_unwind(Box::new("the export worker died (test)"));
                }
                Ended::Finished(run.run(job, &|k, n, l| {
                    guard.progress(k as u64, n as u64);
                    guard.detail(l);
                }))
            },
            Ended::Died,
        );
        drop(guard);
        return match ended {
            Ended::Finished(r) => r,
            Ended::Died(why) => {
                app.ui.slides.export_run = None;
                app.ui.slides.export_died = Some(died_message(&why));
                Err(died_message(&why))
            }
        };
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
            crate::tasks::guarded(
                || {
                    #[cfg(test)]
                    if dies {
                        std::panic::resume_unwind(Box::new("the export worker died (test)"));
                    }
                    Ended::Finished(worker.run(job, &|k, n, l| {
                        handle.progress(k as u64, n as u64);
                        handle.detail(l);
                    }))
                },
                Ended::Died,
            )
        },
        move |app, ctx, ended: Ended| {
            app.ui.slides.export_busy = false;
            match ended {
                Ended::Finished(Ok(v)) => {
                    let n = v.get("files").and_then(Value::as_array).map_or(0, Vec::len);
                    let msg = match kind {
                        Kind::Pdf => crate::i18n::tr_format!("PDF in {dir}", dir = dir),
                        Kind::Video(_) => crate::i18n::tr_format!("Video in {dir}", dir = dir),
                        Kind::Jpeg => crate::i18n::tr_format!("{n} JPEGs in {dir}", n = n, dir = dir),
                    };
                    app.toast(ctx, msg.clone());
                    app.ui.slides.export_status = Some(msg);
                }
                Ended::Finished(Err(e)) => {
                    app.ui.slides.export_status = Some(e.clone());
                    app.toast_error(ctx, e);
                }
                Ended::Died(why) => {
                    // the run never recorded an outcome: drop it (it would report "running" for good)
                    let msg = died_message(&why);
                    app.ui.slides.export_run = None;
                    app.ui.slides.export_died = Some(msg.clone());
                    app.ui.slides.export_status = Some(msg.clone());
                    app.toast_error(ctx, msg);
                }
            }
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
    match (&app.ui.slides.export_run, &app.ui.slides.export_died) {
        (Some(r), _) => r.json(),
        (None, Some(why)) => json!({"running": false, "error": why}),
        (None, None) => json!({"running": false}),
    }
}

// ----------------------------------------------------------------------------------- render slide

/// `slideshow.renderSlide`: one slide (or a title screen) composed as export composes it, as a PNG.
pub(crate) fn render_slide(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let req = request::parse_slide(p)?;
    // the module's settings, or a template's, and the request's changes: the one resolver the export and the headless host use
    let settings = req.settings(&app.ui.slides.settings, &all_templates(app))?;
    let what = match (req.title, req.id) {
        (Some(intro), _) => Err(intro),
        (None, Some(id)) => Ok(id),
        (None, None) => Ok(app.session.active().ok_or("no photo selected (select one or pass `id`)")?),
    };
    if let Some(path) = &req.path {
        app.session.check_write_target(path)?;
    }
    let plate = plate_text(app);
    let img = request::render_slide(&mut app.session, what, &settings, req.size, &plate)?;
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).map_err(|e| format!("PNG: {e}"))?;
    let mut out = json!({"width": img.width, "height": img.height});
    match what {
        Ok(id) => set(&mut out, "id", json!(id.0)),
        Err(intro) => set(&mut out, "title", json!(if intro { "intro" } else { "ending" })),
    }
    match &req.path {
        Some(path) => {
            lcc_engine::export::write_file(path, &png)?;
            set(&mut out, "path", json!(path));
        }
        None => set(&mut out, "png", json!(lcc_engine::base64::encode(&png))),
    }
    Ok(out)
}

// -------------------------------------------------------------------------------------- templates

/// `name`, or `name (2)`, `name (3)`… — the first no template has.
fn unused_name(app: &LccApp, name: &str) -> String {
    let taken = |n: &str| builtin_templates().iter().chain(app.ui.slides.templates.iter()).any(|t| t.name.eq_ignore_ascii_case(n));
    if !taken(name) {
        return name.to_string();
    }
    (2..10_000).map(|k| format!("{name} ({k})")).find(|n| !taken(n)).unwrap_or_else(|| format!("{name} ({})", app.ui.slides.templates.len() + 1))
}

/// Add `t` as a user template (renamed when its name is taken) → the name it got.
fn add_template(app: &mut LccApp, mut t: Template) -> Result<String, String> {
    if app.ui.slides.templates.len() >= MAX_USER_TEMPLATES {
        return Err(format!("at most {MAX_USER_TEMPLATES} user templates"));
    }
    t.name = unused_name(app, &t.name);
    t.settings = t.settings.sanitized();
    let name = t.name.clone();
    app.ui.slides.templates.push(t);
    crate::slideshow_ui::tidy_folders(app);
    Ok(name)
}

/// The catalog photo `id`'s file, for a retired setting that named a photo (a template's background).
fn file_of(catalog: &lcc_catalog::Catalog, id: u64) -> Option<String> {
    match catalog.photo(PhotoId(id)).map(|p| p.source.clone()) {
        Some(lcc_catalog::Source::File { path }) => Some(path),
        _ => None,
    }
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
    let t = all_templates(app).into_iter().find(|t| t.name.eq_ignore_ascii_case(&name)).ok_or_else(|| format!("no template named {name}"))?;
    app.session.check_write_target(path)?;
    let bytes = serde_json::to_vec_pretty(&t).map_err(|e| e.to_string())?;
    lcc_engine::export::write_file(path, &bytes)?;
    Ok(json!({"name": t.name, "path": path}))
}

/// `slideshow.renameTemplate {name, to}`: a user template's new name (not one taken).
pub(crate) fn rename_template(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let name = crate::slideshow_ui::name_param(p)?;
    let to = p.get("to").and_then(Value::as_str).ok_or("missing `to` (the new name)")?;
    // (control characters go before the name is checked: a name of only those is no name)
    let to: String = to.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(crate::slideshow_ui::MAX_NAME_CHARS).collect();
    if to.is_empty() {
        return Err("missing `to` (the new name)".into());
    }
    let clash = builtin_templates()
        .iter()
        .chain(app.ui.slides.templates.iter())
        .any(|t| t.name.eq_ignore_ascii_case(&to) && !t.name.eq_ignore_ascii_case(&name));
    if clash {
        return Err(format!("a template named {to} already exists"));
    }
    let t =
        app.ui.slides.templates.iter_mut().find(|t| t.name.eq_ignore_ascii_case(&name)).ok_or_else(|| format!("no user template named {name}"))?;
    t.name = to.clone();
    if app.ui.slides.template.eq_ignore_ascii_case(&name) {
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

/// What names the library open now in `legacy_migrated_libraries` (its folder; an unsaved session's is empty).
pub(crate) fn library_key(app: &LccApp) -> Option<String> {
    library_ready(app).then(|| app.session.library.as_ref().map(|l| l.dir.display().to_string()).unwrap_or_default())
}

/// How many libraries are remembered as brought over (the oldest are forgotten past this).
const MAX_REMEMBERED_LIBRARIES: usize = 256;
/// Most lines of "not brought over" kept for the user.
const MAX_REPORT_LINES: usize = 200;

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

/// What a folder of old template files left out, as lines in the user's language.
fn folder_lines(r: &legacy::FolderRead) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(e) = &r.list_error {
        out.push(crate::i18n::tr_format!("The earlier templates folder could not be listed: {e}", e = e));
    }
    if r.scan_truncated {
        out.push(crate::i18n::tr("Only the first entries of the earlier templates folder were looked at").to_string());
    }
    if r.unreadable_entries > 0 {
        out.push(crate::i18n::tr_format!("{n} entries of the earlier templates folder could not be read", n = r.unreadable_entries));
    }
    if r.files_over_cap > 0 {
        out.push(crate::i18n::tr_format!("{n} earlier template files were left out (the first ones were read)", n = r.files_over_cap));
    }
    for p in &r.problems {
        out.push(crate::i18n::tr_format!("An earlier template file was left out: {problem}", problem = p));
    }
    out
}

/// What the retired slideshow settings left (the open library's or app store's playback, layout,
/// overlays and titles; `<settings>/slideshow-templates/*.json`) becomes user templates in the
/// "Imported" folder; the earlier library settings also become the module's settings while those
/// were never changed. The old files are left as they are.
///
/// Runs from every way into the Slideshow (its commands, opening the module, `view.slideshow`),
/// and never before a library is loaded (the old settings name photos by id). Each library is
/// brought over once, when it is open (`legacy_migrated_libraries`); the template folder, which
/// belongs to the app, once. What did not carry over (the module has no equivalent) or could not
/// be read is shown to the user: a message, the module's template column and `slideshow.get`
/// (`earlierSettingsNotes`), and logged. Nothing here is fatal.
pub(crate) fn migrate_legacy(app: &mut LccApp) {
    let Some(key) = library_key(app) else { return };
    let sections_due = !app.ui.slides.legacy_migrated_libraries.contains(&key);
    let folder_due = !app.ui.slides.legacy_migrated;
    if !sections_due && !folder_due {
        return;
    }
    if sections_due {
        let list = &mut app.ui.slides.legacy_migrated_libraries;
        list.push(key);
        if list.len() > MAX_REMEMBERED_LIBRARIES {
            list.remove(0);
        }
    }
    app.ui.slides.legacy_migrated = true;
    let old = app.session.legacy_slideshow.clone();
    // read first (the photo lookup borrows the catalog), then add
    let (earlier, folder) = {
        let catalog = &app.session.catalog;
        let photo_file = |id: u64| file_of(catalog, id);
        let sections = OldSections {
            playback: old.playback.as_ref(),
            layout: old.layout.as_ref(),
            overlays: old.overlays.as_ref(),
            titles: old.titles.as_ref(),
        };
        let earlier = (sections_due && !sections.is_empty()).then(|| legacy::settings_from_noted(&sections, &photo_file));
        let folder = old.templates_dir.as_deref().filter(|_| folder_due).map(|dir| legacy::read_template_folder_noted(dir, &photo_file));
        (earlier, folder)
    };
    let mut added = Vec::new();
    let mut report: Vec<String> = Vec::new();
    if let Some((settings, notes)) = earlier {
        if app.ui.slides.settings == Settings::default() {
            app.ui.slides.settings = settings.clone();
        }
        report.extend(notes.iter().map(|n| note_line(EARLIER_SETTINGS, n)));
        match add_template(app, Template { name: EARLIER_SETTINGS.into(), folder: Some(IMPORTED_FOLDER.into()), settings }) {
            Ok(n) => added.push(n),
            Err(e) => report.push(crate::i18n::tr_format!("The earlier slideshow settings were not kept as a template: {e}", e = e)),
        }
    }
    if let Some(read) = folder {
        report.extend(folder_lines(&read));
        for log_line in read.problem_lines(old.templates_dir.as_deref().unwrap_or(std::path::Path::new(""))) {
            log::warn!("slideshow: an earlier template was left out: {log_line}");
        }
        let mut templates = read.templates.into_iter();
        for imported in templates.by_ref() {
            let legacy::Imported { mut template, notes } = imported;
            template.folder = Some(IMPORTED_FOLDER.into());
            match add_template(app, template) {
                Ok(n) => {
                    report.extend(notes.iter().map(|x| note_line(&n, x)));
                    added.push(n);
                }
                Err(e) => {
                    // no room for this one nor the rest: say how many were left out
                    let rest = templates.count() + 1;
                    log::warn!("slideshow: earlier templates were left out: {e}");
                    report.push(crate::i18n::tr_format!("{n} earlier templates were left out: there is no room for more user templates", n = rest));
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
        for line in &report {
            log::warn!("slideshow: earlier settings: {line}");
        }
        let n = report.len();
        let slides = &mut app.ui.slides;
        slides.legacy_report.extend(report);
        slides.legacy_report.truncate(MAX_REPORT_LINES);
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
