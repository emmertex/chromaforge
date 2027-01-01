use crate::json_ext::JsonExt as _;
use egui::RichText;
use serde_json::{Value, json};

use super::settings::{check, hint, row};
use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

const REFRESH_SECS: f64 = 2.0;

/// The width a folder's path is given where the page has it.
const PATH_W: f32 = 380.0;

fn entry(id: &str, label: &str, path: Option<String>, custom: bool, change: bool, reset: bool, note: &str) -> Value {
    json!({"id": id, "label": label, "path": path, "custom": custom, "change": change, "reset": reset, "note": note})
}

pub fn folders(app: &mut LccApp) -> Value {
    let can_pick = app.services.pick_folder.is_some();
    let mut out = Vec::new();
    let library = app.session.library.as_ref().map(|l| l.dir.display().to_string());
    out.push(entry("library", "Library", library, true, can_pick, false, lcc_brand::msgid("The open catalog: its records, previews and settings.")));
    let last = last_export_dir(app);
    let export = last.clone().or_else(|| Some(crate::computer::export_dir(app)).filter(|d| !d.is_empty()));
    out.push(entry(
        "export",
        "Export",
        export,
        last.is_some(),
        true,
        last.is_some(),
        lcc_brand::msgid("Where File → Export puts photos unless you choose another folder."),
    ));
    if !cfg!(target_arch = "wasm32") {
        let auto = app.session.import_defaults.auto_folder.clone();
        let on = app.session.import_defaults.auto_active_folder().is_some();
        out.push(entry(
            "autoImport",
            "Auto Import",
            auto,
            on,
            can_pick,
            on,
            lcc_brand::msgid("Photos that arrive here are added as soon as they're complete."),
        ));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let loc = app.session.execute("library.smartPreviewsLocation", &json!({})).unwrap_or(Value::Null);
        if !loc.is_null() {
            let custom = loc.field("custom").as_bool().unwrap_or(false);
            let path = loc.field("path").as_str().map(str::to_string);
            out.push(entry("smartPreviews", "Smart previews", path, custom, can_pick, custom, "Moving it moves the smart previews already built."));
        }
    }
    if let Some(access) = &app.services.storage_access {
        let state = if (access.granted)() { "All files" } else { "Only the files and folders you pick" };
        out.push(entry(
            "deviceStorage",
            "Device storage",
            Some(state.to_string()),
            true,
            true,
            false,
            "With access to all files, folders on the device are read where they are instead of being copied.",
        ));
    }
    if app.services.camera_roll.is_some() {
        let mut e = entry(
            "cameraRoll",
            lcc_brand::msgid("Camera roll"),
            Some("DCIM/Camera".to_string()),
            true,
            true,
            false,
            lcc_brand::msgid(
                "Adds the photos taken with this device to the catalog (asks for access to your photos). While watched, new photos are added on their own.",
            ),
        );
        *e.field_mut("watch") = json!(app.ui.camera_roll_watch);
        out.push(e);
    }
    let st = app.session.lens_db.status();
    let lens = st.field("dir").as_str().map(str::to_string);
    let env = st.field("origin") == "env";
    out.push(entry(
        "lensProfiles",
        "Lens profiles",
        lens,
        st.field("configured").is_string(),
        !env,
        false,
        lcc_brand::msgid("The lens database lens corrections fall back to."),
    ));
    for (id, label, cmd) in [
        ("faceModels", lcc_brand::msgid("Face models"), "faces.models.list"),
        ("denoiseModels", lcc_brand::msgid("Denoise models"), "denoise.models.list"),
        ("mlModels", lcc_brand::msgid("Semantic search models"), "ml.models.list"),
    ] {
        let dir = app.session.execute(cmd, &json!({})).ok().and_then(|v| v.field("dir").as_str().map(str::to_string));
        out.push(entry(id, label, dir, false, false, false, lcc_brand::msgid("Models you install are kept here.")));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let dir = crate::computer::config_dir(app);
        let note = lcc_brand::env_var("CONFIG_DIR");
        out.push(entry(
            "settings",
            "Settings",
            dir,
            false,
            false,
            false,
            &format!("App settings, keymaps and downloads. Set {note} to keep them elsewhere."),
        ));
    }
    Value::Array(out)
}

fn last_export_dir(app: &LccApp) -> Option<String> {
    let dir = app.session.last_export.as_ref()?.get("dir")?.as_str()?.trim();
    (!dir.is_empty()).then(|| dir.to_string())
}

pub fn export_folder(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let reset = p.get("reset").and_then(Value::as_bool).unwrap_or(false);
    let dir = if reset {
        None
    } else {
        match p.get("dir").and_then(Value::as_str).map(str::trim).filter(|d| !d.is_empty()) {
            Some(d) => Some(d.to_string()),
            None => {
                let req = crate::pick::PickRequest::folder(crate::i18n::tr("Choose Export Folder"));
                match crate::pick::ask(app, "app.exportFolder", p, "dir", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])) {
                    crate::pick::Picked::Now(v) => match v.into_iter().next() {
                        Some(d) => Some(d),
                        None => return Ok(Value::Null),
                    },
                    crate::pick::Picked::Later => return Ok(Value::Null),
                    crate::pick::Picked::Unavailable => return Err("no folder dialog here: pass {dir}".into()),
                }
            }
        }
    };
    let mut last = match app.session.last_export.take() {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    match &dir {
        Some(d) => last.insert("dir".into(), json!(d)),
        None => last.remove("dir"),
    };
    app.session.last_export = Some(Value::Object(last));
    app.session.save_prefs().map_err(|e| format!("export folder not saved: {e}"))?;
    let effective = dir.unwrap_or_else(|| crate::computer::export_dir(app));
    // the Export module keeps its settings while the app runs: its Folder row follows (#1881)
    app.ui.export_module_folder = Some(effective.clone());
    Ok(json!({"dir": effective}))
}

pub(crate) fn act(app: &mut LccApp, ctx: &egui::Context, id: &str, reset: bool) -> Result<Value, String> {
    // the folder comes back as the command once the chooser closes
    let pick = |app: &mut LccApp, command: &str, params: Value, key: &'static str| {
        let req = crate::pick::PickRequest::folder(crate::i18n::tr("Choose Folder…"));
        crate::pick::choose(app, ctx, command, &params, key, req, crate::pick::folder_now, None);
        Ok(Value::Null)
    };
    match (id, reset) {
        ("library", _) => app.run("app.openLibrary", json!({})),
        ("export", false) => app.run("app.exportFolder", json!({})),
        ("export", true) => app.run("app.exportFolder", json!({"reset": true})),
        ("autoImport", false) => pick(app, "library.autoImport", json!({}), "folder"),
        ("autoImport", true) => app.run("library.autoImport", json!({"folder": null})),
        ("smartPreviews", false) => pick(app, "library.smartPreviewsLocation", json!({"existing": "move"}), "path"),
        ("smartPreviews", true) => app.run("library.smartPreviewsLocation", json!({"reset": true, "existing": "move"})),
        ("lensProfiles", false) => app.run("app.lensDbFolder", json!({})),
        ("deviceStorage", false) => app.run("app.allFilesAccess", json!({})),
        ("cameraRoll", false) => crate::camera_roll::add_and_watch(app),
        _ => Ok(Value::Null),
    }
}

pub fn settings_tab(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    use crate::i18n::tr;
    let cache = egui::Id::new("settings-folders");
    let now = ui.input(|i| i.time);
    let list = match ui.data(|d| d.get_temp::<(f64, Value)>(cache)) {
        Some((at, v)) if now - at < REFRESH_SECS => v,
        _ => {
            let v = folders(app);
            ui.data_mut(|d| d.insert_temp(cache, (now, v.clone())));
            v
        }
    };
    super::settings::heading_help(ui, t, tr("Folders"), "folders");
    hint(ui, t, tr("Every folder {app} uses. Changes apply at once; each is also on its own tab."));
    let mut action = None;
    for f in list.as_array().into_iter().flatten() {
        let id = f["id"].as_str().unwrap_or_default();
        let custom = f["custom"].as_bool().unwrap_or(false);
        let path = f["path"].as_str().map(str::to_string);
        ui.add_space(4.0);
        row(ui, t, f["label"].as_str().unwrap_or_default(), |ui| {
            let text = match &path {
                Some(p) if id == "deviceStorage" => tr(p).to_string(),
                Some(p) if custom || id == "library" => p.clone(),
                Some(p) => format!("{p}  ({})", tr("default")),
                None if id == "library" => tr("In memory (nothing is saved)").to_string(),
                None => tr("None").to_string(),
            };
            let label = egui::Label::new(RichText::new(&text).color(if path.is_some() { t.text } else { t.text_dim }));
            let width = ui.available_width();
            let l = if width < PATH_W {
                // a phone has no pointer to hover for the rest of a shortened path: all of it, on as many lines as it takes
                ui.vertical(|ui| ui.add(label.wrap())).inner
            } else {
                ui.allocate_ui(egui::vec2(PATH_W, 20.0), |ui| ui.add(label.truncate())).inner.on_hover_text(&text)
            };
            register(ui.ctx(), format!("label:folder-{id}"), l.rect);
        });
        let (change, reset) = (f["change"].as_bool().unwrap_or(false), f["reset"].as_bool().unwrap_or(false));
        crate::dialog_frame::control_row(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // a phone: the note goes under the buttons, where it has the whole column to wrap in
            let narrow = ui.available_width() < PATH_W;
            let change_label = if id == "cameraRoll" { "Import…" } else { "Change…" };
            if change && crate::widgets::text_button(ui, &format!("folderChange-{id}"), change_label, false).clicked() {
                action = Some((id.to_string(), false));
            }
            if reset {
                let label = if id == "autoImport" { "Turn Off" } else { lcc_brand::msgid("Use Default") };
                if crate::widgets::text_button(ui, &format!("folderReset-{id}"), label, false).clicked() {
                    action = Some((id.to_string(), true));
                }
            }
            if let Some(mut on) = f["watch"].as_bool()
                && check(ui, "folderWatchCameraRoll", &mut on, "Watch for new photos")
            {
                crate::camera_roll::set_watch(app, on);
                ui.data_mut(|d| d.remove::<(f64, Value)>(cache));
            }
            let note = f["note"].as_str().unwrap_or_default();
            let note = if id == "settings" {
                let variable = lcc_brand::env_var("CONFIG_DIR");
                crate::i18n::tr_format!("App settings, keymaps and downloads. Set {variable} to keep them elsewhere.", variable = variable)
            } else {
                tr(note).to_string()
            };
            let note = egui::Label::new(RichText::new(note).size(11.0).color(t.text_dim)).wrap();
            let r = if narrow {
                if change || reset || f["watch"].is_boolean() {
                    ui.end_row();
                }
                // (a block of its own: text wrapped in the row itself has its lines a button's height apart)
                ui.vertical(|ui| ui.add(note)).inner
            } else {
                ui.add(note)
            };
            register(ui.ctx(), format!("note:folder-{id}"), r.rect);
        });
    }
    if let Some((id, reset)) = action {
        ui.data_mut(|d| d.remove::<(f64, Value)>(cache));
        if let Err(e) = act(app, &ui.ctx().clone(), &id, reset) {
            app.toast_error(ui.ctx(), e);
        }
    }
    if app.services.pick_folder.is_none() {
        hint(ui, t, tr("No folder dialog here: agents set these through the commands each tab uses."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> LccApp {
        LccApp::new(lcc_engine::Session::new(), crate::Services::default())
    }

    fn find<'a>(list: &'a Value, id: &str) -> &'a Value {
        list.as_array().unwrap().iter().find(|f| f["id"] == id).unwrap()
    }

    #[test]
    fn lists_the_folders_set_elsewhere() {
        let mut app = app();
        let list = app.run("app.folders", json!({})).unwrap();
        for id in ["library", "export", "lensProfiles", "faceModels", "denoiseModels"] {
            assert!(list.as_array().unwrap().iter().any(|f| f["id"] == id), "{id} missing: {list}");
        }
    }

    #[test]
    fn export_folder_is_set_and_reset() {
        let mut app = app();
        let dir = std::env::temp_dir().join("lc-folders-export").display().to_string();
        app.run("app.exportFolder", json!({"dir": dir})).unwrap();
        let list = app.run("app.folders", json!({})).unwrap();
        assert_eq!(find(&list, "export")["path"], json!(dir));
        assert_eq!(find(&list, "export")["custom"], json!(true));
        assert_eq!(app.session.last_export.as_ref().unwrap()["dir"], json!(dir));
        app.run("app.exportFolder", json!({"reset": true})).unwrap();
        let list = app.run("app.folders", json!({})).unwrap();
        assert_eq!(find(&list, "export")["custom"], json!(false));
    }

    #[test]
    fn device_storage_access_is_shown_and_asked_for_where_the_host_has_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut app = app();
        let list = app.run("app.folders", json!({})).unwrap();
        assert!(!list.as_array().unwrap().iter().any(|f| f["id"] == "deviceStorage"));
        assert!(app.run("app.allFilesAccess", json!({})).is_err());
        let granted = Arc::new(AtomicBool::new(false));
        let (read, set) = (granted.clone(), granted.clone());
        let services = crate::Services {
            storage_access: Some(crate::StorageAccess {
                granted: Box::new(move || read.load(Ordering::Relaxed)),
                ask: Box::new(move || {
                    set.store(true, Ordering::Relaxed);
                    Ok(())
                }),
            }),
            ..Default::default()
        };
        let mut app = LccApp::new(lcc_engine::Session::new(), services);
        let list = app.run("app.folders", json!({})).unwrap();
        assert_eq!(find(&list, "deviceStorage")["change"], json!(true));
        let r = app.run("app.allFilesAccess", json!({})).unwrap();
        assert_eq!(r["granted"], json!(true));
        assert!(granted.load(Ordering::Relaxed));
    }

    /// Settings > Folders in a window `size` large, as a phone offers it (camera roll, storage access) and with an export folder whose path is wider than a phone.
    fn folders_page(size: [f32; 2]) -> crate::headless::Headless {
        let services = crate::Services {
            camera_roll: Some(Box::new(|| Err("none in a test".into()))),
            storage_access: Some(crate::StorageAccess { granted: Box::new(|| false), ask: Box::new(|| Ok(())) }),
            ..Default::default()
        };
        let mut h = crate::headless::Headless::new(LccApp::new(lcc_engine::Session::new(), services), size, 1.0);
        let t = std::time::Duration::from_secs(20);
        let dir = std::env::temp_dir().join("a-folder-with-a-long-name".repeat(6)).display().to_string();
        for (command, params) in
            [("view.modernLayout", json!({"on": true})), ("app.exportFolder", json!({"dir": dir})), ("app.settings", json!({"tab": "folders"}))]
        {
            let r = h.request("engine.execute", json!({"command": command, "params": params}), t);
            assert_eq!(r["ok"], true, "{command}: {r}");
        }
        h.settle(std::time::Duration::from_secs(120));
        h
    }

    #[test]
    fn the_folders_page_fits_a_phone() {
        let h = folders_page([384.0, 832.0]);
        let page = h.app.widgets.iter().find(|(w, _)| w == "settings:rows").map(|(_, r)| *r).expect("the page");
        let shown: Vec<_> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("label:folder-") || w.starts_with("note:folder-")).collect();
        for id in ["export", "cameraRoll", "deviceStorage"] {
            assert!(shown.iter().any(|(w, _)| *w == format!("note:folder-{id}")), "{id}: {shown:?}");
        }
        assert!(shown.iter().any(|(w, _)| w == "label:folder-export"), "{shown:?}");
        for (id, r) in shown {
            assert!(r.left() >= page.left() && r.right() <= page.right(), "{id} {r:?} leaves the page {page:?}");
        }
    }

    /// A phone cannot hover for the rest of a shortened path, so the page shows all of it, and a finger reaches its end.
    #[test]
    fn a_phone_shows_whole_paths_and_scrolls_to_the_last_folder() {
        let mut h = folders_page([384.0, 832.0]);
        let rect = |h: &crate::headless::Headless, id: &str| h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r);
        let (one, path) = (rect(&h, "label:folder-library").expect("a short one"), rect(&h, "label:folder-export").expect("the long path"));
        assert!(path.height() >= 3.0 * one.height(), "the path takes the lines it needs: {path:?}, one line {one:?}");

        let last = folders(&mut h.app).as_array().and_then(|l| l.last()).map(|f| format!("note:folder-{}", f["id"].as_str().unwrap_or_default()));
        let last = last.expect("a folder");
        let page = rect(&h, "settings:rows").expect("the page");
        let t = std::time::Duration::from_secs(20);
        // (the offer to add the camera roll lies over Settings until it is answered)
        let r = h.request("ui.clickWidget", json!({"id": "button:cameraRollNotNow"}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(t);
        for _ in 0..12 {
            // one finger, as Android sends it: a touch and the pointer it moves
            for k in 0..=8 {
                let pos = egui::pos2(page.center().x, 700.0 - 60.0 * k as f32);
                let phase = [egui::TouchPhase::Start, egui::TouchPhase::Move, egui::TouchPhase::End][usize::from(k > 0) + usize::from(k == 8)];
                let touch = egui::Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(1), phase, pos, force: None };
                h.app.synthetic.extend([touch, egui::Event::PointerMoved(pos)]);
                if k % 8 == 0 {
                    let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::default());
                    h.app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: k == 0, modifiers });
                }
                h.step();
            }
            h.settle(t);
        }
        let r = rect(&h, &last).expect("the last note is drawn");
        assert!(r.top() >= page.top() && r.bottom() <= page.bottom(), "{last} {r:?} can be read in {page:?}");
    }

    #[test]
    fn a_wide_folders_page_gives_a_path_its_usual_width() {
        let h = folders_page([1280.0, 800.0]);
        let rect = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).expect("drawn");
        let path = rect("label:folder-export");
        assert!(path.width() > 360.0 && path.width() <= 380.0, "{path:?}");
        assert!(rect("note:folder-export").left() > path.left() + 60.0, "the note stays after the buttons");
    }

    #[test]
    fn export_folder_without_a_dialog_is_an_error() {
        let mut app = app();
        assert!(app.run("app.exportFolder", json!({"dir": "   "})).is_err());
    }
}
