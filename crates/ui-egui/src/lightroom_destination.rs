use std::path::{Path, PathBuf};

use lcc_engine::lightroom_import::{IMPORT, LABEL_ANSWERS};
use serde_json::{Map, Value, json};

use crate::LccApp;
use crate::state::{Dialog, LightroomImport};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Open,

    New,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub into: Option<Destination>,

    pub name: Option<String>,

    pub location: Option<String>,

    /// What is said about the names of colour labels, as the import takes it.
    pub labels: Map<String, Value>,
}

impl Request {
    pub fn parse(p: &Value) -> Result<Request, String> {
        let into = match p.get("into") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "open" => Some(Destination::Open),
            Some(Value::String(s)) if s == "new" => Some(Destination::New),
            Some(v) => return Err(format!("file.importLightroom: `into` must be \"open\" or \"new\", not {v}")),
        };
        let text = |key: &str| match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(v) => Err(format!("file.importLightroom: `{key}` must be a string, not {v}")),
        };
        let labels =
            ["reviewLabels"].iter().chain(&LABEL_ANSWERS).filter_map(|key| Some((key.to_string(), p.get(key).filter(|v| !v.is_null())?.clone())));
        Ok(Request { into, name: text("name")?, location: text("location")?, labels: labels.collect() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    Merge,

    NewLibrary,

    Ask { new_library: bool },
}

pub fn decide(setting: LightroomImport, on_disk: bool, photos: usize, into: Option<Destination>) -> Plan {
    match into {
        Some(Destination::Open) => Plan::Merge,
        Some(Destination::New) => Plan::NewLibrary,
        None if !on_disk || setting == LightroomImport::AlwaysMerge => Plan::Merge,
        None => Plan::Ask { new_library: photos > 0 },
    }
}

fn library_photos(app: &LccApp) -> usize {
    app.session.catalog.photos().filter(|p| p.in_library()).count()
}

fn library_dir(app: &LccApp) -> Option<PathBuf> {
    app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone())
}

pub fn default_location(app: &LccApp) -> Option<PathBuf> {
    library_dir(app).and_then(|d| d.parent().map(Path::to_path_buf))
}

pub fn default_name(catalog: &Path, location: Option<&Path>) -> String {
    let stem = catalog.file_stem().map(|s| s.to_string_lossy().trim().to_string()).filter(|s| !s.is_empty());
    let stem = stem.unwrap_or_else(|| "Lightroom Catalog".to_string());
    match location {
        Some(loc) => crate::panels::settings::free_name(loc, &stem).file_name().map_or(stem.clone(), |n| n.to_string_lossy().into_owned()),
        None => stem,
    }
}

/// Whether there is a Lightroom catalog file, or a Capture One catalog (a folder or a package), at `path`.
fn catalog_there(path: &str) -> bool {
    Path::new(path).is_file() || crate::lightroom_import::is_capture_one(Path::new(path))
}

/// Whether something runs that an import can't start beside. An import that only waits for an answer gives way.
#[cfg(not(target_arch = "wasm32"))]
fn busy(app: &LccApp) -> Result<(), String> {
    if asks(app) { crate::lightroom_import::busy_besides_import(app) } else { crate::lightroom_import::busy(app) }
}

pub fn import(app: &mut LccApp, path: &str, req: &Request) -> Result<Value, String> {
    if cfg!(target_arch = "wasm32") {
        return app.run(IMPORT, json!({"path": path}));
    }
    let on_disk = library_dir(app).is_some();
    // (an import of this catalog that is not finished is asked about first: a second one beside it, into a new library, would
    // leave the person with two halves and no question)
    let unfinished = crate::lightroom_ask::unfinished(app).iter().any(|i| i.is_of(path));
    let into = req.into.or(unfinished.then_some(Destination::Open));
    match decide(app.ui.settings.lightroom_import, on_disk, library_photos(app), into) {
        Plan::Merge => app.run(IMPORT, with(json!({"path": path}), &req.labels)),
        Plan::NewLibrary => into_new_library(app, path, req),
        Plan::Ask { new_library } => {
            busy(app)?;
            if !catalog_there(path) {
                return Err(format!("{path}: there is no Lightroom catalog file here"));
            }
            let location = req.location.clone().or_else(|| default_location(app).map(|d| d.to_string_lossy().into_owned())).unwrap_or_default();
            let name = req.name.clone().unwrap_or_else(|| default_name(Path::new(path), (!location.is_empty()).then_some(Path::new(&location))));
            stop_asking(app);
            app.ui.dialog = Some(Dialog::LightroomDestination {
                catalog: path.to_string(),
                library: crate::panels::settings::open_library_name(app).unwrap_or_default(),
                photos: library_photos(app),
                new_library,
                name,
                location,
                dont_ask: false,
                generation: app.session.library_generation(),
                labels: req.labels.clone(),
            });
            Ok(json!({"asking": true, "path": path, "into": if new_library { "new" } else { "open" }}))
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use crate::lightroom_streamed::{asks, stop_asking};

#[cfg(target_arch = "wasm32")]
use crate::lightroom_import::busy;

#[cfg(target_arch = "wasm32")]
fn stop_asking(_app: &mut LccApp) {}

/// A new library is not made before its catalog's label names are settled: a cancelled import leaves nothing behind. The reply
/// while they are read, `None` when they are settled or nobody asked to be asked. `Err`: what is said about them is no good.
#[cfg(not(target_arch = "wasm32"))]
fn review_labels(app: &mut LccApp, path: &str, params: &Value, labels: &Map<String, Value>) -> Result<Option<Value>, String> {
    let review = lcc_engine::lightroom_import::LabelReview::of(&app.session, &with(json!({"path": path}), labels)).map_err(|e| e.to_string())?;
    if labels.get("reviewLabels") != Some(&Value::Bool(true)) || labels.contains_key("labelColors") {
        return Ok(None);
    }
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    crate::lightroom_streamed::start_label_review(app, review, "file.importLightroom", params, &ctx).map(Some).map_err(|e| e.message)
}

#[cfg(target_arch = "wasm32")]
fn review_labels(_app: &mut LccApp, _path: &str, _params: &Value, _labels: &Map<String, Value>) -> Result<Option<Value>, String> {
    Ok(None)
}

fn into_new_library(app: &mut LccApp, path: &str, req: &Request) -> Result<Value, String> {
    busy(app)?;
    if !catalog_there(path) {
        return Err(format!("{path}: there is no Lightroom catalog file here"));
    }
    let location = match req.location.as_deref().map(str::trim) {
        Some("") => return Err("file.importLightroom: choose where to put the new catalog (`location`)".into()),
        Some(l) => PathBuf::from(l),
        None => default_location(app).ok_or("file.importLightroom: no catalog is open on disk to put the new one next to; give `location`")?,
    };
    if !location.is_absolute() {
        return Err(format!("file.importLightroom: {}: the location must be a full folder path", location.display()));
    }
    let name = req.name.clone().unwrap_or_else(|| default_name(Path::new(path), Some(&location)));
    let params = params(path, true, &name, &location.to_string_lossy(), &req.labels);
    if crate::lightroom_import::is_capture_one(Path::new(path)) {
        // (what its import refuses is refused before there is a library for it)
        lcc_engine::lightroom_import::route(&app.session, &with(json!({"path": path}), &req.labels)).map_err(|e| e.to_string())?;
    } else if !req.labels.is_empty() {
        let dir = location.join(crate::panels::settings::valid_library_name(&name, "file.importLightroom")?);
        crate::panels::settings::free_for_library(&dir)?;
        if let Some(reading) = review_labels(app, path, &params, &req.labels)? {
            return Ok(reading);
        }
    }
    // (its question is answered by this call)
    stop_asking(app);
    // the new catalog's question about running tasks comes first, and the import follows it once they have stopped
    if let Some(asking) = crate::panels::settings::ask_before_switch(app, "file.importLightroom", params) {
        return Ok(asking);
    }
    let library = app.run("app.newLibrary", json!({"path": location.to_string_lossy(), "name": name}))?;
    let mut started = app.run(IMPORT, with(json!({"path": path}), &req.labels))?;
    if let Some(o) = started.as_object_mut() {
        o.insert("library".into(), library);
    }
    Ok(started)
}

/// `params` and what is said about label names.
fn with(mut params: Value, labels: &Map<String, Value>) -> Value {
    if let Some(p) = params.as_object_mut() {
        p.extend(labels.clone());
    }
    params
}

fn params(catalog: &str, new_library: bool, name: &str, location: &str, labels: &Map<String, Value>) -> Value {
    let to = if new_library {
        json!({"path": catalog, "into": "new", "name": name, "location": location})
    } else {
        json!({"path": catalog, "into": "open"})
    };
    with(to, labels)
}

pub fn confirm(app: &mut LccApp, dialog: &Dialog) -> Result<Value, String> {
    let Dialog::LightroomDestination { catalog, new_library, name, location, dont_ask, generation, labels, .. } = dialog else {
        return Err("not the Lightroom catalog destination window".into());
    };
    if *generation != app.session.library_generation() {
        return Err(crate::i18n::tr("Another catalog was opened since this window appeared: nothing was imported").to_string());
    }
    // (whoever answers this window is there to be asked about the label names too)
    let mut labels = labels.clone();
    labels.entry("reviewLabels").or_insert(Value::Bool(true));
    let r = app.run("file.importLightroom", params(catalog, *new_library, name, location, &labels))?;
    if !*new_library && *dont_ask {
        app.ui.settings.lightroom_import = LightroomImport::AlwaysMerge;
    }
    Ok(r)
}

pub fn keeps_open_on_error(app: &LccApp, dialog: &Dialog) -> bool {
    matches!(dialog, Dialog::LightroomDestination { generation, .. } if *generation == app.session.library_generation())
}

pub fn ok_label(dialog: &Dialog) -> &'static str {
    match dialog {
        Dialog::LightroomDestination { new_library: true, .. } => "Create Catalog and Import",
        _ => "Import",
    }
}

pub fn body(app: &mut LccApp, ui: &mut egui::Ui, dialog: &mut Dialog) {
    let Dialog::LightroomDestination { catalog, library, photos, new_library, name, location, dont_ask, .. } = dialog else { return };
    let t = crate::theme::Tokens::get(ui.ctx());
    let tr = crate::i18n::tr;
    let file = Path::new(catalog.as_str()).file_name().map_or_else(|| catalog.clone(), |n| n.to_string_lossy().into_owned());
    ui.label(if crate::lightroom_import::is_capture_one(Path::new(catalog.as_str())) {
        crate::i18n::tr_format!("Where should the Capture One catalog “{catalog}” go?", catalog = file)
    } else {
        crate::i18n::tr_format!("Where should the Lightroom catalog “{catalog}” go?", catalog = file)
    });
    ui.label(egui::RichText::new(catalog.as_str()).color(t.text_dim));
    ui.add_space(4.0);
    let n = *photos;
    let merge = crate::i18n::tr_format!(
        "Merge into the open catalog “{library}” ({count} photo{})",
        if n == 1 { "" } else { "s" },
        library = library,
        count = n
    );
    let r = ui.radio_value(new_library, false, merge);
    crate::widgets::register(ui.ctx(), "radio:lightroomDestination-open", r.rect);
    let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
    let note = |ui: &mut egui::Ui, text: &str| {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add(egui::Label::new(egui::RichText::new(text).color(t.text_dim)).wrap());
        });
    };
    note(
        ui,
        if n == 0 {
            tr("The catalog is empty: the imported catalog's photos, collections and edits become its first.")
        } else {
            tr("The imported catalog's photos, collections and edits join the ones already in this catalog.")
        },
    );
    let r = ui.radio_value(new_library, true, tr("Create a new catalog"));
    crate::widgets::register(ui.ctx(), "radio:lightroomDestination-new", r.rect);
    ui.add_enabled_ui(*new_library, |ui| {
        let font = egui::TextStyle::Body.resolve(ui.style());
        let caption_w = [tr("Catalog name"), tr("Location")]
            .iter()
            .map(|c| ui.painter().layout_no_wrap(c.to_string(), font.clone(), t.text_label).size().x)
            .fold(60.0_f32, f32::max)
            + 8.0;
        let caption = |ui: &mut egui::Ui, text: &str| {
            ui.allocate_ui_with_layout(egui::vec2(caption_w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_width(caption_w);
                ui.label(egui::RichText::new(text).color(t.text_label));
            });
        };
        ui.horizontal(|ui| {
            ui.add_space(indent);
            caption(ui, tr("Catalog name"));
            crate::text_field::TextField::singleline("field:lightroomLibraryName", name)
                .label(tr("Catalog name"))
                .width(ui.available_width().max(120.0))
                .show(ui);
        });
        ui.horizontal(|ui| {
            ui.add_space(indent);
            caption(ui, tr("Location"));
            let choose = app.services.pick_folder.is_some();
            // the field leaves the button the width its text needs: a width guessed for it was too small at larger
            // text, and the row, hence the window, grew a little each frame
            let button_w = if choose { crate::widgets::text_button_width(ui, tr("Choose…")) + ui.spacing().item_spacing.x } else { 0.0 };
            crate::text_field::TextField::singleline("field:lightroomLibraryLocation", location)
                .label(tr("Location"))
                .width((ui.available_width() - button_w).max(0.0))
                .show(ui);
            if choose && crate::widgets::text_button(ui, "lightroomLibraryChoose", tr("Choose…"), false).clicked() {
                choose_location(app, ui.ctx());
            }
        });
        note(ui, tr("{app} opens the new catalog, then imports the Lightroom catalog into it. Its folder must be new or empty."));
    });
    ui.add_space(4.0);

    let mut ticked = *dont_ask && !*new_library;
    let c = ui.add_enabled(!*new_library, egui::Checkbox::new(&mut ticked, tr("Don't ask again (always merge into the open catalog)")));
    crate::widgets::register(ui.ctx(), "check:lightroomDontAsk", c.rect);
    if !*new_library {
        *dont_ask = ticked;
    }
    ui.label(
        egui::RichText::new(tr("To be asked again: Settings → General → When importing a Lightroom or Capture One catalog."))
            .size(11.0)
            .color(t.text_dim),
    );
}

/// Location's Choose…: the folder comes back as `lightroom.chooseLocation`.
pub(crate) fn choose_location(app: &mut LccApp, ctx: &egui::Context) {
    let req = crate::pick::PickRequest::folder(crate::i18n::tr("Choose Folder…"));
    crate::pick::choose(app, ctx, "lightroom.chooseLocation", &json!({}), "path", req, crate::pick::folder_now, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_the_library_and_into_decide() {
        use Destination::{New, Open};
        use LightroomImport::{AlwaysMerge, Ask};
        for setting in [Ask, AlwaysMerge] {
            for on_disk in [true, false] {
                for photos in [0, 5] {
                    assert_eq!(decide(setting, on_disk, photos, Some(Open)), Plan::Merge);
                    assert_eq!(decide(setting, on_disk, photos, Some(New)), Plan::NewLibrary);
                }
            }
        }

        assert_eq!(decide(Ask, true, 0, None), Plan::Ask { new_library: false });
        assert_eq!(decide(Ask, true, 5, None), Plan::Ask { new_library: true });

        assert_eq!(decide(AlwaysMerge, true, 0, None), Plan::Merge);
        assert_eq!(decide(AlwaysMerge, true, 5, None), Plan::Merge);

        assert_eq!(decide(Ask, false, 0, None), Plan::Merge);
        assert_eq!(decide(Ask, false, 5, None), Plan::Merge);
    }

    #[test]
    fn params_are_checked_before_anything_happens() {
        assert_eq!(Request::parse(&json!({})).unwrap(), Request::default());
        assert_eq!(Request::parse(&json!({"into": null})).unwrap(), Request::default());
        let r = Request::parse(&json!({"into": "new", "name": "Travel", "location": "/photos"})).unwrap();
        assert_eq!(r, Request { into: Some(Destination::New), name: Some("Travel".into()), location: Some("/photos".into()), ..Request::default() });
        assert_eq!(Request::parse(&json!({"into": "open"})).unwrap().into, Some(Destination::Open));
        for bad in [json!({"into": "elsewhere"}), json!({"into": 1}), json!({"name": 3}), json!({"location": ["a"]})] {
            let err = Request::parse(&bad).unwrap_err();
            assert!(err.starts_with("file.importLightroom:"), "{err}");
        }
    }

    #[test]
    fn the_new_library_is_named_after_the_catalog() {
        assert_eq!(default_name(Path::new("/x/Travel.lrcat"), None), "Travel");
        assert_eq!(default_name(Path::new("/x/Lightroom Catalog-v13-3.lrcat"), None), "Lightroom Catalog-v13-3");

        assert_eq!(default_name(Path::new(""), None), "Lightroom Catalog");

        let dir = lcc_testkit::TempDir::new("lc-ui-lrdest-name");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Travel")).unwrap();
        assert_eq!(default_name(Path::new("/x/Travel.lrcat"), Some(dir.path())), "Travel 2");
        assert_eq!(default_name(Path::new("/x/Family.lrcat"), Some(dir.path())), "Family");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
