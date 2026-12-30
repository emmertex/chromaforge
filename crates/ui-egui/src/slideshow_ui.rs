use crate::popup_typeahead::PopupItems;
use std::cell::RefCell;

use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, pos2, vec2};
use lcc_catalog::{Flag, PhotoId};
use lcc_classic_slideshow::compose::{Geometry, geometry};
use lcc_classic_slideshow::settings::{
    Anchor, Aspect, MAX_OVERLAY_CHARS, MAX_TEXT_OVERLAYS, MAX_TRACKS, TextOverlay, TitleScreen, find_template, normalized_template_name,
    template_name_taken, template_names_match,
};
use lcc_classic_slideshow::timeline::{Plan, Segment, pan_zoom};
use lcc_classic_slideshow::tokens::{MORE_TOKENS, SlideInfo, TOKENS, expand};
use lcc_classic_slideshow::{SavedSlideshow, Settings, Template, builtin_templates};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::command_error::CommandError;
use crate::module::PanelId;
use crate::render::Slot;
use crate::theme::Tokens;
use crate::widgets::register;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UsePhotos {
    #[default]
    All,
    Selected,
    Flagged,
}

/// The backdrop picture as a texture, or why it cannot be used. Read by the export's own reader
/// ([`lcc_classic_slideshow::export::load_background`]: a regular file of at most
/// [`lcc_classic_slideshow::export::MAX_BACKDROP_BYTES`], nothing else), and the answer kept per path
/// for the session, a failure too: a picture the export refuses is a picture the preview says it
/// cannot use, not one it quietly leaves out.
fn backdrop_texture(ctx: &egui::Context, path: &str) -> Result<Option<egui::TextureHandle>, String> {
    let path = path.trim();
    if path.is_empty() {
        return Ok(None);
    }
    let key = egui::Id::new(("slideshow-backdrop", path.to_string()));
    if let Some(cached) = ctx.data(|d| d.get_temp::<Result<egui::TextureHandle, String>>(key)) {
        return cached.map(Some);
    }
    let tex = lcc_classic_slideshow::export::load_background(path).map(|img| {
        let pixels = img.data.iter().map(|c| Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])).collect();
        let size = [img.width, img.height];
        let color = egui::ColorImage { size, source_size: vec2(size[0] as f32, size[1] as f32), pixels };
        ctx.load_texture("slideshow-backdrop", color, egui::TextureOptions::LINEAR)
    });
    ctx.data_mut(|d| d.insert_temp(key, tex.clone()));
    tex.map(Some)
}

#[cfg(test)]
pub(crate) fn backdrop_texture_for_test(ctx: &egui::Context, path: &str) -> Result<Option<egui::TextureHandle>, String> {
    backdrop_texture(ctx, path)
}

#[derive(Clone, Debug)]
pub struct Playing {
    pub plan: Plan,
    pub photos: Vec<PhotoId>,

    pub start: f64,
    pub paused_at: Option<f64>,

    pub full: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SlideshowState {
    pub settings: Settings,

    pub templates: Vec<Template>,

    pub template_folders: Vec<String>,

    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved: Vec<SavedSlideshow>,

    pub template: String,
    pub use_photos: UsePhotos,

    pub open: Option<String>,

    pub open_id: Option<u64>,
    #[serde(skip)]
    pub playing: Option<Playing>,

    #[serde(skip)]
    pub export_status: Option<String>,

    #[serde(skip)]
    pub export_busy: bool,

    /// Photos a playing show has asked to render ([`crate::render::Slot::Show`]).
    #[serde(skip)]
    pub shown: Vec<PhotoId>,

    /// The last `slideshow.export` (any export of the module), for `slideshow.exportStatus`.
    #[serde(skip)]
    pub export_run: Option<std::sync::Arc<lcc_classic_slideshow::request::ExportRun>>,

    /// The retired slideshow template folder (`<settings>/slideshow-templates`) has been read and
    /// brought over (once; #2065).
    pub legacy_migrated: bool,

    /// What of the retired slideshow settings has been brought over, each once: a section (`playback`,
    /// `layout`, `overlays`, `titles`) of the app store's place
    /// ([`lcc_engine::slideshow_legacy::STORE_SOURCE_KEY`], shared by every library on it) or of a
    /// library's own (its folder), as `<place>\u{1f}<section>`; or, as an earlier build marked it, a
    /// whole library by its folder (see [`crate::slideshow_show::migrate_legacy`]).
    pub legacy_migrated_libraries: Vec<String>,

    /// How `legacy_migrated_libraries` was decided: set once the sources are keyed as above. Before
    /// it, an earlier build's marks (a library's folder, which then covered the store's sections too)
    /// are read as covering the store.
    pub legacy_sources_keyed: bool,

    /// What the move of the retired settings could not bring over or keep, typed (worded in the user's
    /// language when it is shown, in the module's template column and `slideshow.get`). Kept across
    /// restarts: it is the only record of what the old settings held that this version does not.
    #[serde(deserialize_with = "crate::slideshow_show::lenient_issues")]
    pub legacy_report: Vec<crate::slideshow_show::LegacyIssue>,

    /// Why the old saved slideshows could not move into the catalog yet (logged once per cause).
    #[serde(skip)]
    pub saved_error: Option<String>,

    /// The library (its generation) whose retired settings were last looked at with nothing left to
    /// bring over: the module's frames do not look again until another library opens.
    #[serde(skip)]
    pub legacy_checked: Option<u64>,

    /// The library whose saved slideshows failed to move, and how many passes failed: the move is
    /// tried [`MAX_SAVED_PASSES`] times for it, not on every frame.
    #[serde(skip)]
    pub saved_failures: Option<(String, u8)>,
}

thread_local! {

    static PLAYER: RefCell<Option<lcc_classic_slideshow::music::Player>> = const { RefCell::new(None) };
}

pub fn is_command(id: &str) -> bool {
    id.starts_with("slideshow.")
}

pub fn photos(app: &mut LccApp) -> Vec<PhotoId> {
    if let Some(id) = app.ui.slides.open_id
        && let Some(a) = app.session.catalog.album(lcc_catalog::AlbumId(id)).filter(|a| a.creation.is_some())
    {
        let ids: Vec<PhotoId> = a.photos.iter().copied().filter(|i| app.session.catalog.photo(*i).is_some()).collect();
        return ids;
    }
    let visible = app.session.visible_cloned();
    match app.ui.slides.use_photos {
        UsePhotos::All => visible,
        UsePhotos::Selected => {
            let sel = app.session.selection.ids.clone();
            let v: Vec<PhotoId> = visible.iter().copied().filter(|i| sel.contains(i)).collect();
            if v.is_empty() { visible } else { v }
        }
        UsePhotos::Flagged => visible.into_iter().filter(|i| app.session.catalog.photo(*i).is_some_and(|p| p.flag == Flag::Pick)).collect(),
    }
}

pub(crate) fn plate_text(app: &LccApp) -> String {
    let t = app.ui.identity_plate.text.trim();
    if t.is_empty() { lcc_brand::DISPLAY_NAME.to_string() } else { t.to_string() }
}

pub(crate) fn tidy_folders(app: &mut LccApp) {
    let s = &mut app.ui.slides;
    lcc_engine::template_folders::tidy_folders(&mut s.template_folders, &mut s.templates);
}

const TEMPLATE_CMDS: crate::template_browser::Cmds = crate::template_browser::Cmds {
    apply: "slideshow.applyTemplate",
    delete: "slideshow.deleteTemplate",
    move_to: "slideshow.moveTemplate",
    create_folder: "slideshow.createTemplateFolder",
    rename_folder: "slideshow.renameTemplateFolder",
    delete_folder: "slideshow.deleteTemplateFolder",
};

pub(crate) fn all_templates(app: &LccApp) -> Vec<Template> {
    let mut v = builtin_templates();
    v.extend(app.ui.slides.templates.iter().cloned());
    v
}

/// The `name` of a command: [`normalized_template_name`], the one rule for every template name (control
/// characters dropped, trimmed, cut at [`lcc_classic_slideshow::settings::MAX_NAME_CHARS`]); saved
/// slideshows are named by it too.
pub(crate) fn name_param(p: &Value) -> Result<String, String> {
    p.get("name").and_then(Value::as_str).and_then(normalized_template_name).ok_or_else(|| "missing name".to_string())
}

/// Whether `name` is a built-in template's or a user template's (any case), not counting the user template
/// `renaming`. The one "is it taken" every command asks, and the toolbar's naming.
pub(crate) fn template_name_in_use(app: &LccApp, name: &str, renaming: Option<&str>) -> bool {
    template_name_taken(&builtin_templates(), name, None) || template_name_taken(&app.ui.slides.templates, name, renaming)
}

/// `name`, or `name (2)`, `name (3)`… — the first no template has.
pub(crate) fn free_template_name(app: &LccApp, name: &str) -> String {
    lcc_engine::cmd::metadata_files::free_name(name, |n| template_name_in_use(app, n, None))
}

/// The index of the user template `name` names ([`find_template`]: exact, then any case; two of the
/// name are an error naming their folders), `None` when there is none.
pub(crate) fn user_template_index(app: &LccApp, name: &str) -> Result<Option<usize>, String> {
    let list = &app.ui.slides.templates;
    match find_template(list, name) {
        Ok(found) => Ok(list.iter().position(|t| std::ptr::eq(t, found))),
        Err(e) if list.iter().any(|t| template_names_match(&t.name, name)) => Err(e),
        Err(_) => Ok(None),
    }
}

/// Whether the Save Template button replaces the applied template: the box (as the command reads
/// it) names the applied template, which is one of the user's. Any other name that is taken is
/// refused by the command, never overwritten.
pub(crate) fn save_replaces_applied(templates: &[Template], applied: &str, draft: &str) -> bool {
    normalized_template_name(draft).is_some_and(|n| template_names_match(&n, applied) && template_name_taken(templates, &n, None))
}

/// The Save Template button: the module's settings under the name in the box, over the applied
/// template when that is the name, otherwise as a new one.
pub(crate) fn save_template_from_box(app: &mut LccApp, draft: &str) -> Result<Value, String> {
    let replace = save_replaces_applied(&app.ui.slides.templates, &app.ui.slides.template, draft);
    app.run("slideshow.saveTemplate", json!({"name": draft, "replace": replace}))
}

fn saved_list(app: &LccApp) -> Vec<lcc_engine::creations::SavedCreation> {
    lcc_engine::creations::creations_of(&app.session, Some(lcc_layout::CreationKind::Slideshow))
}

/// How many passes that fail to move a library's old saved slideshows into its catalog are tried before the
/// move waits for the next start (or another library): a catalog that refuses saves (read-only, a full disk)
/// is not asked again on every frame and every command.
pub(crate) const MAX_SAVED_PASSES: u8 = 3;

/// Move the saved slideshows an older state file kept into the catalog (once they are saved there).
/// Nothing leaves the old list until its catalog entry exists: with no library open, or a save that
/// fails, the entry stays (listed in the module's Saved Slideshows column as not moved yet) and is tried
/// again, at most [`MAX_SAVED_PASSES`] times for a library; a blank name becomes "Saved Slideshow" and a
/// taken one "(2)", as templates are renamed, and one already there with the same photos is the earlier
/// move and is not repeated. The first failure is told once (a message and the log).
pub(crate) fn migrate_saved(app: &mut LccApp) {
    migrate_saved_with(app, &mut |app, name, s| {
        app.run("creation.save", json!({"kind": "slideshow", "name": name, "settings": s.settings, "ids": s.photos})).map(|_| ())
    });
}

/// [`migrate_saved`] with the way an entry is saved (a test makes it fail).
pub(crate) fn migrate_saved_with(app: &mut LccApp, save: &mut dyn FnMut(&mut LccApp, &str, &SavedSlideshow) -> Result<(), String>) {
    if app.ui.slides.saved.is_empty() || !crate::slideshow_show::library_ready(app) {
        return;
    }
    let key = crate::slideshow_show::library_key(app).unwrap_or_default();
    if matches!(&app.ui.slides.saved_failures, Some((k, n)) if *k == key && *n >= MAX_SAVED_PASSES) {
        return;
    }
    let old = std::mem::take(&mut app.ui.slides.saved);
    let mut left = Vec::new();
    let mut first_error: Option<String> = None;
    for s in old {
        let name = if s.name.trim().is_empty() { "Saved Slideshow".to_string() } else { s.name.trim().to_string() };
        let photos: Vec<PhotoId> = s.photos.iter().map(|i| PhotoId(*i)).collect();
        if let Some(there) = lcc_engine::creations::find_creation(&app.session, lcc_layout::CreationKind::Slideshow, &name)
            && there.photos == photos
        {
            continue;
        }
        let name = lcc_engine::cmd::metadata_files::free_name(&name, |n| {
            lcc_engine::creations::find_creation(&app.session, lcc_layout::CreationKind::Slideshow, n).is_some()
        });
        if let Err(e) = save(app, &name, &s) {
            log::warn!("saved slideshow {:?} could not move into the catalog (it is kept and tried again): {e}", s.name);
            first_error.get_or_insert(e);
            left.push(s);
        }
    }
    app.ui.slides.saved = left;
    let Some(why) = first_error else {
        app.ui.slides.saved_error = None;
        app.ui.slides.saved_failures = None;
        return;
    };
    let passes = match app.ui.slides.saved_failures.take() {
        Some((k, n)) if k == key => n.saturating_add(1),
        _ => 1,
    };
    app.ui.slides.saved_failures = Some((key, passes));
    // told once per cause (a message and the log), not on every pass
    if app.ui.slides.saved_error.as_deref() != Some(why.as_str()) {
        let n = app.ui.slides.saved.len();
        let text = crate::i18n::tr_format!(
            "{n} saved slideshows could not be moved into the catalog yet; they stay listed in the Slideshow module and are tried again later: {e}",
            n = n,
            e = why
        );
        let at = now(app);
        app.ui.show_toast(crate::Toast::new(crate::ToastKind::Message, text, at));
        app.ui.slides.saved_error = Some(why);
    }
    if passes >= MAX_SAVED_PASSES {
        log::warn!(
            "saved slideshows: moving them into the catalog failed {passes} times; they stay listed and are tried again when the app starts or another library opens"
        );
    }
}

fn open_saved(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let list = saved_list(app);
    let found = match p.get("id").and_then(Value::as_u64) {
        Some(id) => list.into_iter().find(|c| c.id.0 == id),
        None => {
            let name = name_param(p)?;
            list.into_iter().find(|c| c.name.eq_ignore_ascii_case(&name))
        }
    };
    let c = found.ok_or("no such saved slideshow")?;
    let settings: Settings = serde_json::from_value(c.settings.clone()).unwrap_or_default();
    app.ui.slides.settings = settings.sanitized();
    app.ui.slides.open = Some(c.name);
    app.ui.slides.open_id = Some(c.id.0);
    Ok(state_json(app))
}

pub(crate) fn state_json(app: &mut LccApp) -> Value {
    let photos = photos(app).len();
    let s = &app.ui.slides;
    json!({
        "settings": s.settings,
        "template": s.template,
        "templates": all_templates(app).iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "templateFolders": crate::template_browser::listing(&s.template_folders, &s.templates),
        "saved": saved_list(app).iter().map(|x| json!({"id": x.id.0, "name": x.name, "photos": x.photos.len()})).collect::<Vec<_>>(),
        "open": s.open,
        "openId": s.open_id,
        "usePhotos": s.use_photos,
        "photos": photos,
        "playing": s.playing.as_ref().map(|p| json!({"full": p.full, "paused": p.paused_at.is_some(), "slides": p.plan.segments.len()})),
        "canPlayMusic": lcc_classic_slideshow::music::CAN_PLAY,
        // what the earlier settings left behind that did not come over (in the user's language, and
        // typed), and the saved slideshows still waiting to move into the catalog
        "earlierSettingsNotes": s.legacy_report.iter().map(crate::slideshow_show::issue_text).collect::<Vec<_>>(),
        "earlierSettingsIssues": s.legacy_report,
        "savedPending": s.saved.len(),
        "savedPendingNames": s.saved.iter().map(|x| x.name.clone()).collect::<Vec<_>>(),
    })
}

pub(crate) fn now(app: &LccApp) -> f64 {
    app.tasks.repaint.as_ref().map_or(0.0, |c| c.input(|i| i.time))
}

pub(crate) fn stop(app: &mut LccApp) {
    app.ui.slides.playing = None;
    PLAYER.with(|p| p.borrow_mut().take());
    release_show(app, &[]);
}

/// Render `id` for a playing show at `long` pixels (its slide's cell, more with pan and zoom),
/// once per size: [`Slot::Show`].
fn request_show(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, long: usize, s: &Settings, priority: u32) {
    let zoom = if s.playback.pan_zoom { 1.0 + 0.3 * s.playback.pan_zoom_amount.clamp(0.0, 1.0) } else { 1.0 };
    let side = crate::panels::detail::texture_side(ctx).clamp(64, 8192);
    let long = ((long as f32 * zoom) as usize).clamp(64, side);
    if !app.ui.slides.shown.contains(&id) {
        app.ui.slides.shown.push(id);
    }
    if let Some(job) = app.session.loupe_job(id, long, long, true)
        && app.renderer.textures.get(&Slot::Show(id)).is_none_or(|t| t.stale || t.key != job.key)
        && !app.renderer.is_pending(Slot::Show(id))
    {
        app.renderer.request(Slot::Show(id), job, priority);
    }
}

/// Drop the show's renders other than `keep`'s (the show moved on, or ended).
fn release_show(app: &mut LccApp, keep: &[PhotoId]) {
    let gone: Vec<PhotoId> = app.ui.slides.shown.iter().copied().filter(|id| !keep.contains(id)).collect();
    for id in gone {
        app.renderer.forget(Slot::Show(id));
    }
    app.ui.slides.shown.retain(|id| keep.contains(id));
}

pub(crate) fn start_music(app: &mut LccApp, repeat: bool) -> Option<String> {
    let m = app.ui.slides.settings.music.clone();
    if !m.enabled || m.tracks.is_empty() {
        return None;
    }
    if !lcc_classic_slideshow::music::CAN_PLAY {
        return Some("this build plays slideshows without sound".into());
    }
    if let Err(e) = lcc_classic_slideshow::music::check_total(&m.tracks) {
        return Some(e);
    }
    let mut all = lcc_classic_slideshow::music::Audio::default();
    for t in &m.tracks {
        match lcc_classic_slideshow::music::decode(std::path::Path::new(t)) {
            Ok(a) if all.rate == 0 || a.rate == all.rate => {
                all.rate = a.rate;
                all.samples.extend(a.samples);
            }
            Ok(_) => return Some(format!("{t}: a different sample rate than the first track (skipped)")),
            Err(e) => return Some(e),
        }
    }
    lcc_classic_slideshow::music::mix(&mut all.samples, m.volume, m.balance);
    match lcc_classic_slideshow::music::Player::play(all, repeat) {
        Ok(p) => {
            PLAYER.with(|slot| *slot.borrow_mut() = Some(p));
            None
        }
        Err(e) => Some(e),
    }
}

fn play(app: &mut LccApp, full: bool) -> Result<Value, String> {
    let ids = photos(app);
    let s = app.ui.slides.settings.clone();
    let seed = (now(app) * 1000.0) as u64 ^ ids.len() as u64;
    crate::slideshow_show::play_ids(app, ids, &s, seed, full)
}

fn step(app: &mut LccApp, delta: i64) -> Result<Value, String> {
    let t = now(app);
    let p = app.ui.slides.playing.as_mut().ok_or("no slideshow is playing")?;
    let at = p.paused_at.unwrap_or(t) - p.start;
    let n = p.plan.segments.len() as i64;
    let k = p.plan.frame_at(at).map_or(0, |f| f.index as i64);
    let to = if p.plan.repeat { (k + delta).rem_euclid(n.max(1)) } else { (k + delta).clamp(0, (n - 1).max(0)) };
    let target = p.plan.start_of(to as usize);
    p.start = p.paused_at.unwrap_or(t) - target;
    Ok(json!({"slide": to}))
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if !is_command(id) {
        return None;
    }
    Some(run_inner(app, id, p))
}

/// What every slideshow command begins with.
fn begin(app: &mut LccApp) {
    migrate_saved(app);
    crate::slideshow_show::migrate_legacy(app);
    tidy_folders(app);
}

/// The exports, which keep a refusal's figures (a person is shown them in a dialog: [`LccApp::run`]).
pub(crate) fn job_command(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, CommandError>> {
    if !is_command(id) {
        return None;
    }
    let r = export_job(app, id, p)?;
    Some(r)
}

fn export_job(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, CommandError>> {
    Some(match id {
        "slideshow.exportJpeg" => export(app, p, Out::Jpeg),
        "slideshow.exportPdf" => export(app, p, Out::Pdf),
        "slideshow.exportVideo" => export(app, p, Out::Video),
        "slideshow.export" => {
            lcc_classic_slideshow::request::parse_export(p).map_err(CommandError::from).and_then(|req| crate::slideshow_show::start_export(app, &req))
        }
        _ => return None,
    })
}

fn run_inner(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    begin(app);
    if let Some(r) = export_job(app, id, p) {
        return r.map_err(|e| e.message);
    }
    match id {
        "slideshow.get" => Ok(state_json(app)),
        "slideshow.set" => {
            if let Some(u) = p.get("usePhotos") {
                app.ui.slides.use_photos = serde_json::from_value(u.clone()).map_err(|_| "usePhotos: all|selected|flagged")?;
            }
            let mut patch = p.clone();
            if let Some(o) = patch.as_object_mut() {
                o.remove("usePhotos");
            }
            app.ui.slides.settings = app.ui.slides.settings.patched(&patch)?;
            Ok(state_json(app))
        }
        "slideshow.toggleGuides" => {
            let on = !app.ui.slides.settings.layout.show_guides;
            app.ui.slides.settings = app.ui.slides.settings.patched(&json!({"layout": {"showGuides": on}}))?;
            Ok(state_json(app))
        }
        "slideshow.reset" => {
            app.ui.slides.settings = Settings::default();
            app.ui.slides.template = "Default".into();
            Ok(state_json(app))
        }
        "slideshow.applyTemplate" => {
            let name = name_param(p)?;
            // the same lookup a request's `template` uses: the exact name, else any case, and two of a name are refused
            let all = all_templates(app);
            let t = find_template(&all, &name)?;
            let (settings, name) = (t.settings.clone().sanitized(), t.name.clone());
            app.ui.slides.settings = settings;
            app.ui.slides.template = name;
            Ok(state_json(app))
        }
        "slideshow.saveTemplate" => save_template(app, p),
        "slideshow.createTemplateFolder" | "slideshow.renameTemplateFolder" | "slideshow.deleteTemplateFolder" | "slideshow.moveTemplate" => {
            let op = match id {
                "slideshow.createTemplateFolder" => "create",
                "slideshow.renameTemplateFolder" => "rename",
                "slideshow.deleteTemplateFolder" => "delete",
                _ => "move",
            };
            let s = &mut app.ui.slides;
            crate::template_browser::folder_command(op, &mut s.template_folders, &mut s.templates, p)
        }
        "slideshow.deleteTemplate" => {
            let name = name_param(p)?;
            match user_template_index(app, &name)? {
                Some(at) => app.ui.slides.templates.remove(at),
                None if template_name_taken(&builtin_templates(), &name, None) => {
                    return Err(format!("{name} is a built-in template and cannot be deleted"));
                }
                None => return Err(format!("no user template named {name}")),
            };
            Ok(state_json(app))
        }
        "slideshow.saveSlideshow" => {
            let name = name_param(p)?;
            let ids: Vec<u64> = photos(app).into_iter().map(|i| i.0).collect();
            if ids.is_empty() {
                return Err("no photos to save in the slideshow".into());
            }

            let settings = serde_json::to_value(&app.ui.slides.settings).map_err(|e| e.to_string())?;
            let existing = lcc_engine::creations::find_creation(&app.session, lcc_layout::CreationKind::Slideshow, &name);
            let cid = match existing {
                Some(c) => {
                    app.run("creation.update", json!({"id": c.id.0, "settings": settings, "ids": ids}))?;
                    c.id.0
                }
                None => app
                    .run("creation.save", json!({"kind": "slideshow", "name": name, "settings": settings, "ids": ids}))?
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or("the slideshow was not saved")?,
            };
            app.ui.slides.open = Some(name);
            app.ui.slides.open_id = Some(cid);
            Ok(state_json(app))
        }
        "slideshow.openSaved" => open_saved(app, p),
        "slideshow.closeSaved" => {
            app.ui.slides.open = None;
            app.ui.slides.open_id = None;
            Ok(state_json(app))
        }
        "slideshow.deleteSaved" => {
            let c = match p.get("id").and_then(Value::as_u64) {
                Some(id) => saved_list(app).into_iter().find(|c| c.id.0 == id),
                None => {
                    let name = name_param(p)?;
                    saved_list(app).into_iter().find(|c| c.name.eq_ignore_ascii_case(&name))
                }
            };
            let c = c.ok_or("no such saved slideshow")?;
            app.run("album.delete", json!({"id": c.id.0}))?;
            if app.ui.slides.open_id == Some(c.id.0) {
                app.ui.slides.open = None;
                app.ui.slides.open_id = None;
            }
            Ok(state_json(app))
        }
        "slideshow.play" => play(app, true),
        "slideshow.preview" => play(app, false),
        "slideshow.stop" | "slideshow.end" => {
            stop(app);
            Ok(Value::Null)
        }
        "slideshow.pause" | "slideshow.togglePause" => {
            let t = now(app);
            let pl = app.ui.slides.playing.as_mut().ok_or("no slideshow is playing")?;
            match pl.paused_at.take() {
                Some(at) => pl.start += t - at,
                None => pl.paused_at = Some(t),
            }
            Ok(json!({"paused": pl.paused_at.is_some()}))
        }
        "slideshow.next" => step(app, 1),
        "slideshow.previous" => step(app, -1),
        "slideshow.addMusic" => {
            let path = p.get("path").and_then(Value::as_str).ok_or("missing path")?;
            let d = lcc_classic_slideshow::music::duration(std::path::Path::new(path))?;
            let m = &mut app.ui.slides.settings.music;
            if m.tracks.len() >= MAX_TRACKS {
                return Err(format!("a slideshow takes at most {MAX_TRACKS} tracks"));
            }
            m.tracks.push(path.to_string());
            m.enabled = true;
            Ok(json!({"seconds": d, "tracks": m.tracks}))
        }
        "slideshow.addText" => {
            let text = p
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or("missing `text` (tokens like {Caption} are filled per photo)")?;
            let texts = &mut app.ui.slides.settings.overlays.texts;
            if texts.len() >= MAX_TEXT_OVERLAYS {
                return Err(format!("a slide takes at most {MAX_TEXT_OVERLAYS} text overlays"));
            }
            texts.push(TextOverlay { text: text.chars().take(MAX_OVERLAY_CHARS).collect(), ..TextOverlay::default() });
            Ok(state_json(app))
        }
        "slideshow.clearMusic" => {
            app.ui.slides.settings.music.tracks.clear();
            Ok(state_json(app))
        }
        "slideshow.exportStatus" => Ok(crate::slideshow_show::export_status(app)),
        "slideshow.renderSlide" => crate::slideshow_show::render_slide(app, p),
        "slideshow.importTemplate" => crate::slideshow_show::import_template(app, p),
        "slideshow.exportTemplate" => crate::slideshow_show::export_template(app, p),
        "slideshow.renameTemplate" => crate::slideshow_show::rename_template(app, p),
        _ => Err(format!("unknown slideshow command: {id}")),
    }
}

/// `slideshow.saveTemplate {name, folder?, replace?}`: the module's settings as a user template. A name
/// that is a template's already (any case, built-in or yours) is refused: a built-in one always, one of
/// yours unless `replace` is true (the name typed in the module's box must not overwrite another
/// template's settings). At most [`crate::slideshow_show::MAX_USER_TEMPLATES`] are kept.
fn save_template(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let name = name_param(p)?;
    if template_name_taken(&builtin_templates(), &name, None) {
        return Err(format!("{name} is a built-in template; choose another name"));
    }
    let replace = match p.get("replace") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| format!("`replace` must be true or false, not {v}"))?,
    };
    let settings = app.ui.slides.settings.clone();
    let given = crate::template_browser::folder_param(&app.ui.slides.template_folders, p)?;
    let at = user_template_index(app, &name)?;
    let list = &mut app.ui.slides.templates;
    let saved = match at {
        Some(_) if !replace => {
            return Err(crate::i18n::tr_format!(
                "A template named {name} already exists: choose another name (a script can give `replace: true` to overwrite it)",
                name = name
            ));
        }
        Some(i) => {
            let t = list.get_mut(i).ok_or("the template is gone")?;
            t.settings = settings;
            if let Some(f) = given {
                t.folder = f;
            }
            t.name.clone()
        }
        None => {
            if list.len() >= crate::slideshow_show::MAX_USER_TEMPLATES {
                return Err(format!("at most {} user templates", crate::slideshow_show::MAX_USER_TEMPLATES));
            }
            list.push(Template { name: name.clone(), folder: given.flatten(), settings });
            name
        }
    };
    app.ui.slides.template = saved;
    Ok(state_json(app))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Out {
    Jpeg,
    Pdf,
    Video,
}

/// The toolbar's and menus' `slideshow.exportJpeg` / `exportPdf` / `exportVideo`: `slideshow.export`
/// with the format fixed. Every parameter `slideshow.export` takes is passed on as given (so a
/// misspelled one is refused there, once, by the one parser), except `format`: for a video it is
/// the codec (`h264` | `prores`, as `codec`), for the others it can only repeat what the command
/// makes. A `format` that says otherwise is refused ([`export_request`]). `size` is the long side in
/// pixels for all three, a video's too (it was a video's height before #2065). Without `dir` or
/// `path` a folder dialog asks.
fn export(app: &mut LccApp, p: &Value, out: Out) -> Result<Value, CommandError> {
    let id = match out {
        Out::Jpeg => "slideshow.exportJpeg",
        Out::Pdf => "slideshow.exportPdf",
        Out::Video => "slideshow.exportVideo",
    };
    let request = export_request(id, p, out)?;
    let given = |k: &str| request.get(k).and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty());
    if !given("dir") && !given("path") {
        let req = crate::pick::PickRequest::folder(crate::i18n::tr("Export Slideshow"));
        return match crate::pick::ask(app, id, p, "dir", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])) {
            crate::pick::Picked::Now(v) => match v.into_iter().next() {
                Some(d) => export(app, &crate::pick::with_answer(p, "dir", crate::pick::PickKind::Folder, &[d]), out),
                None => Ok(Value::Null),
            },
            crate::pick::Picked::Later => Ok(Value::Null),
            crate::pick::Picked::Unavailable => Err(format!("no folder dialog here: run {id} {{dir}}").into()),
        };
    }
    let req = lcc_classic_slideshow::request::parse_export(&request)?;
    crate::slideshow_show::start_export(app, &req)
}

/// The `slideshow.export` request a wrapper command stands for: `p` with `format` fixed to the
/// command's, and for a video the `format` given (`h264` | `prores`) as its `codec`. Refused, not
/// quietly dropped or overwritten: a `format` that is not the command's own (`exportPdf {format:
/// "jpeg"}`), a `format` and a `codec` that name different codecs, and parameters that are not an object.
pub(crate) fn export_request(id: &str, p: &Value, out: Out) -> Result<Value, String> {
    let mut q = match p {
        Value::Null => serde_json::Map::new(),
        Value::Object(o) => o.clone(),
        other => return Err(format!("{id}: parameters must be an object, not {other}")),
    };
    let given = match q.remove("format") {
        None | Some(Value::Null) => None,
        Some(Value::String(f)) => Some(f.trim().to_string()),
        Some(other) => return Err(format!("{id}: `format` must be text, not {other}")),
    };
    let says = |names: &[&str]| given.as_deref().is_none_or(|f| f.is_empty() || names.iter().any(|n| f.eq_ignore_ascii_case(n)));
    let (format, own) = match out {
        Out::Jpeg => ("jpeg", &["jpeg", "jpg"][..]),
        Out::Pdf => ("pdf", &["pdf"][..]),
        Out::Video => ("video", &["video", "movie"][..]),
    };
    match out {
        Out::Video => {
            // `format: "video"` repeats what the command makes; anything else names the codec
            if let Some(codec) = given.as_deref().filter(|f| !f.is_empty() && !says(own)) {
                match q.get("codec").and_then(Value::as_str).map(str::trim) {
                    Some(c) if !c.is_empty() && !c.eq_ignore_ascii_case(codec) => {
                        return Err(format!("{id}: `format` ({codec}) and `codec` ({c}) both name the codec and differ: give one"));
                    }
                    _ => {
                        q.insert("codec".into(), json!(codec));
                    }
                }
            }
        }
        _ if !says(own) => {
            let other = given.as_deref().unwrap_or_default();
            return Err(format!("{id} makes a {format} slideshow: `format` {other:?} conflicts (use slideshow.export, or leave `format` out)"));
        }
        _ => {}
    }
    q.insert("format".into(), json!(format));
    Ok(Value::Object(q))
}

fn c32(c: [u8; 3], a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], (a.clamp(0.0, 1.0) * 255.0) as u8)
}

fn to_rect(r: lcc_classic_slideshow::compose::Rect, at: Pos2) -> Rect {
    Rect::from_min_max(pos2(at.x + r.x0, at.y + r.y0), pos2(at.x + r.x1, at.y + r.y1))
}

fn align(a: Anchor) -> Align2 {
    match a {
        Anchor::TopLeft => Align2::LEFT_TOP,
        Anchor::Top => Align2::CENTER_TOP,
        Anchor::TopRight => Align2::RIGHT_TOP,
        Anchor::Left => Align2::LEFT_CENTER,
        Anchor::Center => Align2::CENTER_CENTER,
        Anchor::Right => Align2::RIGHT_CENTER,
        Anchor::BottomLeft => Align2::LEFT_BOTTOM,
        Anchor::Bottom => Align2::CENTER_BOTTOM,
        Anchor::BottomRight => Align2::RIGHT_BOTTOM,
    }
}

fn anchored_text(p: &egui::Painter, area: Rect, a: Anchor, inset: f32, text: &str, px: f32, col: Color32, shadow: bool) {
    if text.trim().is_empty() || px < 1.0 {
        return;
    }
    let al = align(a);
    let inner = area.shrink(inset);
    let x = match al.x() {
        egui::Align::Min => inner.left(),
        egui::Align::Center => inner.center().x,
        egui::Align::Max => inner.right(),
    };
    let y = match al.y() {
        egui::Align::Min => inner.top(),
        egui::Align::Center => inner.center().y,
        egui::Align::Max => inner.bottom(),
    };
    let font = egui::FontId::proportional(px);
    if shadow {
        p.text(pos2(x + px * 0.06, y + px * 0.06), al, text, font.clone(), Color32::from_black_alpha((col.a() as f32 * 0.6) as u8));
    }
    p.text(pos2(x, y), al, text, font, col);
}

fn star_shape(c: Pos2, r: f32, col: Color32) -> Vec<egui::Shape> {
    let pt = |i: usize, rr: f32| {
        let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
        pos2(c.x + rr * a.cos(), c.y + rr * a.sin())
    };
    let inner: Vec<Pos2> = (0..5).map(|k| pt(2 * k + 1, r * 0.42)).collect();
    let mut v = vec![egui::Shape::convex_polygon(inner.clone(), col, Stroke::NONE)];
    for (k, (&a, &b)) in inner.iter().cycle().skip(4).zip(&inner).enumerate() {
        let tip = pt(2 * k, r);
        v.push(egui::Shape::convex_polygon(vec![a, tip, b], col, Stroke::NONE));
    }
    v
}

fn paint_segment(app: &mut LccApp, ui: &egui::Ui, frame: Rect, seg: Segment, photos: &[PhotoId], progress: f32, alpha: f32, guides: bool) {
    let s = app.ui.slides.settings.clone();
    let p = ui.painter().with_clip_rect(frame);
    let short = frame.width().min(frame.height()).max(1.0);
    let title = |t: &TitleScreen, plate: &str| {
        p.rect_filled(frame, 0.0, c32(t.color, alpha));
        let text = if !t.text.trim().is_empty() {
            t.text.clone()
        } else if t.plate {
            plate.to_string()
        } else {
            String::new()
        };
        anchored_text(&p, frame, Anchor::Center, 0.0, &text, t.size * short, c32(t.text_color, alpha), false);
    };
    let plate = plate_text(app);
    let i = match seg {
        Segment::Intro => return title(&s.titles.intro, &plate),
        Segment::Ending => return title(&s.titles.ending, &plate),
        Segment::Slide(i) => i,
    };
    let Some(&id) = photos.get(i) else { return };
    let ppp = ui.ctx().pixels_per_point();
    let g0 = geometry(frame.width() as usize, frame.height() as usize, 3, 2, &s);
    let long = (g0.cell.w().max(g0.cell.h()) * ppp) as usize;
    crate::panels::grid::request_thumb(app, id, long, 9);
    // a playing show draws each photo rendered at the size its slide shows it (the thumbnail
    // stands in until that render is in); the still preview in the module keeps the thumbnail
    let tex = if app.ui.slides.playing.is_some() {
        request_show(app, ui.ctx(), id, long, &s, 100);
        app.renderer.textures.get(&Slot::Show(id)).filter(|t| t.photo == id).or_else(|| app.renderer.thumb(id)).map(|t| (t.id(), t.tex.size()))
    } else {
        app.renderer.thumb(id).map(|t| (t.id(), t.tex.size()))
    };
    let (pw, ph) = tex.map_or((3, 2), |(_, sz)| (sz[0], sz[1]));
    let g: Geometry = geometry(frame.width().round() as usize, frame.height().round() as usize, pw, ph, &s);
    let at = frame.min;
    let slide = to_rect(g.slide, at);
    let cell = to_rect(g.cell, at);
    let photo = to_rect(g.photo, at);
    let visible = photo.intersect(cell);

    let b = &s.backdrop;
    p.rect_filled(slide, 0.0, c32(b.color, alpha));
    if b.image_opacity > 0.0 {
        match backdrop_texture(ui.ctx(), &b.image) {
            Ok(Some(bg)) => {
                let [bw, bh] = bg.size().map(|v| v.max(1) as f32);
                let k = (slide.width() / bw).max(slide.height() / bh).max(1e-6);
                let (u, v) = ((slide.width() / k / bw).min(1.0), (slide.height() / k / bh).min(1.0));
                let uv = egui::Rect::from_min_max(egui::pos2((1.0 - u) / 2.0, (1.0 - v) / 2.0), egui::pos2((1.0 + u) / 2.0, (1.0 + v) / 2.0));
                p.image(bg.id(), slide, uv, Color32::from_white_alpha((b.image_opacity * alpha * 255.0).clamp(0.0, 255.0) as u8));
            }
            Ok(None) => {}
            // the export refuses this picture: the slide being designed says so rather than showing one the export will not make
            // (not over a show that is playing full screen, which is for the audience)
            Err(e) if !app.ui.slides.playing.as_ref().is_some_and(|pl| pl.full) => {
                let note = crate::i18n::tr_format!("The backdrop picture cannot be used, so an export would refuse it: {e}", e = e);
                p.text(slide.left_top() + vec2(8.0, 8.0), Align2::LEFT_TOP, note, egui::FontId::proportional(12.0), Color32::from_rgb(235, 130, 110));
            }
            Err(_) => {}
        }
    }
    if b.wash && b.wash_opacity > 0.0 {
        let a = b.wash_angle.to_radians();
        let (dx, dy) = (a.cos(), -a.sin());
        let mut mesh = egui::Mesh::default();
        let col_at = |q: Pos2| {
            let half = ((slide.width() * dx).abs() + (slide.height() * dy).abs()).max(1.0) / 2.0;
            let t = ((q.x - slide.center().x) * dx + (q.y - slide.center().y) * dy) / half;
            c32(b.wash_color, ((t + 1.0) / 2.0).clamp(0.0, 1.0) * b.wash_opacity * alpha)
        };
        for q in [slide.left_top(), slide.right_top(), slide.right_bottom(), slide.left_bottom()] {
            mesh.colored_vertex(q, col_at(q));
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(egui::Shape::mesh(mesh));
    }
    let o = &s.options;
    if o.shadow && o.shadow_opacity > 0.0 {
        let a = o.shadow_angle.to_radians();
        let off = vec2(a.cos(), -a.sin()) * o.shadow_offset * short;
        let blur = (o.shadow_radius * short).clamp(0.0, 255.0) as u8;
        let shadow = egui::epaint::Shadow {
            offset: [off.x as i8, off.y as i8],
            blur,
            spread: 0,
            color: Color32::from_black_alpha((o.shadow_opacity * alpha * 255.0) as u8),
        };
        p.add(shadow.as_shape(visible, 0.0));
    }
    if o.stroke && o.stroke_width > 0.0 {
        let w = (o.stroke_width * short).max(1.0);
        p.rect_filled(visible.expand(w), 0.0, c32(o.stroke_color, alpha));
    }
    match tex {
        Some((tid, _)) => {
            let (zoom, cx, cy) = if s.playback.pan_zoom { pan_zoom(i, progress, s.playback.pan_zoom_amount) } else { (1.0, 0.5, 0.5) };

            let uv_of = |q: Pos2| {
                let u = (q.x - photo.left()) / photo.width().max(1e-3);
                let v = (q.y - photo.top()) / photo.height().max(1e-3);
                pos2(cx + (u - 0.5) / zoom, cy + (v - 0.5) / zoom)
            };
            let uv = Rect::from_min_max(uv_of(visible.min), uv_of(visible.max));
            p.image(tid, visible, uv, Color32::from_white_alpha((alpha * 255.0) as u8));
        }
        None => {
            p.rect_filled(visible, 0.0, Color32::from_gray(60).gamma_multiply(alpha));
        }
    }

    let info = app
        .session
        .catalog
        .photo(id)
        .map(|ph| SlideInfo::from_photo(&app.session.catalog, ph, s.text_codes, i + 1, photos.len()))
        .unwrap_or_default();
    let v = &s.overlays;
    if v.identity_plate {
        let text = if v.plate_text.trim().is_empty() { plate.clone() } else { v.plate_text.clone() };
        anchored_text(
            &p,
            slide,
            v.plate_anchor,
            0.02 * short,
            &text,
            v.plate_size * short,
            Color32::from_white_alpha((v.plate_opacity * alpha * 235.0) as u8),
            false,
        );
    }
    if v.rating && info.rating > 0 {
        let r = v.rating_size * short / 2.0;
        let pad = 0.015 * short + r;
        let n = info.rating.min(5);
        for k in 0..n {
            let c = pos2(visible.right() - pad - (n - 1 - k) as f32 * r * 2.2, visible.bottom() - pad);
            for sh in star_shape(c, r, c32(v.rating_color, v.rating_opacity * alpha)) {
                p.add(sh);
            }
        }
    }
    if !v.watermark.trim().is_empty() {
        anchored_text(
            &p,
            visible,
            Anchor::BottomRight,
            0.02 * short,
            &expand(&v.watermark, &info),
            0.025 * short,
            Color32::from_white_alpha((0.6 * alpha * 255.0) as u8),
            true,
        );
    }
    for t in &v.texts {
        let area = if t.on_photo { visible } else { slide };
        anchored_text(&p, area, t.anchor, 0.02 * short, &expand(&t.text, &info), t.size * short, c32(t.color, t.opacity * alpha), t.shadow);
    }
    if guides && s.layout.show_guides {
        let st = Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 170, 255, 160));
        p.rect_stroke(cell, 0.0, st, egui::StrokeKind::Inside);
    }
}

fn paint_show(app: &mut LccApp, ui: &egui::Ui, frame: Rect) -> bool {
    let t = ui.ctx().input(|i| i.time);
    let Some(pl) = app.ui.slides.playing.clone() else { return false };
    let at = pl.paused_at.unwrap_or(t) - pl.start;
    let Some(f) = pl.plan.frame_at(at) else { return false };
    let s = app.ui.slides.settings.clone();
    // the photos of this slide and the next are kept rendered; the next is asked for ahead
    let photo_of = |k: usize| match pl.plan.segments.get(k) {
        Some(Segment::Slide(i)) => pl.photos.get(*i).copied(),
        _ => None,
    };
    let keep: Vec<PhotoId> = [photo_of(f.index), photo_of(f.index + 1)].into_iter().flatten().collect();
    if let Some(next) = photo_of(f.index + 1) {
        let g = geometry(frame.width() as usize, frame.height() as usize, 3, 2, &s);
        request_show(app, ui.ctx(), next, (g.cell.w().max(g.cell.h()) * ui.ctx().pixels_per_point()) as usize, &s, 90);
    }
    release_show(app, &keep);
    ui.painter().rect_filled(frame, 0.0, Color32::BLACK);
    paint_segment(app, ui, frame, f.current, &pl.photos, f.progress, 1.0, false);
    if let Some((next, k)) = f.next {
        if s.playback.color_fade {
            let c = s.playback.fade_color;
            if k < 0.5 {
                ui.painter().rect_filled(frame, 0.0, c32(c, k * 2.0));
            } else {
                paint_segment(app, ui, frame, next, &pl.photos, 0.0, 1.0, false);
                ui.painter().rect_filled(frame, 0.0, c32(c, (1.0 - k) * 2.0));
            }
        } else {
            paint_segment(app, ui, frame, next, &pl.photos, 0.0, k, false);
        }
    }

    if s.playback.manual
        && pl.paused_at.is_none()
        && f.next.is_some()
        && let Some(p) = app.ui.slides.playing.as_mut()
    {
        p.paused_at = Some(t);
    }
    if f.done {
        return false;
    }
    if pl.paused_at.is_none() {
        ui.ctx().request_repaint();
    }
    true
}

pub(crate) fn play_keys(app: &mut LccApp, ctx: &egui::Context) {
    let (esc, space, left, right) = ctx.input_mut(|i| {
        (
            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            i.consume_key(egui::Modifiers::NONE, egui::Key::Space),
            i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft),
            i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight),
        )
    });
    if esc {
        stop(app);
    } else if space {
        if let Ok(v) = app.run("slideshow.pause", json!({})) {
            app.toast(ctx, crate::i18n::tr(if v.get("paused") == Some(&Value::Bool(true)) { "Slideshow paused" } else { "Slideshow resumed" }));
        }
    } else if right {
        let _ = app.run("slideshow.next", json!({}));
    } else if left {
        let _ = app.run("slideshow.previous", json!({}));
    }
}

pub(crate) fn full_screen_show(app: &mut LccApp, ctx: &egui::Context) {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::new("slideshow-full")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
        crate::access::button(&resp, "End Slideshow");
        register(ui.ctx(), "view:slideshow:play".to_string(), r);
        if !paint_show(app, ui, r) {
            stop(app);
        }
    });
}

pub fn toolbar(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Panel::bottom("slideshow-toolbar")
        .exact_size(crate::look::dense(ui).map_or(t.bottom_bar_h, |s| s.grid.footer_h))
        .frame(egui::Frame::NONE.fill(crate::look::dense(ui).map_or(t.chrome, |s| s.panel)).inner_margin(egui::Margin::symmetric(10, 4)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let n = photos(app).len();
                ui.label(crate::i18n::tr("Use:"));
                let cur = app.ui.slides.use_photos;
                let label = |u: UsePhotos| match u {
                    UsePhotos::All => "All Filmstrip Photos",
                    UsePhotos::Selected => lcc_brand::msgid("Selected Photos"),
                    UsePhotos::Flagged => lcc_brand::msgid("Flagged Photos"),
                };
                egui::ComboBox::from_id_salt("slideshow-use").selected_text(crate::i18n::tr(label(cur))).show_ui(ui, |ui| {
                    for u in [UsePhotos::All, UsePhotos::Selected, UsePhotos::Flagged] {
                        if ui.pick_label(cur == u, crate::i18n::tr(label(u))).clicked() {
                            let _ = app.run("slideshow.set", json!({"usePhotos": u}));
                        }
                    }
                });
                ui.label(crate::i18n::tr_format!("{n} photos", n = n));
                if let Some(name) = app.ui.slides.open.clone() {
                    ui.label(format!("· {name}"));
                    if ui.small_button("✕").clicked() {
                        let _ = app.run("slideshow.closeSaved", json!({}));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let play = ui.button(crate::i18n::tr("Play"));
                    register(ui.ctx(), "button:slideshow.play".to_string(), play.rect);
                    if play.clicked() {
                        run_reporting(app, ui.ctx(), "slideshow.play");
                    }
                    let prev = ui.button(crate::i18n::tr("Preview"));
                    register(ui.ctx(), "button:slideshow.preview".to_string(), prev.rect);
                    if prev.clicked() {
                        run_reporting(app, ui.ctx(), "slideshow.preview");
                    }
                    if app.ui.slides.playing.is_some() && ui.button(crate::i18n::tr("Stop")).clicked() {
                        let _ = app.run("slideshow.stop", json!({}));
                    }
                    let ex = ui.button(crate::i18n::tr("Export JPEG…"));
                    register(ui.ctx(), "button:slideshow.exportJpeg".to_string(), ex.rect);
                    if ex.clicked() {
                        run_reporting(app, ui.ctx(), "slideshow.exportJpeg");
                    }
                    let ex = ui.button(crate::i18n::tr("Export PDF…"));
                    register(ui.ctx(), "button:slideshow.exportPdf".to_string(), ex.rect);
                    if ex.clicked() {
                        run_reporting(app, ui.ctx(), "slideshow.exportPdf");
                    }
                    let ex = ui.button(crate::i18n::tr("Export Video…"));
                    register(ui.ctx(), "button:slideshow.exportVideo".to_string(), ex.rect);
                    if ex.clicked() {
                        run_reporting(app, ui.ctx(), "slideshow.exportVideo");
                    }
                    if let Some(s) = &app.ui.slides.export_status {
                        ui.label(egui::RichText::new(s.clone()).color(t.text_dim));
                    }
                });
            });
        });
}

fn run_reporting(app: &mut LccApp, ctx: &egui::Context, id: &str) {
    match app.run(id, json!({})) {
        Ok(v) => {
            // (a show says `music`; an export's `warning` is toasted when the export ends, where the
            // menus' exports get it too: slideshow_show::start_export)
            if let Some(w) = v.get("music").and_then(Value::as_str) {
                app.toast(ctx, w.to_string());
            }
        }
        Err(e) => app.toast_error(ctx, e),
    }
}

pub fn center(app: &mut LccApp, ui: &mut egui::Ui) {
    // opening the module brings the earlier settings over, like its commands do
    crate::slideshow_show::migrate_legacy(app);
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    // (the show's keys and the full-screen show are the app's, any module: slideshow_show)
    let frame = egui::Frame::NONE.fill(t.chrome);
    // (both columns, when both are shown, have one maximum width)
    let pair = (crate::module::edge_visible(app, crate::module::Edge::Left) && crate::module::edge_visible(app, crate::module::Edge::Right))
        .then(|| ui.max_rect().width());
    if crate::module::edge_visible(app, crate::module::Edge::Left) {
        let width = app.ui.left_width;
        let drag = crate::panels::side_column(ui, true, "slideshow-left", frame, width, crate::state::LEFT_WIDTH, pair, |ui| left_column(app, ui));
        if let Some(d) = drag {
            app.ui.set_side_width(true, d);
        }
    }
    if crate::module::edge_visible(app, crate::module::Edge::Right) {
        let width = app.ui.right_width;
        let drag =
            crate::panels::side_column(ui, false, "slideshow-right", frame, width, crate::state::RIGHT_WIDTH, pair, |ui| right_column(app, ui));
        if let Some(d) = drag {
            app.ui.set_side_width(false, d);
        }
    }
    let mut area = ui.available_rect_before_wrap();
    if crate::module::edge_visible(app, crate::module::Edge::Bottom) {
        let film = Rect::from_min_max(pos2(area.left(), area.bottom() - app.ui.film_height()), area.max);
        area.max.y = film.top();
        crate::panels::detail::filmstrip(app, ui, film);
    }
    app.canvas_rect = Some(area);
    ui.allocate_rect(area, Sense::hover());
    register(ui.ctx(), "view:module:slideshow".to_string(), area);
    ui.painter().rect_filled(area, 0.0, t.canvas);

    let aspect = app.ui.slides.settings.layout.aspect.ratio().unwrap_or_else(|| {
        let s = ctx.content_rect();
        s.width() / s.height().max(1.0)
    });
    let avail = area.shrink(24.0);
    let (w, h) = if avail.width() / avail.height().max(1.0) > aspect {
        (avail.height() * aspect, avail.height())
    } else {
        (avail.width(), avail.width() / aspect)
    };
    let frame_r = Rect::from_center_size(avail.center(), vec2(w.max(1.0), h.max(1.0)));
    register(ui.ctx(), "view:slideshow:preview".to_string(), frame_r);
    let previewing = app.ui.slides.playing.as_ref().is_some_and(|p| !p.full);
    if previewing {
        if !paint_show(app, ui, frame_r) {
            stop(app);
        }
        return;
    }
    let ids = photos(app);
    let shown = app.session.active().and_then(|a| ids.iter().position(|x| *x == a)).unwrap_or(0);
    if ids.is_empty() {
        ui.painter().rect_filled(frame_r, 0.0, c32(app.ui.slides.settings.backdrop.color, 1.0));
        ui.painter().text(frame_r.center(), Align2::CENTER_CENTER, crate::i18n::tr("No photos"), t.font(14.0), t.text_dim);
        return;
    }
    paint_segment(app, ui, frame_r, Segment::Slide(shown), &ids, 0.0, 1.0, true);
    ui.painter().text(
        pos2(frame_r.center().x, frame_r.bottom() + 12.0),
        Align2::CENTER_CENTER,
        format!("{} / {}", shown + 1, ids.len()),
        t.font(11.0),
        t.text_dim,
    );
}

fn left_column(app: &mut LccApp, ui: &mut egui::Ui) {
    crate::panels::classic::stack(
        app,
        ui,
        crate::module::SLIDESHOW_LEFT,
        "slideshow-left-scroll",
        |_, _| true,
        |app, ui, p| match p {
            PanelId::SlideTemplates => templates_panel(app, ui),
            PanelId::SlideSaved => saved_panel(app, ui),
            _ => {}
        },
    );
}

fn templates_panel(app: &mut LccApp, ui: &mut egui::Ui) {
    let current = app.ui.slides.template.clone();
    tidy_folders(app);

    let mut rows: Vec<crate::template_browser::Row> = builtin_templates()
        .into_iter()
        .map(|t| crate::template_browser::Row { shown: crate::i18n::tr(&t.name).to_string(), name: t.name, builtin: true, folder: None })
        .collect();
    rows.extend(app.ui.slides.templates.iter().map(|t| crate::template_browser::Row {
        name: t.name.clone(),
        shown: t.name.clone(),
        builtin: false,
        folder: t.folder.clone(),
    }));
    let ids = crate::template_browser::Ids { template: "slideshowTemplate:", folder: "slideshowTemplateFolder:", salt: "slideshow-template-folder" };
    let actions = crate::template_browser::show(ui, &ids, &rows, &app.ui.slides.template_folders, Some(current.as_str()));
    let ctx = ui.ctx().clone();
    crate::template_browser::dispatch(app, &ctx, actions, &TEMPLATE_CMDS);
    let draft_id = egui::Id::new("slideshow-template-name");
    let mut draft: String = ui.data(|d| d.get_temp(draft_id)).unwrap_or_default();
    ui.horizontal(|ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut draft).desired_width(120.0).hint_text(crate::i18n::tr("Name")));
        crate::access::label(&r, "Template name");
        if ui.button(crate::i18n::tr("Save Template")).clicked() {
            // saving over the template that is applied updates it; any other name that is taken is refused
            if let Err(e) = save_template_from_box(app, &draft) {
                app.toast_error(ui.ctx(), e);
            }
        }
    });
    // template files: the dialogs pick the paths, the commands do the work
    ui.horizontal(|ui| {
        if app.services.pick_slideshow_templates.is_some() && ui.button(crate::i18n::tr("Import…")).clicked() {
            choose_templates_to_import(app, ui.ctx());
        }
        if app.services.save_slideshow_template.is_some() && ui.button(crate::i18n::tr("Export…")).clicked() {
            choose_template_file(app, ui.ctx(), &current);
        }
    });
    if !app.ui.slides.legacy_report.is_empty() {
        egui::CollapsingHeader::new(crate::i18n::tr("Earlier settings not brought over")).id_salt("slideshow-legacy-report").show(ui, |ui| {
            for issue in &app.ui.slides.legacy_report {
                ui.label(egui::RichText::new(crate::slideshow_show::issue_text(issue)).color(Tokens::get(ui.ctx()).text_dim));
            }
        });
    }
    // (the box's text is Create Saved Slideshow's name too, in Saved Slideshows)
    ui.data_mut(|d| d.insert_temp(draft_id, draft));
}

fn saved_panel(app: &mut LccApp, ui: &mut egui::Ui) {
    migrate_saved(app);
    let draft: String = ui.data(|d| d.get_temp(egui::Id::new("slideshow-template-name"))).unwrap_or_default();
    let saved: Vec<(u64, String, usize)> = saved_list(app).into_iter().map(|s| (s.id.0, s.name, s.photos.len())).collect();
    let count = saved.len();
    let open = app.ui.slides.open_id;
    for (id, name, n) in saved {
        let r = ui.pick_label(open == Some(id), format!("{name} ({n})"));
        if r.clicked() {
            let _ = app.run("slideshow.openSaved", json!({"id": id}));
        }
        r.context_menu(|ui| {
            if ui.button(crate::i18n::tr("Delete")).clicked() {
                let _ = app.run("slideshow.deleteSaved", json!({"id": id}));
            }
        });
    }
    // old saved slideshows the catalog would not take yet: listed, not hidden (they are tried again later)
    for old in &app.ui.slides.saved {
        let line = crate::i18n::tr_format!("{name} ({n}): not in the catalog yet", name = old.name.trim(), n = old.photos.len());
        ui.label(egui::RichText::new(line).color(Tokens::get(ui.ctx()).text_dim));
    }
    if ui.button(crate::i18n::tr("Create Saved Slideshow")).clicked() {
        let name = if draft.trim().is_empty() { crate::i18n::tr_format!("Slideshow {n}", n = count + 1) } else { draft };
        if let Err(e) = app.run("slideshow.saveSlideshow", json!({"name": name})) {
            app.toast_error(ui.ctx(), e);
        }
    }
}

fn rgb(ui: &mut egui::Ui, c: &mut [u8; 3]) -> bool {
    let r = crate::color_readout::on_picker(ui.color_edit_button_srgb(c), *c);
    crate::access::label(&r, "Color");
    r.changed()
}

fn pct(ui: &mut egui::Ui, label: &str, v: &mut f32, max: f32) -> bool {
    ui.add(egui::Slider::new(v, 0.0..=max).text(crate::i18n::tr(label))).changed()
}

fn anchor_combo(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, a: &mut Anchor) -> bool {
    const ALL: [Anchor; 9] = [
        Anchor::TopLeft,
        Anchor::Top,
        Anchor::TopRight,
        Anchor::Left,
        Anchor::Center,
        Anchor::Right,
        Anchor::BottomLeft,
        Anchor::Bottom,
        Anchor::BottomRight,
    ];
    let name = |x: Anchor| {
        crate::i18n::tr(match x {
            Anchor::TopLeft => "Top Left",
            Anchor::Top => "Top",
            Anchor::TopRight => "Top Right",
            Anchor::Left => "Left",
            Anchor::Center => "Center",
            Anchor::Right => "Right",
            Anchor::BottomLeft => "Bottom Left",
            Anchor::Bottom => "Bottom",
            Anchor::BottomRight => "Bottom Right",
        })
    };
    let mut changed = false;
    egui::ComboBox::from_id_salt(id).selected_text(name(*a)).show_ui(ui, |ui| {
        for x in ALL {
            if ui.pick_label(*a == x, name(x)).clicked() {
                *a = x;
                changed = true;
            }
        }
    });
    changed
}

fn right_column(app: &mut LccApp, ui: &mut egui::Ui) {
    let before = app.ui.slides.settings.clone();
    let mut s = before.clone();
    let mut ch = false;
    crate::panels::classic::stack(
        app,
        ui,
        crate::module::SLIDESHOW_RIGHT,
        "slideshow-right-scroll",
        |_, _| true,
        |app, ui, p| match p {
            PanelId::SlideOptions => {
                ch |= ui.checkbox(&mut s.options.zoom_to_fill, crate::i18n::tr("Zoom to Fill Frame")).changed();
                ui.horizontal(|ui| {
                    ch |= ui.checkbox(&mut s.options.stroke, crate::i18n::tr("Stroke Border")).changed();
                    ch |= rgb(ui, &mut s.options.stroke_color);
                });
                if s.options.stroke {
                    ch |= pct(ui, "Width", &mut s.options.stroke_width, 0.05);
                }
                ch |= ui.checkbox(&mut s.options.shadow, crate::i18n::tr("Cast Shadow")).changed();
                if s.options.shadow {
                    ch |= pct(ui, "Opacity", &mut s.options.shadow_opacity, 1.0);
                    ch |= pct(ui, "Offset", &mut s.options.shadow_offset, 0.1);
                    ch |= pct(ui, "Radius", &mut s.options.shadow_radius, 0.1);
                    ch |= ui.add(egui::Slider::new(&mut s.options.shadow_angle, -180.0..=180.0).text(crate::i18n::tr("Angle"))).changed();
                }
            }
            PanelId::SlideLayout => {
                ch |= ui.checkbox(&mut s.layout.show_guides, crate::i18n::tr("Show Guides")).changed();
                ch |= ui.checkbox(&mut s.layout.linked, crate::i18n::tr("Link All")).changed();
                let names = ["Left", "Top", "Right", "Bottom"];
                for (k, name) in names.into_iter().enumerate() {
                    let Some(mut v) = s.layout.margins.get(k).copied() else { continue };
                    if pct(ui, name, &mut v, 0.45) {
                        ch = true;
                        if s.layout.linked {
                            s.layout.margins = [v; 4];
                        } else if let Some(m) = s.layout.margins.get_mut(k) {
                            *m = v;
                        }
                    }
                }
                let aspect = |a: Aspect| {
                    crate::i18n::tr(match a {
                        Aspect::Screen => "Screen",
                        Aspect::Wide16x9 => "Wide (16:9)",
                        Aspect::Classic4x3 => "Classic (4:3)",
                    })
                };
                egui::ComboBox::from_id_salt("slideshow-aspect").selected_text(aspect(s.layout.aspect)).show_ui(ui, |ui| {
                    for a in [Aspect::Screen, Aspect::Wide16x9, Aspect::Classic4x3] {
                        if ui.pick_label(s.layout.aspect == a, aspect(a)).clicked() {
                            s.layout.aspect = a;
                            ch = true;
                        }
                    }
                });
            }
            PanelId::SlideOverlays => {
                let o = &mut s.overlays;
                ch |= ui.checkbox(&mut o.identity_plate, crate::i18n::tr("Identity Plate")).changed();
                if o.identity_plate {
                    let r = ui.add(egui::TextEdit::singleline(&mut o.plate_text).hint_text(crate::i18n::tr("Identity plate text")));
                    crate::access::label(&r, "Identity plate text");
                    ch |= r.changed();
                    ch |= anchor_combo(ui, "slideshow-plate-anchor", &mut o.plate_anchor);
                    ch |= pct(ui, "Opacity", &mut o.plate_opacity, 1.0);
                    ch |= pct(ui, "Scale", &mut o.plate_size, 0.3);
                }
                ui.horizontal(|ui| {
                    ch |= ui.checkbox(&mut o.rating, crate::i18n::tr("Rating Stars")).changed();
                    ch |= rgb(ui, &mut o.rating_color);
                });
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("Watermark"));
                    let r = ui.text_edit_singleline(&mut o.watermark);
                    crate::access::label(&r, "Watermark");
                    ch |= r.changed();
                });
                let mut remove = None;
                for (k, t) in o.texts.iter_mut().enumerate() {
                    ui.separator();
                    ui.horizontal(|ui| {
                        let r = ui.add(egui::TextEdit::singleline(&mut t.text).desired_width(170.0));
                        crate::access::label(&r, "Text");
                        ch |= r.changed();
                        ch |= rgb(ui, &mut t.color);
                        if ui.small_button("✕").clicked() {
                            remove = Some(k);
                        }
                    });
                    ui.horizontal(|ui| {
                        ch |= anchor_combo(ui, ("slideshow-text-anchor", k), &mut t.anchor);
                        ch |= ui.checkbox(&mut t.on_photo, crate::i18n::tr("On photo")).changed();
                        ch |= ui.checkbox(&mut t.shadow, crate::i18n::tr("Shadow")).changed();
                    });
                    ch |= pct(ui, "Size", &mut t.size, 0.3);
                    ch |= pct(ui, "Opacity", &mut t.opacity, 1.0);
                }
                if let Some(k) = remove {
                    o.texts.remove(k);
                    ch = true;
                }
                ui.horizontal(|ui| {
                    if ui.button(crate::i18n::tr("Add Text")).clicked() {
                        o.texts.push(TextOverlay::default());
                        ch = true;
                    }
                    ui.menu_button(crate::i18n::tr("Tokens"), |ui| {
                        let mut add = |ui: &mut egui::Ui, tok: &str| {
                            if ui.button(tok).clicked() {
                                match o.texts.last_mut() {
                                    Some(t) => t.text.push_str(&format!("{{{tok}}}")),
                                    None => o.texts.push(TextOverlay { text: format!("{{{tok}}}"), ..TextOverlay::default() }),
                                }
                                ch = true;
                            }
                        };
                        for tok in TOKENS {
                            add(ui, tok);
                        }
                        if s.text_codes.is_current() {
                            ui.menu_button(crate::i18n::tr("More"), |ui| {
                                for tok in MORE_TOKENS {
                                    add(ui, tok);
                                }
                            });
                        }
                    });
                });
                ch |= crate::widgets::text_codes_checkbox(ui, "slideTextCodes", &mut s.text_codes);
            }
            PanelId::SlideBackdrop => {
                let b = &mut s.backdrop;
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("Background Color"));
                    ch |= rgb(ui, &mut b.color);
                });
                ui.horizontal(|ui| {
                    ch |= ui.checkbox(&mut b.wash, crate::i18n::tr("Color Wash")).changed();
                    ch |= rgb(ui, &mut b.wash_color);
                });
                if b.wash {
                    ch |= pct(ui, "Opacity", &mut b.wash_opacity, 1.0);
                    ch |= ui.add(egui::Slider::new(&mut b.wash_angle, -180.0..=180.0).text(crate::i18n::tr("Angle"))).changed();
                }
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("Background Image"));
                    let r = ui.add(egui::TextEdit::singleline(&mut b.image).hint_text(crate::i18n::tr("image file path")));
                    crate::access::label(&r, "Background Image");
                    ch |= r.changed();
                });
                ch |= pct(ui, "Opacity", &mut b.image_opacity, 1.0);
            }
            PanelId::SlideTitles => {
                for (label, tt) in
                    [(lcc_brand::msgid("Intro Screen"), &mut s.titles.intro), (lcc_brand::msgid("Ending Screen"), &mut s.titles.ending)]
                {
                    ui.horizontal(|ui| {
                        ch |= ui.checkbox(&mut tt.enabled, crate::i18n::tr(label)).changed();
                        ch |= rgb(ui, &mut tt.color);
                    });
                    if tt.enabled {
                        ch |= ui.checkbox(&mut tt.plate, crate::i18n::tr("Add Identity Plate")).changed();
                        let r = ui.add(egui::TextEdit::singleline(&mut tt.text).hint_text(crate::i18n::tr("Text")));
                        crate::access::label(&r, "Text");
                        ch |= r.changed();
                    }
                }
            }
            PanelId::SlidePlayback => {
                let p = &mut s.playback;
                ch |= ui.checkbox(&mut p.manual, crate::i18n::tr("Manual Slideshow")).changed();
                ch |= ui.add(egui::Slider::new(&mut p.slide_secs, 0.5..=30.0).text(crate::i18n::tr("Slides"))).changed();
                ch |= ui.add(egui::Slider::new(&mut p.fade_secs, 0.0..=10.0).text(crate::i18n::tr("Fades"))).changed();
                ui.horizontal(|ui| {
                    ch |= ui.checkbox(&mut p.color_fade, crate::i18n::tr("Color")).changed();
                    ch |= rgb(ui, &mut p.fade_color);
                });
                ch |= ui.checkbox(&mut p.random, crate::i18n::tr("Random Order")).changed();
                ch |= ui.checkbox(&mut p.repeat, crate::i18n::tr("Repeat Slideshow")).changed();
                ch |= ui.checkbox(&mut p.pan_zoom, crate::i18n::tr("Pan and Zoom")).changed();
                if p.pan_zoom {
                    ch |= pct(ui, "Amount", &mut p.pan_zoom_amount, 1.0);
                }
                ch |= ui.checkbox(&mut p.draft, crate::i18n::tr("Draft Quality")).changed();
            }
            PanelId::SlideMusic => {
                let m = &mut s.music;
                ch |= ui.checkbox(&mut m.enabled, crate::i18n::tr("Soundtrack")).changed();
                if !lcc_classic_slideshow::music::CAN_PLAY {
                    ui.label(egui::RichText::new(crate::i18n::tr("This build plays without sound")).small());
                }
                for tr in &m.tracks {
                    ui.label(egui::RichText::new(std::path::Path::new(tr).file_name().and_then(|f| f.to_str()).unwrap_or(tr)).small());
                }
                ch |= ui.checkbox(&mut m.fit_to_music, crate::i18n::tr("Fit to Music")).changed();
                ch |= pct(ui, "Volume", &mut m.volume, 1.0);
                ch |= ui.add(egui::Slider::new(&mut m.balance, -1.0..=1.0).text(crate::i18n::tr("Balance"))).changed();
                let path_id = egui::Id::new("slideshow-music-path");
                let mut path: String = ui.data(|d| d.get_temp(path_id)).unwrap_or_default();
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut path).desired_width(160.0).hint_text("track.flac"));
                    crate::access::label(&r, "Music");
                    if ui.button(crate::i18n::tr("Add")).clicked() {
                        match app.run("slideshow.addMusic", json!({"path": path})) {
                            Ok(_) => path.clear(),
                            Err(e) => app.toast_error(ui.ctx(), e),
                        }
                    }
                });
                ui.data_mut(|d| d.insert_temp(path_id, path));
                if !m.tracks.is_empty() && ui.button(crate::i18n::tr("Clear Music")).clicked() {
                    m.tracks.clear();
                    ch = true;
                }
            }
            _ => {}
        },
    );

    if app.ui.slides.settings.music.tracks != before.music.tracks {
        s.music.tracks = app.ui.slides.settings.music.tracks.clone();
        s.music.enabled = app.ui.slides.settings.music.enabled;
    }
    if ch && s != before {
        match serde_json::to_value(&s) {
            Ok(v) => {
                let result = app.run("slideshow.set", v);
                app.report(ui.ctx(), result);
            }
            Err(e) => log::warn!("slideshow settings: {e}"),
        }
    }
}

/// A file name to suggest for a template called `name` in a save dialog: letters, digits, spaces
/// and `-_()` kept (anything else becomes `_`), at most 64 characters; `None` when nothing is left.
fn suggested_file_stem(name: &str) -> Option<String> {
    let kept: String = name.trim().chars().take(64).map(|c| if c.is_alphanumeric() || " -_()".contains(c) { c } else { '_' }).collect();
    let kept = kept.trim();
    (!kept.is_empty() && !kept.chars().all(|c| c == '_')).then(|| kept.to_string())
}

/// Template Import…: the files come back as `slideshow.importTemplate`, one at a time.
pub(crate) fn choose_templates_to_import(app: &mut LccApp, ctx: &egui::Context) {
    let req = crate::pick::PickRequest::files(
        Some(crate::i18n::tr("Import Slideshow Templates").into()),
        crate::i18n::tr("Slideshow Templates"),
        &["json"],
    );
    // several files: `slideshow.importTemplate` takes one at a time
    let answer: crate::pick::Answer = |app, ctx, id, p| {
        let paths: Vec<String> =
            p.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        for path in paths {
            if let Err(e) = app.run(id, json!({"path": path})) {
                app.toast_error(ctx, e);
            }
        }
    };
    let now = |s: &mut crate::Services| s.pick_slideshow_templates.as_mut().map(|pick| pick());
    crate::pick::choose(app, ctx, "slideshow.importTemplate", &json!({}), "paths", req, now, Some(answer));
}

/// Template Export…: the file comes back as `slideshow.exportTemplate` of template `current`.
pub(crate) fn choose_template_file(app: &mut LccApp, ctx: &egui::Context, current: &str) {
    let stem = suggested_file_stem(current).unwrap_or_else(|| "Slideshow Template".into());
    let file = format!("{stem}.json");
    let req =
        crate::pick::PickRequest::save(crate::i18n::tr("Export Slideshow Template"), crate::i18n::tr("Slideshow Templates"), &["json"], file.clone());
    let now = move |s: &mut crate::Services| s.save_slideshow_template.as_mut().map(|save| save(&file).into_iter().collect());
    crate::pick::choose(app, ctx, "slideshow.exportTemplate", &json!({"name": current}), "path", req, now, None);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::headless::Headless;
    use crate::{LccApp, Services};

    const T: Duration = Duration::from_secs(20);

    fn demo() -> Headless {
        let services = Services { png: None, ..Default::default() };
        let app = LccApp::new(lcc_engine::Session::with_demo(), services);
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.settle(Duration::from_secs(120));
        h
    }

    fn exec(h: &mut Headless, id: &str, params: Value) -> Value {
        let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
        h.step();
        r
    }

    fn ok(h: &mut Headless, id: &str, params: Value) -> Value {
        let r = exec(h, id, params);
        assert_eq!(r["ok"], true, "{id}: {r}");
        r["result"].clone()
    }

    fn wait_export(h: &mut Headless) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while h.app.ui.slides.export_busy && std::time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!h.app.ui.slides.export_busy, "export did not finish");
        // what `slideshow.exportStatus` says the last export ended with: its result, or `{error}`
        let st = ok(h, "slideshow.exportStatus", json!({}));
        assert_eq!(st["running"], false, "{st}");
        match st.get("result") {
            Some(r) => r.clone(),
            None => json!({"error": st["error"]}),
        }
    }

    fn has_widget(h: &Headless, id: &str) -> bool {
        h.app.widgets.iter().any(|(w, _)| w == id)
    }

    #[test]
    fn template_folders_group_templates_and_survive_ui_json() {
        let mut h = demo();
        ok(&mut h, "module.slideshow", json!({}));
        h.app.ui.left_panel = true;
        let wait = Duration::from_secs(120);
        assert!(h.step_until(wait, |h| has_widget(h, "slideshowTemplate:Default")));

        ok(
            &mut h,
            "ui.prompt",
            json!({"title": "New Template Folder", "hint": "Folder name", "command": "slideshow.createTemplateFolder", "key": "name"}),
        );
        let Some(crate::state::Dialog::TextPrompt { value, command, key, .. }) = &mut h.app.ui.dialog else { panic!("{:?}", h.app.ui.dialog) };
        assert_eq!((command.as_str(), key.as_str()), ("slideshow.createTemplateFolder", "name"));
        *value = " Weddings ".into();
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.step_until(wait, |h| has_widget(h, "slideshowTemplateFolder:Weddings")), "the empty folder is listed");

        let r = ok(&mut h, "slideshow.saveTemplate", json!({"name": "Mine", "folder": "weddings"}));
        assert_eq!(r["templateFolders"]["templates"][0], json!({"name": "Mine", "folder": "Weddings"}));
        let r = ok(&mut h, "slideshow.moveTemplate", json!({"name": "mine", "folder": "User Templates"}));
        assert_eq!((r["moved"].as_bool(), r["templates"][0]["folder"].as_str()), (Some(true), Some("User Templates")));
        let r = ok(&mut h, "slideshow.moveTemplate", json!({"name": "Mine", "folder": "Weddings"}));
        assert_eq!(r["moved"], true);

        // saving over a template of that name is refused unless asked for, and keeps its folder when it is
        assert_eq!(exec(&mut h, "slideshow.saveTemplate", json!({"name": "Mine"}))["ok"], false);
        ok(&mut h, "slideshow.saveTemplate", json!({"name": "Mine", "replace": true}));
        assert_eq!(h.app.ui.slides.templates[0].folder.as_deref(), Some("Weddings"));
        for (id, p) in [
            ("slideshow.moveTemplate", json!({"name": "Default", "folder": "Weddings"})),
            ("slideshow.moveTemplate", json!({"name": "Mine", "folder": "Nope"})),
            ("slideshow.moveTemplate", json!({"name": "Mine"})),
            ("slideshow.createTemplateFolder", json!({"name": "weddings"})),
            ("slideshow.createTemplateFolder", json!({"name": "a\tb"})),
            ("slideshow.renameTemplateFolder", json!({"name": "User Templates", "to": "X"})),
            ("slideshow.deleteTemplateFolder", json!({"name": "User Templates"})),
            ("slideshow.saveTemplate", json!({"name": "New", "folder": "Nope"})),
        ] {
            assert_eq!(exec(&mut h, id, p.clone())["ok"], false, "{id} {p}");
        }

        ok(&mut h, "slideshow.createTemplateFolder", json!({"name": "Empty"}));
        let mut v = serde_json::to_value(&h.app.ui).unwrap();
        v["slides"]["templateFolders"] = json!(["Weddings", "", "empty", "User Templates", "Empty"]);
        let mut saved: crate::state::UiState = serde_json::from_value(v).unwrap();
        lcc_engine::template_folders::tidy_folders(&mut saved.slides.template_folders, &mut saved.slides.templates);
        assert_eq!(saved.slides.template_folders, ["empty", "Weddings"]);
        assert_eq!(saved.slides.templates[0].folder.as_deref(), Some("Weddings"));

        let r = ok(&mut h, "slideshow.renameTemplateFolder", json!({"name": "WEDDINGS", "to": "Proofs"}));
        assert_eq!(r["templates"][0]["folder"], "Proofs");
        let r = ok(&mut h, "slideshow.deleteTemplateFolder", json!({"name": "proofs"}));
        assert_eq!((r["moved"].as_u64(), r["templates"][0]["folder"].as_str()), (Some(1), Some("User Templates")));
        assert!(h.app.ui.slides.templates.iter().any(|t| t.name == "Mine"));
    }

    #[test]
    fn the_module_previews_plays_and_saves() {
        let dir = lcc_testkit::TempDir::new("lcc-slideshow-ui");
        let mut h = demo();
        ok(&mut h, "module.slideshow", json!({}));

        let wait = Duration::from_secs(120);
        assert!(h.step_until(wait, |h| has_widget(h, "view:module:slideshow") && has_widget(h, "view:slideshow:preview")));
        assert!(has_widget(&h, "button:slideshow.play"));
        assert!(!has_widget(&h, "panel:left_panel"), "the Library sources stay away");

        h.app.ui.left_panel = true;
        assert!(h.step_until(wait, |h| has_widget(h, "slideshowTemplate:Default")), "the Template Browser is not on screen");

        let r = ok(&mut h, "slideshow.set", json!({"options": {"zoomToFill": true}, "playback": {"slideSecs": 9999}}));
        assert_eq!(r["settings"]["options"]["zoomToFill"], true);
        assert_eq!(r["settings"]["playback"]["slideSecs"], 600.0);
        assert_eq!(exec(&mut h, "slideshow.set", json!({"layout": {"margins": "wide"}}))["ok"], false);

        ok(&mut h, "slideshow.applyTemplate", json!({"name": "Exif Metadata"}));
        assert_eq!(h.app.ui.slides.settings.overlays.texts.len(), 3);
        ok(&mut h, "slideshow.saveTemplate", json!({"name": "Mine"}));
        assert_eq!(exec(&mut h, "slideshow.saveTemplate", json!({"name": "Default"}))["ok"], false);
        assert_eq!(exec(&mut h, "slideshow.applyTemplate", json!({"name": "Nope"}))["ok"], false);
        h.step();
        assert!(h.app.ui.slides.templates.iter().any(|t| t.name == "Mine"));

        let n = ok(&mut h, "slideshow.get", json!({}))["photos"].as_u64().unwrap();
        assert!(n > 0);
        ok(&mut h, "slideshow.saveSlideshow", json!({"name": "Trip"}));
        ok(&mut h, "slideshow.closeSaved", json!({}));
        let r = ok(&mut h, "slideshow.openSaved", json!({"name": "Trip"}));
        assert_eq!(r["photos"].as_u64(), Some(n));

        let saved: crate::state::UiState = serde_json::from_value(serde_json::to_value(&h.app.ui).unwrap()).unwrap();
        assert_eq!(saved.slides.templates.len(), 1);

        assert!(saved.slides.saved.is_empty());
        let list = ok(&mut h, "creation.list", json!({"kind": "slideshow"}));
        assert_eq!(list["creations"][0]["name"], "Trip", "{list}");
        assert_eq!(list["creations"][0]["photos"].as_u64(), Some(n));

        let r = ok(&mut h, "slideshow.play", json!({}));
        assert!(r["slides"].as_u64().unwrap() > 0);
        assert!(h.step_until(wait, |h| has_widget(h, "view:slideshow:play")));
        ok(&mut h, "slideshow.next", json!({}));
        assert_eq!(ok(&mut h, "slideshow.pause", json!({}))["paused"], true);
        ok(&mut h, "slideshow.stop", json!({}));
        assert!(h.app.ui.slides.playing.is_none());
        assert_eq!(exec(&mut h, "slideshow.next", json!({}))["ok"], false);

        ok(&mut h, "slideshow.preview", json!({}));
        assert!(h.app.ui.slides.playing.as_ref().is_some_and(|p| !p.full));
        ok(&mut h, "slideshow.stop", json!({}));

        assert_eq!(exec(&mut h, "slideshow.addMusic", json!({"path": "/no/such/song.mp3"}))["ok"], false);
        assert!(h.app.ui.slides.settings.music.tracks.is_empty());

        ok(&mut h, "slideshow.closeSaved", json!({}));
        ok(&mut h, "slideshow.set", json!({"usePhotos": "selected"}));
        let first = h.app.session.visible_cloned()[0].0;
        ok(&mut h, "library.select", json!({"ids": [first]}));
        let r = ok(&mut h, "slideshow.exportJpeg", json!({"dir": dir.display().to_string(), "width": 320, "height": 200}));
        assert_eq!(r["background"], true, "{r}");
        let r = wait_export(&mut h);
        assert_eq!(r["files"].as_array().map(Vec::len), Some(1), "{r}");

        let pdf = json!({"dir": dir.display().to_string(), "width": 320, "height": 200, "name": "Show"});
        assert_eq!(super::export(&mut h.app, &pdf, super::Out::Pdf).unwrap()["background"], true);
        assert!(super::export(&mut h.app, &json!({"dir": dir.display().to_string()}), super::Out::Jpeg).is_err(), "one export at a time");
        let r = wait_export(&mut h);
        let pdf = r["files"][0].as_str().unwrap_or_default().to_string();
        assert!(pdf.ends_with("Show.pdf"), "{r}");
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));

        ok(&mut h, "slideshow.set", json!({"playback": {"slideSecs": 1.0, "fadeSecs": 0.5}}));
        ok(&mut h, "slideshow.exportVideo", json!({"dir": dir.display().to_string(), "width": 160, "height": 90, "fps": 4, "name": "Show"}));
        let r = wait_export(&mut h);
        let mp4 = r["files"][0].as_str().unwrap_or_default().to_string();
        assert!(mp4.ends_with("Show.mp4"), "{r}");
        assert!(exec(&mut h, "slideshow.exportVideo", json!({"dir": dir.display().to_string(), "format": "avi"}))["ok"] == false);
        let _ = std::fs::remove_dir_all(dir);
        let img = h.snapshot(T);
        assert!(img.width() > 0);
    }
}
