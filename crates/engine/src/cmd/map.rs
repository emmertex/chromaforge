//! `map.*`: the Map module's library commands — pins and clusters, geotagging, saved locations
//! (with the private flag export honours), track logs, and opt-in reverse geocoding. The map view
//! itself (tiles, panning) lives in the UI; tile servers and geocoders in `lcc-geo`.

use serde_json::{Value, json};

use lcc_catalog::{Op, PhotoId};
use lcc_geo::{LatLon, SavedLocation};

use super::geocode::PLACE_FIELDS;
use super::{CommandSpec, always, bad, bool_or, cmd, f64_or, has_selection, str_param};
use crate::Result;

/// The Location Filter bar: which photos the Map module's filmstrip shows (Lightroom Classic's
/// Visible on Map / Tagged / Untagged / None, plus a saved location). The pins are the filtered
/// photos that have a position.
#[derive(Clone, Debug, PartialEq)]
pub enum LocationFilter {
    /// Every photo (the bar's None).
    All,
    /// Photos positioned inside the map view (see [`in_view`]); as pins, the same as Tagged.
    Visible,
    /// Only photos with a position.
    Tagged,
    /// Photos without a position (no pins: only the filmstrip shows them).
    Untagged,
    /// Photos inside a saved location.
    Location(String),
}

impl LocationFilter {
    pub fn parse(s: &str) -> Option<LocationFilter> {
        Some(match s {
            "" | "all" | "none" => LocationFilter::All,
            "visible" => LocationFilter::Visible,
            "tagged" => LocationFilter::Tagged,
            "untagged" => LocationFilter::Untagged,
            _ => LocationFilter::Location(s.strip_prefix("location:")?.to_string()),
        })
    }

    pub fn key(&self) -> String {
        match self {
            LocationFilter::All => "all".into(),
            LocationFilter::Visible => "visible".into(),
            LocationFilter::Tagged => "tagged".into(),
            LocationFilter::Untagged => "untagged".into(),
            LocationFilter::Location(n) => format!("location:{n}"),
        }
    }
}

/// The map view as a rectangle of positions. `west > east` when the view crosses the antimeridian.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub south: f64,
    pub north: f64,
    pub west: f64,
    pub east: f64,
}

impl Bounds {
    /// The whole world.
    pub const WORLD: Bounds = Bounds { south: -90.0, north: 90.0, west: -180.0, east: 180.0 };

    pub fn contains(&self, p: LatLon) -> bool {
        let lat = p.lat >= self.south && p.lat <= self.north;
        let lon = if self.west <= self.east { p.lon >= self.west && p.lon <= self.east } else { p.lon >= self.west || p.lon <= self.east };
        lat && lon
    }
}

/// The photos in view (the current source and filter) that pass `filter`, with their positions
/// (`None` for untagged). `Visible` keeps every positioned photo here: the pins of a view are the
/// same whatever its edges, and the filmstrip asks [`in_view`] with them.
pub fn filtered(s: &mut crate::Session, filter: &LocationFilter) -> Vec<(PhotoId, Option<LatLon>)> {
    let ids = s.visible().to_vec();
    let place = match filter {
        LocationFilter::Location(n) => s.catalog.saved_location(n).cloned(),
        _ => None,
    };
    ids.into_iter()
        .filter_map(|id| {
            let gps = s.catalog.photo(id)?.meta.gps.map(|(a, b)| LatLon::new(a, b)).filter(|p| p.is_valid());
            let keep = match filter {
                LocationFilter::All => true,
                LocationFilter::Visible | LocationFilter::Tagged => gps.is_some(),
                LocationFilter::Untagged => gps.is_none(),
                LocationFilter::Location(_) => place.as_ref().is_some_and(|l| gps.is_some_and(|g| l.contains(g))),
            };
            keep.then_some((id, gps))
        })
        .collect()
}

/// The photos the Map module's filmstrip shows: the photos in view that pass `filter`, where
/// `Visible` keeps the photos positioned inside `view` (`None` before the map has drawn: any
/// position).
pub fn in_view(s: &mut crate::Session, filter: &LocationFilter, view: Option<Bounds>) -> Vec<PhotoId> {
    filtered(s, filter)
        .into_iter()
        .filter(|(_, gps)| match (filter, view) {
            (LocationFilter::Visible, Some(b)) => gps.is_some_and(|g| b.contains(g)),
            _ => true,
        })
        .map(|(id, _)| id)
        .collect()
}

fn locations_json(s: &crate::Session) -> Value {
    let positions: Vec<LatLon> = s.catalog.photos().filter_map(|p| p.meta.gps.map(|(a, b)| LatLon::new(a, b))).collect();
    let picked: Vec<LatLon> = s.selected().iter().filter_map(|id| s.catalog.photo(*id)?.meta.gps.map(|(a, b)| LatLon::new(a, b))).collect();
    let list: Vec<Value> = s
        .catalog
        .saved_locations()
        .map(|l| {
            let n = positions.iter().filter(|p| l.contains(**p)).count();
            let here = picked.iter().filter(|p| l.contains(**p)).count();
            json!({"name": l.name, "lat": l.lat, "lon": l.lon, "radius": l.radius, "private": l.private, "photos": n, "selected": here})
        })
        .collect();
    json!({"locations": list})
}

fn round7(v: f64) -> f64 {
    (v * 1e7).round() / 1e7
}

fn geotag(s: &mut crate::Session, p: &Value) -> Result<Value> {
    const C: &str = "map.geotag";
    let ids = s.targets(p)?;
    if ids.is_empty() {
        return Err(bad(C, "no photos to geotag"));
    }
    let gps = if bool_or(p, "clear", false) {
        None
    } else {
        let (lat, lon) = (p.get("lat").and_then(Value::as_f64), p.get("lon").and_then(Value::as_f64));
        let (Some(lat), Some(lon)) = (lat, lon) else { return Err(bad(C, "give `lat` and `lon`, or `clear: true`")) };
        if !LatLon::new(lat, lon).is_valid() {
            return Err(bad(C, format!("{lat}, {lon} is not a position")));
        }
        Some((round7(lat), round7(lon)))
    };
    let mut ops = Vec::new();
    for id in &ids {
        let Some(ph) = s.catalog.photo(*id) else { continue };
        if ph.meta.gps != gps {
            let mut meta = ph.meta.clone();
            meta.gps = gps;
            ops.push(Op::SetMeta { id: *id, meta: Box::new(meta) });
        }
    }
    let changed = ops.len();
    if changed > 0 {
        s.commit(if gps.is_some() { "Geotag" } else { "Remove GPS" }, Op::Batch { ops })?;
    }
    Ok(json!({"photos": ids.len(), "changed": changed, "gps": gps.map(|g| [g.0, g.1])}))
}

/// Delete All Location Metadata: the position and every place field, in one undo step.
fn clear_location_metadata(s: &mut crate::Session, p: &Value) -> Result<Value> {
    const C: &str = "map.clearLocationMetadata";
    let ids = s.targets(p)?;
    if ids.is_empty() {
        return Err(bad(C, "no photos selected"));
    }
    let mut ops = Vec::new();
    for id in &ids {
        let Some(ph) = s.catalog.photo(*id) else { continue };
        let m = &ph.meta;
        if m.gps.is_none() && PLACE_FIELDS.iter().all(|f| (f.get)(m).is_empty()) {
            continue;
        }
        let mut meta = m.clone();
        meta.gps = None;
        for f in &PLACE_FIELDS {
            (f.get_mut)(&mut meta).clear();
        }
        ops.push(Op::SetMeta { id: *id, meta: Box::new(meta) });
    }
    let changed = ops.len();
    if changed > 0 {
        s.commit("Delete All Location Metadata", Op::Batch { ops })?;
    }
    Ok(json!({"photos": ids.len(), "changed": changed}))
}

fn save_location(s: &mut crate::Session, p: &Value) -> Result<Value> {
    const C: &str = "map.saveLocation";
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name`"))?;
    let old = str_param(p, "rename").map(str::to_string);
    let existing = s.catalog.saved_location(old.as_deref().unwrap_or(name)).cloned();
    let lat = p.get("lat").and_then(Value::as_f64).or(existing.as_ref().map(|l| l.lat)).ok_or_else(|| bad(C, "missing `lat`"))?;
    let lon = p.get("lon").and_then(Value::as_f64).or(existing.as_ref().map(|l| l.lon)).ok_or_else(|| bad(C, "missing `lon`"))?;
    let radius = f64_or(p, "radius", existing.as_ref().map_or(100.0, |l| l.radius));
    let private = bool_or(p, "private", existing.as_ref().is_some_and(|l| l.private));
    let loc = SavedLocation::new(name, lat, lon, radius, private).map_err(|e| bad(C, e.to_string()))?;
    let mut ops = Vec::new();
    if let Some(o) = old.filter(|o| !o.trim().eq_ignore_ascii_case(name.trim())) {
        if s.catalog.saved_location(&o).is_none() {
            return Err(bad(C, format!("no saved location `{o}`")));
        }
        ops.push(Op::SetSavedLocation { name: o, location: None });
    }
    ops.push(Op::SetSavedLocation { name: loc.name.clone(), location: Some(loc.clone()) });
    s.commit("Save Location", Op::Batch { ops })?;
    Ok(json!({"location": loc}))
}

fn delete_location(s: &mut crate::Session, p: &Value) -> Result<Value> {
    const C: &str = "map.deleteLocation";
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name`"))?;
    if s.catalog.saved_location(name).is_none() {
        return Err(bad(C, format!("no saved location `{name}`")));
    }
    s.commit("Delete Location", Op::SetSavedLocation { name: name.to_string(), location: None })?;
    Ok(json!({"deleted": name}))
}

fn pins(s: &mut crate::Session, p: &Value) -> Result<Value> {
    const C: &str = "map.pins";
    let filter = LocationFilter::parse(str_param(p, "filter").unwrap_or("all"))
        .ok_or_else(|| bad(C, "filter is all|visible|tagged|untagged|location:<name>"))?;
    let zoom = f64_or(p, "zoom", 3.0);
    if !zoom.is_finite() {
        return Err(bad(C, "zoom must be a number"));
    }
    let cell = f64_or(p, "cellPx", 48.0).clamp(1.0, 1024.0);
    let photos = filtered(s, &filter);
    let untagged = photos.iter().filter(|(_, g)| g.is_none()).count();
    let pts: Vec<(PhotoId, LatLon)> = photos.iter().filter_map(|(id, g)| g.map(|g| (*id, g))).collect();
    let clusters: Vec<Value> = lcc_geo::cluster(&pts, zoom, cell)
        .into_iter()
        .map(|c| json!({"lat": c.centre.lat, "lon": c.centre.lon, "count": c.items.len(), "ids": c.items.iter().take(100).map(|i| i.0).collect::<Vec<_>>()}))
        .collect();
    let bounds = lcc_geo::mercator::fit(&pts.iter().map(|p| p.1).collect::<Vec<_>>(), 1000.0, 700.0);
    Ok(json!({
        "filter": filter.key(), "tagged": pts.len(), "untagged": untagged, "clusters": clusters,
        "fit": bounds.map(|(c, z)| json!({"lat": c.lat, "lon": c.lon, "zoom": z})),
    }))
}

fn read_track(p: &Value, c: &str) -> Result<lcc_geo::tracks::Track> {
    let (name, text) = match (str_param(p, "text"), str_param(p, "path")) {
        (Some(t), _) => ("track".to_string(), t.to_string()),
        (None, Some(path)) => {
            let meta = std::fs::metadata(path).map_err(|e| bad(c, format!("can't read {path}: {e}")))?;
            if meta.len() > 512 * 1024 * 1024 {
                return Err(bad(c, "the track file is larger than 512 MB"));
            }
            let t = std::fs::read_to_string(path).map_err(|e| bad(c, format!("can't read {path}: {e}")))?;
            let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (name, t)
        }
        (None, None) => return Err(bad(c, "missing `path` (a .gpx, .kml or .geojson file) or `text`")),
    };
    lcc_geo::tracks::parse(&name, &text).map_err(|e| bad(c, e.to_string()))
}

fn track_info(_s: &mut crate::Session, p: &Value) -> Result<Value> {
    let t = read_track(p, "map.track")?;
    let pts: Vec<LatLon> = t.all_points().collect();
    let fit = lcc_geo::mercator::fit(&pts, 1000.0, 700.0);
    let iso = |x: f64| format!("{}Z", lcc_catalog::dates::civil(x.floor() as i64));
    Ok(json!({
        "name": t.name, "points": t.points(), "segments": t.segments.len(), "timed": t.timed,
        "start": t.span.map(|s| iso(s.0)), "end": t.span.map(|s| iso(s.1)),
        "fit": fit.map(|(c, z)| json!({"lat": c.lat, "lon": c.lon, "zoom": z})),
    }))
}

/// The camera clock's offset from a photo taken at a known point of the track: the track's time
/// at the point nearest `lat, lon` vs. the photo's capture time.
fn track_offset(s: &mut crate::Session, p: &Value) -> Result<Value> {
    const C: &str = "map.trackOffset";
    let text = match (str_param(p, "gpx"), str_param(p, "path")) {
        (Some(t), _) => t.to_string(),
        (None, Some(path)) => std::fs::read_to_string(path).map_err(|e| bad(C, format!("can't read {path}: {e}")))?,
        (None, None) => return Err(bad(C, "missing `path` (a .gpx file) or `gpx`")),
    };
    let log = lcc_meta::parse_gpx(&text).map_err(|e| bad(C, e.to_string()))?;
    let id = p
        .get("id")
        .and_then(Value::as_u64)
        .map(PhotoId)
        .or_else(|| s.active())
        .ok_or_else(|| bad(C, "missing `id` (the photo taken at the known point)"))?;
    let ph = s.catalog.photo(id).ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
    let at = match (p.get("lat").and_then(Value::as_f64), p.get("lon").and_then(Value::as_f64)) {
        (Some(a), Some(b)) => LatLon::new(a, b),
        _ => ph.meta.gps.map(|(a, b)| LatLon::new(a, b)).ok_or_else(|| bad(C, "give `lat` and `lon` (or geotag the photo first)"))?,
    };
    let dt = ph.captured.as_deref().and_then(lcc_meta::DateTime::parse_iso).ok_or_else(|| bad(C, "the photo has no capture time"))?;
    // a year or a month alone has no time of day to compare with the track
    if !dt.is_full() {
        return Err(bad(C, "the photo's capture time is a year or month alone, with no time of day to compare with the track"));
    }
    let nearest = log
        .points
        .iter()
        .min_by(|a, b| {
            let da = lcc_geo::distance_m(at, LatLon::new(a.latitude, a.longitude));
            let db = lcc_geo::distance_m(at, LatLon::new(b.latitude, b.longitude));
            da.total_cmp(&db)
        })
        .ok_or_else(|| bad(C, "the track log has no timed points"))?;
    let local = dt.unix_seconds() + dt.offset_minutes.map_or(0, i64::from) * 60;
    // capture time as written on the camera (wall clock) minus the true UTC time = the zone offset
    let minutes = ((local as f64 - nearest.time) / 60.0).round() as i64;
    if minutes.abs() > 18 * 60 {
        return Err(bad(C, "the photo's time and the track are more than 18 hours apart: is it the right track?"));
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let offset = format!("{sign}{:02}:{:02}", minutes.abs() / 60, minutes.abs() % 60);
    Ok(json!({"offset": offset, "minutes": minutes, "distance": lcc_geo::distance_m(at, LatLon::new(nearest.latitude, nearest.longitude))}))
}

#[cfg(not(target_arch = "wasm32"))]
mod geocoding {
    use super::*;
    use crate::cmd::geocode::online::{self, Finder};
    use crate::cmd::geocode::{Apply, apply_places, geotagged, lookup_and_apply, max_distance_param, offline_names, parse_given, status_json};
    use lcc_geo::geocode::{Consent, GEONAMES_ATTRIBUTION, NOMINATIM_ATTRIBUTION, NOMINATIM_DEFAULT};

    /// The Map module's view of `metadata.placeNamesStatus` (the same answer, so the two cannot
    /// disagree) plus the online server's details.
    pub fn status(s: &mut crate::Session, p: &Value) -> Result<Value> {
        Ok(json!({
            "offline": status_json(s, p),
            "online": {"endpoint": NOMINATIM_DEFAULT, "attribution": NOMINATIM_ATTRIBUTION, "rateLimit": "1 request per second"},
        }))
    }

    /// The Map module's name for `metadata.downloadPlaceNames`: one download, in the background,
    /// always from GeoNames into `<settings>/geonames` (a caller-chosen folder or server is refused,
    /// #2575). `consent: true` stays required here, as the Map panel's opt-in.
    pub fn download(s: &mut crate::Session, p: &Value) -> Result<Value> {
        const C: &str = "map.geonamesDownload";
        if !bool_or(p, "consent", false) {
            return Err(bad(C, "downloading place names contacts download.geonames.org: pass `consent: true` (the user's opt-in)"));
        }
        if p.get("dataset").is_some() || p.get("base").is_some() {
            return Err(bad(C, "the place names always download from GeoNames into the settings folder: `dataset` and `base` are not accepted"));
        }
        s.execute("metadata.downloadPlaceNames", &json!({}))
    }

    /// `map.reverseGeocode`: the place lookups (offline, online) and the given places all end in the
    /// same fill as `metadata.reverseGeocode` ([`apply_places`]), so a typed field is never replaced
    /// without `overwrite` and a field the place lacks is never blanked.
    pub fn reverse(s: &mut crate::Session, p: &Value) -> Result<Value> {
        const C: &str = "map.reverseGeocode";
        let provider = str_param(p, "provider").unwrap_or("offline");
        if provider == "given" {
            return apply_given(s, p);
        }
        let overwrite = bool_or(p, "overwrite", false);
        let max_distance = max_distance_param(p, C)?;
        let dry_run = bool_or(p, "dryRun", false);
        let ids = s.targets(p)?;
        // `given` names its photos itself, so this command doesn't wait for a selection (`always`); the others do
        if ids.is_empty() {
            return Err(bad(C, "no photos selected: select some or pass `ids`"));
        }
        match provider {
            "offline" => {
                let todo = geotagged(s, &ids);
                if todo.is_empty() {
                    return Err(bad(C, "none of these photos has a GPS position"));
                }
                // the session's parsed place names, shared with metadata.reverseGeocode
                let g = offline_names(s, p, C)?;
                let apply = Apply { overwrite, max_distance, distance_known: true, dry_run, attribution: GEONAMES_ATTRIBUTION };
                lookup_and_apply(s, C, &apply, &todo, ids.len().saturating_sub(todo.len()), &mut |at| Ok(g.reverse(at)))
            }
            "online" => {
                if !bool_or(p, "consent", false) {
                    return Err(bad(C, "online reverse geocoding sends photo positions to a server: pass `consent: true` (the user's opt-in)"));
                }
                // the Map panel's Look Up sends the same photos by the same rule ([`online::batch`])
                let batch = online::batch(s, &ids, overwrite).map_err(|r| bad(C, r.to_string()))?;
                let mut finder =
                    Finder::new(str_param(p, "endpoint").unwrap_or(NOMINATIM_DEFAULT), Consent::Granted).map_err(|e| bad(C, e.to_string()))?;
                // an online place has no distance: `maxDistance` does not apply to it
                let apply = Apply { overwrite, max_distance: None, distance_known: false, dry_run, attribution: NOMINATIM_ATTRIBUTION };
                lookup_and_apply(s, C, &apply, &batch.todo, batch.not_looked, &mut |at| finder.find(at).map_err(|e| bad(C, e.to_string())))
            }
            other => Err(bad(C, format!("provider is offline|online|given, not `{other}`"))),
        }
    }

    /// `provider: "given"`: places looked up elsewhere (the UI's background lookups), applied as one
    /// step by the same fill as every other lookup: with `overwrite` a typed field is replaced by a
    /// given value, without it only empty fields are filled, and a key that is absent or empty never
    /// blanks a field. `stopped` (why the lookup that found them ended early) is echoed in the reply.
    fn apply_given(s: &mut crate::Session, p: &Value) -> Result<Value> {
        const C: &str = "map.reverseGeocode";
        let list = p
            .get("places")
            .and_then(Value::as_array)
            .ok_or_else(|| bad(C, "provider `given` needs `places: [{id, sublocation, city, state, country, countryCode}]`"))?;
        // an entry with no photo id, or a place with nothing in it, is not applied
        let places: Vec<_> = list.iter().filter_map(parse_given).collect();
        let unusable = list.len() - places.len();
        let apply = Apply {
            overwrite: bool_or(p, "overwrite", false),
            max_distance: None,
            distance_known: false,
            dry_run: bool_or(p, "dryRun", false),
            attribution: "",
        };
        let mut r = apply_places(s, &apply, places.len(), unusable, places)?;
        if let (Some(why), Some(m)) = (p.get("stopped").and_then(Value::as_str), r.as_object_mut()) {
            m.insert("stopped".into(), json!(why.chars().take(256).collect::<String>()));
        }
        Ok(r)
    }
}

pub fn specs() -> Vec<CommandSpec> {
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut v = vec![
        cmd!(query "map.pins", "Map Pins", [], None, "{zoom?: 0–20 (3), cellPx?: cluster cell in screen px (48), filter?: all|visible|tagged|untagged|location:<name> (visible: the same pins as tagged)} → {tagged, untagged, clusters: [{lat, lon, count, ids}], fit: {lat, lon, zoom}}: the photos in view (current source and filter) as map pins, grid-clustered for the zoom", always, pins),
        cmd!(
            "map.geotag",
            "Geotag",
            [],
            None,
            "{ids?, lat, lon} | {ids?, clear: true}: set (or remove) the GPS position of the photos; one undo step",
            has_selection,
            geotag
        ),
        cmd!(
            "map.clearLocationMetadata",
            "Delete All Location Metadata",
            [],
            None,
            "{ids?} → {photos, changed}: clear the GPS position and the place fields (sublocation, city, state, country, country code) of the photos; one undo step",
            has_selection,
            clear_location_metadata
        ),
        cmd!(query "map.locations", "Saved Locations", [], None, "{} → {locations: [{name, lat, lon, radius (m), private, photos, selected: how many of the selected photos are inside}]}", always, |s, _| Ok(locations_json(s))),
        cmd!(
            "map.saveLocation",
            "Save Location",
            [],
            None,
            "{name, lat, lon, radius?: metres (100), private?: bool (photos inside a private location are exported without GPS or location fields), rename?: old name}: create or change a saved location (undoable)",
            always,
            save_location
        ),
        cmd!("map.deleteLocation", "Delete Location", [], None, "{name}", always, delete_location),
        cmd!(query "map.track", "Track Info", [], None, "{path: .gpx|.kml|.geojson file | text} → {name, points, segments, timed, start, end, fit}: read a track log (Auto-Tag: photo.autoTagTracklog)", always, track_info),
        cmd!(query "map.trackOffset", "Track Time Offset", [], None, "{path | gpx, id?: photo (active), lat?, lon?: where it was taken (else its GPS)} → {offset: \"+HH:MM\", minutes, distance}: the camera clock's UTC offset from one photo at a known point of the track; pass it as photo.autoTagTracklog's offset", always, track_offset),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    v.extend([
        cmd!(query "map.geocodeStatus", "Reverse Geocoding Status", [], None, "{dataset?: folder} → {offline: {downloaded, bytes, path, downloading, lastDownload, lastError, notes, attribution, source}, online: {endpoint, attribution, rateLimit}}: `offline` is metadata.placeNamesStatus", always, geocoding::status),
        cmd!("map.geonamesDownload", "Download Place Names", [], None, "{consent: true (contacts download.geonames.org)} → {started, path, attribution}: starts metadata.downloadPlaceNames (background, cancellable, always into the settings folder); the offline GeoNames cities list (CC-BY 4.0) for reverse geocoding", always, geocoding::download),
        cmd!(
            "map.reverseGeocode",
            "Reverse Geocode",
            [],
            None,
            "{ids?, provider?: offline (default; needs map.geonamesDownload) | online (Nominatim-compatible, needs consent: true; at most 500 photos with something to fill per call, else refused) | given (with places: [{id, sublocation, city, state, country, countryCode}], stopped?: text echoed back; needs no selection), endpoint?, overwrite?: bool (also replace place fields that already have text; default false: only empty ones are filled), maxDistance?: metres (offline only: past this distance from the town found, City is left empty and the town is given as nearestCity), dataset?: folder (offline place names), dryRun?} → {looked, found, changed, skipped, photos: [{id, place: {sublocation, city, state, country, iso, distance? (whole metres, offline only)}, nearestCity?}], attribution?, stopped?}: fills Sublocation/City/State/Country from GPS with the same rules as metadata.reverseGeocode (a value the place lacks never blanks a field); one undo step. `looked` photos were looked up, `found` of them had a place, `changed` of those had a field filled; `skipped` is every other photo the call was about (looked + skipped = the photos asked about): photos with no position, gone, or (online) with nothing left to fill (sent nowhere), places with nothing in them, and the photos not reached after `stopped`. `stopped` says why an online run ended early (the places found before it are still applied); an online run where every photo is already complete asks nobody and returns looked 0",
            always,
            geocoding::reverse
        ),
    ]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;

    fn session_with(n: usize) -> (Session, Vec<PhotoId>) {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        assert!(ids.len() >= n);
        (s, ids)
    }

    #[test]
    fn geotag_pins_locations_clear_and_undo() {
        // clear location metadata one undo and hostile input
        {
            let (mut s, ids) = session_with(3);
            s.execute("map.geotag", &json!({"ids": [ids[0].0, ids[1].0], "lat": 48.8, "lon": 2.3})).unwrap();
            let mut m = s.catalog.photo(ids[0]).unwrap().meta.clone();
            m.city = "Paris".into();
            m.country = "France".into();
            m.country_code = "FR".into();
            m.location = "Louvre".into();
            m.state = "IDF".into();
            s.commit("t", Op::SetMeta { id: ids[0], meta: Box::new(m) }).unwrap();
            let r = s.execute("map.clearLocationMetadata", &json!({"ids": [ids[0].0, ids[1].0, ids[2].0]})).unwrap();
            assert!(r["changed"].as_u64() >= Some(2), "{r}");
            let m = &s.catalog.photo(ids[0]).unwrap().meta;
            assert!(
                m.gps.is_none()
                    && m.city.is_empty()
                    && m.country.is_empty()
                    && m.country_code.is_empty()
                    && m.location.is_empty()
                    && m.state.is_empty()
            );
            s.undo_step().unwrap();
            let m = &s.catalog.photo(ids[0]).unwrap().meta;
            assert!(m.gps.is_some() && m.city == "Paris" && m.country_code == "FR");
            assert!(s.catalog.photo(ids[1]).unwrap().meta.gps.is_some(), "one undo restores both photos");
            // hostile input: errors, never panics
            assert!(s.execute("map.clearLocationMetadata", &json!({"ids": []})).is_err());
            let _ = s.execute("map.clearLocationMetadata", &json!({"ids": [999_999, "x", null, -1]}));
            let _ = s.execute("map.clearLocationMetadata", &json!({"ids": 5}));
        }
        // geotag pins locations and undo
        {
            let (mut s, ids) = session_with(4);
            let r = s.execute("map.geotag", &json!({"ids": [ids[0].0, ids[1].0], "lat": 48.8566, "lon": 2.3522})).unwrap();
            assert_eq!(r["changed"], 2);
            s.execute("map.geotag", &json!({"ids": [ids[2].0], "lat": 51.5, "lon": -0.12})).unwrap();
            let pins = s.execute("map.pins", &json!({"zoom": 4})).unwrap();
            assert_eq!(pins["tagged"], 3);
            assert_eq!(pins["clusters"].as_array().unwrap().len(), 2);
            let near = s.execute("map.pins", &json!({"zoom": 4, "filter": "untagged"})).unwrap();
            assert_eq!((near["tagged"].as_u64(), near["untagged"].as_u64()), (Some(0), Some(ids.len() as u64 - 3)));

            s.execute("map.saveLocation", &json!({"name": "Paris", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
            let l = s.execute("map.locations", &json!({})).unwrap();
            assert_eq!(l["locations"][0]["photos"], 2);
            // `selected` counts the selected photos inside: one of these two is in Paris, then both
            let before = s.selection.ids.clone();
            s.selection.ids = vec![ids[0], ids[2]];
            assert_eq!(s.execute("map.locations", &json!({})).unwrap()["locations"][0]["selected"], 1);
            s.selection.ids = vec![ids[0], ids[1]];
            assert_eq!(s.execute("map.locations", &json!({})).unwrap()["locations"][0]["selected"], 2);
            s.selection.ids = before;
            let inside = s.execute("map.pins", &json!({"filter": "location:paris"})).unwrap();
            assert_eq!(inside["tagged"], 2);
            assert!(s.catalog.is_private_location((48.8566, 2.3522)));
            // rename keeps it one location
            s.execute("map.saveLocation", &json!({"name": "Home", "rename": "Paris"})).unwrap();
            let l = s.execute("map.locations", &json!({})).unwrap();
            assert_eq!((l["locations"].as_array().unwrap().len(), l["locations"][0]["name"].as_str()), (1, Some("Home")));
            s.execute("edit.undo", &json!({})).unwrap();
            assert!(s.catalog.saved_location("Paris").is_some());
            s.execute("map.deleteLocation", &json!({"name": "paris"})).unwrap();
            assert!(s.execute("map.deleteLocation", &json!({"name": "paris"})).is_err());

            // bad input is an error, never a panic
            assert!(s.execute("map.geotag", &json!({"ids": [ids[0].0], "lat": 91, "lon": 0})).is_err());
            assert!(s.execute("map.geotag", &json!({"ids": [ids[0].0]})).is_err());
            assert!(s.execute("map.saveLocation", &json!({"name": "x", "lat": 0, "lon": 0, "radius": -1})).is_err());
            assert!(s.execute("map.pins", &json!({"filter": "bogus"})).is_err());
            s.execute("map.geotag", &json!({"ids": [ids[0].0], "clear": true})).unwrap();
            assert!(s.catalog.photo(ids[0]).unwrap().meta.gps.is_none());
        }
    }

    /// Fork #783: the filmstrip's list follows the Location Filter; Visible on Map keeps the photos
    /// inside the view, across the antimeridian too.
    #[test]
    fn in_view_follows_the_location_filter() {
        let (mut s, ids) = session_with(3);
        s.execute("map.geotag", &json!({"ids": [ids[0].0], "lat": 48.8566, "lon": 2.3522})).unwrap();
        s.execute("map.geotag", &json!({"ids": [ids[1].0], "lat": -17.7, "lon": 178.0})).unwrap();
        let n = ids.len();
        assert_eq!(in_view(&mut s, &LocationFilter::All, None).len(), n);
        assert_eq!(in_view(&mut s, &LocationFilter::Tagged, None), vec![ids[0], ids[1]]);
        assert_eq!(in_view(&mut s, &LocationFilter::Untagged, None).len(), n - 2);
        assert_eq!(in_view(&mut s, &LocationFilter::Visible, None), vec![ids[0], ids[1]]);
        let paris = Bounds { south: 48.0, north: 49.0, west: 2.0, east: 3.0 };
        assert_eq!(in_view(&mut s, &LocationFilter::Visible, Some(paris)), vec![ids[0]]);
        let pacific = Bounds { south: -30.0, north: 0.0, west: 170.0, east: -170.0 };
        assert_eq!(in_view(&mut s, &LocationFilter::Visible, Some(pacific)), vec![ids[1]]);
        assert_eq!(in_view(&mut s, &LocationFilter::Visible, Some(Bounds::WORLD)), vec![ids[0], ids[1]]);
        assert_eq!(LocationFilter::parse("visible").map(|f| f.key()), Some("visible".into()));
        assert_eq!(LocationFilter::parse("none"), Some(LocationFilter::All));
        assert_eq!(s.execute("map.pins", &json!({"filter": "visible"})).unwrap()["tagged"], 2);
    }

    #[test]
    fn track_offset_and_info() {
        let (mut s, ids) = session_with(1);
        let gpx = r#"<gpx><trk><trkseg><trkpt lat="48.0" lon="11.0"><time>2024-05-01T10:00:00Z</time></trkpt>
            <trkpt lat="48.1" lon="11.1"><time>2024-05-01T11:00:00Z</time></trkpt></trkseg></trk></gpx>"#;
        s.commit("t", Op::SetCaptured { id: ids[0], captured: Some("2024-05-01T13:00:00".into()) }).unwrap();
        let r = s.execute("map.trackOffset", &json!({"gpx": gpx, "id": ids[0].0, "lat": 48.1, "lon": 11.1})).unwrap();
        assert_eq!(r["offset"], "+02:00");
        // a year or a month alone has no time of day: an error that says so, not an offset from midnight on the 1st
        s.commit("t", Op::SetCaptured { id: ids[0], captured: Some("2024-05".into()) }).unwrap();
        let e = s.execute("map.trackOffset", &json!({"gpx": gpx, "id": ids[0].0, "lat": 48.1, "lon": 11.1})).unwrap_err();
        assert!(e.to_string().contains("year or month alone"), "{e}");
        let t = s.execute("map.track", &json!({"text": gpx})).unwrap();
        assert_eq!((t["points"].as_u64(), t["timed"].as_bool()), (Some(2), Some(true)));
        assert!(s.execute("map.track", &json!({"text": "nope"})).is_err());
    }

    #[test]
    fn reverse_geocode_offline_given_and_consent() {
        // reverse geocode offline and consent
        {
            let (mut s, ids) = session_with(2);
            s.execute("map.geotag", &json!({"ids": [ids[0].0], "lat": 48.86, "lon": 2.34})).unwrap();
            let dir = lcc_testkit::TempDir::new("lcc-engine-geonames");
            std::fs::write(dir.join("cities15000.txt"), "1\tParis\tParis\t\t48.85341\t2.3488\tP\tPPLC\tFR\t\t11\n").unwrap();
            std::fs::write(dir.join("countryInfo.txt"), "FR\tFRA\t250\tFR\tFrance\n").unwrap();
            let d = dir.to_string_lossy().to_string();
            s.execute("map.geotag", &json!({"ids": [ids[1].0], "clear": true})).unwrap();
            let r = s.execute("map.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0], "dataset": d, "overwrite": true})).unwrap();
            assert_eq!(r["found"], 1);
            let m = &s.catalog.photo(ids[0]).unwrap().meta;
            assert_eq!((m.city.as_str(), m.country.as_str(), m.country_code.as_str()), ("Paris", "France", "FR"));
            // online without consent: refused before anything is sent
            let e = s.execute("map.reverseGeocode", &json!({"ids": [ids[0].0], "provider": "online", "overwrite": true})).unwrap_err();
            assert!(e.to_string().contains("consent"), "{e}");
            assert!(s.execute("map.geonamesDownload", &json!({"dataset": d})).is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }
        // reverse geocode given applies country code
        // The UI's background online lookups come back as `provider: "given"`; their ISO country code
        // lands in the catalog like the place names (issue #784).
        {
            let (mut s, ids) = session_with(1);
            s.execute("map.geotag", &json!({"ids": [ids[0].0], "lat": 48.86, "lon": 2.34})).unwrap();
            let r = s
                .execute(
                    "map.reverseGeocode",
                    &json!({"provider": "given", "overwrite": true, "places": [{"id": ids[0].0, "sublocation": "Louvre", "city": "Paris", "state": "Île-de-France", "country": "France", "countryCode": "FR"}]}),
                )
                .unwrap();
            assert_eq!(r["changed"], 1);
            let m = &s.catalog.photo(ids[0]).unwrap().meta;
            assert_eq!((m.location.as_str(), m.city.as_str(), m.country.as_str(), m.country_code.as_str()), ("Louvre", "Paris", "France", "FR"));
        }
    }

    fn set_place(s: &mut Session, id: PhotoId, gps: Option<(f64, f64)>, fields: [&str; 5]) {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.gps = gps;
        [meta.location, meta.city, meta.state, meta.country, meta.country_code] = fields.map(String::from);
        s.commit("test", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }

    fn fields(s: &Session, id: PhotoId) -> [String; 5] {
        let m = &s.catalog.photo(id).unwrap().meta;
        [m.location.clone(), m.city.clone(), m.state.clone(), m.country.clone(), m.country_code.clone()]
    }

    /// Issue review #2198: `provider: "given"` wrote "" over every field the place lacked and ignored `overwrite`, so the Map
    /// panel's online lookup replaced typed text. It fills like every other lookup now.
    #[test]
    fn given_places_fill_empty_fields_and_replace_typed_ones_only_with_overwrite() {
        let (mut s, ids) = session_with(2);
        set_place(&mut s, ids[0], Some((48.86, 2.34)), ["Louvre", "Typed City", "", "", ""]);
        let place = json!({"id": ids[0].0, "city": "Paris", "state": "Île-de-France", "country": "France", "countryCode": "FR"});
        // without overwrite: the typed City stays, the empty fields fill, the typed Sublocation (absent from the place) is not blanked
        let r = s.execute("map.reverseGeocode", &json!({"provider": "given", "places": [place]})).unwrap();
        assert_eq!(r["changed"], 1, "{r}");
        assert_eq!(fields(&s, ids[0]), ["Louvre", "Typed City", "Île-de-France", "France", "FR"].map(String::from));
        // with overwrite the given values replace typed ones, but a key the place lacks still blanks nothing
        s.execute("map.reverseGeocode", &json!({"provider": "given", "overwrite": true, "places": [place]})).unwrap();
        assert_eq!(fields(&s, ids[0]), ["Louvre", "Paris", "Île-de-France", "France", "FR"].map(String::from));
        // an empty place, a null, a number for a text: nothing changes and nothing panics
        let r = s
            .execute(
                "map.reverseGeocode",
                &json!({"provider": "given", "overwrite": true, "places": [{"id": ids[0].0}, {"id": ids[0].0, "city": null, "state": 7}, {"id": "x"}, {"city": "No id"}, 5, null, {"id": 999_999, "city": "Gone"}]}),
            )
            .unwrap();
        assert_eq!(
            (r["changed"].as_u64(), r["found"].as_u64(), r["skipped"].as_u64()),
            (Some(0), Some(0), Some(7)),
            "every entry that was not applied is counted: no id (4), nothing in the place (2), a photo that is gone (1): {r}"
        );
        assert_eq!(r["looked"], 0, "the gone photo was not looked up either: {r}");
        assert_eq!(fields(&s, ids[0]), ["Louvre", "Paris", "Île-de-France", "France", "FR"].map(String::from));
        // a huge value is cut, not stored whole
        let long = "x".repeat(100_000);
        s.execute("map.reverseGeocode", &json!({"provider": "given", "overwrite": true, "places": [{"id": ids[0].0, "city": long}]})).unwrap();
        assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city.chars().count(), 256);
        // dry run changes nothing
        let before = fields(&s, ids[0]);
        s.execute(
            "map.reverseGeocode",
            &json!({"provider": "given", "overwrite": true, "dryRun": true, "places": [{"id": ids[0].0, "city": "Elsewhere"}]}),
        )
        .unwrap();
        assert_eq!(fields(&s, ids[0]), before);
        // no places at all is an error
        assert!(s.execute("map.reverseGeocode", &json!({"provider": "given"})).is_err());
    }

    /// A Nominatim-like server: reply `n` of `replies` (status, body) answers request `n` (the last one repeats); returns its
    /// base URL (`…/reverse`) and the number of requests it has had.
    fn nominatim(replies: Vec<(u16, String)>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let count = hits.clone();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut r = BufReader::new(c.try_clone().unwrap());
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                let n = count.fetch_add(1, Ordering::SeqCst);
                let (status, body) = replies.get(n).or(replies.last()).cloned().unwrap_or((500, String::new()));
                let _ = c.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (format!("http://127.0.0.1:{port}/reverse"), hits)
    }

    const NOMINATIM_PLACE: &str = r#"{"address": {"suburb": "Sub", "city": "Other", "state": "S", "country": "C", "country_code": "fr"}}"#;

    /// The online lookup: a photo with nothing left to fill sends no position, typed text stays without `overwrite`, an
    /// online place carries no distance (it used to report a 0 that meant nothing), and `maxDistance` doesn't apply to it.
    #[test]
    fn online_lookup_skips_complete_photos_keeps_typed_text_and_reports_no_distance() {
        let (mut s, ids) = session_with(3);
        set_place(&mut s, ids[0], Some((10.0, 10.0)), ["a", "b", "c", "d", "e"]);
        set_place(&mut s, ids[1], Some((20.0, 20.0)), ["", "Typed", "", "", ""]);
        set_place(&mut s, ids[2], None, ["", "", "", "", ""]);
        let (endpoint, hits) = nominatim(vec![(200, NOMINATIM_PLACE.into())]);
        let p = json!({"ids": [ids[0].0, ids[1].0, ids[2].0], "provider": "online", "consent": true, "endpoint": endpoint, "maxDistance": 1});
        let r = s.execute("map.reverseGeocode", &p).unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "only the photo with something to fill was sent: {r}");
        assert_eq!(
            (r["looked"].as_u64(), r["found"].as_u64(), r["changed"].as_u64(), r["skipped"].as_u64()),
            (Some(1), Some(1), Some(1), Some(2)),
            "the complete photo (sent nowhere) and the one without a position are both skipped: {r}"
        );
        assert_eq!(fields(&s, ids[0]), ["a", "b", "c", "d", "e"].map(String::from), "a complete photo is untouched");
        assert_eq!(fields(&s, ids[1]), ["Sub", "Typed", "S", "C", "FR"].map(String::from), "typed text stays, the rest fills");
        assert!(r["photos"][0]["place"].get("distance").is_none(), "{r}");
        assert!(r["photos"][0].get("nearestCity").is_none(), "maxDistance is for the offline names: {r}");
    }

    /// A server that fails after answering once: the place it did give is applied, and the reply says why it stopped.
    #[test]
    fn an_online_lookup_that_fails_midway_keeps_what_it_found() {
        let (mut s, ids) = session_with(2);
        set_place(&mut s, ids[0], Some((10.0, 10.0)), ["", "", "", "", ""]);
        set_place(&mut s, ids[1], Some((20.0, 20.0)), ["", "", "", "", ""]);
        let (endpoint, _) = nominatim(vec![(200, NOMINATIM_PLACE.into()), (500, "{}".into())]);
        let r = s
            .execute("map.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0], "provider": "online", "consent": true, "endpoint": endpoint}))
            .unwrap();
        assert_eq!((r["looked"].as_u64(), r["changed"].as_u64()), (Some(2), Some(1)), "{r}");
        assert!(r["stopped"].is_string(), "{r}");
        assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city, "Other");
        assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "");
    }

    /// `online::batch` is the one rule for which photos an online lookup sends, for the command and the Map panel's Look Up:
    /// the cap is on the photos sent (500 is allowed, 501 is refused) and photos with nothing left to fill don't count
    /// towards it; a photo repeated in `ids` is a photo asked about again.
    #[test]
    fn the_online_batch_caps_what_is_sent_not_what_is_asked_about() {
        use crate::cmd::geocode::online::{LIMIT, Refusal, batch};
        let (mut s, ids) = session_with(3);
        set_place(&mut s, ids[0], Some((10.0, 10.0)), ["", "", "", "", ""]);
        set_place(&mut s, ids[1], Some((20.0, 20.0)), ["a", "b", "c", "d", "e"]);
        set_place(&mut s, ids[2], None, ["", "", "", "", ""]);
        assert_eq!(LIMIT, 500, "the documented cap");
        let ask = |n_needy: usize, n_complete: usize, n_untagged: usize| {
            let mut v = vec![ids[0]; n_needy];
            v.extend(vec![ids[1]; n_complete]);
            v.extend(vec![ids[2]; n_untagged]);
            v
        };
        for (needy, outcome) in [(499, true), (500, true), (501, false)] {
            let r = batch(&s, &ask(needy, 0, 0), false);
            assert_eq!(r.is_ok(), outcome, "{needy} photos to fill");
            if !outcome {
                assert_eq!(r.unwrap_err(), Refusal::TooMany);
            }
        }
        // photos that are complete (or have no position) are not sent, so they don't count: 500 + 700 other photos is fine
        let b = batch(&s, &ask(500, 600, 100), false).unwrap();
        assert_eq!((b.todo.len(), b.not_looked), (500, 700), "the other photos are counted as not looked up");
        // with overwrite a complete photo is sent, so it counts
        assert_eq!(batch(&s, &ask(500, 1, 0), true).unwrap_err(), Refusal::TooMany);
        assert_eq!(batch(&s, &ask(499, 1, 0), true).unwrap().todo.len(), 500);
        // nothing with a position at all is its own refusal; positions that are all complete is not
        assert_eq!(batch(&s, &ask(0, 0, 3), false).unwrap_err(), Refusal::NoPosition);
        assert_eq!(batch(&s, &[], false).unwrap_err(), Refusal::NoPosition);
        let b = batch(&s, &ask(0, 2, 1), false).unwrap();
        assert_eq!((b.todo.len(), b.not_looked), (0, 3));
        // the same limit holds through the command, before anything is sent
        let (endpoint, hits) = nominatim(vec![(200, NOMINATIM_PLACE.into())]);
        let many: Vec<u64> = ask(501, 0, 0).iter().map(|i| i.0).collect();
        let e = s.execute("map.reverseGeocode", &json!({"ids": many, "provider": "online", "consent": true, "endpoint": endpoint})).unwrap_err();
        assert!(e.to_string().contains("500"), "{e}");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was sent");
    }

    /// An online lookup of photos that are all complete sends nothing and is an answer, not an error: looked 0, every photo
    /// skipped (offline gives an error only for photos with no position at all).
    #[test]
    fn an_online_lookup_of_complete_photos_asks_nobody_and_counts_them_skipped() {
        let (mut s, ids) = session_with(2);
        set_place(&mut s, ids[0], Some((10.0, 10.0)), ["a", "b", "c", "d", "e"]);
        set_place(&mut s, ids[1], Some((11.0, 10.0)), ["a", "b", "c", "d", "e"]);
        let (endpoint, hits) = nominatim(vec![(200, NOMINATIM_PLACE.into())]);
        let r = s
            .execute("map.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0], "provider": "online", "consent": true, "endpoint": endpoint}))
            .unwrap();
        assert_eq!(
            (r["looked"].as_u64(), r["found"].as_u64(), r["changed"].as_u64(), r["skipped"].as_u64()),
            (Some(0), Some(0), Some(0), Some(2)),
            "{r}"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// `looked + skipped` is every photo the call was about, whichever provider: the counts are a partition, so a caller that
    /// reads the spec can reconcile them with what it asked for.
    #[test]
    fn looked_and_skipped_add_up_to_the_photos_asked_about_for_every_provider() {
        let (mut s, ids) = session_with(4);
        set_place(&mut s, ids[0], Some((10.0, 10.0)), ["", "", "", "", ""]);
        set_place(&mut s, ids[1], Some((20.0, 20.0)), ["a", "b", "c", "d", "e"]);
        set_place(&mut s, ids[2], None, ["", "", "", "", ""]);
        let asked = json!([ids[0].0, ids[1].0, ids[2].0, 999_999]);
        let total = 4;
        let sum = |r: &Value| r["looked"].as_u64().unwrap() + r["skipped"].as_u64().unwrap();
        // online: the complete photo, the one without a position and the one that is gone are skipped
        let (endpoint, _) = nominatim(vec![(200, NOMINATIM_PLACE.into())]);
        let r = s.execute("map.reverseGeocode", &json!({"ids": asked, "provider": "online", "consent": true, "endpoint": endpoint})).unwrap();
        assert_eq!((r["looked"].as_u64(), sum(&r)), (Some(1), total), "online: {r}");
        // offline: the complete photo is looked up (the names are local, nothing is sent), the other two are skipped
        let dir = lcc_testkit::TempDir::new("lcc-engine-geonames-sum");
        std::fs::write(dir.join("cities15000.txt"), "1\tTown\tTown\t\t10.0\t10.0\tP\tPPL\tFR\t\t11\n").unwrap();
        let r = s.execute("map.reverseGeocode", &json!({"ids": asked, "dataset": dir.to_string_lossy(), "dryRun": true})).unwrap();
        assert_eq!((r["looked"].as_u64(), sum(&r)), (Some(2), total), "offline: {r}");
        // given: an entry with no id, an empty place and a gone photo are skipped, never looked
        let places = json!([{"id": ids[0].0, "city": "A"}, {"city": "no id"}, {"id": ids[1].0}, {"id": 999_999, "city": "Gone"}]);
        let r = s.execute("map.reverseGeocode", &json!({"provider": "given", "places": places, "dryRun": true})).unwrap();
        assert_eq!((r["looked"].as_u64(), r["found"].as_u64(), sum(&r)), (Some(1), Some(1), 4), "given: {r}");
        // after a stop, the photos not reached are skipped too
        let (endpoint, _) = nominatim(vec![(200, NOMINATIM_PLACE.into()), (500, "{}".into())]);
        set_place(&mut s, ids[1], Some((30.0, 30.0)), ["", "", "", "", ""]);
        set_place(&mut s, ids[3], Some((40.0, 40.0)), ["", "", "", "", ""]);
        let ask = json!([ids[0].0, ids[1].0, ids[3].0]);
        let r = s.execute("map.reverseGeocode", &json!({"ids": ask, "provider": "online", "consent": true, "endpoint": endpoint})).unwrap();
        assert!(r["stopped"].is_string(), "{r}");
        assert_eq!((r["looked"].as_u64(), r["skipped"].as_u64(), sum(&r)), (Some(2), Some(1), 3), "stopped: {r}");
    }

    /// `provider: "given"` names its photos in `places`, so an empty selection does not stop it (the Map panel applies its
    /// background lookup after the selection may have changed); the providers that look photos up still need some, with the
    /// reason said. `stopped` comes back in the reply.
    #[test]
    fn given_places_need_no_selection_and_the_other_providers_say_what_is_missing() {
        let (mut s, ids) = session_with(1);
        set_place(&mut s, ids[0], Some((10.0, 10.0)), ["", "", "", "", ""]);
        s.selection.ids.clear();
        s.selection.active = None;
        let r = s
            .execute(
                "map.reverseGeocode",
                &json!({"provider": "given", "stopped": "the server said no", "places": [{"id": ids[0].0, "city": "Town"}]}),
            )
            .unwrap();
        assert_eq!((r["changed"].as_u64(), r["stopped"].as_str()), (Some(1), Some("the server said no")), "{r}");
        assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city, "Town");
        for p in [json!({}), json!({"provider": "online", "consent": true})] {
            let e = s.execute("map.reverseGeocode", &p).unwrap_err().to_string();
            assert!(e.contains("no photos selected"), "{p}: {e}");
        }
        // metadata.reverseGeocode (a menu command) still waits for a selection, unless the call names its photos
        assert!(s.execute("metadata.reverseGeocode", &json!({})).is_err());
        let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": "/nonexistent-geonames-folder"})).unwrap_err().to_string();
        assert!(e.contains("download"), "named photos reach the command: {e}");
    }

    /// Issue #2575: the Map module's name for the download refuses a chosen folder or server too (the refusal was untested:
    /// its only test passed no `consent` and so never reached it), and still needs the opt-in.
    #[test]
    fn the_map_modules_download_refuses_a_chosen_folder_or_server_and_needs_consent() {
        let mut s = Session::with_demo();
        let dir = std::env::temp_dir().join(format!("lcc-map-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for p in [json!({"consent": true, "dataset": dir}), json!({"consent": true, "base": "https://example.com/"})] {
            let e = s.execute("map.geonamesDownload", &p).unwrap_err().to_string();
            assert!(e.contains("not accepted"), "{p}: {e}");
        }
        let e = s.execute("map.geonamesDownload", &json!({})).unwrap_err().to_string();
        assert!(e.contains("consent"), "{e}");
        assert!(!s.place_names.downloading() && s.activity.list().is_empty(), "nothing started");
        assert!(!dir.exists(), "nothing written");
    }

    #[test]
    fn private_locations_strip_gps_on_export() {
        // private locations strip gps on export
        {
            use crate::export::{ExportOptions, export_metadata};
            use lcc_catalog::{Catalog, Photo, Source};
            let mut c = Catalog::new();
            c.apply(Op::SetSavedLocation { name: "Home".into(), location: Some(SavedLocation::new("Home", 48.85, 2.35, 500.0, true).unwrap()) })
                .unwrap();
            let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
            p.meta.gps = Some((48.851, 2.351));
            p.meta.city = "Paris".into();
            let m = export_metadata(&p, &c, &ExportOptions::default()).unwrap();
            assert!(m.gps.is_none() && m.city.is_none());
            p.meta.gps = Some((45.0, 2.35));
            let m = export_metadata(&p, &c, &ExportOptions::default()).unwrap();
            assert!(m.gps.is_some() && m.city.as_deref() == Some("Paris"));
        }
        // private location photo exports a file without location
        // A photo inside a private saved location is exported without GPS or location fields; one
        // outside keeps them.
        // End to end: the JPEG file a rendered export writes carries GPS and place names for a photo
        // outside every private location, and none for one inside a private location.
        {
            use crate::export::{ExportOptions, export_photo};
            let (mut s, ids) = session_with(2);
            s.execute("map.geotag", &json!({"ids": [ids[0].0], "lat": 48.8566, "lon": 2.3522})).unwrap();
            s.execute("map.geotag", &json!({"ids": [ids[1].0], "lat": 51.5, "lon": -0.12})).unwrap();
            s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 500, "private": true})).unwrap();
            let o = ExportOptions { resize: Some(crate::export::Resize::long_edge(256)), ..ExportOptions::default() };
            let inside = export_photo(&mut s, ids[0], &o, 1).unwrap();
            let outside = export_photo(&mut s, ids[1], &o, 2).unwrap();
            assert!(lcc_meta::extract(&outside.contents().unwrap()).gps.is_some(), "a public photo keeps its GPS");
            let m = lcc_meta::extract(&inside.contents().unwrap());
            assert!(m.gps.is_none(), "GPS stripped inside a private location");
            assert!(!String::from_utf8_lossy(&inside.contents().unwrap()).contains("48.85"), "no coordinates anywhere in the file");
            // not private any more: the same photo exports with its location
            s.execute("map.saveLocation", &json!({"name": "Home", "private": false})).unwrap();
            assert!(lcc_meta::extract(&export_photo(&mut s, ids[0], &o, 3).unwrap().into_contents().unwrap()).gps.is_some());
        }
        // private locations strip gps from original and dng exports
        // A private location also holds for Original (sidecar; an original embedding GPS is
        // refused) and DNG exports.
        {
            use crate::export::{ExportOptions, export_photo};
            let dir = crate::tests_xmp::temp_dir("map-private-orig");
            let raw = dir.join("Raw.dng");
            std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
            let mut s = Session::new().with_fs();
            s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
            let id = s.catalog.photos().next().unwrap().id;
            s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [48.851, 2.351]})).unwrap();
            s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.85, "lon": 2.35, "radius": 500, "private": true})).unwrap();
            let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "original"})), 1).unwrap();
            let side = lcc_meta::parse_xmp(std::str::from_utf8(&e.sidecars[0].1).unwrap()).unwrap().metadata;
            assert!(side.gps.is_none(), "{side:?}");
            let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "dng"})), 1).unwrap();
            assert!(lcc_meta::extract(&e.contents().unwrap()).gps.is_none());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
