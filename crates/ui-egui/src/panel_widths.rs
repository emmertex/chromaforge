//! Each catalog's side column widths: every module's left and right column and the Import tab's two keep their own
//! width, saved with the catalog (`catalog-settings.json`, [`lcc_catalog::library::CatalogSettings::panels`]) and
//! restored when it opens. Not `prefs.json`: that file counts in the catalog's backup mark, and a dragged column is not
//! a change to back up.
//!
//! The file holds an object, `{"<module>:left": width, "<module>:right": width, "import:sources": width,
//! "import:settings": width}`. [`crate::UiState::left_width`] and `right_width` stay what the module on show uses (so
//! every column reads them as before), and `ui.json` keeps writing them: the last-used catalog's pair, which a column
//! with no width of its own starts from.
//!
//! Every value is read on its own: one that is not a number is the default width, one outside the limits is brought
//! into them, and a key that names nothing is kept as it is.

use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::LccApp;
use crate::module::ModuleId;
use crate::state::{LEFT_WIDTH, RIGHT_WIDTH};

/// Seconds a change waits before it is saved, so a drag writes the file about once a second, not every frame.
const SAVE_SECONDS: f64 = 1.0;

const IMPORT_SOURCES: &str = "import:sources";
const IMPORT_SETTINGS: &str = "import:settings";

fn left_key(module: ModuleId) -> String {
    format!("{}:left", module.key())
}

fn right_key(module: ModuleId) -> String {
    format!("{}:right", module.key())
}

/// The four widths the interface holds now: the module on show's pair and the Import tab's.
type Widths = [f32; 4];

fn widths_of(app: &LccApp) -> Widths {
    [app.ui.left_width, app.ui.right_width, app.ui.import_sources_width, app.ui.import_settings_width]
}

/// The open catalog's widths between frames.
#[derive(Debug, Default)]
pub struct PanelWidths {
    /// The catalog the widths below belong to; `loaded` once that has been looked at.
    dir: Option<PathBuf>,
    loaded: bool,
    /// What is saved, or to be: unknown keys as the file holds them, known ones as numbers.
    entries: Map<String, Value>,
    /// What the file held when last read or written.
    written: Option<Value>,
    /// The module whose pair `ui` holds, and the widths as last compared.
    module: Option<ModuleId>,
    seen: Widths,
    /// Since when a change has waited to be saved.
    dirty_since: Option<f64>,
    failing: bool,
}

/// A catalog's widths as `value` holds them, each read on its own; anything but an object holds none.
fn read(value: Option<&Value>) -> Map<String, Value> {
    let Some(Value::Object(map)) = value else { return Map::new() };
    map.iter()
        .map(|(key, v)| {
            let limits = if key.ends_with(":right") || key == IMPORT_SETTINGS { RIGHT_WIDTH } else { LEFT_WIDTH };
            let known = key.ends_with(":left") || key.ends_with(":right") || key == IMPORT_SOURCES || key == IMPORT_SETTINGS;
            let v = if known { number(limits.clamp(v.as_f64().map_or(f32::NAN, |w| w as f32))) } else { v.clone() };
            (key.clone(), v)
        })
        .collect()
}

fn number(width: f32) -> Value {
    serde_json::Number::from_f64(f64::from(width)).map_or(Value::Null, Value::Number)
}

impl PanelWidths {
    fn get(&self, key: &str) -> Option<f32> {
        self.entries.get(key).and_then(Value::as_f64).map(|w| w as f32)
    }

    fn put(&mut self, key: &str, width: f32) {
        self.entries.insert(key.to_string(), number(width));
    }

    /// The widths the catalog holds for `app`'s module and the Import tab are the interface's now. A column with none
    /// keeps the width it has (the last-used catalog's).
    fn apply(&self, app: &mut LccApp) {
        let module = app.ui.module;
        if let Some(w) = self.get(&left_key(module)) {
            app.ui.left_width = LEFT_WIDTH.clamp(w);
        }
        if let Some(w) = self.get(&right_key(module)) {
            app.ui.right_width = RIGHT_WIDTH.clamp(w);
        }
        if let Some(w) = self.get(IMPORT_SOURCES) {
            app.ui.import_sources_width = LEFT_WIDTH.clamp(w);
        }
        if let Some(w) = self.get(IMPORT_SETTINGS) {
            app.ui.import_settings_width = RIGHT_WIDTH.clamp(w);
        }
    }

    /// The interface's widths are what the catalog holds for `module` and the Import tab.
    fn take(&mut self, app: &LccApp, module: ModuleId) {
        let [left, right, sources, settings] = widths_of(app);
        for (key, w) in
            [(left_key(module), left), (right_key(module), right), (IMPORT_SOURCES.to_string(), sources), (IMPORT_SETTINGS.to_string(), settings)]
        {
            self.put(&key, LEFT_WIDTH.clamp(w));
        }
    }
}

/// Each frame: a catalog that has just opened gets its widths applied (nothing of the previous one is written into
/// it); a module switch gives the new module its own pair; otherwise changed widths are saved, about once a second.
pub fn tick(app: &mut LccApp, ctx: &egui::Context, now: f64) {
    let dir = crate::window_config::catalog_dir(app);
    if !app.panel_widths.loaded || dir != app.panel_widths.dir {
        opened(app, dir);
        return;
    }
    let module = app.ui.module;
    let widths = widths_of(app);
    let mut pw = std::mem::take(&mut app.panel_widths);
    if pw.module != Some(module) {
        // the module left keeps what it showed (a drag in the frame before has not been taken yet), the one entered
        // takes its own, or keeps what it was shown with and holds it from here
        if let Some(left) = pw.module {
            pw.take(app, left);
        }
        pw.module = Some(module);
        pw.apply(app);
        pw.take(app, module);
    } else if pw.seen != widths {
        pw.take(app, module);
    }
    pw.seen = widths_of(app);
    let changed = Some(Value::Object(pw.entries.clone())) != pw.written && !(pw.entries.is_empty() && pw.written.is_none());
    // (nothing is waiting to be saved where nothing can be: no catalog on disk, a library that saves nothing, or a
    // settings file that was just refused; no frame is asked for then)
    let saves =
        pw.dir.is_some() && !pw.failing && !app.library_problem.as_ref().is_some_and(crate::panels::library_problem::LibraryProblem::saves_nothing);
    if !changed || !saves {
        pw.dirty_since = None;
    } else {
        let since = *pw.dirty_since.get_or_insert(now);
        if now - since >= SAVE_SECONDS {
            app.panel_widths = pw;
            flush(app);
            app.panel_widths.dirty_since = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(SAVE_SECONDS - (now - since) + 0.05));
    }
    app.panel_widths = pw;
}

/// A catalog opened (or none is now): its widths become the interface's. Nothing is written.
fn opened(app: &mut LccApp, dir: Option<PathBuf>) {
    let stored = dir.as_ref().and_then(|_| stored(app));
    let mut pw =
        PanelWidths { dir, loaded: true, entries: read(stored.as_ref()), written: stored, module: Some(app.ui.module), ..PanelWidths::default() };
    pw.apply(app);
    pw.seen = widths_of(app);
    app.panel_widths = pw;
}

/// Saves the widths with the open catalog if they changed. Nothing is written while the session promises to save
/// nothing (library couldn't be opened) or with no catalog on disk; an unreadable catalog settings file is never
/// written over (`CatalogSettings::save` refuses; said once).
pub fn flush(app: &mut LccApp) {
    let pw = &app.panel_widths;
    if !pw.loaded || pw.dir.is_none() || app.library_problem.as_ref().is_some_and(crate::panels::library_problem::LibraryProblem::saves_nothing) {
        return;
    }
    if crate::window_config::catalog_dir(app) != pw.dir {
        return;
    }
    // (a drag since the last frame is taken first)
    let module = app.ui.module;
    let widths = widths_of(app);
    let mut pw = std::mem::take(&mut app.panel_widths);
    if pw.module == Some(module) && pw.seen != widths {
        pw.take(app, module);
        pw.seen = widths;
    }
    app.panel_widths = pw;
    let value = Value::Object(app.panel_widths.entries.clone());
    if app.panel_widths.entries.is_empty() || app.panel_widths.written.as_ref() == Some(&value) {
        return;
    }
    match store(app, value.clone()) {
        Ok(()) => {
            app.panel_widths.written = Some(value);
            app.panel_widths.failing = false;
        }
        Err(e) => {
            if !app.panel_widths.failing {
                log::warn!("saving the catalog's panel widths: {e}");
            }
            app.panel_widths.failing = true;
        }
    }
}

/// The widths the open catalog's settings hold.
#[cfg(not(target_arch = "wasm32"))]
fn stored(app: &LccApp) -> Option<Value> {
    app.session.catalog_settings().panels
}

#[cfg(target_arch = "wasm32")]
fn stored(_: &LccApp) -> Option<Value> {
    None
}

/// Saves `widths` in the open catalog's settings, keeping everything else they hold.
#[cfg(not(target_arch = "wasm32"))]
fn store(app: &mut LccApp, widths: Value) -> Result<(), String> {
    let mut settings = app.session.catalog_settings();
    settings.panels = Some(widths);
    app.session.set_catalog_settings(&settings).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
fn store(_: &mut LccApp, _: Value) -> Result<(), String> {
    Err("the web build keeps no catalog settings".into())
}
