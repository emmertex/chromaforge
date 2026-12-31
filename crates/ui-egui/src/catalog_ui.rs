use crate::dialog_window::HoldWidth as _;
use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use std::path::{Path, PathBuf};

use lcc_catalog::library::RecentCatalogs;
use serde_json::{Value, json};

use crate::LccApp;
use crate::pick::Picked;
use crate::state::{AppSettings, LaunchLibrary};

#[derive(Clone, Debug, PartialEq)]
pub enum CatalogDialog {
    Welcome {
        parent: String,
        name: String,
        demo: bool,
        updates: bool,
        foreign: Vec<String>,
    },
    NewCatalog {
        parent: String,
        name: String,
    },
    Settings {
        settings: Value,
    },
    ExportCatalog {
        parent: String,
        name: String,
        scope: String,
        originals: bool,
        previews: bool,
    },

    ImportCatalog {
        path: String,
        plan: Result<Value, String>,
        rule: String,
    },

    XmpConflict {
        command: String,
        ids: Vec<u64>,
        affected: usize,
    },

    Refine {
        picks: usize,
        unflagged: usize,
    },

    #[cfg(not(target_arch = "wasm32"))]
    RestoreCatalog(crate::restore_ui::Chosen),

    /// What a check, a preview or a transfer of the metadata inside image files came to (issue #2258).
    EmbeddedSync(crate::embedded_ui::Shown),
}

#[derive(Default)]
pub struct CatalogUi {
    pub dialog: Option<CatalogDialog>,

    pub pending_import: Vec<String>,

    pub update_error: Option<String>,

    /// Why a new catalog didn't get the chosen backup schedule, to be said on the next frame.
    pub defaults_error: Option<String>,

    /// Work on the metadata inside image files that its window waits for.
    pub embedded: crate::embedded_ui::EmbeddedUi,
}

pub fn welcome(app: &mut LccApp, foreign: Vec<String>) {
    let parent = lcc_engine::library::default_dir()
        .and_then(|d| d.parent().map(Path::to_path_buf))
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    app.catalog_ui.dialog =
        Some(CatalogDialog::Welcome { parent, name: lcc_brand::LIBRARY_DEFAULT.to_string(), demo: false, updates: false, foreign });

    app.onboarding.after_welcome = true;
}

#[derive(Debug, PartialEq)]
pub enum CarryOver {
    Nothing,

    Carried { added: usize, ask: bool },

    Skipped(String),
}

pub fn carry_over_recent_catalogs(settings: &mut AppSettings, file: &Path) -> CarryOver {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return CarryOver::Nothing,
        Err(e) => {
            let why = format!("{}: can't be read: {e}", file.display());
            log::warn!("recent catalogs: {why}; not carried over");
            return CarryOver::Skipped(why);
        }
    };
    let old: RecentCatalogs = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(e) => {
            let why = format!("{}: not a recent-catalogs list: {e}", file.display());
            log::warn!("recent catalogs: {why}; not carried over");
            set_aside_recent_catalogs(file);
            return CarryOver::Skipped(why);
        }
    };
    let mut added = 0;
    for path in &old.paths {
        if settings.recent_libraries.len() >= crate::state::RECENT_LIBRARIES {
            break;
        }

        let Ok(dir) = lcc_catalog::library::resolve(path) else { continue };
        if lcc_catalog::library::foreign_format(&dir).is_some() || settings.recent_libraries.iter().any(|r| Path::new(r) == dir) {
            continue;
        }
        settings.recent_libraries.push(dir.to_string_lossy().into_owned());
        added += 1;
    }
    if old.prompt_at_startup {
        settings.at_launch = LaunchLibrary::Ask;
    }
    CarryOver::Carried { added, ask: old.prompt_at_startup }
}

pub fn set_aside_recent_catalogs(file: &Path) {
    let mut name = file.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".carried-over");
    if let Err(e) = std::fs::rename(file, file.with_file_name(name)) {
        log::warn!("recent catalogs: can't set {} aside: {e}", file.display());
    }
}

fn open_catalog(app: &mut LccApp, path: &str, p: &Value) -> Result<Value, String> {
    let dir = lcc_catalog::library::resolve(Path::new(path)).map_err(|e| e.to_string())?;
    open_dir(app, &dir, false, p)
}

fn check_at_startup(p: &Value) -> bool {
    p.get("checkAtStartup").and_then(Value::as_bool).unwrap_or(false)
}

fn open_dir(app: &mut LccApp, dir: &Path, demo: bool, p: &Value) -> Result<Value, String> {
    let r = crate::panels::settings::open_library(app, &json!({"path": dir.to_string_lossy(), "demo": demo}))?;
    if check_at_startup(p)
        && let Err(e) = app.session.execute("update.prefs", &json!({"checkAtStartup": true}))
    {
        log::warn!("update.prefs: {e}");
        app.catalog_ui.update_error = Some(e.to_string());
    }
    app.catalog_ui.dialog = None;
    Ok(r)
}

fn str_of<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn pick_folder(app: &mut LccApp, command: &str, p: &Value, key: &'static str, title: &str) -> Result<Option<String>, String> {
    let req = crate::pick::PickRequest::folder(crate::i18n::tr(title));
    match crate::pick::ask(app, command, p, key, req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])) {
        Picked::Now(v) => Ok(v.into_iter().next()),
        Picked::Later => Ok(None),
        Picked::Unavailable => Err("no folder dialog on this platform: pass the path".into()),
    }
}

/// Whether opening `dir` would make a new catalog there: it holds neither a catalog nor the
/// settings of one.
pub(crate) fn is_new_catalog(dir: &Path) -> bool {
    // (a catalog's database alone is a catalog too: one copied by hand has no log or settings)
    !lcc_engine::library::is_library(dir) && !dir.join(lcc_catalog::db::DB_FILE).exists() && !dir.join(lcc_catalog::library::SETTINGS_FILE).exists()
}

/// Give the catalog just made in `dir` the schedule chosen for new catalogs. A catalog that
/// can't take it is still made, with the usual schedule, and the person is told.
pub(crate) fn apply_new_catalog_defaults(app: &mut LccApp, dir: &Path) {
    let mut settings = lcc_catalog::library::CatalogSettings::load(dir);
    settings.backup = app.ui.settings.new_catalog_backup;
    if let Err(e) = settings.save(dir) {
        log::warn!("new catalog: {}: the backup schedule was not saved: {e}", dir.display());
        app.catalog_ui.defaults_error = Some(e.to_string());
    }
}

/// `catalog.defaults {backup?}`: read or set what new catalogs start with.
fn defaults(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    if let Some(v) = p.get("backup").filter(|v| !v.is_null()) {
        app.ui.settings.new_catalog_backup = serde_json::from_value(v.clone()).map_err(|_| {
            let choices: Vec<&str> = SCHEDULES.iter().map(|(k, _)| *k).collect();
            format!("catalog.defaults: unknown backup schedule {v} ({})", choices.join("|"))
        })?;
    }
    Ok(json!({"backup": app.ui.settings.new_catalog_backup}))
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "catalog.defaults" => defaults(app, p),
        "catalog.new" => new_catalog(app, p),
        "catalog.open" => match str_of(p, "path") {
            Some(path) => open_catalog(app, path, p),
            None => match pick_folder(app, id, p, "path", "Open Catalog") {
                Ok(Some(path)) => open_catalog(app, &path, p),
                Ok(None) => Ok(Value::Null),
                Err(e) => Err(e),
            },
        },
        "catalog.openRecent" => match str_of(p, "path") {
            Some(path) => {
                let r = open_catalog(app, path, p);
                if r.is_err() && !Path::new(path).exists() {
                    crate::panels::settings::forget_library(&mut app.ui.settings, path);
                    app.recent_checks.forget(path);
                }
                r
            }
            None => Ok(json!({"recent": recent_existing(app)})),
        },
        "catalog.welcome" => {
            welcome(app, Vec::new());
            Ok(Value::Null)
        }

        "catalog.chooser" => crate::panels::library_problem::offer_list(app).map(|()| Value::Null),

        "catalog.promptAtStartup" => {
            let on = p.get("on").and_then(Value::as_bool).unwrap_or(app.ui.settings.at_launch != LaunchLibrary::Ask);
            app.ui.settings.at_launch = if on { LaunchLibrary::Ask } else { LaunchLibrary::Last };
            Ok(json!({"promptAtStartup": on, "atLaunch": app.ui.settings.at_launch}))
        }
        "dialog.catalogSettings" => {
            let mut settings = app.session.execute("catalog.info", &json!({})).map(|v| v.field("settings").clone()).unwrap_or_default();
            // a restore that can be undone (read from the folder once, here: not every frame)
            *settings.field_mut("lastRestore") =
                app.session.catalog_dir().and_then(|d| lcc_catalog::restore_apply::latest_restore(d).ok().flatten()).map_or(Value::Null, Value::from);
            app.catalog_ui.dialog = Some(CatalogDialog::Settings { settings });
            Ok(Value::Null)
        }
        "dialog.restoreCatalog" => crate::restore_ui::open_dialog(app, None),
        "catalog.restore" | "catalog.restoreUndo" | "catalog.restoreFinish" | "catalog.restoreRollback" => {
            crate::restore_ui::run_replacing(app, id, p)
        }
        // the window's Restore button: closes the window and starts the restore beside the session
        "catalog.restoreStart" => crate::restore_ui::start(app, p),
        "dialog.exportCatalog" => {
            let scope = if app.session.selection.ids.len() > 1 { "selected" } else { "all" };
            let parent = app.session.catalog_dir().and_then(Path::parent).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            app.catalog_ui.dialog =
                Some(CatalogDialog::ExportCatalog { parent, name: "Exported Catalog".into(), scope: scope.into(), originals: false, previews: true });
            Ok(Value::Null)
        }

        crate::legacy::IMPORT_LIBRARY_ID => crate::legacy::import_library(app, id, p),
        "dialog.importCatalog" => match str_of(p, "path") {
            Some(path) => {
                let plan = app.session.execute("catalog.import", &json!({"path": path, "preview": true})).map_err(|e| e.to_string());
                app.catalog_ui.dialog = Some(CatalogDialog::ImportCatalog { path: path.into(), plan, rule: "replaceSettingsAndMetadata".into() });
                Ok(Value::Null)
            }
            None => match pick_folder(app, id, p, "path", "Import from Another Catalog") {
                Ok(Some(path)) => run(app, id, &json!({"path": path}))?,
                Ok(None) => Ok(Value::Null),
                Err(e) => Err(e),
            },
        },
        "photo.readMetadataFromFile" | "photo.saveMetadataToFile" if !p.get("confirmed").and_then(Value::as_bool).unwrap_or(false) => {
            return xmp_conflict(app, id, p);
        }
        _ if crate::menubar::is_image_file_job(id) => {
            if p.get("show").and_then(Value::as_bool) != Some(true) {
                // a script's call is the engine's own, unless a person waits for a job
                return crate::embedded_ui::free(app).err().map(Err);
            }
            crate::embedded_ui::start(app, id, p)
        }
        "photo.embeddedMetadataPump" => return crate::embedded_ui::taken(app).map(Ok),
        "library.refine" if !p.get("confirmed").and_then(Value::as_bool).unwrap_or(false) => return refine_question(app),
        _ => return None,
    })
}

fn refine_question(app: &mut LccApp) -> Option<Result<Value, String>> {
    let ids = app.session.visible_cloned();
    let flag_of = |id: &lcc_catalog::PhotoId| app.session.catalog.photo(*id).map(|p| p.flag);
    let picks = ids.iter().filter(|id| flag_of(id) == Some(lcc_catalog::Flag::Pick)).count();
    let unflagged = ids.iter().filter(|id| flag_of(id) == Some(lcc_catalog::Flag::None)).count();
    if picks + unflagged == 0 {
        return None;
    }
    app.catalog_ui.dialog = Some(CatalogDialog::Refine { picks, unflagged });
    Some(Ok(json!({"confirm": "dialog", "picks": picks, "unflagged": unflagged})))
}

fn xmp_conflict(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let st = app.session.execute("photo.xmpStatus", p).ok()?;
    let lost = if id == "photo.readMetadataFromFile" { ["changedInCatalog", "conflict"] } else { ["changedOnDisk", "conflict"] };
    let photos = st.field("photos").as_array()?;
    let ids: Vec<u64> = photos.iter().filter_map(|x| x["id"].as_u64()).collect();
    let affected = photos.iter().filter(|x| x["status"].as_str().is_some_and(|s| lost.contains(&s))).count();
    if affected == 0 {
        return None;
    }
    app.catalog_ui.dialog = Some(CatalogDialog::XmpConflict { command: id.into(), ids, affected });
    Some(Ok(json!({"confirm": "dialog", "affected": affected})))
}

fn new_catalog(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    match (str_of(p, "parent"), str_of(p, "name")) {
        (Some(parent), Some(name)) => {
            let r = if p.get("demo").and_then(Value::as_bool).unwrap_or(false) {
                let dir = lcc_catalog::library::create_folder(Path::new(parent), name).map_err(|e| e.to_string())?;
                let mut r = open_dir(app, &dir, true, p)?;
                *r.field_mut("entry") = json!(lcc_catalog::library::find_entry(&dir));
                r
            } else {
                let entry = lcc_catalog::library::create(Path::new(parent), name).map_err(|e| e.to_string())?;
                let dir = entry.parent().map(Path::to_path_buf).ok_or("library without a folder")?;
                apply_new_catalog_defaults(app, &dir);
                let mut r = open_dir(app, &dir, false, p)?;
                *r.field_mut("entry") = json!(entry);
                r
            };
            Ok(r)
        }
        _ => {
            let parent = str_of(p, "parent")
                .map(str::to_string)
                .or_else(|| app.session.catalog_dir().and_then(Path::parent).map(|d| d.to_string_lossy().into_owned()))
                .unwrap_or_default();
            app.catalog_ui.dialog = Some(CatalogDialog::NewCatalog { parent, name: str_of(p, "name").unwrap_or("New Catalog").into() });
            Ok(Value::Null)
        }
    }
}

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    let busy = crate::lightroom_import::is_running(app) || app.session.restore_running();
    Some(match id {
        "catalog.new" | "catalog.open" | "catalog.chooser" | "catalog.openRecent" | "catalog.welcome" => !busy,
        "dialog.importCatalog" | crate::legacy::IMPORT_LIBRARY_ID => !busy && app.services.pick_folder.is_some(),
        "dialog.catalogSettings" => app.session.catalog_dir().is_some(),
        "dialog.exportCatalog" => !app.session.catalog.is_empty(),
        "dialog.restoreCatalog" => {
            !busy
                && !app.session.backup_running()
                && crate::panels::settings::can_switch_library(app).is_ok()
                && app.session.library.as_ref().is_some_and(|l| l.on_disk)
        }
        _ => return None,
    })
}

fn recent_existing(app: &LccApp) -> Vec<String> {
    app.ui.settings.recent_libraries.iter().filter(|p| Path::new(p).exists()).cloned().collect()
}

fn display_name(p: &Path) -> String {
    let dir = if p.is_file() { p.parent().unwrap_or(p) } else { p };
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
    format!("{name}: {}", dir.parent().map(|d| d.display().to_string()).unwrap_or_default())
}

fn picking_catalog(app: &LccApp) -> bool {
    app.pending_picks.iter().any(|p| p.command == "catalog.open")
}

/// What each of the catalog dialogs holds, which decides whether the user can resize it (docs/dialog-windows.md).
fn kind(dialog: &CatalogDialog) -> crate::dialog_window::Kind {
    use crate::dialog_window::Kind;
    match dialog {
        CatalogDialog::XmpConflict { .. } | CatalogDialog::Refine { .. } => Kind::Question,
        CatalogDialog::Welcome { .. }
        | CatalogDialog::NewCatalog { .. }
        | CatalogDialog::Settings { .. }
        | CatalogDialog::ExportCatalog { .. }
        | CatalogDialog::ImportCatalog { .. }
        | CatalogDialog::EmbeddedSync(_) => Kind::Form,
        CatalogDialog::RestoreCatalog(_) => Kind::Content,
    }
}

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    if let Some(e) = app.catalog_ui.update_error.take() {
        app.toast_error(ctx, format!("{}: {e}", crate::i18n::tr("Checking for updates when the app starts is still off")));
    }
    if let Some(e) = app.catalog_ui.defaults_error.take() {
        app.toast_error(ctx, format!("{}: {e}", crate::i18n::tr("The new catalog's backup schedule could not be saved")));
    }
    let Some(mut dlg) = app.catalog_ui.dialog.clone() else { return };
    let welcoming = matches!(dlg, CatalogDialog::Welcome { .. });
    let top_before = crate::widgets::top_modal(ctx);
    // Esc with a dropdown open in the window closes the list only: claimed before the window is drawn,
    // since the popup is gone once it has handled the key
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && egui::Popup::is_any_open(ctx) {
        crate::widgets::take_escape(ctx);
    }

    if welcoming && app.ui.dialog.is_some() {
        return;
    }
    if welcoming {
        crate::panels::library_problem::dim(ctx);
    }
    let title = match &dlg {
        CatalogDialog::Welcome { .. } => "Welcome to {app}",
        CatalogDialog::NewCatalog { .. } => "New Catalog",
        CatalogDialog::Settings { .. } => "Catalog Settings",
        CatalogDialog::ExportCatalog { .. } => "Export as Catalog",
        CatalogDialog::ImportCatalog { .. } => "Import from Another Catalog",
        CatalogDialog::XmpConflict { command, .. } if command == "photo.readMetadataFromFile" => "Read Metadata from File",
        CatalogDialog::XmpConflict { .. } => "Save Metadata to File",
        CatalogDialog::Refine { .. } => "Refine Photos",
        CatalogDialog::RestoreCatalog(_) => "Restore Catalog from Backup",
        CatalogDialog::EmbeddedSync(_) => "Metadata in Image Files",
    };
    let mut close = false;
    let mut action: Option<(String, Value)> = None;
    let t = crate::theme::Tokens::get(ctx);
    let frame = crate::dialog_frame::card_frame(ctx);
    let window_id = egui::Id::new("catalog-dialog");
    let shown = egui::Window::new(crate::i18n::tr(title))
        .title_bar(false)
        .order(if welcoming { egui::Order::Foreground } else { egui::Order::Middle })
        .collapsible(false)
        .frame(frame)
        .held(kind(&dlg), window_id, 440.0)
        .page(title)
        .size_of(title)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            crate::dialog_frame::card_header(ui, crate::i18n::tr(title), None);
            let dim = |s: &str| egui::RichText::new(crate::i18n::tr(s)).color(t.text_dim);

            let mut layout = crate::dialog_frame::ModalLayout::begin(ui, window_id);
            layout.body(ui, |ui| match &mut dlg {
                CatalogDialog::Welcome { parent, name, demo, updates, foreign } => {
                    welcome_ui(app, ui, &t, parent, name, demo, updates, foreign, &mut action);
                }
                CatalogDialog::NewCatalog { parent, name } => {
                    ui.label(dim("A catalog is a folder: its photos' records, settings and history. The photos themselves stay where they are."));
                    text_row(ui, "Name", name, "field:catalogName");
                    folder_row(app, ui, "Location", parent, "field:catalogParent", "button:catalogParent");
                }
                CatalogDialog::Settings { settings } => settings_ui(app, ui, settings, &mut action),
                CatalogDialog::ExportCatalog { parent, name, scope, originals, previews } => {
                    let n = app.session.selection.ids.len().max(usize::from(app.session.active().is_some()));
                    ui.horizontal(|ui| {
                        let r = ui.radio_value(scope, "selected".to_string(), format!("{} ({n})", crate::i18n::tr("Selected photos")));
                        crate::widgets::register(ui.ctx(), "radio:exportCatalogSelected", r.rect);
                        let r = ui.radio_value(scope, "all".to_string(), crate::i18n::tr("All photos"));
                        crate::widgets::register(ui.ctx(), "radio:exportCatalogAll", r.rect);
                    });
                    text_row(ui, "Name", name, "field:exportCatalogName");
                    folder_row(app, ui, "Location", parent, "field:exportCatalogParent", "button:exportCatalogParent");
                    let r = ui.checkbox(originals, crate::i18n::tr("Export the original files (copied into the new catalog's Originals folder)"));
                    crate::widgets::register(ui.ctx(), "check:exportCatalogOriginals", r.rect);
                    let r = ui.checkbox(previews, crate::i18n::tr("Include available previews"));
                    crate::widgets::register(ui.ctx(), "check:exportCatalogPreviews", r.rect);
                }
                CatalogDialog::ImportCatalog { path, plan, rule } => {
                    ui.label(egui::RichText::new(path.as_str()).color(t.text_label));
                    match plan {
                        Err(e) => {
                            ui.label(egui::RichText::new(e.as_str()).color(egui::Color32::from_rgb(230, 90, 80)));
                        }
                        Ok(v) => import_preview(ui, v, rule, &t),
                    }
                }
                CatalogDialog::RestoreCatalog(chosen) => crate::restore_ui::body(app, ui, &t, chosen),
                CatalogDialog::EmbeddedSync(shown) => crate::embedded_ui::body(app, ui, &t, shown, &mut action),
                CatalogDialog::Refine { picks, unflagged } => {
                    ui.label(crate::i18n::tr("Refine Photos unflags the picked photos in view and rejects the unflagged ones. Rejected photos stay as they are."));
                    ui.label(egui::RichText::new(crate::i18n::tr_format!("Picks to unflag: {n}", n = picks)).strong());
                    ui.label(egui::RichText::new(crate::i18n::tr_format!("Unflagged photos to reject: {n}", n = unflagged)).strong());
                }
                CatalogDialog::XmpConflict { command, affected, .. } => {
                    let read = command == "photo.readMetadataFromFile";
                    ui.label(crate::i18n::tr(if read {
                            "Photos changed in the catalog since their metadata file was last read or written: reading replaces those changes with what the file says."
                        } else {
                            "Photos whose metadata file another program changed: saving replaces those changes with the catalog's."
                        }));
                    ui.label(egui::RichText::new(format!("{}: {affected}", crate::i18n::tr("Photos affected"))).strong());
                }
            });
            layout.footer(ui, |ui| foot(app, ui, &mut dlg, &mut close, &mut action));
        });
    crate::dialog_frame::ModalLayout::finish(ctx, window_id, shown.as_ref().map(|w| w.response.rect));

    // which leaves the app alone (a notice from the first start stays clickable)
    let own_layer = shown.as_ref().map(|w| w.response.layer_id);
    if let Some(w) = shown.as_ref().filter(|_| !welcoming) {
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
    }
    if app.catalog_ui.dialog.is_some() {
        app.catalog_ui.dialog = Some(dlg);
    }

    // a question in front (tasks still running) takes the keys: the window stays behind it until it's answered
    if !welcoming
        && app.quit_prompt.is_none()
        && !crate::widgets::escape_taken(ctx)
        && crate::widgets::esc_for(own_layer, top_before)
        && ctx.input(|i| i.key_pressed(egui::Key::Escape))
    {
        close = true;
    }
    if close {
        app.catalog_ui.dialog = None;
    }
    if let Some((cmd, params)) = action {
        let prev = app.catalog_ui.dialog.take();
        if cmd == crate::embedded_ui::FILTER {
            crate::embedded_ui::to_grid(app);
        }
        let r = app.run(&cmd, params);

        // tasks are running: the window stays behind the question, so Cancel leaves it as it was (Switch Anyway closes it)
        let asking = r.as_ref().is_ok_and(|v| v.get("asking").and_then(Value::as_bool) == Some(true));
        let keep = r.is_err()
            || asking
            || (welcoming && cmd == "catalog.open" && picking_catalog(app) && app.session.library.is_none())
            || matches!(cmd.as_str(), "catalog.backup" | "catalog.checkIntegrity" | "catalog.optimize");
        if keep && app.catalog_ui.dialog.is_none() {
            app.catalog_ui.dialog = prev;
        }
        match r {
            Ok(v) => {
                if let Some(msg) = done_message(&cmd, &v) {
                    app.toast(ctx, msg);
                }
            }
            Err(e) => app.toast_error(ctx, e),
        }
    }

    if !app.catalog_ui.pending_import.is_empty() && app.session.library.is_some() {
        let files = std::mem::take(&mut app.catalog_ui.pending_import);
        if let Err(e) = crate::import::start_paths(app, files) {
            log::warn!("import: {e}");
        }
    }
}

/// The keys at the foot of a catalog dialog, and what they do.
fn foot(app: &mut LccApp, ui: &mut egui::Ui, dialog: &mut CatalogDialog, close: &mut bool, action: &mut Option<(String, Value)>) {
    match dialog {
        CatalogDialog::Welcome { updates, .. } => {
            ui.add_enabled_ui(!picking_catalog(app), |ui| welcome_foot(app, ui, *updates, action));
        }
        CatalogDialog::NewCatalog { parent, name } => {
            if buttons(ui, "Create", "button:catalogCreate", close) {
                *action = Some(("catalog.new".into(), json!({"parent": parent, "name": name})));
            }
        }
        CatalogDialog::Settings { settings } => {
            if buttons(ui, "OK", "button:catalogSettingsOk", close) {
                *action = Some(settings_chosen(settings));
            }
        }
        CatalogDialog::ExportCatalog { parent, name, scope, originals, previews } => {
            if buttons(ui, "Export Catalog", "button:exportCatalog", close) {
                *action = Some((
                    "catalog.export".into(),
                    json!({"parent": parent, "name": name, "scope": scope, "originals": originals, "previews": previews}),
                ));
            }
        }
        CatalogDialog::ImportCatalog { plan: Err(_), .. } => *close |= buttons(ui, "Close", "button:importCatalogClose", close),
        CatalogDialog::ImportCatalog { path, plan: Ok(_), rule } => {
            if buttons(ui, "Import", "button:importCatalog", close) {
                *action = Some(("catalog.import".into(), json!({"path": path, "rule": rule})));
            }
        }
        CatalogDialog::RestoreCatalog(chosen) => crate::restore_ui::foot(ui, chosen, close, action),
        CatalogDialog::EmbeddedSync(shown) => crate::embedded_ui::foot(app, ui, shown, close, action),
        CatalogDialog::Refine { .. } => {
            if buttons(ui, "Refine", "button:refineConfirm", close) {
                *action = Some(("library.refine".into(), json!({"confirmed": true})));
            }
        }
        CatalogDialog::XmpConflict { command, ids, .. } => {
            let read = command == "photo.readMetadataFromFile";
            if buttons(ui, if read { "Read" } else { "Overwrite" }, "button:xmpConflictConfirm", close) {
                *action = Some((command.clone(), json!({"ids": ids, "confirmed": true})));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn welcome_ui(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    t: &crate::theme::Tokens,
    parent: &mut String,
    name: &mut String,
    demo: &mut bool,
    updates: &mut bool,
    foreign: &[String],
    action: &mut Option<(String, Value)>,
) {
    ui.set_min_width(ui.available_width().min(460.0));
    let dim = |s: &str| egui::RichText::new(crate::i18n::tr(s)).color(t.text_dim);
    ui.label(dim(
        "{app} keeps the records of your photos, their edits and history in a catalog. Create one to start, or open one you already have. Your photos stay where they are.",
    ));

    if picking_catalog(app) {
        ui.label(egui::RichText::new(crate::i18n::tr("Choose a folder…")).strong());
        ui.disable();
    }
    ui.add_space(4.0);
    ui.label(egui::RichText::new(crate::i18n::tr("Create a new catalog")).strong());
    ui.horizontal(|ui| {
        ui.add_sized([80.0, 20.0], egui::Label::new(crate::i18n::tr("Name")));
        let width = field_width(ui, 360.0, 0.0);
        crate::text_field::at_width(ui, width, |ui| crate::text_field::TextField::singleline("field:welcomeName", name).width(width).show(ui));
    });
    ui.horizontal(|ui| {
        ui.add_sized([80.0, 20.0], egui::Label::new(crate::i18n::tr("Location")));
        let width = field_width(ui, 280.0, crate::dialog_frame::key_width(ui, "Choose…"));
        crate::text_field::at_width(ui, width, |ui| crate::text_field::TextField::singleline("field:welcomeParent", parent).width(width).show(ui));
        let r = ui.add_enabled(app.services.pick_folder.is_some(), egui::Button::new(crate::i18n::tr("Choose…")));
        crate::widgets::register(ui.ctx(), "button:welcomeParent", r.rect);
        if r.clicked() {
            choose_location(app, ui.ctx());
        }
    });
    let r = ui.checkbox(demo, crate::i18n::tr("Add sample photos to try things out"));
    crate::widgets::register(ui.ctx(), "check:welcomeDemo", r.rect);
    let r = ui.checkbox(updates, crate::i18n::tr("Check for updates when the app starts"));
    crate::widgets::register(ui.ctx(), "check:welcomeUpdates", r.rect);
    let ready = !name.trim().is_empty() && !parent.trim().is_empty();
    let r = ui.add_enabled(ready, egui::Button::new(egui::RichText::new(crate::i18n::tr("Create Catalog")).strong()).min_size(egui::vec2(0.0, 26.0)));
    crate::widgets::register(ui.ctx(), "button:welcomeCreate", r.rect);
    if r.clicked() {
        *action = Some(("catalog.new".into(), json!({"parent": parent.trim(), "name": name.trim(), "demo": *demo, "checkAtStartup": *updates})));
    }
    ui.separator();
    ui.label(egui::RichText::new(crate::i18n::tr("Open an existing catalog")).strong());

    let recent: Vec<PathBuf> = recent_existing(app)
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| lcc_catalog::library::resolve(p).is_ok_and(|d| lcc_catalog::library::foreign_format(&d).is_none()))
        .collect();
    for (i, p) in recent.iter().enumerate() {
        let r = ui.pick_label(false, display_name(p));
        crate::widgets::register(ui.ctx(), format!("item:welcomeRecent{i}"), r.rect);
        if r.clicked() {
            *action = Some(("catalog.openRecent".into(), json!({"path": p, "checkAtStartup": *updates})));
        }
    }
    if !foreign.is_empty() {
        ui.label(dim("A catalog of another app was found here. {app} can't open its format, and leaves it untouched:"));
        for f in foreign {
            ui.label(egui::RichText::new(f.as_str()).color(t.text_label));
        }
    }
}

/// Opening a catalog there is already, and leaving.
fn welcome_foot(app: &mut LccApp, ui: &mut egui::Ui, updates: bool, action: &mut Option<(String, Value)>) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let r = ui.add_enabled(app.services.pick_folder.is_some(), egui::Button::new(crate::i18n::tr("Open Catalog…")));
        crate::widgets::register(ui.ctx(), "button:welcomeOpen", r.rect);
        if r.clicked() {
            *action = Some(("catalog.open".into(), json!({"checkAtStartup": updates})));
        }
        let r = ui.button(crate::i18n::tr("Quit"));
        crate::widgets::register(ui.ctx(), "button:welcomeQuit", r.rect);
        if r.clicked() {
            app.ui.quit = true;
        }
    });
}

fn done_message(cmd: &str, v: &Value) -> Option<String> {
    // tasks are running: the question about them is up, and nothing is done yet
    if v.get("asking").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    Some(match cmd {
        "catalog.export" => format!("{}: {}", crate::i18n::tr("Photos exported as a catalog"), v["photos"]),
        "catalog.import" if v["imported"] == true => crate::i18n::tr("Imported from the other catalog").to_string(),
        "catalog.import" => crate::i18n::tr("Nothing to import").to_string(),
        "catalog.restoreUndo" => crate::i18n::tr("The restore was undone").to_string(),

        _ => return None,
    })
}

/// The width of a text field that shares its row with `beside` points of keys: `usual`, or what a window the user made
/// narrower or wider leaves.
fn field_width(ui: &egui::Ui, usual: f32, beside: f32) -> f32 {
    // (the field's own margin)
    let room = ui.available_width() - beside - 8.0;
    if crate::dialog_frame::fills(ui.ctx(), egui::Id::new("catalog-dialog")) { room.max(60.0) } else { usual }
}

fn field(ui: &mut egui::Ui, value: &mut String, width: f32) -> egui::Response {
    crate::text_field::at_width(ui, width, |ui| ui.add(egui::TextEdit::singleline(value).desired_width(width)))
}

fn text_row(ui: &mut egui::Ui, label: &str, value: &mut String, widget: &str) {
    ui.horizontal(|ui| {
        ui.add_sized([80.0, 20.0], egui::Label::new(crate::i18n::tr(label)));
        let width = field_width(ui, 300.0, 0.0);
        let r = field(ui, value, width);
        crate::widgets::register(ui.ctx(), widget, r.rect);
    });
}

fn folder_row(app: &mut LccApp, ui: &mut egui::Ui, label: &str, value: &mut String, widget: &str, button: &str) {
    ui.horizontal(|ui| {
        ui.add_sized([80.0, 20.0], egui::Label::new(crate::i18n::tr(label)));
        let width = field_width(ui, 230.0, crate::dialog_frame::key_width(ui, "Choose…"));
        let r = field(ui, value, width);
        crate::widgets::register(ui.ctx(), widget, r.rect);
        let r = ui.button(crate::i18n::tr("Choose…"));
        crate::widgets::register(ui.ctx(), button, r.rect);
        if r.clicked() {
            choose_location(app, ui.ctx());
        }
    });
}

/// A catalog dialog's Choose…: the folder comes back as `catalog.chooseLocation`, which fills the
/// dialog's folder once the chooser closes (the dialog is drawn from a copy: nothing in this frame).
fn choose_location(app: &mut LccApp, ctx: &egui::Context) {
    let req = crate::pick::PickRequest::folder(crate::i18n::tr("Choose Folder…"));
    crate::pick::choose(app, ctx, "catalog.chooseLocation", &json!({}), "path", req, crate::pick::folder_now, None);
}

pub(crate) fn buttons(ui: &mut egui::Ui, ok: &str, widget: &str, close: &mut bool) -> bool {
    let mut clicked = false;
    ui.add_space(4.0);
    if crate::look::dense(ui).is_some() {
        match crate::dialog_look::foot_keys(ui, &[("Cancel", "button:catalogCancel", true), (ok, widget, true)]) {
            Some(0) => *close = true,
            Some(_) => clicked = true,
            None => {}
        }
        return clicked;
    }
    ui.horizontal(|ui| {
        let r = ui.button(crate::i18n::tr("Cancel"));
        crate::widgets::register(ui.ctx(), "button:catalogCancel", r.rect);
        if r.clicked() {
            *close = true;
        }
        let r = ui.button(egui::RichText::new(crate::i18n::tr(ok)).strong());
        crate::widgets::register(ui.ctx(), widget, r.rect);
        clicked = r.clicked();
    });
    clicked
}

pub(crate) const SCHEDULES: &[(&str, &str)] = &[
    ("never", "Never"),
    ("everyExit", "Every time the app exits"),
    ("daily", "Once a day, when exiting"),
    ("weekly", "Once a week, when exiting"),
    ("monthly", "Once a month, when exiting"),
];
const DISCARD: &[(&str, &str)] = &[("never", "Never"), ("day", "After one day"), ("week", "After one week"), ("month", "After 30 days")];
const AT_IMPORT: &[(&str, &str)] = &[("minimal", lcc_brand::msgid("Minimal")), ("standard", "Standard"), ("full", "1:1")];
const EDGES: &[u64] = &[1024, 1440, 1680, 2048, 2560, 3840, 5120];

fn combo(ui: &mut egui::Ui, id: &str, label: &str, value: &mut Value, options: &[(&str, &str)]) {
    ui.horizontal(|ui| {
        ui.add_sized([150.0, 20.0], egui::Label::new(crate::i18n::tr(label)));
        let cur = value.as_str().unwrap_or("").to_string();
        let shown = options.iter().find(|(k, _)| *k == cur).map_or(cur.as_str(), |(_, l)| l);
        let r = egui::ComboBox::from_id_salt(id).selected_text(crate::i18n::tr(shown)).width(220.0).show_ui(ui, |ui| {
            for (k, l) in options {
                if ui.pick_label(cur == *k, crate::i18n::tr(l)).clicked() {
                    *value = json!(k);
                }
            }
        });
        crate::widgets::register(ui.ctx(), format!("combo:{id}"), r.response.rect);
    });
}

/// Where backups go and what goes in them.
fn backup_choices(app: &mut LccApp, ui: &mut egui::Ui, s: &mut Value) {
    let mut dir = s["backupDir"].as_str().unwrap_or("").to_string();
    folder_row(app, ui, "Backup folder", &mut dir, "field:catalogBackupDir", "button:catalogBackupDir");
    s["backupDir"] = json!(dir);
    for (key, label, widget) in [
        ("testIntegrity", "Test integrity before backing up", "check:catalogIntegrity"),
        ("optimize", "Optimize catalog after backing up", "check:catalogOptimize"),
    ] {
        let mut b = s[key].as_bool().unwrap_or(false);
        let r = ui.checkbox(&mut b, crate::i18n::tr(label));
        crate::widgets::register(ui.ctx(), widget, r.rect);
        s[key] = json!(b);
    }
    {
        let mut b = s["backupGenfill"].as_bool().unwrap_or(true);
        let r = ui.checkbox(&mut b, crate::i18n::tr("Include generative fills")).on_hover_text(crate::i18n::tr(
            "Generative fills can cost money or minutes to make, and can be large. Turn this off to leave them out of backups.",
        ));
        crate::widgets::register(ui.ctx(), "check:catalogBackupGenfill", r.rect);
        s["backupGenfill"] = json!(b);
        if let Some(bytes) = s["genfillBytes"].as_u64() {
            ui.label(egui::RichText::new(crate::i18n::tr_format!("Generative fills take {size} now.", size = crate::i18n::file_size(bytes))).weak());
        }
    }
}

fn settings_ui(app: &mut LccApp, ui: &mut egui::Ui, s: &mut Value, action: &mut Option<(String, Value)>) {
    ui.label(egui::RichText::new(crate::i18n::tr("Backup")).strong());
    combo(ui, "catalogBackup", "Back up catalog", &mut s["backup"], SCHEDULES);
    // nothing is backed up with Never: what a backup is made of can't matter (the values are kept)
    let scheduled = s["backup"] != "never";
    ui.add_enabled_ui(scheduled, |ui| backup_choices(app, ui, s));
    ui.separator();
    ui.label(egui::RichText::new(crate::i18n::tr("Library")).strong());
    {
        let mut b = s["rawJpegCompanions"].as_bool().unwrap_or(true);
        let r = ui
            .checkbox(&mut b, crate::i18n::tr("Treat JPEGs next to raw files as companions"))
            .on_hover_text(crate::i18n::tr(
                "At import, a JPEG with a raw's name beside it is not a photo of its own but the raw's companion: one thumbnail, one face scan, one set of metadata. It travels with the raw when copied, moved or renamed.",
            ));
        crate::widgets::register(ui.ctx(), "check:catalogCompanions", r.rect);
        s["rawJpegCompanions"] = json!(b);
    }
    if let Some(last) = s["lastBackup"].as_i64() {
        let when = lcc_catalog::dates::local(last).unwrap_or_else(|| lcc_catalog::dates::civil(last));
        let when = when.get(..19).unwrap_or(&when).replace('T', " ");
        ui.label(egui::RichText::new(format!("{} {}", crate::i18n::tr("Last backup:"), when)).weak());
    }
    ui.horizontal_wrapped(|ui| {
        let restore = (!s["lastRestore"].is_null()).then_some(("catalog.restoreUndo", "Undo Last Restore"));
        for (cmd, label) in [("catalog.backup", "Back Up Now"), ("catalog.checkIntegrity", "Test Integrity"), ("catalog.optimize", "Optimise")]
            .into_iter()
            .chain(restore)
        {
            let r = ui.button(crate::i18n::tr(label));
            crate::widgets::register(ui.ctx(), format!("button:{cmd}"), r.rect);
            if r.clicked() {
                *action = Some((cmd.into(), json!({})));
            }
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(crate::i18n::tr("Previews")).strong());
    ui.horizontal(|ui| {
        ui.add_sized([150.0, 20.0], egui::Label::new(crate::i18n::tr("Standard preview size")));
        let cur = s.field("previews").field("standardEdge").as_u64().unwrap_or(2048);
        let r = egui::ComboBox::from_id_salt("catalogEdge").selected_text(format!("{cur} px")).width(220.0).show_ui(ui, |ui| {
            for e in EDGES {
                if ui.pick_label(cur == *e, format!("{e} px")).clicked() {
                    *s.field_mut("previews").field_mut("standardEdge") = json!(e);
                }
            }
        });
        crate::widgets::register(ui.ctx(), "combo:catalogEdge", r.response.rect);
    });
    combo(ui, "catalogDiscard", "Discard 1:1 previews", s.field_mut("previews").field_mut("discardFull"), DISCARD);
    combo(ui, "catalogAtImport", "Build at import", s.field_mut("previews").field_mut("atImport"), AT_IMPORT);
}

/// The command that keeps what Catalog Settings says.
fn settings_chosen(s: &mut Value) -> (String, Value) {
    if s["backupDir"] == s["defaultBackupDir"] {
        s["backupDir"] = json!("");
    }
    let p = &s["previews"];
    (
        "catalog.settings".into(),
        json!({
            "backup": s["backup"], "backupDir": s["backupDir"], "testIntegrity": s["testIntegrity"], "optimize": s["optimize"],
            "rawJpegCompanions": s["rawJpegCompanions"], "backupGenfill": s["backupGenfill"],
            "previews": {"standardEdge": p["standardEdge"], "discardFull": p["discardFull"], "atImport": p["atImport"]},
        }),
    )
}

fn import_preview(ui: &mut egui::Ui, v: &Value, rule: &mut String, t: &crate::theme::Tokens) {
    let n = |k: &str| v[k].as_array().map_or(0, Vec::len);
    let rows = [
        (crate::i18n::tr("New photos"), n("newPhotos").to_string()),
        (crate::i18n::tr("Changed photos"), n("changed").to_string()),
        (crate::i18n::tr("  with changed settings"), v["changedSettings"].to_string()),
        (crate::i18n::tr("  with changed metadata"), v["changedMetadata"].to_string()),
        (crate::i18n::tr("Unchanged photos"), v["unchanged"].to_string()),
        (crate::i18n::tr("New collections"), n("newAlbums").to_string()),
        (crate::i18n::tr("Collections photos are added to"), n("extendedAlbums").to_string()),
    ];
    // what did not come across, only when something did not (a clean import shows none of these)
    let mut rows: Vec<(String, String)> = rows.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let count = |key: &str| v[key].as_u64().unwrap_or(0);
    if count("readLeftOut") > 0 {
        rows.push((crate::i18n::tr("Could not be read, left out").to_string(), count("readLeftOut").to_string()));
    }
    if count("readDamaged") > 0 {
        rows.push((crate::i18n::tr("  damaged on disk (failed checksum)").to_string(), count("readDamaged").to_string()));
    }
    if count("readEventsFailed") > 0 {
        rows.push((crate::i18n::tr("Changes that could not be applied").to_string(), count("readEventsFailed").to_string()));
    }
    if count("droppedTotal") > 0 {
        rows.push((crate::i18n::tr("Names in collections that are in neither catalog, left out").to_string(), count("droppedTotal").to_string()));
    }
    egui::Grid::new("import-catalog-preview").num_columns(2).show(ui, |ui| {
        for (k, v) in rows {
            ui.label(egui::RichText::new(k).color(t.text_label));
            ui.label(v);
            ui.end_row();
        }
    });
    if let Some(changed) = v["changed"].as_array().filter(|c| !c.is_empty()) {
        egui::ScrollArea::vertical().max_height(120.0).min_scrolled_height(120.0).show_following(ui, |ui| {
            for c in changed.iter().take(200) {
                let what = match (c["settingsDiffer"] == true, c["metadataDiffer"] == true) {
                    (true, true) => lcc_brand::msgid("settings, metadata"),
                    (true, false) => lcc_brand::msgid("settings"),
                    _ => lcc_brand::msgid("metadata"),
                };
                ui.label(egui::RichText::new(format!("{} · {}", c["fileName"].as_str().unwrap_or(""), crate::i18n::tr(what))).weak());
            }
        });
    }
    let rules = [
        ("keep", "Nothing (keep this catalog's version)"),
        ("replaceSettings", "Develop settings only"),
        ("replaceMetadata", "Metadata only"),
        ("replaceSettingsAndMetadata", "Metadata and develop settings"),
    ];
    ui.label(egui::RichText::new(crate::i18n::tr("For changed photos, replace:")).strong());
    for (k, l) in rules {
        let r = ui.radio_value(rule, k.to_string(), crate::i18n::tr(l));
        crate::widgets::register(ui.ctx(), format!("radio:importRule.{k}"), r.rect);
    }
}
