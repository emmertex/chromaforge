//! The Choose… buttons' commands: each puts a chosen path into the field of the dialog or form
//! that is open, or opens the dialog a chosen file starts. A button asks through
//! [`crate::pick::choose`], off the frame that drew it, and its answer comes back as one of these
//! commands; the control port and MCP pass the path and no chooser opens.

use serde_json::{Value, json};

use crate::LccApp;
#[cfg(not(target_arch = "wasm32"))]
use crate::catalog_ui::CatalogDialog;
use crate::pick::{PickRequest, Picked};
use crate::state::Dialog;

pub const COMMANDS: &[crate::menus::UiCommand] = &[
    ("catalog.chooseLocation", "Choose…", None, ""),
    ("lightroom.chooseLocation", "Choose…", None, ""),
    ("import.chooseDestination", "Choose…", None, ""),
    ("watermark.chooseImage", "Choose…", None, ""),
    ("editors.chooseApplication", "Browse…", None, ""),
    ("dialog.createFolder", "Create Folder…", None, ""),
    ("dialog.denoiseModel", "Install from file…", None, ""),
];

/// What each command takes, for the command list (`control::all_commands`).
pub fn params_doc(id: &str) -> Option<&'static str> {
    Some(match id {
        "catalog.chooseLocation" => {
            "{path?: a folder}: the open catalog dialog's folder (New Catalog's and Export as Catalog's Location, the Welcome screen's Location, Catalog Settings' Backup folder); without path, asks for one → {path}"
        }
        "lightroom.chooseLocation" => {
            "{path?: a folder}: the Lightroom catalog import's Location for a new catalog; without path, asks for one → {path}"
        }
        "import.chooseDestination" => {
            "{path?: a folder, tab?: true for the Import tab's settings (default: the open import review)}: where Copy and Move put the files; without path, asks for one → {path}"
        }
        "watermark.chooseImage" => {
            "{path?: an image file}: the graphic of the watermark being edited (the Watermark Editor, the Export dialog's, the Export module's or a publish service's watermark); without path, asks for one → {path}"
        }
        "editors.chooseApplication" => {
            "{path?: a program}: the Application of the external editor being edited (Settings ▸ External Editing); without path, asks for one → {path}"
        }
        "dialog.createFolder" => {
            "{parent?: a folder}: asks for the new folder's name, then creates it in parent (`folder.create`); without parent, asks for the folder first"
        }
        "dialog.denoiseModel" => "{path?: an .onnx file}: checks a denoise model file and opens its dialog to install it; without path, asks for one",
        _ => return None,
    })
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "catalog.chooseLocation" => catalog_location(app, p),
        "lightroom.chooseLocation" => lightroom_location(app, p),
        "import.chooseDestination" => import_destination(app, p),
        "watermark.chooseImage" => watermark_image(app, p),
        "editors.chooseApplication" => editor_application(app, p),
        "dialog.createFolder" => create_folder(app, p),
        "dialog.denoiseModel" => denoise_model(app, p),
        _ => return None,
    })
}

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    let folder = app.services.pick_folder.is_some() || app.services.picker.is_some();
    Some(match id {
        "catalog.chooseLocation" => app.catalog_ui.dialog.is_some(),
        "lightroom.chooseLocation" => matches!(app.ui.dialog, Some(Dialog::LightroomDestination { .. })),
        "watermark.chooseImage" => watermark_open(app),
        "dialog.createFolder" => folder,
        "dialog.denoiseModel" => app.services.pick_denoise_model.is_some() || app.services.picker.is_some(),
        "import.chooseDestination" => true,
        "editors.chooseApplication" => crate::panels::settings_external::has_draft(),
        _ => return None,
    })
}

/// The path in `p[key]`, or (without one) the chooser's answer: `Ok(Some)` to use now, `Ok(None)`
/// when it comes back later as this command.
fn path_or_ask(
    app: &mut LccApp,
    id: &str,
    p: &Value,
    key: &'static str,
    req: PickRequest,
    now: impl FnOnce(&mut crate::Services) -> Option<Vec<String>>,
) -> Result<Option<String>, String> {
    if let Some(v) = p.get(key) {
        return match v.as_str().map(str::trim) {
            Some(s) if !s.is_empty() => Ok(Some(s.to_string())),
            _ => Err(format!("{id}: {key} must be a non-empty string")),
        };
    }
    match crate::pick::ask(app, id, p, key, req, now) {
        Picked::Now(v) => Ok(v.into_iter().next()),
        Picked::Later => Ok(None),
        Picked::Unavailable => Err(format!("no file dialog here: pass `{key}`")),
    }
}

fn folder(app: &mut LccApp, id: &str, p: &Value, key: &'static str, title: &str) -> Result<Option<String>, String> {
    path_or_ask(app, id, p, key, PickRequest::folder(crate::i18n::tr(title)), crate::pick::folder_now)
}

fn filled(path: Option<String>, fill: impl FnOnce(&str) -> Result<(), String>) -> Result<Value, String> {
    let Some(path) = path else { return Ok(Value::Null) };
    fill(&path)?;
    Ok(json!({"path": path}))
}

#[cfg(not(target_arch = "wasm32"))]
fn catalog_location(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = folder(app, "catalog.chooseLocation", p, "path", "Choose Folder…")?;
    filled(path, |d| match app.catalog_ui.dialog.as_mut() {
        Some(CatalogDialog::Welcome { parent, .. } | CatalogDialog::NewCatalog { parent, .. } | CatalogDialog::ExportCatalog { parent, .. }) => {
            *parent = d.to_string();
            Ok(())
        }
        Some(CatalogDialog::Settings { settings }) => {
            if settings.is_null() {
                *settings = json!({});
            }
            let map = settings.as_object_mut().ok_or("catalog.chooseLocation: the catalog's settings aren't readable")?;
            map.insert("backupDir".into(), json!(d));
            Ok(())
        }
        _ => Err("catalog.chooseLocation: no catalog dialog with a folder is open".into()),
    })
}

/// The web build has no catalog dialogs with a folder.
#[cfg(target_arch = "wasm32")]
fn catalog_location(_app: &mut LccApp, _p: &Value) -> Result<Value, String> {
    Err("catalog.chooseLocation: unsupported in the browser".into())
}

fn lightroom_location(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = folder(app, "lightroom.chooseLocation", p, "path", "Choose Folder…")?;
    filled(path, |d| match app.ui.dialog.as_mut() {
        Some(Dialog::LightroomDestination { location, .. }) => {
            *location = d.to_string();
            Ok(())
        }
        _ => Err("lightroom.chooseLocation: the Lightroom catalog import isn't open".into()),
    })
}

fn import_destination(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let path = folder(app, "import.chooseDestination", p, "path", "Choose Folder…")?;
    let tab = p.get("tab").and_then(Value::as_bool).unwrap_or(false);
    filled(path, |d| {
        if tab {
            // a changed setting is no longer the chosen preset (as an edit in the tab does)
            let s = &mut app.ui.settings.import_tab;
            if s.opts.destination != d {
                s.opts.destination = d.to_string();
                s.preset_name.clear();
            }
            return Ok(());
        }
        match app.ui.dialog.as_mut() {
            Some(Dialog::Import { opts }) => {
                opts.destination = d.to_string();
                Ok(())
            }
            _ => Err("import.chooseDestination: the import review isn't open (pass tab: true for the Import tab)".into()),
        }
    })
}

/// The Export module's settings column is showing (no dialog over it: the module keeps its own form).
fn export_module_column(app: &LccApp) -> bool {
    app.ui.dialog.is_none() && app.ui.module == crate::module::ModuleId::Export && !crate::modern::on(app)
}

fn watermark_open(app: &LccApp) -> bool {
    match &app.ui.dialog {
        Some(Dialog::Watermark { .. }) => true,
        Some(Dialog::Export { opts, .. }) => opts.watermark.is_some(),
        #[cfg(not(target_arch = "wasm32"))]
        Some(Dialog::PublishService { opts, .. }) => opts.watermark.is_some(),
        _ => export_module_column(app),
    }
}

fn watermark_image(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let req = PickRequest::file(crate::i18n::tr("Choose…"), crate::i18n::tr("Photos"), lcc_engine::import::EXTENSIONS);
    let path = path_or_ask(app, "watermark.chooseImage", p, "path", req, |s| s.pick_files.as_mut().map(|f| f()))?;
    filled(path, |f| {
        let column = export_module_column(app);
        let wm = match app.ui.dialog.as_mut() {
            Some(Dialog::Watermark { wm, .. }) => wm,
            Some(Dialog::Export { opts, .. }) => opts.watermark.as_mut().ok_or("watermark.chooseImage: the export has no watermark")?,
            #[cfg(not(target_arch = "wasm32"))]
            Some(Dialog::PublishService { opts, .. }) => {
                opts.watermark.as_mut().ok_or("watermark.chooseImage: the publish service's export has no watermark")?
            }
            // the Export module's column takes it on its next frame
            _ if column => {
                app.ui.export_module_watermark = Some(f.to_string());
                return Ok(());
            }
            _ => return Err("watermark.chooseImage: no watermark is being edited".into()),
        };
        wm.image = f.to_string();
        Ok(())
    })
}

fn editor_application(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let req = PickRequest { kind: crate::pick::PickKind::File, ..PickRequest::folder(crate::i18n::tr("Choose the Editor's Program")) };
    let path = path_or_ask(app, "editors.chooseApplication", p, "path", req, |s| s.pick_executable.as_mut().map(|f| f()))?;
    filled(path, |f| {
        if crate::panels::settings_external::set_draft_application(f) {
            Ok(())
        } else {
            Err("editors.chooseApplication: no external editor is being edited".into())
        }
    })
}

fn create_folder(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    match folder(app, "dialog.createFolder", p, "parent", "Create Folder…")? {
        Some(parent) => {
            crate::panels::folders::create_prompt(app, &parent);
            Ok(json!({"parent": parent}))
        }
        None => Ok(Value::Null),
    }
}

fn denoise_model(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let req = PickRequest::file(crate::i18n::tr("Install from file…"), crate::i18n::tr("ONNX model"), &["onnx"]);
    match path_or_ask(app, "dialog.denoiseModel", p, "path", req, |s| s.pick_denoise_model.as_mut().map(|f| f()))? {
        Some(path) => crate::panels::denoise::open_model_file(app, &path),
        None => Ok(Value::Null),
    }
}
