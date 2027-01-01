//! The two workspace tabs, Import and Library (OneSlips, LR-IMP-WINDOW), with Settings ▸ Import ▸
//! "Cull before import" (off by default, when Import… opens the import review; on, Import is a tab).
//!
//! **Import** browses a folder or card without adding it (the Local view of a folder), for culling
//! with the grid and the loupe: the sources on the left, a bar over the photos (where they are,
//! what the big button takes: Picks / Selected / All, and the button), the import settings on the
//! right. **Library** is the catalog, where everything imported is edited.
//!
//! Browsed photos are only looked at: nothing here writes into, moves or deletes their files (the
//! engine refuses deleting or renaming them). Importing hands the files to `library.import`, in the
//! background (the activity stack shows it), switches to the Library tab where they come in, and
//! then builds their previews unattended (`library.finishImport`).
//!
//! The layout follows OneSlips' Import tab; the look is this app's own (its tokens, buttons and
//! cards). On a narrow window (Compact, Modern on a phone) the three columns become one, with the
//! sources and the settings a tap away in the bar. Ported by hand from OneSlips dd7bb41aa,
//! db061a0a7, 437ed003f, 6e4fa44d0, 12d31e4fc.

use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use egui::{Align2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;
use lcc_engine::LibrarySource;
pub use lcc_engine::cmd::import_tab::Take;

/// The workspace tab on show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tab {
    Import,
    #[default]
    Library,
}

/// The Import tab's settings: what the big button takes, and what the import does to the photos
/// (the import review's options, with the preset stack), kept between sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportSettings {
    /// `picks` | `selected` | `all`: what the big button imports.
    pub take: String,
    /// `none` | `standard` | `full`: previews built after the import.
    pub previews: String,
    /// The import preset these settings came from ("" = none).
    pub preset_name: String,
    /// Transfer, destination, renaming, album, presets, keywords, metadata (never files: the
    /// folder's photos are the Import tab's).
    pub opts: crate::import::ImportDialog,
}

impl Default for ImportSettings {
    fn default() -> Self {
        // add in place, as the review starts: copying is a choice the user makes
        ImportSettings { take: "selected".into(), previews: "standard".into(), preset_name: String::new(), opts: Default::default() }
    }
}

impl ImportSettings {
    pub fn take(&self) -> Take {
        Take::parse(&self.take).unwrap_or(Take::Selected)
    }

    /// These settings from an import preset's (unknown fields keep their defaults).
    pub fn from_preset(name: &str, v: &Value) -> ImportSettings {
        let mut opts: crate::import::ImportDialog = serde_json::from_value(v.clone()).unwrap_or_default();
        opts.fold_preset();
        let previews = v.get("previews").and_then(Value::as_str).filter(|p| matches!(*p, "none" | "standard" | "full")).unwrap_or("standard");
        ImportSettings { take: "selected".into(), previews: previews.to_string(), preset_name: name.to_string(), opts: settings_only(opts) }
    }

    /// Take over an import preset's settings. What to take stays, and so does the number the last
    /// import left (a preset carries neither).
    pub fn apply_preset(&mut self, name: &str, v: &Value) {
        let (take, rename_start) = (std::mem::take(&mut self.take), self.opts.rename_start);
        *self = ImportSettings::from_preset(name, v);
        (self.take, self.opts.rename_start) = (take, rename_start);
    }

    /// What an import preset keeps of these settings (not what to take, nor any file).
    pub fn to_preset(&self) -> Value {
        let mut v = serde_json::to_value(settings_only(self.opts.clone())).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            // (`renameStart`: where the last import left its numbering, nothing a preset should carry)
            for k in ["candidates", "checked", "trashed", "sources", "onDeleted", "recipe", "recipeName", "immich", "renameStart"] {
                o.remove(k);
            }
            o.insert("previews".into(), json!(self.previews));
        }
        v
    }
}

/// The options of `d` without the files a review scanned.
pub fn settings_only(mut d: crate::import::ImportDialog) -> crate::import::ImportDialog {
    d.candidates.clear();
    d.checked.clear();
    d.trashed.clear();
    d.sources.clear();
    d.recipe.clear();
    d.immich = false;
    d
}

/// Whether Import is a tab (Settings ▸ Import ▸ Cull before import). Browsing folders needs a file
/// system: the web build keeps the import review.
pub fn enabled(app: &LccApp) -> bool {
    app.ui.settings.import_as_tab && !cfg!(target_arch = "wasm32")
}

/// Whether the Import tab is on show.
pub fn showing(app: &LccApp) -> bool {
    enabled(app) && app.ui.tab == Tab::Import
}

/// Entering Import: put the Library's filter aside (as Library ▸ Enable Filters off does). A card
/// or folder being culled for import must show all of its files, and the tab has no filter bar to
/// clear one with. The filter comes back when the Library tab does ([`leave`]).
pub(crate) fn enter(app: &mut LccApp) {
    app.ui.import_develop = false;
    if !app.session.filters_off()
        && app.session.filter != lcc_catalog::Filter::default()
        && app.without_view_steps(|app| app.run("library.toggleFilters", json!({}))).is_ok()
    {
        app.ui.import_shelved_filter = true;
    }
}

/// Leaving Import: bring back the filter the tab put aside — unless something else already
/// touched the filter state (cleared, or toggled back on by hand), which wins.
pub(crate) fn leave(app: &mut LccApp) {
    if app.ui.import_shelved_filter && app.session.filters_off() {
        let _ = app.without_view_steps(|app| app.run("library.toggleFilters", json!({})));
    }
    app.ui.import_shelved_filter = false;
}

/// The open library's name, as the Import button names it.
pub fn library_name(app: &LccApp) -> String {
    app.session
        .library
        .as_ref()
        .filter(|l| l.on_disk)
        .and_then(|l| l.dir.file_stem().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| crate::i18n::tr("Library").to_string())
}

/// Show a tab (`view.importTab` / `view.libraryTab`). Import shows the folder browsed last (or
/// the sources to choose one from); Library goes back to the view it had.
pub fn switch(app: &mut LccApp, tab: Tab) -> Result<Value, String> {
    if !enabled(app) {
        return Err(crate::i18n::tr("Import is not a tab: turn on Settings ▸ Import ▸ Cull before import").to_string());
    }
    if app.ui.tab == tab {
        return Ok(json!({"tab": tab}));
    }
    app.ui.tab = tab;
    match tab {
        Tab::Import => enter(app),
        Tab::Library => leave(app),
    }
    match tab {
        Tab::Import => {
            if app.session.source != LibrarySource::Folder {
                app.ui.library_source = Some(app.session.source);
                app.ui.library_union = app.session.union().map(<[_]>::to_vec).unwrap_or_default();
            }
            crate::module::to_library_for_import(app);
            if let Some(b) = app.session.browse.clone()
                && std::path::Path::new(&b.path).is_dir()
                && app.session.source != LibrarySource::Folder
            {
                let _ = crate::import::browse(app, &b.path, Some(b.subfolders), None);
            }
        }
        Tab::Library => {
            // developing a browsed photo without importing it keeps the folder view on: the grid
            // comes back to the Browse tab when it ends ([`keep_in_step`])
            if app.session.source == LibrarySource::Folder && !app.ui.import_develop {
                go_back_to_library(app);
                app.session.keep_active_in_view();
            }
        }
    }
    app.ui.import_was_browsing = app.session.source == LibrarySource::Folder;
    Ok(json!({"tab": tab}))
}

/// Browsed photos show only in the Import tab, as in Lightroom (OneSlips db061a0a7): a browsed
/// folder on show, however it got there (the Local panel, a command, an agent, the view a library
/// reopens on), brings up the Import tab; the view leaving the folder (All Photos, an album…)
/// brings back the Library tab. Checked every frame. Off (or on the web), the Library tab is all
/// there is.
pub fn keep_in_step(app: &mut LccApp) {
    if !enabled(app) {
        app.ui.tab = Tab::Library;
        leave(app);
        return;
    }
    // Show Alternatives looks at a folder too, but in the Library tab, under its own bar
    if app.session.alternatives.is_some() {
        app.ui.tab = Tab::Library;
        app.ui.import_was_browsing = false;
        leave(app);
        return;
    }
    let browsing = app.session.source == LibrarySource::Folder;
    // "Develop without Import" (and Print, Export, Slideshow): the Library tab shows the module on
    // the browsed folder's photos, the folder view (and so the Browse tab) waiting until it ends
    let developing = app.ui.import_develop && acts_in_place(app.ui.module);
    if !browsing || !developing {
        app.ui.import_develop = browsing && developing;
    }
    if browsing && app.ui.tab != Tab::Import && !developing {
        app.ui.tab = Tab::Import;
        crate::module::to_library_for_import(app);
        enter(app);
    } else if !browsing && app.ui.import_was_browsing && app.ui.tab == Tab::Import {
        app.ui.tab = Tab::Library;
        leave(app);
    }
    app.ui.import_was_browsing = browsing;
}

/// Why an import with `take` would import zero photos from the browsed folder.
fn empty_take_reason(take: Take) -> &'static str {
    match take {
        Take::Picks => "No picks to import: flag the photos you want with P first",
        Take::Selected => "No photos selected to import",
        Take::All => "Every photo here is in the catalog already",
    }
}

/// The big button: import what the settings take from the browsed folder, in the background,
/// then show the Library tab as the photos come in (`import.start {what?}`).
pub fn start(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    if app.session.source != LibrarySource::Folder {
        return Err(crate::i18n::tr("Choose a folder or card to import from first").to_string());
    }
    crate::import::busy_synchronizing(app)?;
    if app.import.as_ref().is_some_and(|t| !t.is_browse()) || app.scan.as_ref().is_some_and(|t| !t.browse) {
        return Err(crate::i18n::tr("An import is running").to_string());
    }
    if let Some(take) = p.get("what").and_then(Value::as_str) {
        if Take::parse(take).is_none() {
            return Err(format!("unknown what `{take}` (picks|selected|all)"));
        }
        app.ui.settings.import_tab.take = take.to_string();
    }
    let settings = app.ui.settings.import_tab.clone();
    let take = settings.take();
    // a folder still being read: what is in so far is what there is
    let paths = app.session.import_paths(take);
    if paths.is_empty() {
        return Err(crate::i18n::tr(empty_take_reason(take)).to_string());
    }
    let mut params = settings.opts.params()?;
    // a new album named in the settings is made with the first batch (a later batch joins it)
    if settings.opts.album.is_none() && !settings.opts.new_album.trim().is_empty() {
        *params.field_mut("albumName") = json!(settings.opts.new_album.trim());
    }
    // checked now, not halfway through: an unknown preset or template refuses the import
    let mut check = params.clone();
    *check.field_mut("paths") = json!(paths.first().cloned().into_iter().collect::<Vec<_>>());
    lcc_engine::cmd::library::import_params(&app.session, &check).map_err(|e| e.to_string())?;
    // a browse still reading the folder stops: its files are what is imported now
    if app.import.as_ref().is_some_and(crate::import::ImportTask::is_browse) {
        app.import = None;
    }
    if let Some(t) = app.scan.take() {
        t.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let n = paths.len();
    let undo0 = app.session.undo.len();
    let mut task = crate::import::ImportTask::new(paths, params, undo0, false);
    task.finish_previews = Some(settings.previews.clone());
    app.import = Some(task);
    app.renderer.forget_imports();
    // the Library tab, where the photos come in (Recently Added shows them as they arrive)
    app.ui.tab = Tab::Library;
    leave(app);
    app.ui.library_source = None;
    app.ui.library_union.clear();
    app.session.source = LibrarySource::RecentlyAdded;
    app.session.refresh_view();
    app.ui.import_was_browsing = false;
    Ok(json!({"importing": n, "into": library_name(app)}))
}

/// Develop the browsed folder's active photo without importing it (`import.develop`): the
/// Library tab's Develop module on the local photo, the folder view kept on so returning to the
/// Browse tab (or any change of source) brings it back. The edits go to the photo's XMP sidecar
/// like any photo added in place; the library catalog stays untouched.
pub fn develop_without_import(app: &mut LccApp) -> Result<Value, String> {
    open_without_import(app, crate::module::ModuleId::Develop)
}

/// The modules that work on browsed photos where they are, without importing them: Develop, Print,
/// Export and Slideshow act on the photo (or the selection) itself. Map, Book and Web are about the
/// library (its places, its collections), so they leave the folder for the library.
pub fn acts_in_place(m: crate::module::ModuleId) -> bool {
    use crate::module::ModuleId;
    matches!(m, ModuleId::Develop | ModuleId::Print | ModuleId::Export | ModuleId::Slideshow)
}

/// Open module `to` on the Import tab's selection without importing it (Develop, Print, Export…
/// from the Browse tab: the module bar, a shortcut, an agent). The browsed photos stay browsed:
/// the Library tab shows the module with the folder view kept on, and going back to Library (or
/// to the Browse tab) brings the folder back. When everything selected is in the library already
/// (Show All shows those files too), the module opens on the library's own photos instead.
pub fn open_without_import(app: &mut LccApp, to: crate::module::ModuleId) -> Result<Value, String> {
    if app.session.source != LibrarySource::Folder {
        return Err(crate::i18n::tr("Choose a folder or card to browse first").to_string());
    }
    let Some(active) = app.session.active() else {
        return Err(crate::i18n::tr("Select a photo to develop").to_string());
    };
    let selected = app.session.selected();
    let in_library = !selected.is_empty() && selected.iter().all(|id| app.session.catalog.photo(*id).is_some_and(|p| p.in_library()));
    if in_library {
        // the library's own photos: the Library tab on the whole library, the same selection
        app.ui.import_develop = false;
        app.ui.tab = Tab::Library;
        leave(app);
        app.ui.library_source = None;
        app.ui.library_union.clear();
        app.session.source = LibrarySource::All;
        app.session.refresh_view();
        app.ui.import_was_browsing = false;
        let ids: Vec<u64> = selected.iter().map(|id| id.0).collect();
        app.without_view_steps(|app| app.run("library.select", json!({"ids": ids, "active": active.0})))?;
        crate::module::switch(app, to)?;
        return Ok(json!({"tab": "library", "module": to.key(), "photo": app.session.active(), "inLibrary": true}));
    }
    app.ui.import_develop = true;
    app.ui.import_was_browsing = true;
    leave(app);
    app.ui.tab = Tab::Library;
    crate::module::switch(app, to)?;
    Ok(json!({"tab": "library", "module": to.key(), "photo": app.session.active(), "inLibrary": false}))
}

/// Show the library view the Import tab left (all of its sources, when there were several), or All Photographs.
fn go_back_to_library(app: &mut LccApp) {
    let back = app.ui.library_source.take().filter(|s| *s != LibrarySource::Folder).unwrap_or(LibrarySource::All);
    let union = std::mem::take(&mut app.ui.library_union);
    app.session.source = back;
    if union.len() > 1 && union.first().is_some_and(|m| m.source == back) {
        app.session.set_union(union);
    } else {
        app.session.refresh_view();
    }
}

/// Leave browsed photos opened without import (see [`open_without_import`]) for the library: a module
/// that is about the library (Map, Book, Web) was chosen from one of them.
pub(crate) fn end_without_import(app: &mut LccApp) {
    app.ui.import_develop = false;
    app.ui.import_was_browsing = false;
    if app.session.source == LibrarySource::Folder {
        go_back_to_library(app);
        app.session.keep_active_in_view();
    }
}

/// Keep what the settings column changed this frame. A changed option drops the preset's name, except
/// the start number (no preset holds it) and the changes that choosing a preset itself makes.
fn keep(app: &mut LccApp, mut s: ImportSettings) {
    let old = &app.ui.settings.import_tab;
    if s == *old {
        return;
    }
    let mut was = old.opts.clone();
    was.rename_start = s.opts.rename_start;
    if s.preset_name == old.preset_name && s.opts != was {
        s.preset_name.clear();
    }
    app.ui.settings.import_tab = s;
}

/// Apply an import preset to the Import tab's settings (`import.usePreset {name}`).
pub fn use_preset(app: &mut LccApp, name: &str) -> Result<Value, String> {
    let Some(p) = app.session.import_presets.iter().find(|p| p.name.eq_ignore_ascii_case(name)).cloned() else {
        return Err(format!("no import preset `{name}`"));
    };
    app.ui.settings.import_tab.apply_preset(&p.name, &p.settings);
    Ok(json!({"name": p.name}))
}

/// Keep the Import tab's settings as an import preset (`import.saveSettings {name}`).
pub fn save_preset(app: &mut LccApp, name: &str) -> Result<Value, String> {
    let settings = app.ui.settings.import_tab.to_preset();
    let r = app.session.execute("import.savePreset", &json!({"name": name, "settings": settings})).map_err(|e| e.to_string())?;
    app.ui.settings.import_tab.preset_name = r.field("name").as_str().unwrap_or(name).to_string();
    Ok(r)
}

/// Change the Import tab's settings (`import.configure`): any of `take`, `previews`, and the
/// import review's options (`copy`, `moveFiles`, `destination`, `organize`, `folderTemplate`,
/// `rename`, `preset`, `presets`, `presetProfile`, `keywords`, `metadataPreset`, `album`, `newAlbum`, `dng`), by
/// name. Returns the settings.
pub fn configure(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let Some(given) = p.as_object() else { return Err("settings must be an object".into()) };
    let mut s = app.ui.settings.import_tab.clone();
    let mut opts = serde_json::to_value(&s.opts).map_err(|e| e.to_string())?;
    for (k, v) in given {
        match k.as_str() {
            "take" => {
                let t = v.as_str().filter(|t| Take::parse(t).is_some()).ok_or("take: picks|selected|all")?;
                s.take = t.to_string();
            }
            "previews" => {
                let t = v.as_str().filter(|t| matches!(*t, "none" | "standard" | "full")).ok_or("previews: none|standard|full")?;
                s.previews = t.to_string();
            }
            "candidates" | "checked" | "trashed" | "sources" | "recipe" | "immich" => return Err(format!("`{k}` is not a setting")),
            _ if opts.get(k).is_some() => *opts.field_mut(k) = v.clone(),
            _ => return Err(format!("unknown import setting `{k}`")),
        }
    }
    s.opts = serde_json::from_value(opts).map_err(|e| format!("import settings: {e}"))?;
    s.opts.params()?;
    s.preset_name.clear();
    app.ui.settings.import_tab = s;
    serde_json::to_value(&app.ui.settings.import_tab).map_err(|e| e.to_string())
}

/// The UI commands of the tabs; `None` for another id.
pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "view.importTab" => switch(app, Tab::Import),
        "view.libraryTab" => switch(app, Tab::Library),
        "import.start" => start(app, p),
        "import.develop" => develop_without_import(app),
        "import.configure" => configure(app, p),
        "import.usePreset" => match p.get("name").and_then(Value::as_str) {
            Some(n) => use_preset(app, n),
            None => Err("missing name".into()),
        },
        "import.saveSettings" => match p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) {
            Some(n) => save_preset(app, n),
            None => Err(lcc_brand::msgid("give the preset a name").into()),
        },
        "import.settings" => serde_json::to_value(&app.ui.settings.import_tab).map_err(|e| e.to_string()),
        _ => return None,
    })
}

// ------------------------------------------------------------------------------------- drawing

/// From this width the sources and the settings stand beside the photos.
const WIDE: f32 = 900.0;
const BAR_H: f32 = 48.0;

/// What a narrow window shows in the one column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Pane {
    #[default]
    Photos,
    Sources,
    Settings,
}

fn pane_id() -> egui::Id {
    egui::Id::new("import-tab-pane")
}

/// The Import | Library switch, in the top bar (Classic, Compact) or the Modern library bar.
/// Nothing when Import is not a tab.
/// The width [`tabs`] takes in the top bar, its spacing before included (0 when the tabs are off),
/// so the in-window menus and the search field leave it room.
pub fn tabs_width(app: &LccApp, ui: &egui::Ui) -> f32 {
    if !enabled(app) {
        return 0.0;
    }
    let t = Tokens::get(ui.ctx());
    let finger = crate::dialog_frame::finger_sized(ui);
    let font = t.semibold(if finger { 14.0 } else { 12.5 });
    6.0 + 4.0
        + ["Browse", "Library"]
            .iter()
            .map(|l| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), font.clone(), t.text).size().x + 24.0)
            .sum::<f32>()
}

pub fn tabs(app: &mut LccApp, ui: &mut egui::Ui) {
    if !enabled(app) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let finger = crate::dialog_frame::finger_sized(ui);
    let h = if finger { 36.0 } else { 26.0 };
    let font = t.semibold(if finger { 14.0 } else { 12.5 });
    let labels = [(Tab::Import, "Browse", "tab-import"), (Tab::Library, "Library", "tab-library")];
    let widths: Vec<f32> =
        labels.iter().map(|(_, l, _)| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), font.clone(), t.text).size().x + 24.0).collect();
    let (outer, _) = ui.allocate_exact_size(vec2(widths.iter().sum::<f32>() + 4.0, h), Sense::hover());
    ui.painter().rect(outer, t.radius(h / 2.0), t.field, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    let mut x = outer.left() + 2.0;
    for ((tab, label, wid), w) in labels.iter().zip(widths) {
        let r = Rect::from_min_size(pos2(x, outer.top() + 2.0), vec2(w, h - 4.0));
        x += w;
        let resp = ui.interact(r, ui.id().with(*wid), Sense::click());
        register(ui.ctx(), format!("button:{wid}"), r);
        let on = app.ui.tab == *tab;
        crate::access::choice(&resp, label, on);
        if on {
            ui.painter().rect_filled(r, t.radius((h - 4.0) / 2.0), t.accent);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, t.radius((h - 4.0) / 2.0), t.hover);
        }
        let color = if on { t.canvas } else { t.text };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, crate::i18n::tr(label), font.clone(), color);
        if resp.clicked() && !on {
            let id = if *tab == Tab::Import { "view.importTab" } else { "view.libraryTab" };
            if let Err(e) = app.run(id, json!({})) {
                app.toast_error(ui.ctx(), e);
            }
        }
    }
}

/// The Import tab, in the window's centre (below the top bar): sources, bar and photos, settings.
pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let area = ui.max_rect();
    register(ui.ctx(), "panel:importTab", area);
    let wide = area.width() >= WIDE;
    let mut pane: Pane = ui.data(|d| d.get_temp(pane_id())).unwrap_or_default();
    if wide {
        pane = Pane::Photos;
    }
    // each column's inner edge drags it (the handles are drawn after the contents, below); the widths are kept in the UI
    // state
    let limits = crate::state::LEFT_WIDTH;
    // a narrow window shows the panes one at a time, chosen in the bar, whether or not the columns are hidden
    // (Modern has no side panels to hide, and nothing on screen here to bring one back)
    let always = crate::modern::on(app);
    let left = wide && (always || crate::module::edge_visible(app, crate::module::Edge::Left));
    let right = wide && (always || crate::module::edge_visible(app, crate::module::Edge::Right));
    let pair = (left && right).then(|| area.width());
    let (sources_r, rest) = if left {
        let mut rest = area;
        let (r, max) = crate::panels::side_rect(&mut rest, true, app.ui.import_sources_width, limits, pair);
        (Some((r, max)), rest)
    } else {
        (None, area)
    };
    let (middle, settings_r) = if right {
        let mut middle = rest;
        let (r, max) = crate::panels::side_rect(&mut middle, false, app.ui.import_settings_width, limits, pair);
        (middle, Some((r, max)))
    } else {
        (rest, None)
    };
    if let Some((r, _)) = sources_r {
        ui.painter().rect_filled(r, 0.0, t.chrome);
        ui.painter().vline(r.right(), r.y_range(), Stroke::new(1.0, t.divider));
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("import-tab-sources").max_rect(r));
        child.set_clip_rect(r.intersect(ui.clip_rect()));
        let mut lap = crate::now_ms();
        sources(app, &mut child);
        app.lap(&mut lap, "import.sources");
    }
    if let Some((r, _)) = settings_r {
        ui.painter().rect_filled(r, 0.0, t.chrome);
        ui.painter().vline(r.left(), r.y_range(), Stroke::new(1.0, t.divider));
        let inset = if crate::look::dense(ui).is_some() { 0.0 } else { 10.0 };
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("import-tab-settings").max_rect(r.shrink2(vec2(inset, 0.0))));
        child.set_clip_rect(r.intersect(ui.clip_rect()));
        child.set_clip_rect(r.intersect(ui.clip_rect()));
        let mut lap = crate::now_ms();
        settings(app, &mut child);
        app.lap(&mut lap, "import.settings");
    }
    // the handles after the contents, so a row reaching a column's edge doesn't take the drag
    if let Some((r, max)) = sources_r
        && let Some(d) = crate::panels::side_handle(ui, r, true, "importSources", limits, max, pair.is_some())
    {
        app.ui.import_sources_width = d.width;
        if d.shift {
            app.ui.import_settings_width = d.width;
        }
    }
    if let Some((r, max)) = settings_r
        && let Some(d) = crate::panels::side_handle(ui, r, false, "importSettings", limits, max, pair.is_some())
    {
        app.ui.import_settings_width = d.width;
        if d.shift {
            app.ui.import_sources_width = d.width;
        }
    }
    // Library's toolbar under the browsed photos (View ▸ Show Toolbar): view modes, sort, flags,
    // rating, colour labels and thumbnail size, for culling the card in place
    let mut middle = middle;
    // the new look's import bar sits under the photos (counts, check all, what to take, the Import key)
    let moved = pane == Pane::Photos
        && app.session.source == LibrarySource::Folder
        && crate::look::dense(ui).is_some_and(|s| middle.height() > s.grid.footer_h + 2.0 * BAR_H);
    if moved && let Some(s) = crate::look::dense(ui) {
        let r = Rect::from_min_max(pos2(middle.left(), middle.bottom() - s.grid.footer_h), middle.max);
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("import-tab-bottom-bar").max_rect(r));
        child.set_clip_rect(r.intersect(ui.clip_rect()));
        register(ui.ctx(), "importBottomBar", r);
        bar_dense(app, &mut child, s);
        middle.max.y = r.top();
    }
    if app.ui.toolbar
        && app.ui.screen_mode != crate::module::ScreenMode::FullScreenHidePanels
        && pane == Pane::Photos
        && app.session.source == LibrarySource::Folder
        && middle.height() > 2.0 * t.bottom_bar_h + BAR_H
    {
        let r = Rect::from_min_max(pos2(middle.left(), middle.bottom() - t.bottom_bar_h), middle.max);
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("import-tab-toolbar").max_rect(r));
        child.set_clip_rect(r);
        let mut lap = crate::now_ms();
        crate::panels::bottombar::show(app, &mut child);
        app.lap(&mut lap, "import.toolbar");
        register(ui.ctx(), "importToolbar", r);
        middle.max.y = r.top();
    }
    let bar_r = Rect::from_min_max(middle.min, pos2(middle.right(), middle.top() + BAR_H));
    let body = Rect::from_min_max(pos2(middle.left(), bar_r.bottom()), middle.max);
    {
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("import-tab-bar").max_rect(bar_r));
        let mut lap = crate::now_ms();
        bar(app, &mut child, wide, &mut pane, moved);
        app.lap(&mut lap, "import.bar");
    }
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("import-tab-body", pane as u8)).max_rect(body));
    child.set_clip_rect(body);
    match pane {
        Pane::Sources => {
            child.painter().rect_filled(body, 0.0, t.chrome);
            sources(app, &mut child);
        }
        Pane::Settings => {
            child.painter().rect_filled(body, 0.0, t.chrome);
            let inset = if crate::look::dense(&child).is_some() { 0.0 } else { 12.0 };
            let mut inner = child.new_child(egui::UiBuilder::new().max_rect(body.shrink2(vec2(inset, 0.0))));
            settings(app, &mut inner);
        }
        Pane::Photos if app.session.source == LibrarySource::Folder => {
            let mut lap = crate::now_ms();
            photos(app, &mut child);
            app.lap(&mut lap, "import.photos");
        }
        Pane::Photos => choose_source(app, &mut child),
    }
    if !wide {
        ui.data_mut(|d| d.insert_temp(pane_id(), pane));
    }
}

/// The browsed folder's photos: the grid, or the loupe for a closer look.
fn photos(app: &mut LccApp, ui: &mut egui::Ui) {
    use crate::state::ViewMode;
    match app.ui.view {
        ViewMode::Detail => crate::panels::detail::show(app, ui),
        _ => crate::panels::grid::show(app, ui),
    }
}

fn heading(ui: &mut egui::Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    if let Some(s) = crate::look::dense(ui) {
        // the group's name in bold, title case, on the kit's name column (inside the group's tray)
        let g = &s.grid;
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.list_row), Sense::hover());
        let d = crate::look::Draw::of(ui);
        let room = Rect::from_min_max(pos2(r.left() + g.margin + g.tick + g.step, r.top()), pos2(r.right() - g.margin, r.bottom()));
        d.text(room, egui::Align::Min, r.center().y, crate::look::parts::Text { strong: true, ..d.body() }, crate::i18n::tr(text));
        return;
    }
    ui.add_space(10.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr(text).to_uppercase(), t.semibold(11.0), t.text_dim);
}

/// A group of the sources: its heading and rows. In the new look each group is a sunken tray of its own.
fn group(ui: &mut egui::Ui, text: &str, rows: impl FnOnce(&mut egui::Ui)) {
    if crate::look::dense(ui).is_some() {
        crate::look::rows::card(ui, None, |ui| {
            heading(ui, text);
            rows(ui);
        });
        let step = crate::look::style_of(ui).grid.step;
        ui.add_space(step);
    } else {
        heading(ui, text);
        rows(ui);
    }
}

/// A row of the sources: a label that browses `path` when clicked.
fn source_row(app: &mut LccApp, ui: &mut egui::Ui, wid: &str, label: &str, path: &str, on: bool, icon: crate::icons::Icon) {
    let t = Tokens::get(ui.ctx());
    if let Some(s) = crate::look::dense(ui) {
        // the kit's row: icon and name on its columns, the name cut with an ellipsis (the path on hover)
        let h = if crate::dialog_frame::finger_sized(ui) { 40.0 } else { s.grid.list_row };
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
        register(ui.ctx(), format!("button:{wid}"), r);
        let row = crate::look::Row { icon: Some(icon), name: label, ..Default::default() };
        crate::look::Draw::new(ui.painter(), s).row(r, &row, crate::look::parts::state_of(&resp, crate::look::Is { selected: on, enabled: true }));
        let resp = resp.on_hover_text(path);
        if resp.clicked() {
            browse(app, ui.ctx(), path);
        }
        return;
    }
    let h = if crate::dialog_frame::finger_sized(ui) { 40.0 } else { 26.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    register(ui.ctx(), format!("button:{wid}"), r);
    if on {
        ui.painter().rect_filled(r.shrink2(vec2(6.0, 1.0)), t.radius(4.0), t.cell_selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(r.shrink2(vec2(6.0, 1.0)), t.radius(4.0), t.hover);
    }
    let shown = crate::widgets::elide_head(label, r.width() - 30.0, |s| ui.painter().layout_no_wrap(s.to_string(), t.font(12.5), t.text).size().x);
    ui.painter().text(pos2(r.left() + 16.0, r.center().y), Align2::LEFT_CENTER, shown, t.font(12.5), t.text);
    let resp = resp.on_hover_text(path);
    if resp.clicked() {
        browse(app, ui.ctx(), path);
    }
}

fn browse(app: &mut LccApp, ctx: &egui::Context, path: &str) {
    ctx.data_mut(|d| d.insert_temp(pane_id(), Pane::Photos));
    if let Err(e) = app.without_view_steps(|app| app.run("library.browse", json!({"path": path}))) {
        app.toast_error(ctx, e);
    }
}

/// The sources: cards and cameras, the Local places (the folders kept there, with their trees),
/// the folders browsed lately, and a file picker for single files (with the import review).
/// The drives and volumes of this computer as (label, path), read on a worker thread
/// ([`crate::panels::left::fs_cached`]): on Windows every drive letter that answers (local, USB,
/// cards, mapped network drives); elsewhere the root and the mounted volumes.
/// The one drive tests see: a folder of their own in the temporary folder.
pub(crate) fn test_drive() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("app-test-drive-{}", std::process::id()))
}

/// A card mounted inside the test drive, as `/run/media/me/CARD` lies inside `/`: listed as a drive of its own too.
pub(crate) fn test_card() -> std::path::PathBuf {
    test_drive().join("Card")
}

pub(crate) fn list_drives(_: &str) -> Vec<(String, String)> {
    // tests never touch this machine's drives (mapped network drives can be slow to answer)
    if cfg!(test) {
        return vec![
            ("Test drive".into(), test_drive().to_string_lossy().to_string()),
            ("Test card".into(), test_card().to_string_lossy().to_string()),
        ];
    }
    let mut v: Vec<(String, String)> = Vec::new();
    if cfg!(windows) {
        for l in b'A'..=b'Z' {
            let p = format!("{}:\\", l as char);
            if std::fs::metadata(&p).is_ok() {
                v.push((format!("{}:", l as char), p));
            }
        }
    } else {
        v.push(("/".into(), "/".into()));
        let user = std::env::var("USER").unwrap_or_default();
        for base in ["/Volumes".to_string(), format!("/media/{user}"), format!("/run/media/{user}"), "/mnt".to_string()] {
            let Ok(rd) = std::fs::read_dir(&base) else { continue };
            let mut found: Vec<(String, String)> = rd
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
                .map(|e| (e.file_name().to_string_lossy().to_string(), e.path().to_string_lossy().to_string()))
                .collect();
            found.sort();
            v.extend(found);
        }
    }
    v
}

fn sources(app: &mut LccApp, ui: &mut egui::Ui) {
    use crate::icons::Icon;
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing.y = 0.0;
    let dense = crate::look::dense(ui);
    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), dense.map_or(46.0, |s| s.grid.header_h)), Sense::hover());
    register(ui.ctx(), "label:importFrom", hr);
    if let Some(s) = dense {
        // the kit's bar: the title at the left, the hint in the second ink at the right (cut when the column is narrow)
        let g = &s.grid;
        let d = crate::look::Draw::of(ui);
        d.block(hr.with_max_y(hr.top() + g.seam), s.seam);
        d.face(hr.with_min_y(hr.top() + g.seam), egui::CornerRadius::ZERO, &s.header.normal);
        let y = hr.top() + g.seam + (g.header_h - g.seam) / 2.0;
        let title = crate::i18n::tr("Import from");
        let title_w = d.p.layout_no_wrap(title.to_owned(), egui::FontId::proportional(s.text.title), s.ink).size().x;
        let room = Rect::from_min_max(pos2(hr.left() + g.margin, hr.top()), pos2(hr.right() - g.margin, hr.bottom()));
        d.text(room, egui::Align::Min, y, crate::look::parts::Text { size: s.text.title, strong: false, color: s.ink }, title);
        let hint = Rect::from_min_max(pos2(hr.left() + g.margin + title_w + g.pad, hr.top()), pos2(hr.right() - g.margin, hr.bottom()));
        if hint.width() > 40.0 {
            d.text(hint, egui::Align::Max, y, d.dim(), crate::i18n::tr("A card, a drive or a folder"));
        }
    } else {
        ui.painter().text(pos2(hr.left() + 14.0, hr.center().y - 7.0), Align2::LEFT_CENTER, crate::i18n::tr("Import from"), t.semibold(14.0), t.text);
        ui.painter().text(
            pos2(hr.left() + 14.0, hr.center().y + 10.0),
            Align2::LEFT_CENTER,
            crate::i18n::tr("A card, a drive or a folder"),
            t.font(11.0),
            t.text_dim,
        );
    }
    let current = app.session.browse.clone().filter(|_| app.session.source == LibrarySource::Folder).map(|b| b.path);
    // the file picker stays at the foot of the column in the new look
    let foot_h = dense.map_or(0.0, |s| s.grid.footer_h);
    let full = ui.available_rect_before_wrap();
    let body = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - foot_h));
    let mut scroll = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
    scroll.spacing_mut().item_spacing.y = 0.0;
    crate::panels::left::in_own_column(&mut scroll, body, |scroll| {
        egui::ScrollArea::vertical().id_salt("import-tab-sources-scroll").auto_shrink([false, false]).show_following(scroll, |ui| {
            if dense.is_some() {
                ui.add_space(crate::look::style_of(ui).grid.step);
            }
            let cards = crate::import_screen::devices(ui.ctx());
            if !cards.is_empty() {
                group(ui, "Cards and Cameras", |ui| {
                    for (i, (name, path)) in cards.iter().enumerate() {
                        // a card opens at its DCIM folder
                        let open_at = card_folder(ui, path);
                        let on = current.as_deref().is_some_and(|c| crate::panels::left::same_folder(c, &open_at));
                        source_row(app, ui, &format!("importCard-{i}"), name, &open_at, on, Icon::Card);
                    }
                });
            }
            // This PC: every drive, each a folder tree to open down to the folder to import from
            group(ui, "This PC", |ui| {
                let drives = crate::panels::left::fs_cached(ui, "import-drives", "", 5.0, list_drives).unwrap_or_default();
                if drives.is_empty() {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        ui.label(egui::RichText::new(crate::i18n::tr("Looking for drives…")).color(t.text_dim));
                    });
                }
                for (label, path) in &drives {
                    // each drive its own tree (`place` = the drive): a card lies inside the disk it is mounted on too,
                    // and its two rows must not share an arrow (issue #1234)
                    crate::panels::left::folder_tree(app, ui, &format!("drives:{path}"), label, path, 0.0, current.as_deref(), true, false);
                }
            });
            group(ui, "Folders", |ui| crate::panels::left::local_body(app, ui));
            // the folders browsed lately, newest first
            let mut recent: Vec<(String, String)> = app.session.catalog.browsed_folders().iter().map(|(f, at)| (at.clone(), f.clone())).collect();
            recent.sort_by(|a, b| b.cmp(a));
            let recent = recent_folders(ui, recent.into_iter().map(|(_, f)| f));
            if !recent.is_empty() {
                group(ui, "Recent", |ui| {
                    for (i, f) in recent.iter().enumerate() {
                        let name = std::path::Path::new(f).file_name().map_or_else(|| f.clone(), |n| n.to_string_lossy().to_string());
                        let on = current.as_deref().is_some_and(|c| crate::panels::left::same_folder(c, f));
                        source_row(app, ui, &format!("importRecent-{i}"), &name, f, on, Icon::Folder);
                    }
                });
            }
            if dense.is_none() {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    if crate::button::Button::new(crate::i18n::tr("Import Individual Files…")).widget("importFiles").show(ui).clicked()
                        && let Err(e) = app.run("file.addPhotos", json!({}))
                    {
                        app.toast_error(ui.ctx(), e);
                    }
                });
                ui.add_space(16.0);
            }
        });
    });
    if let Some(s) = dense {
        let g = &s.grid;
        let bar = Rect::from_min_max(pos2(full.left(), full.bottom() - foot_h), full.max);
        crate::look::Draw::of(ui).bar(bar);
        let key = Rect::from_min_size(
            pos2(bar.left() + g.margin - g.step, bar.top() + g.line + (bar.height() - g.line - g.footer_key) / 2.0),
            vec2(bar.width() - 2.0 * (g.margin - g.step), g.footer_key),
        );
        register(ui.ctx(), "button:importFiles", key);
        if crate::look::parts::key(ui, key, "import-files", crate::look::Mark::Text(crate::i18n::tr("Import Individual Files…")), crate::look::PLAIN)
            .clicked()
            && let Err(e) = app.run("file.addPhotos", json!({}))
        {
            app.toast_error(ui.ctx(), e);
        }
    }
}

/// Folders the Import tab checks on disk are checked on a worker thread ([`crate::panels::left::fs_cached`],
/// at most every [`FOLDER_CHECK_EVERY`] s), never in a frame: a remembered folder on a sleeping NAS, a dropped
/// share or a drive spinning up held the window for seconds (5.4 s seen) while the Import tab drew.
const FOLDER_CHECK_EVERY: f64 = 5.0;

/// The most remembered folders checked for the Recent list: it shows [`RECENT_SHOWN`], the newest that are still
/// there, and the check of each runs on a thread of its own.
const RECENT_CHECKED: usize = 24;
const RECENT_SHOWN: usize = 6;

fn is_folder(p: &str) -> bool {
    std::path::Path::new(p).is_dir()
}

/// Whether `path` is a folder, from the last background check (`None` before the first answer).
fn folder_known(ui: &egui::Ui, path: &str) -> Option<bool> {
    crate::panels::left::fs_cached(ui, "is-dir", path, FOLDER_CHECK_EVERY, is_folder)
}

/// Where a card opens: its DCIM folder once the background check has found one, else the card.
fn card_folder(ui: &egui::Ui, card: &str) -> String {
    let dcim = std::path::Path::new(card).join("DCIM").to_string_lossy().to_string();
    if folder_known(ui, &dcim) == Some(true) { dcim } else { card.to_string() }
}

/// The Recent list from the remembered folders, newest first: those the background check found still there
/// (one missing or not yet checked is left out until its answer comes).
fn recent_folders(ui: &egui::Ui, newest_first: impl Iterator<Item = String>) -> Vec<String> {
    newest_first.take(RECENT_CHECKED).filter(|f| folder_known(ui, f) == Some(true)).take(RECENT_SHOWN).collect()
}

/// The bar over the photos: where they come from, what the big button takes and the button. On a
/// narrow window, Sources and Settings toggles too.
fn bar(app: &mut LccApp, ui: &mut egui::Ui, wide: bool, pane: &mut Pane, moved: bool) {
    let t = Tokens::get(ui.ctx());
    let r = ui.max_rect();
    ui.painter().rect_filled(r, 0.0, t.chrome);
    ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, t.divider));
    let browsing = app.session.source == LibrarySource::Folder;
    let (picks, selected, all) = if browsing { counts(app) } else { (0, 0, 0) };
    let take = app.ui.settings.import_tab.take();
    let n = match take {
        Take::Picks => picks,
        Take::Selected => selected,
        Take::All => all,
    };
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    row.spacing_mut().item_spacing.x = 8.0;
    // whatever happens on a very narrow window, nothing of the bar paints over the panels beside it
    row.set_clip_rect(r.intersect(ui.clip_rect()));
    register(ui.ctx(), "importBar", r);
    // Modern draws no top bar over the tab: the way back to the library is here
    if crate::modern::on(app) && crate::widgets::text_button(&mut row, "importBackToLibrary", crate::i18n::tr("‹ Library"), false).clicked() {
        let _ = app.run("view.libraryTab", json!({}));
    }
    if !wide {
        for (p, label, wid) in [(Pane::Sources, "Sources", "importPane-sources"), (Pane::Settings, "Settings", "importPane-settings")] {
            let on = *pane == p;
            if crate::widgets::text_button(&mut row, wid, crate::i18n::tr(label), on).clicked() {
                *pane = if on { Pane::Photos } else { p };
            }
        }
    }
    // where: the folder's name, all of it in a tooltip
    let folder = app.session.browse.as_ref().filter(|_| browsing).map(|b| b.path.clone());
    let name = folder.as_ref().map(|f| std::path::Path::new(f).file_name().map_or_else(|| f.clone(), |n| n.to_string_lossy().to_string()));
    // the button says what it does; how many and where to (or why it is disabled) are in its tooltip
    let import_label = crate::i18n::tr("Import").to_string();
    let import_tip = if !browsing {
        crate::i18n::tr("Choose a folder or card to import from first").to_string()
    } else if n == 0 {
        crate::i18n::tr(empty_take_reason(take)).to_string()
    } else {
        crate::i18n::tr_format!("Import {n} into {library}", n = n, library = library_name(app))
    };
    let mut layout = bar_layout(&row, &import_label, name.as_deref(), folder.as_deref(), wide);
    if moved {
        // (the bottom bar has them)
        layout.take = false;
        layout.show = false;
    }
    let mut room = layout.room.max(40.0);
    // the folders above it as a breadcrumb (OneSlips LR-IMP-WINDOW 6e4fa44d0): each opens, those that don't fit
    // go under "…", whose menu lists them. It yields to the controls: the parents go first, then the folder's name
    // is cut, then (under `label_min`) the whole label is left out
    if let Some(f) = folder.as_ref().filter(|_| layout.label) {
        room = (room - folder_crumbs(app, &mut row, f, (room - layout.name_w).max(0.0))).max(layout.name_w.min(room));
    }
    if layout.label {
        let text = match &name {
            Some(name) => crate::i18n::tr_format!("{name} · {all} not imported · {picks} picks", name = name, all = all, picks = picks),
            None => crate::i18n::tr("Choose where to import from").to_string(),
        };
        let width = |s: &str| row.painter().layout_no_wrap(s.to_string(), t.font(12.5), t.text).size().x;
        let shown = crate::widgets::elide_head(&text, room, width);
        // no wider than its room, so the right-hand group keeps the rest of the row (cut short at its end, the
        // folder's name first)
        let label_w = width(&shown).min(room);
        let lr = row.add_sized(vec2(label_w, 20.0), egui::Label::new(egui::RichText::new(shown).color(t.text).size(12.5)).truncate());
        register(row.ctx(), "label:importWhere", lr.rect);
        if let Some(f) = &folder {
            lr.on_hover_text(f);
        }
    }
    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        // right of the Import button (first in the right-to-left row): develop the active photo
        // here, without importing it — the Develop module in the Library tab, edits to the
        // sidecar, the catalog untouched
        if browsing
            && crate::button::Button::new(crate::i18n::tr("Develop"))
                .enabled(app.session.active().is_some())
                .widget("importDevelop")
                .show(ui)
                .on_hover_text(crate::i18n::tr("Develop without Import"))
                .clicked()
        {
            match app.run("import.develop", json!({})) {
                Ok(_) => {}
                Err(e) => app.toast_error(ui.ctx(), e),
            }
        }
        if !moved
            && crate::button::Button::new(&import_label).primary().enabled(n > 0).widget("importGo").show(ui).on_hover_text(&import_tip).clicked()
        {
            match app.run("import.start", json!({})) {
                Ok(v) => {
                    let n = v.field("importing").as_u64().unwrap_or(0);
                    app.toast(ui.ctx(), crate::i18n::tr_format!("Importing {n} photos…", n = n));
                }
                Err(e) => app.toast_error(ui.ctx(), e),
            }
        }
        if layout.show {
            show_segments(app, ui);
        }
        if layout.take {
            take_segments(app, ui);
        }
        if layout.sub {
            subfolders_check(app, ui);
        }
    });
}

const SHOW_LABELS: [&str; 2] = ["Show All", "Show Not Imported"];
const TAKE_LABELS: [&str; 3] = ["Picks", "Selected", "All"];

/// What the import bar shows, measured so it fits its row: the right-hand group in its fullest
/// form that leaves the browsed folder's own name whole, and the room left for the folder.
#[derive(Debug, PartialEq)]
pub(crate) struct BarLayout {
    /// Picks / Selected / All (also under Import Settings).
    pub take: bool,
    /// Show All / Show Not Imported.
    pub show: bool,
    /// Include subfolders.
    pub sub: bool,
    /// What the right-hand group leaves the breadcrumb and the folder's label.
    pub room: f32,
    /// Whether `room` holds a readable label; when not, the breadcrumb and the label are left out.
    pub label: bool,
    /// The folder's own name, which the breadcrumb never takes (0 when nothing is browsed).
    pub name_w: f32,
}

/// Lay out the import bar's right-hand group in `row`: the controls come first and the breadcrumb takes what
/// they leave, but only while every control fits. When the controls alone don't fit, Picks / Selected / All
/// (also under Import Settings), Show All / Show Not Imported and Include subfolders go, in that order, and the
/// breadcrumb with them: as the window narrows the bar only ever loses things. Nothing is laid out past the row,
/// so the bar never runs over the panel beside it.
fn bar_layout(row: &egui::Ui, import_label: &str, name: Option<&str>, folder: Option<&str>, wide: bool) -> BarLayout {
    let t = Tokens::get(row.ctx());
    let browsing = folder.is_some();
    let gap = row.spacing().item_spacing.x;
    let avail = row.available_width();
    let measure = |s: &str| row.painter().layout_no_wrap(s.to_string(), t.font(12.5), t.text).size().x;
    let button = |label: &str, primary: bool| {
        let b = crate::button::Button::new(label);
        if primary { b.primary() } else { b }.desired_size(row).x
    };
    // the folder's own name and a little of what follows it: the parents take what is left beyond it
    let name_w = name.map_or(0.0, |n| measure(&format!("{n} …")) + gap);
    // less than this is a stub, not a label (a short folder name alone can still be narrower: it is shown whole)
    let label_min = measure("Mmmmmm …");
    let import_w = button(import_label, true);
    let develop_w = if browsing { button(crate::i18n::tr("Develop"), false) + gap } else { 0.0 };
    let show_w = crate::widgets::segments_width(row, &SHOW_LABELS) + gap;
    let take_w = crate::widgets::segments_width(row, &TAKE_LABELS) + gap;
    // the checkbox in its own text style (egui's Button), the icon and the gap between them
    let button_font = egui::TextStyle::Button.resolve(row.style());
    let sub_w = row.painter().layout_no_wrap(crate::i18n::tr("Include subfolders").to_string(), button_font, t.text).size().x + 26.0 + gap;
    let mut l = BarLayout { take: wide, show: browsing, sub: browsing, room: 0.0, label: true, name_w };
    let right = |l: &BarLayout| {
        import_w + develop_w + if l.show { show_w } else { 0.0 } + if l.take { take_w } else { 0.0 } + if l.sub { sub_w } else { 0.0 } + gap
    };
    let fits = |l: &BarLayout| avail - right(l) >= 0.0;
    for step in 0..3 {
        if fits(&l) {
            break;
        }
        match step {
            0 => l.take = false,
            1 => l.show = false,
            _ => l.sub = false,
        }
    }
    l.room = (avail - right(&l)).max(0.0);
    // once a control has gone for want of room the label stays gone: the room it frees would bring the label
    // back at a narrower width, and the bar would alternate between losing controls and losing the breadcrumb
    let whole = l.take == wide && l.show == browsing && l.sub == browsing;
    l.label = whole && l.room >= label_min;
    l
}

/// The browsed folder's parents, nearest last, as a breadcrumb in the bar at most `max_w` wide (widgets
/// `importCrumb:{i}`, `i` the folder's place in the path; `importCrumb:more` for "…"): a click on one opens it. The
/// parents that don't fit, from the top of the path down, are listed by "…"'s menu. → the width it took.
fn folder_crumbs(app: &mut LccApp, ui: &mut egui::Ui, path: &str, max_w: f32) -> f32 {
    let t = Tokens::get(ui.ctx());
    let crumbs = crate::panels::grid::crumbs(path);
    // every folder above the browsed one (the last part is the bar's own label)
    let parents = crumbs.len().saturating_sub(1);
    if parents == 0 || !max_w.is_finite() || max_w <= 0.0 {
        return 0.0;
    }
    let font = t.font(12.5);
    let sep_w = 14.0 + 2.0 * ui.spacing().item_spacing.x;
    let painter = ui.painter().clone();
    let width = |s: &str| painter.layout_no_wrap(s.to_string(), font.clone(), t.text_label).size().x.min(140.0);
    let dots_w = width("…") + sep_w;
    // the nearest parents that fit, keeping room for "…" when any are left out
    let mut shown = 0;
    let mut used = 0.0;
    for (name, _) in crumbs.iter().take(parents).rev() {
        let w = width(name) + sep_w;
        let need = if shown + 1 < parents { dots_w } else { 0.0 };
        if used + w + need > max_w {
            break;
        }
        used += w;
        shown += 1;
    }
    let hidden = parents - shown;
    // not even "…" fits: leave the parents out
    if shown == 0 && max_w < dots_w {
        return 0.0;
    }
    let start = ui.cursor().left();
    let separator = |ui: &mut egui::Ui| {
        let (r, _) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
        crate::icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(12.0, 12.0)), crate::icons::Icon::ChevronRight, t.text_dim);
    };
    let mut open: Option<String> = None;
    if hidden > 0 {
        let dots = ui.add(egui::Label::new(egui::RichText::new("…").font(font.clone()).color(t.text_dim)).sense(Sense::click()));
        register(ui.ctx(), "importCrumb:more", dots.rect);
        if dots.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let dots = dots.on_hover_text(path);
        egui::Popup::menu(&dots).show(|ui| {
            for (i, (name, to)) in crumbs.iter().enumerate().take(hidden) {
                let item = ui.button(*name);
                register(ui.ctx(), format!("importCrumb:{i}"), item.rect);
                if item.on_hover_text(to).clicked() {
                    open = Some(to.clone());
                    ui.close();
                }
            }
        });
        separator(ui);
    }
    for (i, (name, to)) in crumbs.iter().enumerate().take(parents).skip(hidden) {
        let r = ui.add_sized(
            vec2(width(name), 20.0),
            egui::Label::new(egui::RichText::new(*name).font(font.clone()).color(t.text_label)).truncate().sense(Sense::click()),
        );
        register(ui.ctx(), format!("importCrumb:{i}"), r.rect);
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if r.on_hover_text(to).clicked() {
            open = Some(to.clone());
        }
        separator(ui);
    }
    if let Some(to) = open {
        browse(app, ui.ctx(), &to);
    }
    (ui.cursor().left() - start).max(0.0)
}

/// Show All / Show Not Imported: the browse quick filter (`library.browse`'s `show`). Not
/// imported is the default: the files an import would take. Show All adds the files the library
/// has already, each marked In library in the grid.
fn show_segments(app: &mut LccApp, ui: &mut egui::Ui) {
    let Some(b) = app.session.browse.clone() else { return };
    let chosen = if b.not_imported { 1 } else { 0 };
    let Some(i) = crate::widgets::segments(ui, "browseShow", &["Show All", "Show Not Imported"], Some(chosen)) else {
        return;
    };
    let show = if i == 0 { "all" } else { "notImported" };
    if (i == 1) != b.not_imported
        && let Err(e) = app.without_view_steps(|app| app.run("library.browse", json!({"path": b.path, "subfolders": b.subfolders, "show": show})))
    {
        app.toast_error(ui.ctx(), e);
    }
}

/// Include subfolders: whether the browse reaches into the folder's subfolders (`library.browse`'s
/// `subfolders`), as the Local folder header and the import review offer it. A change re-browses
/// the folder with the choice given, so the view — and the import that follows — take it at once.
fn subfolders_check(app: &mut LccApp, ui: &mut egui::Ui) {
    let Some(b) = app.session.browse.clone() else { return };
    let mut sub = b.subfolders;
    let c = ui.checkbox(&mut sub, crate::i18n::tr("Include subfolders"));
    register(ui.ctx(), "check:includeSubfolders", c.rect);
    if c.changed()
        && let Err(e) = app.without_view_steps(|app| app.run("library.browse", json!({"path": b.path, "subfolders": sub})))
    {
        app.toast_error(ui.ctx(), e);
    }
}

/// Picks / Selected / All: what the big button takes.
fn take_segments(app: &mut LccApp, ui: &mut egui::Ui) {
    let chosen = match app.ui.settings.import_tab.take() {
        Take::Picks => 0,
        Take::Selected => 1,
        Take::All => 2,
    };
    if let Some(i) = crate::widgets::segments(ui, "importTake", &["Picks", "Selected", "All"], Some(chosen)) {
        app.ui.settings.import_tab.take = ["picks", "selected", "all"].get(i).copied().unwrap_or("selected").to_string();
    }
}

/// (picks, selected, all) of the browsed folder not in the library yet, counted once a frame at
/// most (`import.targets`).
fn counts(app: &mut LccApp) -> (usize, usize, usize) {
    let (p, s, a) = app.session.import_targets();
    (p.len(), s.len(), a.len())
}

/// Nothing browsed yet: where an import can start.
fn choose_source(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let r = ui.max_rect();
    ui.painter().rect_filled(r, 0.0, t.grid_bg);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink(24.0)).layout(egui::Layout::top_down(egui::Align::Center)));
    child.add_space((r.height() * 0.25).min(160.0));
    child.label(egui::RichText::new(crate::i18n::tr("Choose a card, a drive or a folder")).color(t.text).size(18.0));
    child.add_space(6.0);
    child.label(
        egui::RichText::new(crate::i18n::tr(
            "Its photos show here without being added: cull them (P picks, X rejects), then import the picks, the selection or all of them.",
        ))
        .color(t.text_dim)
        .size(12.5),
    );
    child.add_space(16.0);
    if app.services.pick_folder.is_some()
        && crate::button::Button::new(crate::i18n::tr("Browse Folder…")).primary().widget("importBrowse").show(&mut child).clicked()
    {
        choose_browse_folder(app, child.ctx());
    }
    for (i, (name, path)) in crate::import_screen::devices(child.ctx()).iter().enumerate() {
        let open_at = card_folder(&child, path);
        if crate::button::Button::new(name).widget(format!("importCardBig-{i}")).show(&mut child).clicked() {
            browse(app, child.ctx(), &open_at);
        }
    }
}

/// The settings on the right: the import preset, what to take, the import review's options (how,
/// apply, with the preset stack), the previews to build, and the big button again at the bottom.
fn settings(app: &mut LccApp, ui: &mut egui::Ui) {
    if crate::look::dense(ui).is_some() {
        settings_dense(app, ui);
        return;
    }
    let t = Tokens::get(ui.ctx());
    // (one ordered stack: a single preset from older settings goes first, the import preset's name stays)
    app.ui.settings.import_tab.opts.fold_preset();
    let mut s = app.ui.settings.import_tab.clone();
    egui::ScrollArea::vertical().id_salt("import-tab-settings-scroll").auto_shrink([false, false]).show_following(ui, |ui| {
        ui.add_space(12.0);
        ui.label(egui::RichText::new(crate::i18n::tr("Import Settings")).color(t.text).size(14.0).strong());
        ui.add_space(6.0);
        crate::dialog_frame::stacked_form(ui, 92.0, |ui| {
            use crate::dialog_frame::{form_row, group_begin};
            group_begin(ui, Some("Import Preset"));
            preset_row(app, ui, &mut s);
            form_row(ui, "Take", |ui| {
                let chosen = match s.take() {
                    Take::Picks => 0,
                    Take::Selected => 1,
                    Take::All => 2,
                };
                if let Some(i) = crate::widgets::segments(ui, "importTakeSettings", &["Picks", "Selected", "All"], Some(chosen)) {
                    s.take = ["picks", "selected", "all"].get(i).copied().unwrap_or("selected").to_string();
                }
            });
            crate::import_screen::options_for(app, ui, &mut s.opts, true);
            group_begin(ui, Some("After the Import"));
            form_row(ui, "Previews", |ui| {
                let opts = [("none", "None"), ("standard", "Standard"), ("full", "1:1")];
                let chosen = opts.iter().position(|(k, _)| *k == s.previews);
                let labels: Vec<&str> = opts.iter().map(|(_, l)| *l).collect();
                if let Some(i) = crate::widgets::segments(ui, "importPreviews", &labels, chosen)
                    && let Some((k, _)) = opts.get(i)
                {
                    s.previews = (*k).to_string();
                }
            });
            crate::dialog_frame::help(ui, "Built in the background once the photos are in, from the one on screen outward.");
        });
        ui.add_space(16.0);
    });
    keep(app, s);
}

/// The settings in the new look: cards under one title, one label column (`panels::lib_form`), every field on the
/// same line. The same rows, ids and defaults as the classic column.
fn settings_dense(app: &mut LccApp, ui: &mut egui::Ui) {
    use crate::dialog_frame::{form_row, help};
    use crate::panels::lib_form::card;
    app.ui.settings.import_tab.opts.fold_preset();
    let mut s = app.ui.settings.import_tab.clone();
    let Some(style) = crate::look::dense(ui) else { return };
    let was = crate::dialog_frame::set_lib_form(ui.ctx(), true);
    egui::ScrollArea::vertical().id_salt("import-tab-settings-scroll").auto_shrink([false, false]).show_following(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let g = style.grid;
        let (head, _) = ui.allocate_exact_size(vec2(ui.max_rect().width(), g.header_h), Sense::hover());
        let d = crate::look::Draw::of(ui);
        let title = crate::look::parts::Text { size: style.text.title, strong: false, color: style.ink };
        d.text(head.shrink2(vec2(g.margin, 0.0)), egui::Align::Min, head.center().y, title, crate::i18n::tr("Import Settings"));
        card(ui, Some("Import Preset"), |ui| {
            preset_dense(app, ui, &mut s);
            // Take lives in the bar under the photos; here only while that bar has no room for it
            let in_bar: bool = ui.data(|d| d.get_temp(egui::Id::new("import-bar-take-shown"))).unwrap_or(false);
            if !in_bar {
                form_row(ui, "Take", |ui| {
                    let chosen = match s.take() {
                        Take::Picks => 0,
                        Take::Selected => 1,
                        Take::All => 2,
                    };
                    if let Some(i) = crate::import_screen::segs(ui, "importTakeSettings", &["Picks", "Selected", "All"], Some(chosen)) {
                        s.take = ["picks", "selected", "all"].get(i).copied().unwrap_or("picks").to_string();
                    }
                });
            }
        });
        card(ui, Some("How"), |ui| crate::import_screen::how_rows(app, ui, &mut s.opts, true));
        card(ui, Some("Apply"), |ui| crate::import_screen::apply_card_rows(app, ui, &mut s.opts, true));
        card(ui, Some("After the Import"), |ui| {
            let opts = [("none", "None"), ("standard", "Standard"), ("full", "1:1")];
            let chosen = opts.iter().position(|(k, _)| *k == s.previews);
            let labels: Vec<&str> = opts.iter().map(|(_, l)| *l).collect();
            if let Some(i) = crate::import_screen::segs_rows(ui, "Previews", "importPreviews", "importPreviewsMore", &labels, chosen)
                && let Some((k, _)) = opts.get(i)
            {
                s.previews = (*k).to_string();
            }
            help(ui, "Built in the background once the photos are in, from the one on screen outward.");
        });
        ui.add_space(16.0);
    });
    crate::dialog_frame::set_lib_form(ui.ctx(), was);
    keep(app, s);
}

/// The import preset's rows in the new look: choose one, or keep the settings as one.
fn preset_dense(app: &mut LccApp, ui: &mut egui::Ui, s: &mut ImportSettings) {
    use crate::dialog_frame::form_row;
    let names: Vec<String> = app.session.import_presets.iter().map(|p| p.name.clone()).collect();
    let mut chosen: Option<String> = None;
    form_row(ui, "Preset", |ui| {
        let shown = if s.preset_name.is_empty() { crate::i18n::tr("None").to_string() } else { s.preset_name.clone() };
        crate::import_screen::menu_button(ui, "importPreset", &shown, |ui| {
            for (i, n) in names.iter().enumerate() {
                let r = ui.selectable_label(*n == s.preset_name, n);
                register(ui.ctx(), format!("button:importPreset-{i}"), r.rect);
                if r.clicked() {
                    chosen = Some(n.clone());
                }
            }
        });
    });
    let name_id = egui::Id::new("import-tab-preset-name");
    let mut name: String = ui.data(|d| d.get_temp(name_id)).unwrap_or_default();
    let mut save = false;
    form_row(ui, "Save as", |ui| {
        let rect = ui.max_rect();
        let w = crate::look::style_of(ui).grid.number_w * 1.5;
        let (clicked, field) = crate::import_screen::key_at_end(ui, rect, "importPresetSave", "Save", w, !name.trim().is_empty());
        save = clicked;
        // (a narrow field keeps its whole hint by saying less)
        let d = crate::look::Draw::of(ui);
        let hint = if d.wide(crate::i18n::tr("Preset name")) + 2.0 * crate::look::style_of(ui).grid.pad <= field.width() {
            crate::i18n::tr("Preset name")
        } else {
            crate::i18n::tr("Name")
        };
        let tf = crate::text_field::TextField::singleline("field:importPresetName", &mut name).hint(hint);
        crate::panels::lib_form::text_in(ui, field, tf, "field:importPresetName", 1);
    });
    if save && !name.trim().is_empty() {
        app.ui.settings.import_tab = s.clone();
        match save_preset(app, name.trim()) {
            Ok(_) => {
                s.preset_name = name.trim().to_string();
                name.clear();
            }
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    ui.data_mut(|d| d.insert_temp(name_id, name));
    if let Some(n) = chosen
        && let Some(p) = app.session.import_presets.iter().find(|p| p.name == n)
    {
        s.apply_preset(&p.name, &p.settings);
    }
}

/// The import bar under the photos in the new look: All / New, Check All, how many are selected, Include
/// subfolders, what to take and the Import key. What does not fit goes, the Import key last.
fn bar_dense(app: &mut LccApp, ui: &mut egui::Ui, s: &'static crate::look::Style) {
    use crate::look::{Draw, Is, PLAIN, parts};
    let g = s.grid;
    let r = ui.max_rect();
    Draw::of(ui).bar(r);
    let (picks, selected, all) = counts(app);
    let take = app.ui.settings.import_tab.take();
    let n = match take {
        Take::Picks => picks,
        Take::Selected => selected,
        Take::All => all,
    };
    let key_h = g.footer_key;
    let top = (r.center().y - key_h / 2.0).round();
    let each = 2.0 * g.number_w;
    let cell = |x: f32, w: f32| Rect::from_min_size(pos2(x, top), vec2(w, key_h));
    // the Import key at the right end
    let verb = if app.ui.settings.import_tab.opts.copy && app.ui.settings.import_tab.opts.move_files { "Move" } else { "Import" };
    let label = crate::i18n::tr_format!("{verb} {n} Photo{}", if n == 1 { "" } else { "s" }, verb = crate::i18n::tr(verb), n = n);
    let go = cell(r.right() - g.margin - 4.0 * g.number_w, 4.0 * g.number_w);
    let limit = go.left() - g.gutter;
    let resp = parts::go(ui, go, "importGo", &label, Is::when(n > 0));
    register(ui.ctx(), "button:importGo", go);
    register(ui.ctx(), "importGo", go);
    if resp.on_hover_text(crate::i18n::tr_format!("Import {n} into {library}", n = n, library = library_name(app))).clicked() && n > 0 {
        match app.run("import.start", json!({})) {
            Ok(v) => {
                let n = v.get("importing").and_then(|n| n.as_u64()).unwrap_or(0);
                app.toast(ui.ctx(), crate::i18n::tr_format!("Importing {n} photos…", n = n));
            }
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    let mut x = r.left() + g.margin;
    // All / New
    if let Some(b) = app.session.browse.clone() {
        let w = 2.0 * (each + g.gutter);
        if x + w <= limit {
            let new = crate::i18n::tr_format!("New {n}", n = all);
            // the total is what the grid lists with Show All on; it is kept for the turns Show Not Imported is on
            let total_id = egui::Id::new(("import-bar-total", b.path.as_str(), b.subfolders));
            if !b.not_imported {
                let listed = app.session.visible_cloned().len();
                ui.data_mut(|d| d.insert_temp(total_id, listed));
            }
            let total: Option<usize> = ui.data(|d| d.get_temp(total_id));
            let every = match total {
                Some(n) => crate::i18n::tr_format!("All {n}", n = n),
                None => crate::i18n::tr("All").to_string(),
            };
            let chosen = if b.not_imported { 1 } else { 0 };
            if let Some(i) = crate::import_screen::segs_in(ui, cell(x, w), "browseShow", &[&every, &new], Some(chosen))
                && (i == 1) != b.not_imported
            {
                let show = if i == 0 { "all" } else { "notImported" };
                if let Err(e) = app.run("library.browse", json!({"path": b.path, "subfolders": b.subfolders, "show": show})) {
                    app.toast_error(ui.ctx(), e);
                }
            }
            x += w + g.gutter;
        }
    }
    // Check All
    if x + each <= limit {
        let k = cell(x, each);
        let resp = parts::key(ui, k, "importCheckAll", crate::look::Mark::Text(crate::i18n::tr("Check All")), PLAIN);
        register(ui.ctx(), "button:importCheckAll", k);
        if resp.clicked()
            && let Err(e) = app.run("library.selectAll", json!({}))
        {
            app.toast_error(ui.ctx(), e);
        }
        x += each + g.step;
    }
    let d = Draw::of(ui);
    let word = |x: f32, text: &str, dim: bool| {
        let t = if dim { d.dim() } else { d.body() };
        d.text(Rect::from_min_max(pos2(x, top), pos2(limit, top + key_h)), egui::Align::Min, r.center().y, t, text).rect.right()
    };
    let counted = crate::i18n::tr_format!("{n} of {all} selected", n = selected, all = all);
    let measure = |text: &str| ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(g_text(s)), s.ink).size().x;
    if x + measure(&counted) <= limit {
        x = word(x, &counted, true) + g.gutter;
    }
    // Include subfolders
    if let Some(b) = app.session.browse.clone() {
        let text = crate::i18n::tr("Include subfolders");
        if x + measure(text) + g.tick + g.step <= limit {
            let mut sub = b.subfolders;
            let resp = parts::tick(ui, x, r.center().y, "importBarSubfolders", text, false, &mut sub, PLAIN);
            register(ui.ctx(), "check:importBarSubfolders", resp.rect);
            if resp.clicked()
                && let Err(e) = app.run("library.browse", json!({"path": b.path, "subfolders": sub}))
            {
                app.toast_error(ui.ctx(), e);
            }
            x = resp.rect.right() + g.gutter;
        }
    }
    // Take: what the Import key takes
    let take_w = 3.0 * each;
    let take_name = crate::i18n::tr("Take");
    let take_fits = x + measure(take_name) + g.step + take_w <= limit;
    ui.data_mut(|d| d.insert_temp(egui::Id::new("import-bar-take-shown"), take_fits));
    if take_fits {
        x = word(x, take_name, false) + g.step;
        let chosen = match take {
            Take::Picks => 0,
            Take::Selected => 1,
            Take::All => 2,
        };
        if let Some(i) = crate::import_screen::segs_in(ui, cell(x, take_w), "importTake", &["Picks", "Selected", "All"], Some(chosen)) {
            app.ui.settings.import_tab.take = ["picks", "selected", "all"].get(i).copied().unwrap_or("picks").to_string();
        }
    }
}

/// The size of the body text in the new look.
fn g_text(s: &crate::look::Style) -> f32 {
    s.text.body
}

/// The import preset: choose one, or keep the settings as one.
fn preset_row(app: &mut LccApp, ui: &mut egui::Ui, s: &mut ImportSettings) {
    use crate::dialog_frame::form_row;
    let names: Vec<String> = app.session.import_presets.iter().map(|p| p.name.clone()).collect();
    let mut chosen: Option<String> = None;
    form_row(ui, "Preset", |ui| {
        let shown = if s.preset_name.is_empty() { crate::i18n::tr("None").to_string() } else { s.preset_name.clone() };
        let list_w = crate::import::combo_list_width(ui, names.iter().map(String::as_str));
        let combo = crate::widgets::combo_box("import-tab-preset").selected_text(shown).width(ui.available_width().max(120.0)).show_ui(ui, |ui| {
            ui.set_min_width(list_w);
            for (i, n) in names.iter().enumerate() {
                let r = ui.pick_label(*n == s.preset_name, n);
                register(ui.ctx(), format!("button:importPreset-{i}"), r.rect);
                if r.clicked() {
                    chosen = Some(n.clone());
                }
            }
        });
        register(ui.ctx(), "combo:importPreset", combo.response.rect);
    });
    let name_id = egui::Id::new("import-tab-preset-name");
    let mut name: String = ui.data(|d| d.get_temp(name_id)).unwrap_or_default();
    form_row(ui, "Save as", |ui| {
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 60.0).max(60.0);
            let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text(crate::i18n::tr("Preset name")).desired_width(w));
            register(ui.ctx(), "field:importPresetName", r.rect);
            if crate::widgets::text_button(ui, "importPresetSave", crate::i18n::tr("Save"), false).clicked() && !name.trim().is_empty() {
                app.ui.settings.import_tab = s.clone();
                match save_preset(app, name.trim()) {
                    Ok(_) => {
                        s.preset_name = name.trim().to_string();
                        name.clear();
                    }
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
        });
    });
    ui.data_mut(|d| d.insert_temp(name_id, name));
    if let Some(n) = chosen
        && let Some(p) = app.session.import_presets.iter().find(|p| p.name == n)
    {
        s.apply_preset(&p.name, &p.settings);
    }
}

/// Browse Folder…: the folder comes back as `library.browse`, shown in the Photos pane.
pub(crate) fn choose_browse_folder(app: &mut LccApp, ctx: &egui::Context) {
    let req = crate::pick::PickRequest::folder(crate::i18n::tr("Browse Folder…"));
    let answer: crate::pick::Answer = |app, ctx, _, p| browse(app, ctx, p.get("path").and_then(Value::as_str).unwrap_or_default());
    crate::pick::choose(app, ctx, "library.browse", &json!({}), "path", req, crate::pick::folder_now, Some(answer));
}
