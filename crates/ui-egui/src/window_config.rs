//! Each catalog's window configuration: how its windows were left (Primary's size, place, screen mode; the
//! Secondary Display's too, plus whether it was open and what it showed), saved with the catalog and restored on open.
//! Kept in the catalog's own settings (`catalog-settings.json`, [`lcc_catalog::library::CatalogSettings::windows`]), not
//! `prefs.json`: that file counts in the catalog's backup mark, and a window moved is not a change to back up.
//!
//! The settings hold one such configuration per set of displays the catalog has been used with: a list, most recently
//! used first and at most [`crate::display_set::MAX_RECORDS`] long, of `{"displays": key, "primary": record,
//! "secondary": record}` ([`crate::display_set`]). A host that cannot list its displays keeps the older shape, one
//! `{"primary": record, "secondary": record}` (read as the configuration of whatever set it first meets).
//!
//! App settings (`ui.json`) keep the last-used catalog's records as `window` and `secondDisplay`; a catalog without
//! records of its own opens with them (a new catalog starts as the last one used was). [`ui_json_to_file`] and
//! [`ui_json_from_file`] move the screen mode and the Secondary's open / view into those records and back, so
//! [`crate::UiState`] keeps its fields and `ui.set` / `ui.get` are unchanged. The keys the records replace (top-level
//! `screenMode`, `secondWindow`, `secondMode`) are read where a record has no value, no longer written; `fullscreen`
//! (Full Screen Preview) is never written nor read: the app always opens in the screen mode beneath it.
//!
//! Every value is read on its own: an invalid one (another shape, NaN, a size no window has) leaves what the window
//! had, never costing the rest.

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::display_set::{Display, Event, Key, Records, Watch, clamp_place};
use crate::module::{ScreenMode, SecondMode};
use crate::window_place::{MIN_SIZE, SECOND_MIN_SIZE, WindowPlace};
use crate::{LccApp, UiState};

/// Seconds between comparisons of the records with what the catalog holds. A window's frame only changes once it has
/// rested (`window_place`), so this only spaces the writes out.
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

    /// The record as a file holds it (frame fields beside the others, as `ui.json`'s `window` always had them).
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

    /// The Primary's record in `ui` (always open: no `open`, no `view`: what it shows is the module's).
    pub fn primary(ui: &UiState) -> Record {
        Record { place: ui.window, open: None, screen_mode: Some(ui.screen_mode), view: None }
    }

    /// The Secondary Display's record in `ui`: its screen mode is Normal or Full Screen.
    pub fn secondary(ui: &UiState) -> Record {
        Record {
            place: ui.second_display,
            open: Some(ui.second_window),
            screen_mode: Some(second_mode_of(ui.second_full_screen)),
            view: Some(ui.second_mode),
        }
    }
}

/// The Secondary Display's full screen as its record holds it.
fn second_mode_of(full: bool) -> ScreenMode {
    if full { ScreenMode::FullScreen } else { ScreenMode::Normal }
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

/// Applies a catalog's records (`windows`, as its settings hold them) to `ui`: each value that reads, and only those
/// (anything else stays: the last good value). A screen mode that takes the window in or out of full screen asks for
/// it (`window_fullscreen`).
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
        if let Some(mode) = secondary.screen_mode {
            ui.second_full_screen = mode != ScreenMode::Normal;
        }
        if let Some(view) = secondary.view {
            ui.second_mode = view;
        }
        // Grid is in one place (`second_swap`): a record holding it for the Secondary while the main window shows it
        // doesn't take it from there
        if ui.second_window && ui.second_mode == crate::module::SecondMode::Grid && ui.module == crate::module::ModuleId::Library && ui.view.is_grid()
        {
            ui.second_mode = crate::module::SecondMode::Loupe;
        }
    }
    if !ui.second_window {
        applied.secondary = None;
    }
    applied
}

/// `ui.json` as the interface's state serializes (`v`), made into the file: screen mode goes into the Primary's
/// record, the Secondary's open and view into its own (`secondDisplay`); Full Screen Preview is left out.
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
    let full = fields.remove("secondFullScreen").and_then(|v| v.as_bool()) == Some(true);
    second.insert("screenMode".into(), json!(second_mode_of(full)));
    if let Some(view) = fields.remove("secondMode") {
        second.insert("view".into(), view);
    }
    fields.insert("secondDisplay".into(), Value::Object(second));
}

/// `ui.json` as read (`fields`), made into what the interface's state reads: a record's screen mode, open and view
/// replace the older top-level keys (which stay where a record has no value that reads); Full Screen Preview dropped.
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
        if let Some(mode) = secondary.screen_mode {
            fields.insert("secondFullScreen".into(), json!(mode != ScreenMode::Normal));
        }
        if let Some(view) = secondary.view {
            fields.insert("secondMode".into(), json!(view));
        }
    }
}

/// Keeps the open catalog's records up to date, and applies a catalog's records on open. Off until the host turns it
/// on ([`CatalogWindows::watch`]): only a desktop app with real windows has anything to save (a headless snapshot run
/// against a library must not write its make-believe window into it).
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
    /// The displays as the host last listed them, and whether it lists any (`None`: it cannot, so the catalog keeps
    /// one configuration for all sets).
    displays: Option<Vec<Display>>,
    /// When the displays have changed and stayed changed.
    sets: Watch,
    /// The catalog's configurations, one per display set (only with a host that lists displays).
    records: Records<Value>,
    /// The windows were moved because their display went (by us, onto another): a set that comes back puts them where
    /// its record has them. Windows nobody displaced stay where the person left them. Holds the most displays any set had
    /// since the windows were last undisturbed: the windows are home again once a set has that many.
    displaced: Option<usize>,
    /// The most displays a settled set had while nothing was displaced.
    peak: usize,
    /// Where the windows were while the displays were settled (the system moves them as a display goes, before the
    /// change settles: this is where they were before).
    places: (Option<WindowPlace>, Option<WindowPlace>),
}

/// The interface state the records are made of, to tell cheaply each frame whether anything to save changed.
type Windows = (Option<WindowPlace>, Option<WindowPlace>, ScreenMode, bool, bool, SecondMode);

fn windows_of(ui: &UiState) -> Windows {
    (ui.window, ui.second_display, ui.screen_mode, ui.second_window, ui.second_full_screen, ui.second_mode)
}

impl CatalogWindows {
    /// The host has windows to save: follow the catalog open in `app` from now on (its records
    /// are taken as applied already: the host opened its windows from them).
    pub fn watch(app: &mut LccApp) {
        let dir = catalog_dir(app);
        let written = dir.as_ref().and_then(|_| stored(app));
        let displays = app.catalog_windows.displays.take();
        let sets = Watch::starting_with(displays.as_deref().and_then(Key::of));
        let records = displays.as_ref().map(|_| records_of(written.as_ref(), sets.settled())).unwrap_or_default();
        app.catalog_windows = CatalogWindows { on: true, dir, written, displays, sets, records, ..CatalogWindows::default() };
        // (a Secondary open at launch was reopened by the app, not the person)
        crate::panels::second::restoring(app);
    }

    /// The displays now, as the host lists them (empty: none, as while they sleep). A host that calls this each frame
    /// gets one configuration per display set; one that never does keeps one for all.
    pub fn set_displays(&mut self, displays: Vec<Display>) {
        self.displays = Some(displays);
    }

    /// The connected displays' frames once they have settled; `None` while they change, sleep, or are not listed.
    pub(crate) fn settled_display_frames(&self) -> Option<Vec<[f64; 4]>> {
        let displays = self.displays.as_ref().filter(|d| !d.is_empty() && !self.sets.unsettled())?;
        Some(displays.iter().map(|d| d.frame).collect())
    }

    /// The machine has just woken from sleep: the system may have moved windows, whatever the display list says.
    pub fn woke(&mut self, now: f64) {
        if self.displays.is_some() {
            log::info!("windows: woke from sleep; saving held until the displays have stayed as they are");
            self.sets.woke(now);
        }
    }

    /// Whether the displays have changed and not yet stayed so: windows may be somewhere the system put them, and
    /// nothing of them is saved.
    pub fn displays_unsettled(&self) -> bool {
        self.displays.is_some() && self.sets.unsettled()
    }

    /// The host has yet to be told of a new place for the main window.
    pub(crate) fn moves_primary(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.primary.is_some())
    }

    /// What the host must tell its windows since it last asked: a catalog opened with records of
    /// its own.
    pub fn take_pending(&mut self) -> Option<Applied> {
        self.pending.take()
    }
}

/// If the catalog `dir` names is open and has records: what `ui` should open its windows with before they are built
/// (launch): those of the display set `displays` makes, else the most recently used. Nothing changes when it has none.
/// (Native only: the web build opens no catalog folder.)
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_at_launch(ui: &mut UiState, dir: &std::path::Path, displays: Option<&[Display]>) {
    if let Some(windows) = lcc_catalog::library::CatalogSettings::load(dir).windows {
        let key = displays.and_then(Key::of);
        let records = records_of(Some(&windows), key.as_ref());
        let record = key.as_ref().and_then(|k| records.get(k)).or_else(|| records.latest()).cloned();
        if let Some(record) = record {
            apply_catalog_record(ui, &record);
            // (the window is built from these: nothing to ask of it)
            ui.window_fullscreen = None;
        }
        // a set with no record of its own opens with another's frames: brought onto a display that is there
        if let Some(displays) = displays {
            for place in [&mut ui.window, &mut ui.second_display] {
                if let Some(moved) = place.and_then(|p| clamped(p, displays)) {
                    *place = Some(moved);
                }
            }
        }
    }
}

/// One configuration as a record holds it: only `primary` and `secondary` (the record's key is not part of it).
fn configuration(value: &Value) -> Option<Value> {
    let mut out = Map::new();
    for key in ["primary", "secondary"] {
        if let Some(v) = value.get(key).filter(|v| v.is_object()) {
            out.insert(key.into(), v.clone());
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// The configurations `windows` (what a catalog's settings hold) has, by display set. The older shape, one
/// configuration for all, is the configuration of `key`'s set (none without one); a record that does not read is
/// skipped and the others load.
fn records_of(windows: Option<&Value>, key: Option<&Key>) -> Records<Value> {
    match windows {
        Some(v) if v.is_array() => Records::lenient(v, configuration),
        Some(v) => {
            let mut records = Records::default();
            if let (Some(key), Some(config)) = (key, configuration(v)) {
                records.put(key, config);
            }
            records
        }
        None => Records::default(),
    }
}

/// Each frame: a catalog that has just opened gets its records applied (nothing of the previous one is written into
/// it); otherwise changed records are saved, at most about once a second (a frame is asked for then: an idle app draws
/// none by itself).
pub fn tick(app: &mut LccApp, ctx: &egui::Context, now: f64) {
    if !app.catalog_windows.on {
        return;
    }
    let dir = catalog_dir(app);
    if dir != app.catalog_windows.dir {
        opened(app, dir);
        return;
    }
    if let Some(displays) = &app.catalog_windows.displays {
        match app.catalog_windows.sets.observe(now, Key::of(displays)) {
            Event::Changing => {
                log::trace!("windows: displays changing");
                // (the system sends several notifications while a display wakes: nothing is saved, nothing acted on)
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
                return;
            }
            Event::Returned if ctx.input(|i| i.pointer.any_down()) => {
                // (a person is dragging or resizing: not now; once they let go)
                app.catalog_windows.sets.woke(now);
                return;
            }
            Event::Returned => {
                log::info!("windows: displays back to the settled set: applying its record");
                restore_set(app);
            }
            Event::Settled { from, to } => {
                log::info!("windows: displays settled: {} display(s)", to.displays());
                let removed = from.as_ref().is_some_and(|from| to.displays() < from.displays());
                display_set_changed(app, from.as_ref(), &to, removed);
            }
            Event::Nothing => {}
        }
    }
    if app.catalog_windows.displays.is_some() && !app.catalog_windows.sets.unsettled() {
        app.catalog_windows.places = (app.ui.window, app.ui.second_display.filter(|_| app.ui.second_window));
        if app.catalog_windows.displaced.is_none() {
            let count = app.catalog_windows.sets.settled().map_or(0, Key::displays);
            app.catalog_windows.peak = app.catalog_windows.peak.max(count);
        }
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

/// What the catalog's windows are applied from for the display set now: its own record for the set, else (a host that
/// lists no displays) the most recently used.
fn applicable(app: &LccApp) -> Option<Value> {
    let cw = &app.catalog_windows;
    match (&cw.displays, cw.sets.settled()) {
        (Some(_), Some(key)) => cw.records.get(key).cloned(),
        (Some(_), None) => None,
        (None, _) => cw.records.latest().cloned().or_else(|| stored(app)),
    }
}

/// Applies a configuration the host must now tell its windows about.
fn apply_to_windows(app: &mut LccApp, windows: &Value) {
    let mut applied = apply_catalog_record(&mut app.ui, windows);
    // (the windows are told to go to the record's place even when the interface already holds it: the system may have
    // moved them since, which the interface has not caught up with)
    applied.primary = app.ui.window;
    applied.secondary = app.ui.second_display.filter(|_| app.ui.second_window);
    // (an open Secondary is moved by its own window's code; a closed one opens there)
    app.second_host.move_to = applied.secondary;
    crate::panels::second::restoring(app);
    app.catalog_windows.pending = Some(applied);
    app.catalog_windows.checked = None;
    app.catalog_windows.seen = None;
}

/// The displays went back to the set they were before a change that did not settle: the system may have moved the
/// windows on the way (a display waking), so the set's configuration is applied again.
fn restore_set(app: &mut LccApp) {
    if let Some(windows) = applicable(app) {
        apply_to_windows(app, &windows);
    }
}

/// The displays changed to `to` and stayed so. A set the catalog has a configuration for gets it (and it becomes the
/// most recently used). A set with none keeps the windows where they are, brought onto a display where the system left
/// them out of reach, and a full screen on a display that is gone drops to Normal; the configuration of the set before
/// is left as it was, and one is started for this set when the windows are next saved.
fn display_set_changed(app: &mut LccApp, from: Option<&Key>, to: &Key, removed: bool) {
    app.catalog_windows.records.touch(to);
    let displays = app.catalog_windows.displays.clone().unwrap_or_default();
    let count = to.displays();
    let out_of_reach = |place: Option<WindowPlace>| place.and_then(|p| clamped(p, &displays)).is_some();
    let reachable = !out_of_reach(app.ui.window) && !(app.ui.second_window && out_of_reach(app.ui.second_display));
    let (was_primary, was_secondary) = app.catalog_windows.places;
    // (the system has already moved a window whose display went: where it was before says whether it was moved)
    // (the system re-arranges the displays that stay, so a window's old place may still overlap one of them: it was
    // on a display that went when no display of the set it was on is left the same)
    let on_a_gone_display =
        |place: Option<WindowPlace>| place.and_then(|p| from?.display_under(p.position?, p.size)).is_some_and(|display| !to.has(&display));
    let lost =
        removed && (out_of_reach(was_primary) || out_of_reach(was_secondary) || on_a_gone_display(was_primary) || on_a_gone_display(was_secondary));
    if app.catalog_windows.displaced.is_none() {
        app.catalog_windows.peak = app.catalog_windows.peak.max(count);
    }
    if lost || !reachable {
        app.catalog_windows.displaced = Some(app.catalog_windows.displaced.unwrap_or(app.catalog_windows.peak));
    }
    let displaced = app.catalog_windows.displaced.is_some();
    if reachable && !lost && (removed || !displaced) {
        // every window is on a display that is there, and none was moved because its display went (or a display went
        // and these stayed): they stay as they are, not sent to an older frame of this set and back, and the set's
        // record follows them from here
        log::info!("windows: the displays changed and the windows are on ones that stayed: left where they are");
        app.catalog_windows.pending = Some(Applied::default());
        app.catalog_windows.checked = None;
        app.catalog_windows.seen = None;
        return;
    }
    if lost && reachable {
        log::info!("windows: the displays changed and the system moved the windows off a display that went");
    }
    // the windows are home again once the set has as many displays as when they were last undisturbed
    if app.catalog_windows.displaced.is_some_and(|peak| count >= peak && !removed) {
        app.catalog_windows.displaced = None;
        app.catalog_windows.peak = count;
    }
    if let Some(windows) = app.catalog_windows.records.get(to).cloned() {
        apply_to_windows(app, &windows);
        return;
    }
    let mut applied = Applied::default();
    if let Some(place) = app.ui.window.and_then(|p| clamped(p, &displays)) {
        if app.ui.screen_mode.window_fullscreen() {
            // its display is gone: the window is a plain one on a display that is there
            app.ui.screen_mode = ScreenMode::Normal;
            app.ui.window_fullscreen = Some(false);
        }
        app.ui.window = Some(place);
        applied.primary = Some(place);
    }
    if let Some(place) = app.ui.second_display.and_then(|p| clamped(p, &displays)) {
        // (its display is gone, as for the main window)
        app.ui.second_full_screen = false;
        app.ui.second_display = Some(place);
        applied.secondary = app.ui.second_window.then_some(place);
        app.second_host.move_to = applied.secondary;
    }
    app.catalog_windows.pending = Some(applied);
    app.catalog_windows.checked = None;
    app.catalog_windows.seen = None;
}

/// `place` moved onto a display of `displays` when it is out of reach of all of them.
fn clamped(place: WindowPlace, displays: &[Display]) -> Option<WindowPlace> {
    let (position, size) = clamp_place(place.position?, place.size, displays)?;
    Some(WindowPlace { size, position: Some(position) })
}

/// A catalog opened (or none is now): its configuration for the display set now, where it has one, becomes the
/// windows'.
fn opened(app: &mut LccApp, dir: Option<PathBuf>) {
    let windows = dir.as_ref().and_then(|_| stored(app));
    app.catalog_windows.dir = dir;
    app.catalog_windows.failing = false;
    // (what was learned of the windows' displacement belongs to the catalog before)
    app.catalog_windows.displaced = None;
    app.catalog_windows.peak = 0;
    app.catalog_windows.places = (None, None);
    app.catalog_windows.checked = None;
    app.catalog_windows.seen = None;
    if app.catalog_windows.displays.is_some() {
        app.catalog_windows.records = records_of(windows.as_ref(), app.catalog_windows.sets.settled());
    }
    app.catalog_windows.written = windows;
    if let Some(windows) = applicable(app) {
        apply_to_windows(app, &windows);
    }
}

/// Saves the records with the open catalog if they changed. Nothing is written while the session promises to save
/// nothing (library couldn't be opened), with no catalog on disk, or before the host turns this on; an unreadable
/// catalog settings file is never written over (`CatalogSettings::save` refuses; said once).
pub fn flush(app: &mut LccApp) {
    let cw = &app.catalog_windows;
    if !cw.on || cw.dir.is_none() || app.library_problem.as_ref().is_some_and(crate::panels::library_problem::LibraryProblem::saves_nothing) {
        return;
    }
    if catalog_dir(app) != cw.dir || cw.displays_unsettled() {
        return;
    }
    let configuration = catalog_record(&app.ui);
    let record = match (&cw.displays, cw.sets.settled().cloned()) {
        (Some(_), Some(key)) => {
            let mut records = cw.records.clone();
            records.put(&key, configuration);
            serde_json::to_value(&records).unwrap_or(Value::Null)
        }
        // (no display set to file it under: nothing is saved, the records stay as they are)
        (Some(_), None) => return,
        (None, _) => configuration,
    };
    if record.is_null() || cw.written.as_ref() == Some(&record) {
        return;
    }
    match store(app, record.clone()) {
        Ok(()) => {
            if let (Some(_), Some(key)) = (&app.catalog_windows.displays, app.catalog_windows.sets.settled().cloned()) {
                app.catalog_windows.records = records_of(Some(&record), Some(&key));
            }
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
pub(crate) fn catalog_dir(app: &LccApp) -> Option<PathBuf> {
    app.session.catalog_dir().map(std::path::Path::to_path_buf)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn catalog_dir(_: &LccApp) -> Option<PathBuf> {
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
