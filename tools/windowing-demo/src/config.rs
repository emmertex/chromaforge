//! Window configuration per catalog, as plain data: no egui, no windows. One JSON file in the shape of
//! `ui.json` (camelCase, tolerant reading) holds each catalog's configuration under its name:
//!
//! ```json
//! { "lastCatalog": "wedding", "catalogs": { "wedding": { "primary": {…}, "secondary": {…} } } }
//! ```
//!
//! What it promises (the ticket's ACs): a hostile or missing value reads as the default and never costs the
//! rest; a file that could not be read is never written over; Full Screen Preview and a minimized or hidden window
//! are never saved; a new catalog starts as a copy of the last-used one; writes are debounced.

use crate::display_set::{Key, Records};
use crate::modes::ScreenMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// No window is wider or taller, or further from the origin, than this: a larger number is not a size or a place.
const MAX_SIDE: f32 = 16_384.0;
/// The smallest the Primary gets.
pub const MIN_SIZE: [f32; 2] = [320.0, 200.0];
/// A frame must stay this long as it is before it is written (the existing settle rule of `window_place`).
pub const SETTLED_SECONDS: f64 = 0.5;

fn size_is_one(s: [f32; 2]) -> bool {
    s.iter().all(|v| v.is_finite() && (1.0..=MAX_SIDE).contains(v))
}

fn place_is_one(p: [f32; 2]) -> bool {
    p.iter().all(|v| v.is_finite() && (-MAX_SIDE..=MAX_SIDE).contains(v))
}

/// A window's place and size, in the system's points: its outer top-left and its inner size.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub size: [f32; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f32; 2]>,
}

impl Frame {
    /// The `size` and `position` in `v`, if they make a frame.
    fn read(v: &Value) -> Option<Frame> {
        serde_json::from_value::<Frame>(v.clone()).ok().and_then(Frame::checked)
    }

    /// Something a window can be, or nothing: a size within bounds (raised to the minimum), a place that is a place.
    pub fn checked(self) -> Option<Frame> {
        size_is_one(self.size).then(|| Frame {
            size: [self.size[0].max(MIN_SIZE[0]), self.size[1].max(MIN_SIZE[1])],
            position: self.position.filter(|p| place_is_one(*p)),
        })
    }
}

/// Reads a field without letting a bad one cost the others: anything that is not what this version writes reads
/// as the field's default.
fn lenient<T: for<'de> Deserialize<'de> + Default>(v: &Value, key: &str) -> T {
    v.get(key).and_then(|f| serde_json::from_value(f.clone()).ok()).unwrap_or_default()
}

/// Grid or Loupe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum View {
    #[default]
    Grid,
    Loupe,
}

/// One window's configuration: the same for the Primary and the Secondary, except that `open` is always true for the
/// Primary, and that the Secondary has only Normal and Full (it never takes the menu bar's side).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowConfig {
    pub open: bool,
    /// Where the window is in Normal, and kept while a full mode is on, to go back to. Written flat
    /// (`size`, `position`), as `ui.json`'s `window` is today. A zoomed window is saved as the frame it has.
    #[serde(flatten)]
    pub frame: Option<Frame>,
    #[serde(serialize_with = "mode_id")]
    pub screen_mode: ScreenMode,
    pub view: View,
}

fn mode_id<S: serde::Serializer>(m: &ScreenMode, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(m.id())
}

impl WindowConfig {
    pub fn primary() -> Self {
        Self { open: true, frame: None, screen_mode: ScreenMode::Normal, view: View::Grid }
    }

    pub fn secondary() -> Self {
        Self { open: false, ..Self::primary() }
    }

    /// `v` as this version writes it, a field at a time (a bad one is the default's); `default` says which window.
    fn read(v: &Value, default: Self) -> Self {
        let mut screen_mode = v.get("screenMode").and_then(Value::as_str).and_then(ScreenMode::from_id).unwrap_or_default();
        if !default.open && screen_mode == ScreenMode::FullWithMenubar {
            screen_mode = ScreenMode::Normal;
        }
        Self {
            // the Primary is always open
            open: default.open || lenient(v, "open"),
            frame: Frame::read(v),
            screen_mode,
            view: lenient(v, "view"),
        }
    }
}

/// One catalog's windows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogWindows {
    pub primary: WindowConfig,
    pub secondary: WindowConfig,
}

impl Default for CatalogWindows {
    fn default() -> Self {
        Self { primary: WindowConfig::primary(), secondary: WindowConfig::secondary() }
    }
}

impl CatalogWindows {
    fn read(v: &Value) -> Self {
        Self {
            primary: v.get("primary").map(|p| WindowConfig::read(p, WindowConfig::primary())).unwrap_or(WindowConfig::primary()),
            secondary: v.get("secondary").map(|p| WindowConfig::read(p, WindowConfig::secondary())).unwrap_or(WindowConfig::secondary()),
        }
    }
}

impl CatalogWindows {
    fn to_value(self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// One settings file (`ui.json`, a catalog's `prefs.json`): its whole document is kept, so a key this module does
/// not know is written back as it was, and a file that exists but could not be read is never written.
struct JsonFile {
    path: PathBuf,
    doc: serde_json::Map<String, Value>,
    writable: bool,
    warning: Option<String>,
}

impl JsonFile {
    fn load(path: PathBuf) -> JsonFile {
        let (doc, writable, warning) = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(m)) => (m, true, None),
                Ok(_) => (Default::default(), false, Some(format!("{}: not a JSON object; not overwritten", path.display()))),
                Err(e) => (Default::default(), false, Some(format!("{}: {e}; not overwritten", path.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Default::default(), true, None),
            Err(e) => (Default::default(), false, Some(format!("{}: {e}; not overwritten", path.display()))),
        };
        JsonFile { path, doc, writable, warning }
    }

    fn set(&mut self, key: &str, v: Value) -> Result<(), String> {
        if !self.writable {
            return Err(format!("{} could not be read, so it is left alone", self.path.display()));
        }
        self.doc.insert(key.to_string(), v);
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(&self.doc).map_err(|e| e.to_string())?;
        // write beside, then rename: a crash mid-write never leaves half a file
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

/// The two files. `<root>/ui.json` is the app's (the demo's stand-in for the settings folder): `window` as today and
/// the new `secondWindow`, always the last-used catalog's, so they are what a catalog with none of its own, and
/// a new catalog, start from. `<root>/<catalog>/prefs.json` is the catalog's: `windows`, a list of records, one per set of displays:
/// `{displays: [[x, y, w, h, menuBar]…], primary, secondary}`, most recently used first, at most 16. `ui.json` does not know the catalogs.
pub struct Store {
    root: PathBuf,
    catalog: String,
    ui: JsonFile,
    prefs: JsonFile,
    /// The catalog's `windows`: one record per set of displays it has been used with, most recent first.
    records: Records<CatalogWindows>,
}

impl Store {
    pub fn open(root: &Path, catalog: &str) -> Result<Store, String> {
        let (ui, prefs) = Self::files(root, catalog)?;
        let records = Self::records_of(&prefs);
        Ok(Store { root: root.to_path_buf(), catalog: catalog.to_string(), ui, prefs, records })
    }

    fn files(root: &Path, catalog: &str) -> Result<(JsonFile, JsonFile), String> {
        let bad = catalog.is_empty() || catalog.starts_with('.') || catalog.contains(['/', '\\', '\0']);
        if bad {
            return Err(format!("{catalog:?} is not a catalog name (no slashes, not empty, no leading dot)"));
        }
        Ok((JsonFile::load(root.join("ui.json")), JsonFile::load(root.join(catalog).join("prefs.json"))))
    }

    fn records_of(prefs: &JsonFile) -> Records<CatalogWindows> {
        prefs.doc.get("windows").map(|w| Records::lenient(w, |r| Some(CatalogWindows::read(r)))).unwrap_or_default()
    }

    pub fn warnings(&self) -> Option<String> {
        let w: Vec<_> = [&self.ui, &self.prefs].iter().filter_map(|f| f.warning.clone()).collect();
        (!w.is_empty()).then(|| w.join("; "))
    }

    pub fn catalog_path(&self) -> &Path {
        &self.prefs.path
    }

    /// Whether the catalog has a configuration of its own (else it opens with the app-wide one).
    pub fn has_own(&self) -> bool {
        !self.records.is_empty()
    }

    /// How many display sets the catalog has a record for.
    pub fn record_count(&self) -> usize {
        self.records.len()
    }

    /// The record for exactly this set of displays.
    pub fn record(&self, key: &Key) -> Option<CatalogWindows> {
        self.records.get(key).copied()
    }

    /// What the open catalog's windows start as: its own, else the app-wide `window` and `secondWindow` (which a
    /// catalog new to the file takes: they are the last used), else today's defaults.
    pub fn windows(&self, key: Option<&Key>) -> CatalogWindows {
        if let Some(r) = key.and_then(|k| self.records.get(k)).or_else(|| self.records.latest()) {
            return *r;
        }
        CatalogWindows {
            primary: self.ui.doc.get("window").map(|v| WindowConfig::read(v, WindowConfig::primary())).unwrap_or(WindowConfig::primary()),
            secondary: self.ui.doc.get("secondWindow").map(|v| WindowConfig::read(v, WindowConfig::secondary())).unwrap_or(WindowConfig::secondary()),
        }
    }

    /// Opens `catalog`; ui.json is read again too, as the old catalog's save has just changed it. What the new
    /// catalog starts as is [`windows`](Self::windows); nothing is written until [`save`](Self::save).
    pub fn switch(&mut self, catalog: &str) -> Result<(), String> {
        let (ui, prefs) = Self::files(&self.root, catalog)?;
        self.catalog = catalog.to_string();
        self.ui = ui;
        self.records = Self::records_of(&prefs);
        self.prefs = prefs;
        Ok(())
    }

    /// Writes `windows` as the open catalog's and as the app-wide last used. A file that could not be read is
    /// skipped (and named in the error); the other is still written.
    pub fn save(&mut self, key: Option<&Key>, windows: CatalogWindows) -> Result<(), String> {
        let v = windows.to_value();
        // with no display set there is no record to keep it under
        let own = match key {
            Some(k) => {
                self.records.put(k, windows);
                self.prefs.set("windows", serde_json::to_value(&self.records).unwrap_or_default())
            }
            None => Ok(()),
        };
        let app = self.ui.set("window", v["primary"].clone()).and_then(|()| self.ui.set("secondWindow", v["secondary"].clone()));
        own.and(app)
    }
}

/// What the windows report in one frame, in the system's points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Observed {
    pub primary: Option<Frame>,
    /// The Primary is minimized, hidden or not on any display: nothing it says is kept.
    pub primary_unseen: bool,
    pub secondary: Option<Frame>,
}

/// The configuration that follows from `prev` and what is seen now. Frames are taken only when the window is in
/// Normal and seen (a full mode's frame is the display's; a minimized one's is nothing); Preview is not a field.
pub fn snapshot(prev: &CatalogWindows, state: &crate::commands::State, seen: &Observed) -> CatalogWindows {
    use crate::modes::{Plan, SecondaryView};
    let view = |loupe: bool| if loupe { View::Loupe } else { View::Grid };
    // a window's frame is kept only while it is plain: in Normal (the caller says), and seen
    let take = |w: &mut WindowConfig, normal: bool, frame: Option<Frame>| {
        if normal && let Some(f) = frame.and_then(Frame::checked) {
            w.frame = Some(f);
        }
    };
    let mut out = *prev;
    out.primary.screen_mode = state.screen.saved();
    out.primary.view = view(state.primary_loupe);
    take(&mut out.primary, state.screen.plan() == Plan::Normal && !seen.primary_unseen, seen.primary);
    out.secondary.open = state.secondary_open;
    out.secondary.view = view(state.secondary_view == SecondaryView::Loupe);
    out.secondary.screen_mode = if state.secondary_fullscreen { ScreenMode::Full } else { ScreenMode::Normal };
    take(&mut out.secondary, state.secondary_open && !state.secondary_fullscreen && !seen.primary_unseen, seen.secondary);
    out
}

/// The debounce: a configuration is written once it has stayed as it is for [`SETTLED_SECONDS`], and on exit.
#[derive(Default)]
pub struct Saver {
    saved: CatalogWindows,
    candidate: Option<(CatalogWindows, f64)>,
}

impl Saver {
    /// Forgets a pending change without saving it: while the displays are changing nothing is written.
    pub fn hold(&mut self) {
        self.candidate = None;
    }

    /// Starts from `windows` as what the file holds, forgetting anything pending (a catalog switch).
    pub fn reset(&mut self, windows: CatalogWindows) {
        self.saved = windows;
        self.candidate = None;
    }

    /// Feed each frame's configuration with the time in seconds; `Some` is what to write now.
    pub fn observe(&mut self, now: f64, cfg: CatalogWindows) -> Option<CatalogWindows> {
        if cfg == self.saved {
            self.candidate = None;
            return None;
        }
        match self.candidate {
            Some((c, since)) if c == cfg => {
                if now - since >= SETTLED_SECONDS {
                    self.saved = cfg;
                    self.candidate = None;
                    return Some(cfg);
                }
            }
            _ => self.candidate = Some((cfg, now)),
        }
        None
    }

    /// On exit: whatever is seen now, if it differs from the file.
    pub fn flush(&mut self, cfg: CatalogWindows) -> Option<CatalogWindows> {
        (cfg != self.saved).then(|| {
            self.saved = cfg;
            self.candidate = None;
            cfg
        })
    }

    /// The configuration last written, which is what the file holds.
    pub fn saved(&self) -> CatalogWindows {
        self.saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::State;
    use serde_json::json;

    fn frame(x: f32, w: f32) -> Frame {
        Frame { size: [w, 600.0], position: Some([x, 40.0]) }
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("windowing-demo-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("windows.json")
    }

    /// A set of `n` displays.
    fn displays(n: usize) -> Option<Key> {
        let all = [[0.0, 0.0, 1512.0, 982.0], [1512.0, 0.0, 2560.0, 1440.0], [-1920.0, 100.0, 1920.0, 1080.0]];
        let v: Vec<_> = all[..n].iter().map(|f| crate::backend::DisplayInfo { frame: *f, has_menubar: true, ..Default::default() }).collect();
        Key::of(&v)
    }

    fn open(dir: &Path, catalog: &str) -> Store {
        Store::open(dir, catalog).expect("a catalog name")
    }

    fn root(name: &str) -> PathBuf {
        scratch(name).parent().expect("parent").to_path_buf()
    }

    #[test]
    fn a_saved_catalog_reads_back_the_same_and_ui_json_follows() {
        let dir = root("roundtrip");
        let mut s = open(&dir, "a");
        assert!(!s.has_own());
        let mut w = CatalogWindows::default();
        w.primary.frame = Some(frame(100.0, 1000.0));
        w.primary.screen_mode = ScreenMode::Full;
        w.secondary = WindowConfig { open: true, view: View::Loupe, frame: Some(frame(900.0, 500.0)), ..WindowConfig::secondary() };
        s.save(displays(3).as_ref(), w).expect("save");
        let back = open(&dir, "a");
        assert!(back.has_own());
        assert_eq!(back.windows(displays(3).as_ref()), w, "every field must survive prefs.json");
        let ui: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("ui.json")).expect("ui.json")).expect("json");
        assert!(
            ui.get("window").is_some() && ui.get("secondWindow").is_some() && ui.get("catalogs").is_none(),
            "ui.json has the app-wide records and no catalogs"
        );
        assert!(
            open(&dir, "b").windows(displays(3).as_ref()) == w && !open(&dir, "b").has_own(),
            "a catalog with none starts from ui.json's last used, writing nothing"
        );
    }

    #[test]
    fn other_keys_in_both_files_survive_a_save() {
        let dir = root("keys");
        std::fs::create_dir_all(dir.join("a")).expect("dir");
        std::fs::write(dir.join("ui.json"), r#"{"zoom": 1.5, "window": {"size": [900, 700]}}"#).expect("w");
        std::fs::write(dir.join("a/prefs.json"), r#"{"cache_mb": 64}"#).expect("w");
        let mut s = open(&dir, "a");
        assert_eq!(
            s.windows(displays(3).as_ref()).primary.frame.map(|f| f.size),
            Some([900.0, 700.0]),
            "the old window record is read as the fallback"
        );
        s.save(displays(3).as_ref(), CatalogWindows::default()).expect("save");
        let ui: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("ui.json")).expect("r")).expect("j");
        let prefs: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("a/prefs.json")).expect("r")).expect("j");
        assert_eq!(ui["zoom"], 1.5);
        assert_eq!(prefs["cache_mb"], 64);
    }

    #[test]
    fn hostile_values_read_as_defaults_without_costing_the_rest() {
        let v = json!({
            "primary": {"size": [1e30, 600.0], "position": [0, 0], "screenMode": "sideways"},
            "secondary": {"open": true, "size": [800.0, 600.0], "position": [1e30, 2.0]}
        });
        let a = CatalogWindows::read(&v);
        assert_eq!(a.primary, WindowConfig::primary(), "a size that is no size, a non-bool and an unknown mode read as defaults");
        assert!(a.secondary.open, "a good field beside bad ones is kept");
        assert_eq!(a.secondary.frame, Some(Frame { size: [800.0, 600.0], position: None }), "a place that is no place is dropped, the size kept");
        assert_eq!(CatalogWindows::read(&json!(7)), CatalogWindows::default(), "a record of the wrong shape reads as the default");
    }

    #[test]
    fn the_two_windows_share_one_shape_and_the_primary_is_always_open() {
        let v = json!({"primary": {"open": false}, "secondary": {"screenMode": "fullWithMenubar"}});
        let w = CatalogWindows::read(&v);
        assert!(w.primary.open, "the Primary is always open");
        assert_eq!(w.secondary.screen_mode, ScreenMode::Normal, "the Secondary has no menu-bar mode");
        let out = serde_json::to_value(CatalogWindows::default()).expect("json");
        let keys = |v: &Value| v.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(keys(&out["primary"]), keys(&out["secondary"]), "the same fields in both");
    }

    #[test]
    fn nan_and_negative_sizes_are_no_size() {
        for size in [[f32::NAN, 600.0], [-5.0, 600.0], [0.0, 0.0], [f32::INFINITY, 1.0]] {
            assert_eq!(Frame { size, position: None }.checked(), None, "{size:?}");
        }
    }

    #[test]
    fn a_file_that_could_not_be_read_is_never_written_over() {
        let dir = root("corrupt");
        std::fs::create_dir_all(dir.join("a")).expect("dir");
        std::fs::write(dir.join("a/prefs.json"), "{ not json").expect("write");
        let mut s = open(&dir, "a");
        assert!(s.warnings().is_some());
        assert!(s.save(displays(3).as_ref(), CatalogWindows::default()).is_err(), "the save reports the file it left alone");
        assert_eq!(std::fs::read_to_string(dir.join("a/prefs.json")).expect("read"), "{ not json", "the file must be untouched");
        assert!(dir.join("ui.json").exists(), "the readable file is still written");
    }

    #[test]
    fn each_display_set_has_its_own_record_and_an_unknown_set_takes_the_latest() {
        let dir = root("sets");
        let mut s = open(&dir, "a");
        let (mut three, mut two) = (CatalogWindows::default(), CatalogWindows::default());
        three.primary.frame = Some(frame(1700.0, 1000.0));
        two.primary.frame = Some(frame(10.0, 800.0));
        s.save(displays(3).as_ref(), three).expect("save");
        s.save(displays(2).as_ref(), two).expect("save");
        let back = open(&dir, "a");
        assert_eq!(back.windows(displays(3).as_ref()), three, "unplugging and replugging finds the first record again");
        assert_eq!(back.windows(displays(2).as_ref()), two);
        assert_eq!(back.windows(displays(1).as_ref()), two, "a set with no record starts from the most recently used");
        assert_eq!(back.record(&displays(1).expect("key")), None, "and has no record of its own until one is saved");
        assert_eq!(back.record_count(), 2);
    }

    #[test]
    fn a_catalog_name_cannot_leave_its_folder() {
        for bad in ["", ".", "..", "a/b", "../x", ".hidden"] {
            assert!(Store::open(Path::new("/nonexistent"), bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn switching_starts_the_new_catalog_from_the_last_used_and_keeps_its_own() {
        let dir = root("switch");
        let mut s = open(&dir, "old");
        let (mut w, mut other) = (CatalogWindows::default(), CatalogWindows::default());
        w.primary.frame = Some(frame(5.0, 700.0));
        other.primary.screen_mode = ScreenMode::Full;
        s.save(displays(3).as_ref(), w).expect("save");
        s.switch("new").expect("switch");
        assert_eq!(s.windows(displays(3).as_ref()), w, "a new catalog takes the last used");
        s.save(displays(3).as_ref(), other).expect("save");
        s.switch("old").expect("switch");
        assert_eq!(s.windows(displays(3).as_ref()), w, "a catalog with its own configuration keeps it");
    }

    #[test]
    fn preview_and_unseen_windows_are_never_saved() {
        let prev = CatalogWindows::default();
        let seen = Observed { primary: Some(frame(10.0, 1200.0)), ..Default::default() };
        let mut st = State::default();
        let normal = snapshot(&prev, &st, &seen);
        assert_eq!(normal.primary.frame, seen.primary);

        st.screen.preview = true;
        let in_preview = snapshot(&normal, &st, &Observed { primary: Some(frame(0.0, 2560.0)), ..Default::default() });
        assert_eq!(in_preview, normal, "the preview's whole-display frame must not be saved, nor is the preview a field");

        st.screen.preview = false;
        let hidden = snapshot(&normal, &st, &Observed { primary: Some(frame(-30000.0, 10.0)), primary_unseen: true, ..Default::default() });
        assert_eq!(hidden.primary, normal.primary, "a minimized or offscreen window saves nothing");

        st.screen.set_mode(ScreenMode::Full);
        let full = snapshot(&normal, &st, &Observed { primary: Some(frame(0.0, 2560.0)), ..Default::default() });
        assert_eq!(full.primary.screen_mode, ScreenMode::Full);
        assert_eq!(full.primary.frame, normal.primary.frame, "a full mode keeps the Normal frame to go back to");
    }

    #[test]
    fn saves_wait_for_the_frame_to_settle_and_flush_on_exit() {
        let mut s = Saver::default();
        let (a, mut b, mut c) = (CatalogWindows::default(), CatalogWindows::default(), CatalogWindows::default());
        b.primary.frame = Some(frame(1.0, 800.0));
        c.primary.frame = Some(frame(2.0, 900.0));
        assert_eq!(s.observe(0.0, a), None);
        assert_eq!(s.observe(1.0, b), None, "a change starts the wait");
        assert_eq!(s.observe(1.3, c), None, "a frame still moving restarts it");
        assert_eq!(s.observe(1.7, c), None);
        assert_eq!(s.observe(1.9, c), Some(c), "after the settle time it is written");
        assert_eq!(s.observe(2.5, c), None, "and not again");
        assert_eq!(s.flush(b), Some(b), "exit writes what is pending at once");
        assert_eq!(s.flush(b), None);
    }

    #[test]
    fn a_catalog_switch_leaks_nothing() {
        let mut s = Saver::default();
        let (mut old, mut new) = (CatalogWindows::default(), CatalogWindows::default());
        old.primary.frame = Some(frame(1.0, 800.0));
        new.primary.frame = Some(frame(900.0, 1000.0));
        assert_eq!(s.observe(0.0, old), None);
        s.reset(new); // switching: the new catalog's configuration is what its file holds
        assert_eq!(s.observe(0.1, old), None, "windows still showing the old frame start a wait");
        assert_eq!(s.observe(0.2, new), None, "windows arriving at the new one end it");
        assert_eq!(s.observe(5.0, new), None, "nothing is written");
    }
}
