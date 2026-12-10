//! Each catalog's window configuration: how its windows were left (the Primary's size, place,
//! zoom and screen mode; the Secondary Display's too, and whether it was open and what it showed),
//! saved with the catalog and restored when it opens. Kept in the catalog's own settings
//! (`catalog-settings.json`, [`lcc_catalog::library::CatalogSettings::windows`]), under
//! `{"primary": record, "secondary": record}`, not in its `prefs.json`: that file counts in the
//! catalog's backup mark, and a window moved is not a change to back up.
//!
//! The app settings (`ui.json`) keep the last-used catalog's records as `window` and
//! `secondDisplay`, which a catalog without records of its own opens with (so a new catalog starts
//! as the last one used was). [`ui_json_to_file`] and [`ui_json_from_file`] move the screen mode and
//! the Secondary's open / view into those records and back, so the interface's state
//! ([`crate::UiState`]) keeps its fields and `ui.set` / `ui.get` are unchanged. The keys the
//! records replace (the top-level `screenMode`, `secondWindow` and `secondMode`) are read where a
//! record has no value, and no longer written; `fullscreen` (Full Screen Preview) is never written
//! nor read: the app always opens in the screen mode beneath it.
//!
//! Every value is read on its own: one that is not one (another shape, NaN, a size no window has)
//! leaves what the window had, and never costs the rest.

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::module::{ScreenMode, SecondMode};
use crate::window_place::{MIN_SIZE, SECOND_MIN_SIZE, WindowPlace};
use crate::{LccApp, UiState};

/// How often (seconds) the records are compared with what the catalog holds. A window's frame
/// only changes once it has rested (`window_place`), so this only spaces the writes out.
const CHECK_SECONDS: f64 = 1.0;

/// One window as a record holds it. `None`: not in the record (or not readable there).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Record {
    pub place: Option<WindowPlace>,
    pub open: Option<bool>,
    pub screen_mode: Option<ScreenMode>,
    pub view: Option<SecondMode>,
}

impl Record {
    /// Reads `value`, each field on its own, for a window whose smallest is `min`.
    pub fn read(value: &Value, min: [f32; 2]) -> Record {
        let field = |key: &str| value.get(key).cloned();
        Record {
            place: serde_json::from_value::<WindowPlace>(value.clone()).ok().and_then(|p| p.checked_at_least(min)),
            open: value.get("open").and_then(Value::as_bool),
            screen_mode: field("screenMode").and_then(|v| serde_json::from_value(v).ok()),
            view: field("view").and_then(|v| serde_json::from_value(v).ok()),
        }
    }

    /// The record as a file holds it (the frame's fields beside the others, as `ui.json`'s
    /// `window` always had them).
    pub fn to_value(&self) -> Value {
        let mut out = match self.place.map(serde_json::to_value) {
            Some(Ok(Value::Object(m))) => m,
            _ => Map::new(),
        };
        if let Some(open) = self.open {
            out.insert("open".into(), json!(open));
        }
        if let Some(mode) = self.screen_mode {
            out.insert("screenMode".into(), json!(mode));
        }
        if let Some(view) = self.view {
            out.insert("view".into(), json!(view));
        }
        Value::Object(out)
    }

    /// The Primary's record in `ui` (always open: no `open`, and no `view`: what it shows is the
    /// module's).
    pub fn primary(ui: &UiState) -> Record {
        Record { place: ui.window, open: None, screen_mode: Some(ui.screen_mode), view: None }
    }

    /// The Secondary Display's record in `ui`. It has no full screen of its own yet: Normal.
    pub fn secondary(ui: &UiState) -> Record {
        Record { place: ui.second_display, open: Some(ui.second_window), screen_mode: Some(ScreenMode::Normal), view: Some(ui.second_mode) }
    }
}

/// The catalog's records for `ui`, as its settings hold them.
pub fn catalog_record(ui: &UiState) -> Value {
    json!({"primary": Record::primary(ui).to_value(), "secondary": Record::secondary(ui).to_value()})
}

/// What applying a catalog's records changed, for the host to tell its windows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Applied {
    /// The Primary's frame to move it to (place first, then size), when it changed.
    pub primary: Option<WindowPlace>,
    /// The Secondary's frame, when it changed and the Secondary is open (a closed one opens at it).
    pub secondary: Option<WindowPlace>,
}

/// Applies a catalog's records (`windows`, as its settings hold them) to `ui`: each value that
/// reads, and only those (anything else stays as it was: the last good value). A screen mode
/// that takes the window in or out of full screen asks for it (`window_fullscreen`).
pub fn apply_catalog_record(ui: &mut UiState, windows: &Value) -> Applied {
    let mut applied = Applied::default();
    if let Some(primary) = windows.get("primary").map(|v| Record::read(v, MIN_SIZE)) {
        if let Some(place) = primary.place
            && ui.window != Some(place)
        {
            ui.window = Some(place);
            applied.primary = Some(place);
        }
        if let Some(mode) = primary.screen_mode {
            if ui.screen_mode.window_fullscreen() != mode.window_fullscreen() {
                ui.window_fullscreen = Some(mode.window_fullscreen());
            }
            ui.screen_mode = mode;
        }
    }
    if let Some(secondary) = windows.get("secondary").map(|v| Record::read(v, SECOND_MIN_SIZE)) {
        if let Some(place) = secondary.place
            && ui.second_display != Some(place)
        {
            ui.second_display = Some(place);
            applied.secondary = Some(place);
        }
        if let Some(open) = secondary.open {
            ui.second_window = open;
        }
        if let Some(view) = secondary.view {
            ui.second_mode = view;
        }
    }
    if !ui.second_window {
        applied.secondary = None;
    }
    applied
}

/// `ui.json` as the interface's state serializes (`v`), made into the file: the screen mode goes
/// into the Primary's record, the Secondary's open and view into its own (`secondDisplay`), and
/// Full Screen Preview is left out.
pub fn ui_json_to_file(v: &mut Value) {
    let Some(fields) = v.as_object_mut() else { return };
    fields.remove("fullscreen");
    let ui_record = |fields: &mut Map<String, Value>, key: &str| -> Map<String, Value> {
        match fields.remove(key) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        }
    };
    let mut window = ui_record(fields, "window");
    if let Some(mode) = fields.remove("screenMode") {
        window.insert("screenMode".into(), mode);
    }
    fields.insert("window".into(), Value::Object(window));
    let mut second = ui_record(fields, "secondDisplay");
    if let Some(open) = fields.remove("secondWindow") {
        second.insert("open".into(), open);
    }
    second.insert("screenMode".into(), json!(ScreenMode::Normal));
    if let Some(view) = fields.remove("secondMode") {
        second.insert("view".into(), view);
    }
    fields.insert("secondDisplay".into(), Value::Object(second));
}

/// `ui.json` as read (`fields`), made into what the interface's state reads: a record's screen
/// mode, open and view take the place of the older top-level keys (which stay where a record has
/// no value that reads), and Full Screen Preview is dropped.
pub fn ui_json_from_file(fields: &mut Map<String, Value>) {
    fields.remove("fullscreen");
    if let Some(primary) = fields.get("window").map(|v| Record::read(v, MIN_SIZE))
        && let Some(mode) = primary.screen_mode
    {
        fields.insert("screenMode".into(), json!(mode));
    }
    if let Some(secondary) = fields.get("secondDisplay").map(|v| Record::read(v, SECOND_MIN_SIZE)) {
        if let Some(open) = secondary.open {
            fields.insert("secondWindow".into(), json!(open));
        }
        if let Some(view) = secondary.view {
            fields.insert("secondMode".into(), json!(view));
        }
    }
}

/// Keeps the open catalog's records up to date, and applies a catalog's records when it opens.
/// Off until the host turns it on ([`CatalogWindows::watch`]): only a desktop app with real
/// windows has anything to save (a headless snapshot run against a library must not write its
/// make-believe window into it).
#[derive(Debug, Default)]
pub struct CatalogWindows {
    on: bool,
    /// The catalog the records belong to (`None`: none open on disk).
    dir: Option<PathBuf>,
    /// What its settings hold, as last read or written.
    written: Option<Value>,
    /// When the records were last compared (seconds, the interface's clock), and the windows as
    /// they were then: nothing is compared again until they change.
    checked: Option<f64>,
    seen: Option<Windows>,
    /// The last write failed (said once until one works).
    failing: bool,
    /// What a catalog opened since the host last looked changed of its windows.
    pending: Option<Applied>,
}

/// The interface's state that the records are made of, to tell cheaply, each frame, whether
/// anything to save has changed.
type Windows = (Option<WindowPlace>, Option<WindowPlace>, ScreenMode, bool, SecondMode);

fn windows_of(ui: &UiState) -> Windows {
    (ui.window, ui.second_display, ui.screen_mode, ui.second_window, ui.second_mode)
}

impl CatalogWindows {
    /// The host has windows to save: follow the catalog open in `app` from now on (its records
    /// are taken as applied already: the host opened its windows from them).
    pub fn watch(app: &mut LccApp) {
        let dir = catalog_dir(app);
        let written = dir.as_ref().and_then(|_| stored(app));
        app.catalog_windows = CatalogWindows { on: true, dir, written, ..CatalogWindows::default() };
        // (a Secondary open at launch was reopened by the app, not the person)
        crate::panels::second::restoring(app);
    }

    /// What the host must tell its windows since it last asked: a catalog opened with records of
    /// its own.
    pub fn take_pending(&mut self) -> Option<Applied> {
        self.pending.take()
    }
}

/// The catalog `dir` names, if one is open, has records: what `ui` should open its windows with
/// before they are built (launch). Nothing changes when it has none. (Native only: the web build
/// opens no catalog folder.)
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_at_launch(ui: &mut UiState, dir: &std::path::Path) {
    if let Some(windows) = lcc_catalog::library::CatalogSettings::load(dir).windows {
        apply_catalog_record(ui, &windows);
        // (the window is built from these: nothing to ask of it)
        ui.window_fullscreen = None;
    }
}

/// Each frame: a catalog that has just opened gets its records applied (and nothing of the one
/// before is written into it); otherwise records that changed are saved, at most about once a
/// second (a frame is asked for then: an idle app draws none by itself).
pub fn tick(app: &mut LccApp, ctx: &egui::Context, now: f64) {
    if !app.catalog_windows.on {
        return;
    }
    let dir = catalog_dir(app);
    if dir != app.catalog_windows.dir {
        opened(app, dir);
        return;
    }
    let windows = windows_of(&app.ui);
    if app.catalog_windows.seen == Some(windows) {
        return;
    }
    if let Some(at) = app.catalog_windows.checked
        && (0.0..CHECK_SECONDS).contains(&(now - at))
    {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(CHECK_SECONDS - (now - at) + 0.05));
        return;
    }
    app.catalog_windows.checked = Some(now);
    app.catalog_windows.seen = Some(windows);
    flush(app);
}

/// A catalog opened (or none is now): its records, where it has some, become the windows'.
fn opened(app: &mut LccApp, dir: Option<PathBuf>) {
    let windows = dir.as_ref().and_then(|_| stored(app));
    app.catalog_windows.dir = dir;
    app.catalog_windows.failing = false;
    app.catalog_windows.checked = None;
    app.catalog_windows.seen = None;
    if let Some(windows) = &windows {
        let applied = apply_catalog_record(&mut app.ui, windows);
        // (an open Secondary is moved by its own window's code; a closed one opens there)
        app.second_host.move_to = applied.secondary;
        crate::panels::second::restoring(app);
        app.catalog_windows.pending = Some(applied);
    }
    app.catalog_windows.written = windows;
}

/// Saves the records with the open catalog if they changed. Nothing is written while the session
/// promises to save nothing (the library couldn't be opened), with no catalog on disk, or before
/// the host has turned this on; a catalog settings file that couldn't be read is never written
/// over (`CatalogSettings::save` refuses, and that is said once).
pub fn flush(app: &mut LccApp) {
    let cw = &app.catalog_windows;
    if !cw.on || cw.dir.is_none() || app.library_problem.as_ref().is_some_and(crate::panels::library_problem::LibraryProblem::saves_nothing) {
        return;
    }
    if catalog_dir(app) != cw.dir {
        return;
    }
    let record = catalog_record(&app.ui);
    if cw.written.as_ref() == Some(&record) {
        return;
    }
    match store(app, record.clone()) {
        Ok(()) => {
            app.catalog_windows.written = Some(record);
            app.catalog_windows.failing = false;
        }
        Err(e) => {
            if !app.catalog_windows.failing {
                log::warn!("saving the catalog's windows: {e}");
            }
            app.catalog_windows.failing = true;
        }
    }
}

/// The open catalog's folder, when it is one on disk (the web build opens none).
#[cfg(not(target_arch = "wasm32"))]
fn catalog_dir(app: &LccApp) -> Option<PathBuf> {
    app.session.catalog_dir().map(std::path::Path::to_path_buf)
}

#[cfg(target_arch = "wasm32")]
fn catalog_dir(_: &LccApp) -> Option<PathBuf> {
    None
}

/// The records the open catalog's settings hold.
#[cfg(not(target_arch = "wasm32"))]
fn stored(app: &LccApp) -> Option<Value> {
    app.session.catalog_settings().windows
}

#[cfg(target_arch = "wasm32")]
fn stored(_: &LccApp) -> Option<Value> {
    None
}

/// Saves `record` in the open catalog's settings, keeping everything else they hold.
#[cfg(not(target_arch = "wasm32"))]
fn store(app: &mut LccApp, record: Value) -> Result<(), String> {
    let mut settings = app.session.catalog_settings();
    settings.windows = Some(record);
    app.session.set_catalog_settings(&settings).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
fn store(_: &mut LccApp, _: Value) -> Result<(), String> {
    Err("the web build keeps no catalog settings".into())
}
