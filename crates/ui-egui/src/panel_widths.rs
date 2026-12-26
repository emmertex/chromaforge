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
//! The same object holds the panels' order, under one `"order"` key (not a `<module>:left` kind of key, which reads as
//! a width): `{"order": {"<module>.<group>": ["<panel>", …]}}`, a group being a column, the Edit stack or the tool strip
//! (`crate::module::groups`). Only a group that differs from its declared order, or was saved before, is written. A
//! module entered (or a catalog opened) gets its groups' saved orders; a group with none keeps the order it has, the
//! last-used catalog's (`ui.json`). An entry that names no group or no panel of its group is dropped on read.
//!
//! And each column's Solo Mode and folded panels, under one `"folds"` key: `{"folds": {"<module>.<left|right>":
//! {"solo": bool, "open": {"<panel>": bool}}}}` (`crate::module::columns`). The first fold or Solo change in a catalog
//! saves every column; until then the catalog shows the last-used one's (`ui.json`). A column, panel or value that is
//! none is dropped on read. The right column of Library and of Develop also has `"histogram": bool`, whether the histogram
//! above its panels is unfolded.
//!
//! And what shows, under one `"shown"` key: `{"shown": {"<module>": {"left": bool, "right": bool, "hidden":
//! ["<panel>", …]}, "import": {"left": bool, "right": bool}}}`. The first column or panel shown or hidden in a catalog
//! saves every module visited so far; until then the catalog shows the last-used one's (`ui.json`). A module, panel or
//! value that is none is dropped on read.
//!
//! Every value is read on its own: one that is not a number is the default width, one outside the limits is brought
//! into them, and a key that names nothing is kept as it is.

use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::LccApp;
use crate::module::{ModuleId, PanelId, columns};
use crate::state::{LEFT_WIDTH, RIGHT_WIDTH, RightPanel};

/// Seconds a change waits before it is saved, so a drag writes the file about once a second, not every frame.
const SAVE_SECONDS: f64 = 1.0;

const IMPORT_SOURCES: &str = "import:sources";
const IMPORT_SETTINGS: &str = "import:settings";
const ORDER: &str = "order";
const FOLDS: &str = "folds";
const SHOWN: &str = "shown";
/// The Import tab's entry under [`SHOWN`].
const IMPORT: &str = "import";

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
    /// Each module's flat panel order as last compared (an empty one for a module with none yet).
    seen_order: std::collections::BTreeMap<ModuleId, Vec<PanelId>>,
    /// Every column's Solo Mode, open panels and histogram as last compared ([`folds_of`]).
    seen_folds: Vec<Folds>,
    /// What shows in every module visited and in the Import tab, as last compared ([`shown_of`]).
    seen_shown: std::collections::BTreeMap<&'static str, Shown>,
    /// Since when a change has waited to be saved.
    dirty_since: Option<f64>,
    failing: bool,
}

/// A catalog's widths as `value` holds them, each read on its own; anything but an object holds none.
fn read(value: Option<&Value>) -> Map<String, Value> {
    let Some(Value::Object(map)) = value else { return Map::new() };
    map.iter()
        .map(|(key, v)| {
            if key == ORDER {
                return (key.clone(), read_order(v));
            }
            if key == FOLDS {
                return (key.clone(), read_folds(v));
            }
            if key == SHOWN {
                return (key.clone(), read_shown(v));
            }
            let limits = if key.ends_with(":right") || key == IMPORT_SETTINGS { RIGHT_WIDTH } else { LEFT_WIDTH };
            let known = key.ends_with(":left") || key.ends_with(":right") || key == IMPORT_SOURCES || key == IMPORT_SETTINGS;
            let v = if known { number(limits.clamp(v.as_f64().map_or(f32::NAN, |w| w as f32))) } else { v.clone() };
            (key.clone(), v)
        })
        .collect()
}

/// The modules whose panels are in groups (`crate::module::groups`).
fn ordered_modules() -> Vec<ModuleId> {
    let mut out: Vec<ModuleId> = Vec::new();
    for g in crate::module::groups() {
        if !out.contains(&g.module) {
            out.push(g.module);
        }
    }
    out
}

/// `module`'s flat panel order: the interface's if it is on show, else the one its layout was left with.
fn flat_of(app: &LccApp, module: ModuleId) -> Vec<PanelId> {
    if module == app.ui.module { Some(&app.ui.panel_order) } else { app.ui.layouts.get(&module).map(|l| &l.order) }.cloned().unwrap_or_default()
}

fn orders_of(app: &LccApp) -> std::collections::BTreeMap<ModuleId, Vec<PanelId>> {
    ordered_modules().into_iter().map(|m| (m, flat_of(app, m))).collect()
}

/// The saved orders as `value` holds them: a group that exists, with the panels of it that exist, each once.
fn read_order(value: &Value) -> Value {
    let Value::Object(map) = value else { return Value::Object(Map::new()) };
    let mut out = Map::new();
    for group in crate::module::groups() {
        let Some(Value::Array(list)) = map.get(group.name) else { continue };
        let mut keep: Vec<PanelId> = Vec::new();
        for p in list.iter().filter_map(Value::as_str).filter_map(PanelId::parse) {
            if group.members.contains(&p) && !keep.contains(&p) {
                keep.push(p);
            }
        }
        out.insert(group.name.to_string(), Value::Array(keep.iter().map(|p| Value::String(p.key())).collect()));
    }
    Value::Object(out)
}

/// A column's Solo Mode, which of its panels are open in the order it declares them, and whether its histogram is (if it
/// has one).
type Folds = (bool, Vec<bool>, Option<bool>);

/// Every column's folds, in the order [`columns`] declares them.
fn folds_of(app: &LccApp) -> Vec<Folds> {
    let u = &app.ui;
    columns()
        .map(|c| {
            let open = c.panels.iter().map(|p| u.panel_open(c.module, *p)).collect();
            (u.solo(c.name), open, c.has_histogram().then(|| u.histogram_open(c.module)))
        })
        .collect()
}

/// The saved folds as `value` holds them: a column that exists, with the panels of it that exist.
fn read_folds(value: &Value) -> Value {
    let mut out = Map::new();
    for column in columns() {
        let Some(Value::Object(saved)) = value.get(column.name) else { continue };
        let mut keep = Map::new();
        if let Some(solo @ Value::Bool(_)) = saved.get("solo") {
            keep.insert("solo".into(), solo.clone());
        }
        if let Some(open @ Value::Bool(_)) = saved.get("histogram").filter(|_| column.has_histogram()) {
            keep.insert("histogram".into(), open.clone());
        }
        let open = column.panels.iter().map(|p| p.key());
        let open = open.filter_map(|key| saved.get("open")?.get(&key).filter(|v| v.is_boolean()).map(|v| (key, v.clone())));
        keep.insert("open".into(), Value::Object(open.collect()));
        out.insert(column.name.to_string(), Value::Object(keep));
    }
    Value::Object(out)
}

/// Which side columns show, and the hidden panels of those the module has (the Import tab has none).
type Shown = (bool, bool, Vec<PanelId>);

/// The panels `module` has that can be hidden, each once, in the order its groups declare them.
fn hideable(module: ModuleId) -> Vec<PanelId> {
    let mut out: Vec<PanelId> = Vec::new();
    for p in crate::module::groups().iter().filter(|g| g.module == module).flat_map(|g| g.members) {
        // (Edit is the way back from every tool)
        if *p != PanelId::Edit && !out.contains(p) {
            out.push(*p);
        }
    }
    out
}

/// Develop's right column is off the screen because no panel is open in it (`shell`); entering Develop opens one again.
/// The Modern layout has no column, and none is its usual state.
fn develop_column_closed(u: &crate::UiState) -> bool {
    u.module == ModuleId::Develop && u.right == RightPanel::None && !u.modern.enabled
}

/// What shows in every module visited (one never entered has no state yet) and in the Import tab.
fn shown_of(app: &LccApp) -> std::collections::BTreeMap<&'static str, Shown> {
    let u = &app.ui;
    let of = |m: ModuleId, left: bool, right: bool, hidden: &[PanelId]| {
        (m.key(), (left, right, hideable(m).into_iter().filter(|p| hidden.contains(p)).collect()))
    };
    let mut out: std::collections::BTreeMap<&'static str, Shown> =
        u.layouts.iter().map(|(m, l)| of(*m, l.shown.left, l.shown.right && !l.collapsed, &l.hidden)).collect();
    out.extend([of(u.module, u.left_panel, u.right_edge && !u.right_collapsed && !develop_column_closed(u), &u.hidden_panels)]);
    out.insert(IMPORT, (u.import_sources_shown, u.import_settings_shown, Vec::new()));
    out
}

/// What the catalog says shows, as `value` holds it: a module that exists, with the panels of it that exist.
fn read_shown(value: &Value) -> Value {
    let mut out = Map::new();
    for (key, module) in ModuleId::ALL.iter().map(|m| (m.key(), Some(*m))).chain([(IMPORT, None)]) {
        let Some(Value::Object(saved)) = value.get(key) else { continue };
        let mut keep: Map<String, Value> =
            ["left", "right"].iter().filter_map(|side| Some((side.to_string(), saved.get(*side).filter(|v| v.is_boolean())?.clone()))).collect();
        if let (Some(m), Some(Value::Array(list))) = (module, saved.get("hidden")) {
            let named: Vec<PanelId> = list.iter().filter_map(Value::as_str).filter_map(PanelId::parse).collect();
            keep.insert("hidden".into(), hideable(m).iter().filter(|p| named.contains(p)).map(|p| Value::String(p.key())).collect());
        }
        out.insert(key.to_string(), Value::Object(keep));
    }
    Value::Object(out)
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

    /// The panel order the catalog holds for `module`'s groups is the interface's now (the module on show's).
    fn apply_order(&self, app: &mut LccApp, module: ModuleId) {
        let Some(Value::Object(saved)) = self.entries.get(ORDER) else { return };
        for group in crate::module::groups().into_iter().filter(|g| g.module == module) {
            let Some(Value::Array(list)) = saved.get(group.name) else { continue };
            let wanted: Vec<PanelId> = list.iter().filter_map(Value::as_str).filter_map(PanelId::parse).collect();
            app.ui.panel_order = crate::module::place_group(&app.ui.panel_order, group.members, &wanted);
        }
    }

    /// The folds and Solo Mode the catalog holds are the interface's now, for every module (each column has its own).
    fn apply_folds(&self, app: &mut LccApp) {
        let Some(saved) = self.entries.get(FOLDS) else { return };
        for column in columns() {
            let Some(saved) = saved.get(column.name) else { continue };
            for p in column.panels {
                if let Some(open) = saved.get("open").and_then(|o| o.get(p.key())).and_then(Value::as_bool) {
                    app.ui.fold_panel(&column, *p, open);
                }
            }
            // (set as it is: turning it on would fold what Expand All left open)
            if let Some(solo) = saved.get("solo").and_then(Value::as_bool) {
                app.ui.columns.entry(column.name.to_string()).or_default().solo = solo;
            }
            if let Some(open) = saved.get("histogram").and_then(Value::as_bool) {
                app.ui.set_histogram_open(column.module, open);
            }
        }
    }

    /// Folds or a Solo Mode that changed since they were last looked at: every column is what the catalog holds now.
    fn sync_folds(&mut self, app: &LccApp) {
        let now = folds_of(app);
        if now == self.seen_folds {
            return;
        }
        let saved = columns().zip(&now).map(|(column, (solo, open, histogram))| {
            let open: Map<String, Value> = column.panels.iter().zip(open).map(|(p, open)| (p.key(), Value::Bool(*open))).collect();
            let mut saved = Map::from_iter([("solo".to_string(), Value::Bool(*solo)), ("open".to_string(), Value::Object(open))]);
            if let Some(open) = histogram {
                saved.insert("histogram".into(), Value::Bool(*open));
            }
            (column.name.to_string(), Value::Object(saved))
        });
        self.entries.insert(FOLDS.to_string(), Value::Object(saved.collect()));
        self.seen_folds = now;
    }

    /// The columns and panels the catalog says `module` shows are what it shows now: the module on show's state, or the
    /// one its layout holds.
    fn apply_shown(&self, app: &mut LccApp, module: ModuleId) {
        let Some(saved) = self.entries.get(SHOWN).and_then(|s| s.get(module.key())) else { return };
        let u = &mut app.ui;
        let (left, right_edge, collapsed, hidden) = if module == u.module {
            (&mut u.left_panel, &mut u.right_edge, &mut u.right_collapsed, &mut u.hidden_panels)
        } else if let Some(l) = u.layouts.get_mut(&module) {
            (&mut l.shown.left, &mut l.shown.right, &mut l.collapsed, &mut l.hidden)
        } else {
            return;
        };
        let flag = |side: &str| saved.get(side).and_then(Value::as_bool);
        if let Some(on) = flag("left") {
            *left = on;
        }
        if let Some(on) = flag("right") {
            (*right_edge, *collapsed) = (on, false);
        }
        if let Some(list) = saved.get("hidden").and_then(Value::as_array) {
            let own = hideable(module);
            hidden.retain(|p| !own.contains(p));
            hidden.extend(list.iter().filter_map(Value::as_str).filter_map(PanelId::parse));
        }
    }

    /// The panel left open in `module`'s right column is one the catalog just opened shows: a tool it hides goes back to
    /// the Edit panels, another panel it hides closes, and Develop's column, if it shows, has its Edit panels in it.
    fn fit_open_panel(&self, app: &mut LccApp, module: ModuleId) {
        let Some(saved) = self.entries.get(SHOWN).and_then(|s| s.get(module.key())) else { return };
        let u = &mut app.ui;
        let closed = module == u.module && develop_column_closed(u) && saved.get("right").and_then(Value::as_bool) == Some(true);
        let (hidden, right) = if module == u.module {
            (&u.hidden_panels, &mut u.right)
        } else if let Some(l) = u.layouts.get_mut(&module) {
            (&l.hidden, &mut l.right)
        } else {
            return;
        };
        if closed {
            *right = RightPanel::Edit;
        }
        if hidden.iter().any(|p| p.right_panel() == Some(*right) || (*p == PanelId::Profiles && *right == RightPanel::Profiles)) {
            *right = if right.is_edit_tool() { RightPanel::Edit } else { RightPanel::None };
        }
    }

    /// Everything the catalog says shows is what shows now, in the modules visited and the Import tab.
    fn apply_all_shown(&self, app: &mut LccApp) {
        for module in ModuleId::ALL {
            self.apply_shown(app, module);
            self.fit_open_panel(app, module);
        }
        let import = |side: &str| self.entries.get(SHOWN)?.get(IMPORT)?.get(side)?.as_bool();
        if let Some(on) = import("left") {
            app.ui.import_sources_shown = on;
        }
        if let Some(on) = import("right") {
            app.ui.import_settings_shown = on;
        }
    }

    /// A column or panel shown or hidden since this was last looked at: every module visited is what the catalog holds
    /// now. A module entered for the first time is no change of its own.
    fn sync_shown(&mut self, app: &LccApp) {
        let now = shown_of(app);
        if now == self.seen_shown {
            return;
        }
        let changed = now.iter().any(|(key, state)| self.seen_shown.get(key).is_some_and(|was| was != state));
        if changed || self.entries.contains_key(SHOWN) {
            let mut saved = match self.entries.remove(SHOWN) {
                // (a module not visited yet keeps what the catalog holds for it)
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            for (key, (left, right, hidden)) in &now {
                let mut state = Map::from_iter([("left".to_string(), Value::Bool(*left)), ("right".to_string(), Value::Bool(*right))]);
                if *key != IMPORT {
                    state.insert("hidden".into(), hidden.iter().map(|p| Value::String(p.key())).collect());
                }
                saved.insert(key.to_string(), Value::Object(state));
            }
            self.entries.insert(SHOWN.to_string(), Value::Object(saved));
        }
        self.seen_shown = now;
    }

    /// `module`'s groups, as the interface holds them, are what the catalog holds. `flat` is the module's flat order
    /// (the module on show's, or the one its layout was left with).
    fn take_order(&mut self, flat: &[PanelId], before: &[PanelId], module: ModuleId) {
        let mut saved = match self.entries.remove(ORDER) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        // the first time a catalog saves an order for a module, every group of it that is not as declared goes in: the
        // arrangement a person had from before (one list for the module) is split by group and kept
        let first = !crate::module::groups().iter().any(|g| g.module == module && saved.contains_key(g.name));
        for group in crate::module::groups().into_iter().filter(|g| g.module == module) {
            let now = crate::module::arrange(flat, group.members);
            // (a group whose order did not change is left as the catalog holds it)
            let changed = now != crate::module::arrange(before, group.members) || (first && now != group.members);
            if !changed {
                continue;
            }
            saved.insert(group.name.to_string(), Value::Array(now.iter().map(|p| Value::String(p.key())).collect()));
        }
        if !saved.is_empty() {
            self.entries.insert(ORDER.to_string(), Value::Object(saved));
        }
    }

    /// A module whose order changed since it was last looked at (a drag, `panel.order`, a layout left behind) is what
    /// the catalog holds now; `except` is the module just entered, whose order is what it was given.
    fn sync_order(&mut self, app: &LccApp, except: Option<ModuleId>) {
        for module in ordered_modules().into_iter().filter(|m| Some(*m) != except) {
            let flat = flat_of(app, module);
            if self.seen_order.get(&module) != Some(&flat) {
                let before = self.seen_order.get(&module).cloned().unwrap_or_default();
                self.take_order(&flat, &before, module);
            }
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

/// `module` has just got its first state (entered, or its order set from elsewhere): it shows what the open catalog
/// holds for it.
pub(crate) fn first_visit(app: &mut LccApp, module: ModuleId) {
    let pw = std::mem::take(&mut app.panel_widths);
    pw.apply_shown(app, module);
    app.panel_widths = pw;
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
        // (the order the module left was kept with its layout when it was left)
        // (an order changed since the module was left is the catalog's before the saved one is laid over it; one
        // never visited has no layout yet, and the order it shows is the module left's)
        let entered = if app.ui.layouts.contains_key(&module) { None } else { Some(module) };
        pw.sync_order(app, entered);
        pw.module = Some(module);
        pw.apply(app);
        pw.apply_order(app, module);
        pw.take(app, module);
    } else {
        if pw.seen != widths {
            pw.take(app, module);
        }
        pw.sync_order(app, None);
    }
    pw.sync_folds(app);
    pw.sync_shown(app);
    pw.seen = widths_of(app);
    pw.seen_order = orders_of(app);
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
    pw.apply_order(app, app.ui.module);
    pw.apply_folds(app);
    pw.seen_folds = folds_of(app);
    pw.apply_all_shown(app);
    pw.seen_shown = shown_of(app);
    pw.seen = widths_of(app);
    pw.seen_order = orders_of(app);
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
    pw.sync_folds(app);
    pw.sync_shown(app);
    if pw.module == Some(module) {
        pw.sync_order(app, None);
        pw.seen_order = orders_of(app);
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
