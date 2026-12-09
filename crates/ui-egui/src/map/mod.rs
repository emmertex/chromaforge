//! The Map module (Classic): a slippy map of the photos in view with pins and clusters,
//! drag-to-geotag (from the filmstrip or grid, and by moving pins), track logs with Auto-Tag,
//! saved locations (private ones keep their photos' positions out of exports), a location
//! filter, place search and opt-in reverse geocoding.
//!
//! The library side is `lcc_engine::cmd::map` (`map.pins`, `map.geotag`, `map.saveLocation`, …);
//! tiles, clustering, tracks and geocoders are `lcc_geo`. This module holds the view state
//! (centre, zoom, style, tracks), persisted in `<settings>/map.json`, and the UI commands that
//! drive it (`map.view`, `map.style`, `map.addServer`, `map.loadTrack`, `map.geotagAt`, …).

mod info;
mod side;
#[cfg(test)]
mod tests;
pub mod tiles;
mod view;

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use lcc_engine::cmd::map::LocationFilter;
use lcc_geo::LatLon;
use lcc_geo::tiles::{TileKind, TileServer};
use lcc_geo::tracks::Track;

use crate::LccApp;
use crate::module::{Module, ModuleId, ModuleKey, PanelId};

/// What `map.json` keeps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MapPrefs {
    pub lat: f64,
    pub lon: f64,
    pub zoom: f64,
    /// Tile server id.
    pub style: String,
    pub servers: Vec<TileServer>,
    /// Reverse geocoding: "off" | "offline" | "online".
    pub geocoder: String,
    pub endpoint: String,
    /// The user allowed online lookups (search and reverse geocoding) — off by default.
    pub online_consent: bool,
    /// Tile cache limit (MB).
    pub cache_mb: u64,
    /// View ▸ Lock Markers: pins can't be dragged to a new position.
    pub lock_markers: bool,
    /// View ▸ Show Saved Location Overlay: the saved locations' circles and names.
    pub show_saved: bool,
    /// View ▸ Show Map Info: the box naming the centre's place, zoom and style.
    pub show_info: bool,
    /// View ▸ Show Map Key: the legend of the map's symbols.
    pub show_key: bool,
}

impl Default for MapPrefs {
    fn default() -> Self {
        MapPrefs {
            lat: 30.0,
            lon: 0.0,
            zoom: 2.0,
            style: "osm".into(),
            servers: Vec::new(),
            geocoder: "off".into(),
            endpoint: lcc_geo::geocode::NOMINATIM_DEFAULT.into(),
            online_consent: false,
            cache_mb: lcc_geo::cache::DEFAULT_MAX_BYTES / (1024 * 1024),
            lock_markers: false,
            show_saved: true,
            show_info: false,
            show_key: false,
        }
    }
}

/// A loaded track log.
pub struct LoadedTrack {
    pub path: String,
    pub track: Track,
    pub shown: bool,
}

/// Background network work the map started (search, geocoding, dataset download).
pub enum Job {
    Search(Receiver<Result<Vec<(String, LatLon)>, String>>),
    Geocode(Receiver<Result<Value, String>>),
    Download(Receiver<Result<usize, String>>),
}

/// The Edit Location panel: a saved location being created or changed. Nothing is saved until
/// Save; the circle and its handles on the map show the draft meanwhile.
#[derive(Clone, Debug, PartialEq)]
pub struct LocationEditor {
    /// The location's name in the library (`None`: a new location).
    pub original: Option<String>,
    pub name: String,
    pub centre: LatLon,
    /// Metres.
    pub radius: f64,
    pub private: bool,
    /// The radius field counts kilometres (else metres).
    pub km: bool,
    /// Why the last Save was refused.
    pub error: Option<String>,
}

impl LocationEditor {
    pub fn json(&self) -> Value {
        json!({"original": self.original, "name": self.name, "lat": self.centre.lat, "lon": self.centre.lon, "radius": self.radius, "private": self.private, "error": self.error})
    }
}

/// Which handle of a saved location's circle is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationHandle {
    /// The centre: moves the location.
    Centre,
    /// The knob on the circle's top edge: changes the radius.
    Edge,
}

/// A saved-location handle being dragged: the circle follows the pointer and is saved (one undo
/// step) on release, or written to the open Edit Location panel when it is that panel's circle.
#[derive(Clone, Debug, PartialEq)]
pub struct LocationDrag {
    /// The saved location (`None`: the Edit Location panel's draft).
    pub name: Option<String>,
    pub handle: LocationHandle,
    /// Screen offset from the pointer to the centre when the drag began (the centre doesn't jump).
    pub grab: egui::Vec2,
    pub centre: LatLon,
    pub radius: f64,
}

/// The Map module's state (not in `ui.json`: `map.json` beside it).
pub struct MapUi {
    pub prefs: MapPrefs,
    /// Where `prefs` are saved (`None`: tests and headless hosts, which never touch the user's files).
    pub prefs_path: Option<PathBuf>,
    started: bool,
    pub tiles: tiles::TileLoader,
    pub filter: LocationFilter,
    pub tracks: Vec<LoadedTrack>,
    /// Camera clock's offset for Auto-Tag (`+02:00`).
    pub offset: String,
    pub search: String,
    /// Map ▸ Search…: the side panel's search box takes focus on the next frame.
    pub focus_search: bool,
    pub results: Vec<(String, LatLon)>,
    /// Saved locations matching the last search when there were several: listed under the search
    /// box until one is picked, Esc, a click elsewhere or new typing.
    pub location_matches: Vec<String>,
    pub jobs: Vec<Job>,
    /// The Edit Location panel over the map (a new location or an existing one), while open.
    pub editor: Option<LocationEditor>,
    /// The saved location whose radius handle shows (clicked on the map or in the list).
    pub active_location: Option<String>,
    /// A saved-location handle being dragged.
    pub dragging_location: Option<LocationDrag>,
    /// The add-server form.
    pub new_server: (String, String, String),
    /// A pin being dragged: its photos.
    pub dragging_pin: Option<Vec<u64>>,
    /// Where the open context menu was opened.
    pub menu_at: Option<LatLon>,
    /// Pins as drawn last frame: (screen centre, photo ids) — for `map.inspect`-style queries and tests.
    pub drawn: Vec<(egui::Pos2, Vec<u64>)>,
    /// The card over a hovered pin (Lightroom Classic's): stays while the pointer is on the pin or
    /// the card, so its arrows can step through the pin's photos.
    pub hover_card: Option<HoverCard>,
    /// The map moving to a photo clicked in the filmstrip ([`centre_on_photo`]).
    pub glide: Option<Glide>,
    /// The selection the map last saw (sorted ids): a filmstrip selection change reveals the new
    /// pins when they lie off screen (fork #741). `None` before the first frame.
    pub last_selection: Option<Vec<u64>>,
    /// The map canvas (screen), last frame.
    pub canvas: Option<egui::Rect>,
    /// The offline place list (`None`: not read yet; `Some(None)`: not downloaded).
    pub(crate) names: Option<Option<std::sync::Arc<lcc_geo::geocode::GeoNames>>>,
    /// The place named for the centre last looked up: (centre, name).
    centre_name: Option<(LatLon, Option<String>)>,
    pins_cache: Option<(u64, usize, String, i64, std::sync::Arc<Vec<lcc_geo::Cluster<u64>>>)>,
}

/// The card over a hovered pin: the pin's photos, the one shown, where the pin is and where the
/// card was drawn last frame.
#[derive(Clone, Debug, PartialEq)]
pub struct HoverCard {
    pub ids: Vec<u64>,
    pub index: usize,
    pub anchor: egui::Pos2,
    pub rect: Option<egui::Rect>,
}

/// The map's centre on its way to a place: from and to (Web Mercator, 0..1), when it started (egui
/// time, s), and the centre it set last frame (anything else moving the map ends the glide).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glide {
    pub from: (f64, f64),
    pub to: (f64, f64),
    pub start: f64,
    pub last: LatLon,
}

/// How long the map takes to glide to a nearby photo (s).
pub const GLIDE_SECONDS: f64 = 0.45;

impl Default for MapUi {
    fn default() -> Self {
        MapUi {
            prefs: MapPrefs::default(),
            prefs_path: None,
            started: false,
            tiles: tiles::TileLoader::default(),
            filter: LocationFilter::All,
            tracks: Vec::new(),
            offset: String::new(),
            search: String::new(),
            focus_search: false,
            results: Vec::new(),
            location_matches: Vec::new(),
            jobs: Vec::new(),
            editor: None,
            active_location: None,
            dragging_location: None,
            new_server: Default::default(),
            dragging_pin: None,
            menu_at: None,
            drawn: Vec::new(),
            hover_card: None,
            glide: None,
            last_selection: None,
            canvas: None,
            names: None,
            centre_name: None,
            pins_cache: None,
        }
    }
}

/// `<settings>/` (never in tests).
fn settings_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_engine::config::config_dir()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

impl MapUi {
    /// First use: read `map.json`, start the tile fetcher with its disk cache.
    pub fn start(&mut self, headless: bool) {
        if self.started {
            return;
        }
        self.started = true;
        let dir = settings_dir();
        if !headless {
            self.prefs_path = dir.as_ref().map(|d| d.join("map.json"));
            if let Some(p) = &self.prefs_path
                && let Ok(text) = std::fs::read_to_string(p)
            {
                match serde_json::from_str::<MapPrefs>(&text) {
                    Ok(prefs) => self.prefs = prefs,
                    Err(e) => log::warn!("map.json: {e}; using defaults"),
                }
            }
        }
        self.sanitize();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.tiles.start(dir.map(|d| d.join("tile-cache")));
        }
    }

    /// Keep hostile or stale prefs in range.
    fn sanitize(&mut self) {
        let p = &mut self.prefs;
        if !LatLon::new(p.lat, p.lon).is_valid() {
            (p.lat, p.lon) = (30.0, 0.0);
        }
        p.lat = p.lat.clamp(-lcc_geo::mercator::MAX_LAT, lcc_geo::mercator::MAX_LAT);
        if !p.zoom.is_finite() {
            p.zoom = 2.0;
        }
        p.zoom = p.zoom.clamp(1.0, f64::from(lcc_geo::mercator::MAX_ZOOM));
        p.servers.retain(|s| s.validate().is_ok());
        if !self.servers().iter().any(|s| s.id == self.prefs.style) {
            self.prefs.style = "osm".into();
        }
    }

    pub fn save(&self) {
        let Some(p) = &self.prefs_path else { return };
        let Ok(text) = serde_json::to_string_pretty(&self.prefs) else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("json.part");
        if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, p)).is_err() {
            log::warn!("couldn't save {}", p.display());
        }
    }

    pub fn servers(&self) -> Vec<TileServer> {
        lcc_geo::tiles::all(&self.prefs.servers)
    }

    pub fn server(&self) -> TileServer {
        let all = self.servers();
        let pick = all.iter().find(|s| s.id == self.prefs.style).cloned();
        pick.or_else(|| all.into_iter().next()).unwrap_or_else(|| TileServer {
            id: "osm".into(),
            name: "OpenStreetMap".into(),
            url: "https://tile.openstreetmap.org/{z}/{x}/{y}.png".into(),
            attribution: "© OpenStreetMap contributors".into(),
            max_zoom: 19,
            kind: TileKind::Road,
            subdomains: Vec::new(),
        })
    }

    pub fn centre(&self) -> LatLon {
        LatLon::new(self.prefs.lat, self.prefs.lon)
    }

    pub fn set_view(&mut self, c: LatLon, zoom: f64) {
        if c.is_valid() {
            self.prefs.lat = c.lat.clamp(-lcc_geo::mercator::MAX_LAT, lcc_geo::mercator::MAX_LAT);
            self.prefs.lon = (c.lon + 180.0).rem_euclid(360.0) - 180.0;
        }
        if zoom.is_finite() {
            self.prefs.zoom = zoom.clamp(1.0, f64::from(self.server().max_zoom.max(1)));
        }
    }

    /// The map view as a rectangle of positions, from the canvas drawn last frame (`None` before
    /// the first frame). A view wider than the world spans every longitude.
    pub fn view_bounds(&self) -> Option<lcc_engine::cmd::map::Bounds> {
        let r = self.canvas?;
        let nw = view::screen_to_geo(self, r, r.min);
        let se = view::screen_to_geo(self, r, r.max);
        let whole = f64::from(r.width()) >= lcc_geo::mercator::world_px(self.prefs.zoom);
        Some(lcc_engine::cmd::map::Bounds {
            south: se.lat,
            north: nw.lat,
            west: if whole { -180.0 } else { nw.lon },
            east: if whole { 180.0 } else { se.lon },
        })
    }

    /// The photos the filmstrip under the map shows: the photos in view that pass the Location
    /// Filter (fork #783).
    pub fn film_ids(&self, app_session: &mut lcc_engine::Session) -> Vec<lcc_catalog::PhotoId> {
        lcc_engine::cmd::map::in_view(app_session, &self.filter, self.view_bounds())
    }

    /// The pins for the photos in view at the current zoom (cached per catalog revision, filter and zoom step;
    /// shared, so a frame doesn't copy 50k clusters — P6.1).
    pub fn pins(&mut self, app_session: &mut lcc_engine::Session) -> std::sync::Arc<Vec<lcc_geo::Cluster<u64>>> {
        let rev = app_session.catalog.revision;
        let n = app_session.visible().len();
        let zkey = (self.prefs.zoom * 4.0).round() as i64;
        let fkey = self.filter.key();
        if let Some((r, vn, f, z, pins)) = &self.pins_cache
            && *r == rev
            && *vn == n
            && *f == fkey
            && *z == zkey
        {
            return std::sync::Arc::clone(pins);
        }
        let pts: Vec<(u64, LatLon)> =
            lcc_engine::cmd::map::filtered(app_session, &self.filter).into_iter().filter_map(|(id, g)| g.map(|g| (id.0, g))).collect();
        let pins = std::sync::Arc::new(lcc_geo::cluster(&pts, zkey as f64 / 4.0, 44.0));
        self.pins_cache = Some((rev, n, fkey, zkey, std::sync::Arc::clone(&pins)));
        pins
    }
}

// ---------- revealing a selection (fork #741)

/// Move the map so the selected photos' pins are on screen. Only when at least one lies off the
/// map canvas, and then only by panning (the zoom stays, so a look around isn't yanked); `force`
/// re-frames and zooms in on the pins even when they are already visible — a double-clicked
/// filmstrip thumbnail. Returns whether the view moved.
pub fn reveal_selection(app: &mut LccApp, force: bool) -> bool {
    let mut sel: Vec<u64> = app.session.selection.ids.iter().map(|p| p.0).collect();
    sel.sort_unstable();
    app.map.last_selection = Some(sel.clone());
    let pts: Vec<LatLon> = sel
        .iter()
        .filter_map(|id| app.session.catalog.photo(lcc_catalog::PhotoId(*id)))
        .filter_map(|p| p.meta.gps)
        .filter(|g| LatLon::new(g.0, g.1).is_valid())
        .map(|g| LatLon::new(g.0, g.1))
        .collect();
    if pts.is_empty() {
        return false;
    }
    let r = app.map.canvas.unwrap_or_else(|| egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 700.0)));
    if !force && pts.iter().all(|p| r.expand(30.0).contains(view::geo_to_screen(&app.map, r, *p))) {
        return false;
    }
    let Some((c, zf)) = lcc_geo::mercator::fit(&pts, f64::from(r.width()), f64::from(r.height())) else { return false };
    // without `force`: only zoom out when the pins don't fit at the current zoom, never in
    let zoom = if force { zf } else { zf.min(app.map.prefs.zoom) };
    app.map.set_view(c, zoom);
    true
}

/// One click on a filmstrip thumbnail (Lightroom Classic): the map centres on that photo's pin at
/// the zoom it has, gliding there when the pin is within a few map widths, jumping when it is
/// farther. A photo without a position leaves the map alone. Returns whether the map moves.
pub fn centre_on_photo(app: &mut LccApp, id: lcc_catalog::PhotoId, now: f64) -> bool {
    let Some(to) = app.session.catalog.photo(id).and_then(|p| p.meta.gps).map(|g| LatLon::new(g.0, g.1)).filter(|g| g.is_valid()) else {
        return false;
    };
    // the selection this click made is the map's: no reveal of it on top of the move
    let mut sel: Vec<u64> = app.session.selection.ids.iter().map(|p| p.0).collect();
    sel.sort_unstable();
    app.map.last_selection = Some(sel);
    let from = lcc_geo::mercator::project(app.map.centre());
    let mut target = lcc_geo::mercator::project(to);
    // the short way round the antimeridian
    let dx = target.0 - from.0;
    target.0 = from.0 + (dx - dx.round());
    let world = lcc_geo::mercator::world_px(app.map.prefs.zoom);
    let px = (target.0 - from.0).hypot(target.1 - from.1) * world;
    if px < 0.5 {
        app.map.glide = None;
        return false;
    }
    let r = app.map.canvas.unwrap_or_else(|| egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 700.0)));
    let near = px <= 3.0 * f64::from(r.width().max(r.height()));
    let zoom = app.map.prefs.zoom;
    if near {
        app.map.glide = Some(Glide { from, to: target, start: now, last: app.map.centre() });
    } else {
        app.map.glide = None;
        app.map.set_view(to, zoom);
        app.map.save();
    }
    true
}

/// Moves the map one frame along its glide; `true` while it is still on its way.
pub fn glide_step(m: &mut MapUi, now: f64) -> bool {
    let Some(g) = m.glide else { return false };
    let c = m.centre();
    // someone else moved the map (a drag, a zoom, a search): it stops here
    if (c.lat - g.last.lat).abs() > 1e-9 || (c.lon - g.last.lon).abs() > 1e-9 {
        m.glide = None;
        return false;
    }
    let t = ((now - g.start) / GLIDE_SECONDS).clamp(0.0, 1.0);
    // ease in and out
    let e = t * t * (3.0 - 2.0 * t);
    let at = lcc_geo::mercator::unproject(g.from.0 + (g.to.0 - g.from.0) * e, g.from.1 + (g.to.1 - g.from.1) * e);
    let zoom = m.prefs.zoom;
    m.set_view(at, zoom);
    if t >= 1.0 {
        m.glide = None;
        m.save();
        return false;
    }
    m.glide = Some(Glide { last: m.centre(), ..g });
    true
}

// ---------- the Module

pub struct MapModule;
pub static MAP: MapModule = MapModule;

impl Module for MapModule {
    fn id(&self) -> ModuleId {
        ModuleId::Map
    }
    fn left_panels(&self) -> &'static [PanelId] {
        crate::module::MAP_LEFT
    }
    // the window's shared columns stay away: `view::center` draws both sides
    fn own_sides(&self) -> bool {
        true
    }
    fn right_panels(&self) -> &'static [PanelId] {
        &[]
    }
    fn toolbar(&self, _ui: &mut egui::Ui, _app: &mut LccApp) {}
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        view::center(ui, app);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        MAP_KEYS
    }
    fn command_prefixes(&self) -> &'static [&'static str] {
        &["map."]
    }
}

/// Map: `=` / `-` zoom in / out one level (Classic's Map keys).
const MAP_KEYS: &[ModuleKey] =
    &[("Cmd+F", "map.focusSearch", "{}"), ("=", "map.view", r#"{"zoomBy": 1}"#), ("-", "map.view", r#"{"zoomBy": -1}"#), crate::help_overlay::KEY];

// ---------- UI commands

/// The Map module's UI commands: `(id, label, shortcut, menu)`; dispatched from `module::run`.
pub const COMMANDS: &[crate::menus::UiCommand] = &[
    ("map.view", "Map View", None, ""),
    ("map.style", "Map Style", None, ""),
    ("map.addServer", "Add Tile Server", None, ""),
    ("map.removeServer", "Remove Tile Server", None, ""),
    ("map.filter", "Location Filter", None, ""),
    ("map.loadTrack", "Load Tracklog", None, ""),
    ("map.clearTracks", "Clear Tracklogs", None, ""),
    ("map.autoTag", "Auto-Tag Selected Photos", None, ""),
    ("map.geotagAt", "Geotag at Map Point", None, ""),
    ("map.fit", "Show All Pins", None, ""),
    ("map.reveal", "Show Selected Pins", None, ""),
    ("map.search", "Find Place", None, ""),
    ("map.focusSearch", "Search…", None, ""),
    ("map.toggleLockMarkers", "Lock Markers", None, ""),
    ("map.toggleSavedLocations", "Show Saved Location Overlay", None, ""),
    ("map.geocoder", "Reverse Geocoding Settings", None, ""),
    ("map.lookup", "Look Up Locations", None, ""),
    ("map.tileCache", "Tile Cache", None, ""),
    ("map.showInfo", "Show Map Info", None, ""),
    ("map.showKey", "Show Map Key", None, ""),
    ("map.newLocation", "New Saved Location", None, ""),
    ("map.editLocation", "Edit Saved Location", None, ""),
    ("map.locationEditor", "Edit Location Panel", None, ""),
];

// ---------- saved locations: the Edit Location panel

/// How saved-location names compare (the library keys them this way).
fn location_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// A radius that suits the zoom: about 60 px on screen, rounded down to 1, 2 or 5 × 10ⁿ metres.
pub fn default_radius(lat: f64, zoom: f64) -> f64 {
    let want = (lcc_geo::mercator::metres_per_px(lat, zoom) * 60.0).clamp(10.0, 100_000.0);
    let decade = 10f64.powf(want.log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|k| k * decade).filter(|v| *v <= want).fold(decade, f64::max)
}

/// Open the Edit Location panel for a new location at `centre` (saved only by Save).
pub fn open_new_location(app: &mut LccApp, centre: LatLon, radius: Option<f64>) {
    let mut n = app.session.catalog.saved_locations().count() + 1;
    let mut name = crate::i18n::tr_format!("Location {n}", n = n);
    while app.session.catalog.saved_location(&name).is_some() && n < 100_000 {
        n += 1;
        name = crate::i18n::tr_format!("Location {n}", n = n);
    }
    let radius = radius.unwrap_or_else(|| default_radius(centre.lat, app.map.prefs.zoom));
    app.map.editor = Some(LocationEditor { original: None, name, centre, radius, private: false, km: radius >= 1000.0, error: None });
    app.map.active_location = None;
}

/// Open the Edit Location panel for the saved location `name`.
pub fn open_edit_location(app: &mut LccApp, name: &str) -> Result<(), String> {
    let l = app.session.catalog.saved_location(name).cloned().ok_or_else(|| format!("no saved location `{name}`"))?;
    app.map.editor = Some(LocationEditor {
        original: Some(l.name.clone()),
        name: l.name.clone(),
        centre: l.centre(),
        radius: l.radius,
        private: l.private,
        km: l.radius >= 1000.0,
        error: None,
    });
    app.map.active_location = Some(l.name);
    Ok(())
}

/// The panel's Save: create or change the location (one undo step), refusing an empty name or one
/// another location already has; the panel closes when it worked, else shows why.
pub fn save_location_editor(app: &mut LccApp) -> Result<Value, String> {
    let ed = app.map.editor.clone().ok_or("no saved location is being edited")?;
    let name = ed.name.trim().to_string();
    let refuse = |app: &mut LccApp, why: String| {
        if let Some(e) = app.map.editor.as_mut() {
            e.error = Some(why.clone());
        }
        Err(why)
    };
    if name.is_empty() {
        return refuse(app, crate::i18n::tr("Give the location a name").to_string());
    }
    let same = ed.original.as_deref().is_some_and(|o| location_key(o) == location_key(&name));
    if !same && app.session.catalog.saved_location(&name).is_some() {
        return refuse(app, crate::i18n::tr_format!("A saved location named “{name}” already exists", name = name));
    }
    let rename = ed.original.as_deref().filter(|o| *o != name);
    let params = json!({"name": name, "lat": ed.centre.lat, "lon": ed.centre.lon, "radius": ed.radius, "private": ed.private, "rename": rename});
    match app.run("map.saveLocation", params) {
        Ok(v) => {
            if let (Some(o), LocationFilter::Location(f)) = (ed.original.as_deref(), &app.map.filter)
                && location_key(o) == location_key(f)
            {
                app.map.filter = LocationFilter::Location(name.clone());
            }
            app.map.editor = None;
            app.map.active_location = Some(name);
            Ok(v)
        }
        Err(e) => refuse(app, e),
    }
}

/// The panel's Delete: remove the location being edited (undoable) and close the panel.
pub fn delete_location_editor(app: &mut LccApp) -> Result<Value, String> {
    let ed = app.map.editor.clone().ok_or("no saved location is being edited")?;
    let Some(name) = ed.original else {
        app.map.editor = None;
        return Ok(json!({"deleted": null}));
    };
    let v = app.run("map.deleteLocation", json!({"name": name}))?;
    if matches!(&app.map.filter, LocationFilter::Location(f) if location_key(f) == location_key(&name)) {
        app.map.filter = LocationFilter::All;
    }
    app.map.editor = None;
    app.map.active_location = None;
    Ok(v)
}

/// The radius as the panel and the drag label show it: metres below 1 km, else kilometres.
pub fn radius_label(m: f64) -> String {
    if m >= 1000.0 { format!("{:.2} km", m / 1000.0).replace(".00 km", " km") } else { format!("{} m", m.round()) }
}

fn f(p: &Value, k: &str) -> Option<f64> {
    p.get(k).and_then(Value::as_f64)
}

fn s<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(Value::as_str)
}

fn view_json(app: &LccApp) -> Value {
    let m = &app.map;
    json!({
        "lat": m.prefs.lat, "lon": m.prefs.lon, "zoom": m.prefs.zoom, "style": m.prefs.style, "showInfo": m.prefs.show_info, "showKey": m.prefs.show_key,
        "filter": m.filter.key(), "tracks": m.tracks.iter().map(|t| json!({"name": t.track.name, "path": t.path, "points": t.track.points(), "shown": t.shown})).collect::<Vec<_>>(),
        "pins": m.drawn.iter().map(|(p, ids)| json!({"x": p.x, "y": p.y, "ids": ids})).collect::<Vec<_>>(),
        "tiles": {"loaded": m.tiles.loaded, "failed": m.tiles.failed, "error": m.tiles.last_error, "fetcher": m.tiles.has_fetcher()},
        "attribution": m.server().attribution,
        "locationEditor": m.editor.as_ref().map(LocationEditor::json), "activeLocation": m.active_location,
    })
}

/// Run a map UI command; `None`: not one.
pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if !COMMANDS.iter().any(|c| c.0 == id) {
        return None;
    }
    app.map.start(app.headless_host);
    Some(run_inner(app, id, p))
}

fn run_inner(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    match id {
        "map.view" => {
            let c = app.map.centre();
            let lat = f(p, "lat").unwrap_or(c.lat);
            let lon = f(p, "lon").unwrap_or(c.lon);
            if !LatLon::new(lat, lon).is_valid() {
                return Err(format!("{lat}, {lon} is not a position"));
            }
            let zoom = f(p, "zoom").unwrap_or(app.map.prefs.zoom) + f(p, "zoomBy").filter(|d| d.is_finite()).unwrap_or(0.0);
            app.map.set_view(LatLon::new(lat, lon), zoom);
            if p.as_object().is_some_and(|o| !o.is_empty()) {
                app.map.save();
            }
            Ok(view_json(app))
        }
        "map.newLocation" => {
            let c = app.map.centre();
            let at = LatLon::new(f(p, "lat").unwrap_or(c.lat), f(p, "lon").unwrap_or(c.lon));
            if !at.is_valid() {
                return Err(format!("{}, {} is not a position", at.lat, at.lon));
            }
            let radius = f(p, "radius").filter(|r| r.is_finite() && (lcc_geo::places::MIN_RADIUS_M..=lcc_geo::places::MAX_RADIUS_M).contains(r));
            open_new_location(app, at, radius);
            if let (Some(n), Some(e)) = (s(p, "name"), app.map.editor.as_mut()) {
                e.name = n.to_string();
            }
            Ok(json!({"editor": app.map.editor.as_ref().map(LocationEditor::json)}))
        }
        "map.editLocation" => {
            let name = s(p, "name").ok_or("missing `name`")?.to_string();
            open_edit_location(app, &name)?;
            Ok(json!({"editor": app.map.editor.as_ref().map(LocationEditor::json)}))
        }
        "map.locationEditor" => {
            if let Some(e) = app.map.editor.as_mut() {
                if let Some(n) = s(p, "name") {
                    e.name = n.to_string();
                }
                if let Some(r) = f(p, "radius") {
                    if !(r.is_finite() && (lcc_geo::places::MIN_RADIUS_M..=lcc_geo::places::MAX_RADIUS_M).contains(&r)) {
                        return Err(format!("the radius is {}–{} m", lcc_geo::places::MIN_RADIUS_M, lcc_geo::places::MAX_RADIUS_M));
                    }
                    e.radius = r;
                }
                if let (Some(lat), Some(lon)) = (f(p, "lat"), f(p, "lon")) {
                    let at = LatLon::new(lat, lon);
                    if !at.is_valid() {
                        return Err(format!("{lat}, {lon} is not a position"));
                    }
                    e.centre = at;
                }
                if let Some(v) = p.get("private").and_then(Value::as_bool) {
                    e.private = v;
                }
            }
            match s(p, "action") {
                None => {}
                Some("save") => {
                    save_location_editor(app)?;
                }
                Some("delete") => {
                    delete_location_editor(app)?;
                }
                Some("cancel") => app.map.editor = None,
                Some(other) => return Err(format!("action is save|delete|cancel, not `{other}`")),
            }
            Ok(json!({"editor": app.map.editor.as_ref().map(LocationEditor::json), "active": app.map.active_location}))
        }
        "map.showInfo" | "map.showKey" => {
            let flag = if id == "map.showInfo" { &mut app.map.prefs.show_info } else { &mut app.map.prefs.show_key };
            *flag = p.get("on").and_then(Value::as_bool).unwrap_or(!*flag);
            let (info, key) = (app.map.prefs.show_info, app.map.prefs.show_key);
            app.map.save();
            Ok(json!({"showInfo": info, "showKey": key}))
        }
        "map.style" => {
            let Some(want) = s(p, "id") else {
                return Ok(json!({"style": app.map.prefs.style, "servers": app.map.servers()}));
            };
            if !app.map.servers().iter().any(|x| x.id == want) {
                return Err(format!("no tile server `{want}`"));
            }
            app.map.prefs.style = want.to_string();
            app.map.tiles.clear();
            let z = app.map.prefs.zoom;
            app.map.set_view(app.map.centre(), z);
            app.map.save();
            Ok(json!({"style": want}))
        }
        "map.addServer" => {
            let name = s(p, "name").ok_or("missing `name`")?.trim();
            let url = s(p, "url").ok_or("missing `url` (https://…/{z}/{x}/{y}.png)")?.trim();
            let attribution = s(p, "attribution").ok_or("missing `attribution` (shown on the map)")?;
            let id: String = s(p, "id").map(str::to_string).unwrap_or_else(|| {
                let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
                let slug = slug.trim_matches('-').chars().take(40).collect::<String>();
                if slug.is_empty() { "custom".into() } else { slug }
            });
            let kind = match s(p, "kind").unwrap_or("road") {
                "terrain" => TileKind::Terrain,
                "satellite" => TileKind::Satellite,
                _ => TileKind::Road,
            };
            let max = f(p, "maxZoom").unwrap_or(19.0).clamp(0.0, 20.0) as u8;
            let mut server = TileServer::custom(&id, name, url, attribution, max, kind).map_err(|e| e.to_string())?;
            if let Some(subs) = p.get("subdomains").and_then(Value::as_array) {
                server.subdomains = subs.iter().filter_map(Value::as_str).map(str::to_string).take(16).collect();
                server.validate().map_err(|e| e.to_string())?;
            }
            app.map.prefs.servers.retain(|x| x.id != server.id);
            app.map.prefs.servers.push(server.clone());
            if p.get("use").and_then(Value::as_bool).unwrap_or(true) {
                app.map.prefs.style = server.id.clone();
                app.map.tiles.clear();
            }
            app.map.save();
            Ok(json!({"server": server}))
        }
        "map.removeServer" => {
            let want = s(p, "id").ok_or("missing `id`")?;
            let before = app.map.prefs.servers.len();
            app.map.prefs.servers.retain(|x| x.id != want);
            if app.map.prefs.servers.len() == before {
                return Err(format!("`{want}` is not a server you added"));
            }
            if app.map.prefs.style == want {
                app.map.prefs.style = "osm".into();
                app.map.tiles.clear();
            }
            app.map.save();
            Ok(json!({"removed": want}))
        }
        "map.filter" => {
            let want = s(p, "filter").unwrap_or("all");
            let filter = LocationFilter::parse(want).ok_or("filter is all|visible|tagged|untagged|location:<name>")?;
            if let LocationFilter::Location(n) = &filter
                && app.session.catalog.saved_location(n).is_none()
            {
                return Err(format!("no saved location `{n}`"));
            }
            app.map.filter = filter;
            Ok(json!({"filter": app.map.filter.key()}))
        }
        "map.loadTrack" => {
            let path = match s(p, "path") {
                Some(x) => x.to_string(),
                None => {
                    let req = crate::pick::PickRequest::file(
                        crate::i18n::tr("Load Tracklog"),
                        crate::i18n::tr("Track Log"),
                        &["gpx", "kml", "geojson", "json"],
                    );
                    match crate::pick::ask(app, id, p, "path", req, |s| s.pick_tracklog.as_mut().map(|f| f())) {
                        crate::pick::Picked::Now(v) => match v.into_iter().next() {
                            Some(x) => x,
                            None => return Ok(Value::Null),
                        },
                        crate::pick::Picked::Later => return Ok(json!({"pending": true})),
                        crate::pick::Picked::Unavailable => return Err("no file dialog here: pass `path`".into()),
                    }
                }
            };
            let meta = std::fs::metadata(&path).map_err(|e| format!("can't read {path}: {e}"))?;
            if meta.len() > 512 * 1024 * 1024 {
                return Err("the track file is larger than 512 MB".into());
            }
            let text = std::fs::read_to_string(&path).map_err(|e| format!("can't read {path}: {e}"))?;
            let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let track = lcc_geo::tracks::parse(&name, &text).map_err(|e| e.to_string())?;
            let pts: Vec<LatLon> = track.all_points().collect();
            let fit = app.map.canvas.map(|r| (f64::from(r.width()), f64::from(r.height()))).unwrap_or((1000.0, 700.0));
            if let Some((c, z)) = lcc_geo::mercator::fit(&pts, fit.0, fit.1) {
                app.map.set_view(c, z);
            }
            let out = json!({"name": track.name, "points": track.points(), "segments": track.segments.len(), "timed": track.timed});
            app.map.tracks.retain(|t| t.path != path);
            app.map.tracks.push(LoadedTrack { path, track, shown: true });
            Ok(out)
        }
        "map.clearTracks" => {
            let n = app.map.tracks.len();
            app.map.tracks.clear();
            Ok(json!({"cleared": n}))
        }
        "map.autoTag" => {
            let track = app.map.tracks.iter().rev().find(|t| t.track.timed && t.shown).ok_or("load a GPX track log with times first")?;
            let path = track.path.clone();
            let offset = s(p, "offset").map(str::to_string).unwrap_or_else(|| app.map.offset.clone());
            let mut params = json!({"path": path, "offset": offset});
            if let (Some(o), Some(ids)) = (params.as_object_mut(), p.get("ids")) {
                o.insert("ids".into(), ids.clone());
            }
            app.run("photo.autoTagTracklog", params)
        }
        "map.geotagAt" => {
            // a screen point of the map (control channel / tests): what a drop there does
            let (x, y) = (f(p, "x").ok_or("missing `x`")?, f(p, "y").ok_or("missing `y`")?);
            let r = app.map.canvas.ok_or("the map isn't on screen")?;
            let at = view::screen_to_geo(&app.map, r, egui::pos2(x as f32, y as f32));
            let mut params = json!({"lat": at.lat, "lon": at.lon});
            if let (Some(o), Some(ids)) = (params.as_object_mut(), p.get("ids")) {
                o.insert("ids".into(), ids.clone());
            }
            app.run("map.geotag", params)
        }
        "map.fit" => {
            let pins = app.map.pins(&mut app.session);
            let pts: Vec<LatLon> = pins.iter().map(|c| c.centre).collect();
            let size = app.map.canvas.map(|r| (f64::from(r.width()), f64::from(r.height()))).unwrap_or((1000.0, 700.0));
            let (c, z) = lcc_geo::mercator::fit(&pts, size.0, size.1).ok_or("no photos with a location in view")?;
            app.map.set_view(c, z);
            Ok(view_json(app))
        }
        "map.reveal" => {
            let force = p.get("force").and_then(Value::as_bool).unwrap_or(false);
            reveal_selection(app, force);
            Ok(view_json(app))
        }
        "map.focusSearch" => {
            app.map.focus_search = true;
            Ok(json!({"focus": "map:search"}))
        }
        "map.toggleLockMarkers" => {
            app.map.prefs.lock_markers = !app.map.prefs.lock_markers;
            app.map.dragging_pin = None;
            app.map.save();
            Ok(json!({"lockMarkers": app.map.prefs.lock_markers}))
        }
        "map.toggleSavedLocations" => {
            app.map.prefs.show_saved = !app.map.prefs.show_saved;
            app.map.save();
            Ok(json!({"showSaved": app.map.prefs.show_saved}))
        }
        "map.search" => {
            let q = s(p, "query").ok_or("missing `query`")?.to_string();
            app.map.search = q.clone();
            if p.get("online").and_then(Value::as_bool).unwrap_or(false) { side::search_online(app, &q) } else { side::search(app, &q) }
        }
        "map.geocoder" => {
            if let Some(g) = s(p, "provider") {
                if !matches!(g, "off" | "offline" | "online") {
                    return Err("provider is off|offline|online".into());
                }
                app.map.prefs.geocoder = g.to_string();
            }
            if let Some(e) = s(p, "endpoint") {
                if !(e.starts_with("https://") || e.starts_with("http://")) {
                    return Err("the endpoint starts with https://".into());
                }
                app.map.prefs.endpoint = e.to_string();
            }
            if let Some(c) = p.get("consent").and_then(Value::as_bool) {
                app.map.prefs.online_consent = c;
            }
            app.map.save();
            Ok(json!({"provider": app.map.prefs.geocoder, "endpoint": app.map.prefs.endpoint, "consent": app.map.prefs.online_consent}))
        }
        "map.lookup" => side::lookup(app, p),
        "map.tileCache" => {
            if p.get("clear").and_then(Value::as_bool).unwrap_or(false) {
                app.map.tiles.clear_cache()?;
            }
            let (bytes, files) = app.map.tiles.cache_usage().unwrap_or((0, 0));
            Ok(json!({"bytes": bytes, "files": files, "limitMb": app.map.prefs.cache_mb}))
        }
        _ => Err(format!("unknown map command {id}")),
    }
}
