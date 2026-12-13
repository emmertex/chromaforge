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
use lcc_classic_slideshow::legacy::{self, OldSections};
use lcc_classic_slideshow::request::{self, ExportRequest, ExportRun, Kind};
use lcc_classic_slideshow::{Settings, Template, builtin_templates};
use serde_json::{Value, json};

use crate::LccApp;
use crate::slideshow_ui::{Playing, all_templates, now, photos, plate_text, state_json, stop};

/// The folder template files migrated from the retired settings are put in.
pub const IMPORTED_FOLDER: &str = "Imported";
/// The user template the retired library settings become.
pub const EARLIER_SETTINGS: &str = "Earlier Slideshow Settings";

/// A slideshow is playing full screen (the module's Play, or the impromptu show).
pub fn full_screen_playing(app: &LccApp) -> bool {
    app.ui.slides.playing.as_ref().is_some_and(|p| p.full)
}

/// `view.slideshow {interval?, seed?, ids?}`: the photos in view (or `ids`) full screen with the
/// Slideshow module's settings, from the active photo on, wherever the app is.
pub fn impromptu(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let mut settings = app.ui.slides.settings.clone();
    match p.get("interval").or_else(|| p.get("slideSecs")) {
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
        Some(ids) => ids.into_iter().filter(|i| app.session.catalog.photo(*i).is_some()).collect(),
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
    let _ = app.session.end_interaction();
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

/// The activity row's label for an export of `kind`.
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Jpeg => "Exporting JPEG slideshow",
        Kind::Pdf => "Exporting PDF slideshow",
        Kind::Video(_) => "Exporting slideshow video",
    }
}

/// Start (or with `wait`, run here) the export `req` asks for, with the module's photos and
/// settings unless it names its own. One export at a time.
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
    let job = req.prepare(&mut app.session, &ids, &settings, &plate, &default_name)?;
    let frames = job.len();
    let warning = job.warning().map(str::to_string);
    let (w, h) = req.size.pixels(&settings);
    let cancel = Arc::new(AtomicBool::new(false));
    let kind = req.kind;
    let mut reply = json!({"format": kind.id(), "dir": req.dir.display().to_string(), "slides": ids.len(), "frames": frames,
        "width": w, "height": h, "music": warning});
    if req.wait {
        let guard = app.session.activity.start("export", label(kind), lcc_engine::activity::Cancel::Flag(cancel.clone()));
        let run = Arc::new(ExportRun::new(guard.id(), kind, &req.dir, frames, cancel));
        app.ui.slides.export_run = Some(run.clone());
        let r = run.run(job, &|k, n, l| {
            guard.progress(k as u64, n as u64);
            guard.detail(l);
        });
        drop(guard);
        app.ui.slides.export_last = Some(r.clone().unwrap_or_else(|e| json!({"error": e})));
        return r;
    }
    // the run is shared by the worker and exportStatus; the row's id is set once it exists
    let run = Arc::new(ExportRun::new(0, kind, &req.dir, frames, cancel.clone()));
    let worker = run.clone();
    let dir = req.dir.display().to_string();
    app.ui.slides.export_busy = true;
    app.ui.slides.export_status = Some(crate::i18n::tr("Exporting…").to_string());
    let started = crate::tasks::spawn_tracked_id(
        app,
        label(kind),
        "export",
        cancel,
        move |handle| {
            worker.run(job, &|k, n, l| {
                handle.progress(k as u64, n as u64);
                handle.detail(l);
            })
        },
        move |app, ctx, r: Result<Value, String>| {
            app.ui.slides.export_busy = false;
            match r {
                Ok(v) => {
                    let n = v.get("files").and_then(Value::as_array).map_or(0, Vec::len);
                    let msg = match kind {
                        Kind::Pdf => crate::i18n::tr_format!("PDF in {dir}", dir = dir),
                        Kind::Video(_) => crate::i18n::tr_format!("Video in {dir}", dir = dir),
                        Kind::Jpeg => crate::i18n::tr_format!("{n} JPEGs in {dir}", n = n, dir = dir),
                    };
                    app.toast(ctx, msg.clone());
                    app.ui.slides.export_status = Some(msg);
                    app.ui.slides.export_last = Some(v);
                }
                Err(e) => {
                    app.ui.slides.export_status = Some(e.clone());
                    app.ui.slides.export_last = Some(json!({"error": e}));
                    app.toast_error(ctx, e);
                }
            }
        },
    );
    let task = match started {
        Ok(id) => id,
        Err(e) => {
            app.ui.slides.export_busy = false;
            return Err(e);
        }
    };
    run.set_task_id(task);
    app.ui.slides.export_run = Some(run);
    set(&mut reply, "taskId", json!(task));
    set(&mut reply, "background", json!(true));
    Ok(reply)
}

/// `slideshow.exportStatus`: the last export, or `{running: false}`.
pub(crate) fn export_status(app: &LccApp) -> Value {
    app.ui.slides.export_run.as_ref().map_or_else(|| json!({"running": false}), |r| r.json())
}

// ----------------------------------------------------------------------------------- render slide

/// `slideshow.renderSlide`: one slide (or a title screen) composed as export composes it, as a PNG.
pub(crate) fn render_slide(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let req = request::parse_slide(p)?;
    let base = match &req.template {
        Some(n) => all_templates(app)
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(n))
            .map(|t| t.settings)
            .ok_or_else(|| format!("no template named {n}"))?,
        None => app.ui.slides.settings.clone(),
    };
    let settings = match &req.settings {
        Some(patch) => base.patched(patch)?,
        None => base.sanitized(),
    };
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
    if app.ui.slides.templates.len() >= legacy::MAX_FILES {
        return Err(format!("at most {} user templates", legacy::MAX_FILES));
    }
    t.name = unused_name(app, &t.name);
    t.settings = t.settings.sanitized();
    let name = t.name.clone();
    app.ui.slides.templates.push(t);
    crate::slideshow_ui::tidy_folders(app);
    Ok(name)
}

/// `slideshow.importTemplate {path}`: a template file (exported here, or one the retired settings saved).
pub(crate) fn import_template(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).ok_or("missing `path` (a template .json file)")?;
    let t = legacy::read_template(std::path::Path::new(path))?;
    let asked = t.name.clone();
    let name = add_template(app, t)?;
    let mut out = state_json(app);
    set(&mut out, "renamed", json!(name != asked));
    set(&mut out, "imported", json!(name));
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
    let to = p.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).ok_or("missing `to` (the new name)")?;
    let to: String = to.chars().filter(|c| !c.is_control()).take(80).collect();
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

/// Once: what the retired slideshow settings left (the library's or app store's playback, layout,
/// overlays and titles; `<settings>/slideshow-templates/*.json`) becomes user templates in the
/// "Imported" folder; the earlier library settings also become the module's settings while those
/// were never changed. The old files are left as they are; problems are logged, never fatal.
pub(crate) fn migrate_legacy(app: &mut LccApp) {
    if app.ui.slides.legacy_migrated {
        return;
    }
    app.ui.slides.legacy_migrated = true;
    let old = app.session.legacy_slideshow.clone();
    let mut added = Vec::new();
    let sections =
        OldSections { playback: old.playback.as_ref(), layout: old.layout.as_ref(), overlays: old.overlays.as_ref(), titles: old.titles.as_ref() };
    if !sections.is_empty() {
        let catalog = &app.session.catalog;
        let file_of = |id: u64| match catalog.photo(PhotoId(id)).map(|p| p.source.clone()) {
            Some(lcc_catalog::Source::File { path }) => Some(path),
            _ => None,
        };
        let settings = legacy::settings_from(&sections, &file_of);
        if app.ui.slides.settings == Settings::default() {
            app.ui.slides.settings = settings.clone();
        }
        match add_template(app, Template { name: EARLIER_SETTINGS.into(), folder: Some(IMPORTED_FOLDER.into()), settings }) {
            Ok(n) => added.push(n),
            Err(e) => log::warn!("slideshow: the earlier slideshow settings were not kept: {e}"),
        }
    }
    if let Some(dir) = old.templates_dir.as_deref() {
        let (templates, problems) = legacy::read_template_folder(dir);
        for p in problems {
            log::warn!("slideshow: an earlier template was left out: {p}");
        }
        for mut t in templates {
            t.folder = Some(IMPORTED_FOLDER.into());
            match add_template(app, t) {
                Ok(n) => added.push(n),
                Err(e) => {
                    log::warn!("slideshow: earlier templates were left out: {e}");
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
}

/// `v[key] = value` for a reply object (a reply that is not one is left alone).
fn set(v: &mut Value, key: &str, value: Value) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.into(), value);
    }
}
