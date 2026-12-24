//! Reverse geocoding (issue #582): fill City / State / Country from a photo's GPS position, offline, with the
//! GeoNames place names ([`lcc_geo::geocode`], shared with the Map module's `map.reverseGeocode`). The place names (CC-BY 4.0) are not shipped with the app: the user
//! downloads them once (`metadata.downloadPlaceNames`, ~3 MB from download.geonames.org) into the settings folder;
//! after that every lookup is local and no position ever leaves the machine.
//!
//! Sources: GeoNames dump readme (prose); own design.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use lcc_catalog::{Meta, Op, PhotoId};
use lcc_geo::LatLon;
use lcc_geo::geocode::{GEONAMES_ATTRIBUTION, GEONAMES_FILES, GeoNames, GeoNamesCache, Place};

use super::{CommandSpec, always, bad, bool_or, cmd, has_selection, str_param};
use crate::activity::Cancel;
use crate::{Result, Session};

/// Where the place names live: `dataset` (a folder) or `<settings>/geonames`. The one rule for every
/// command that reads them (`metadata.*` and `map.*`); a download never takes `dataset` (#2575).
pub(crate) fn dataset_dir(p: &Value) -> Option<PathBuf> {
    str_param(p, "dataset").map(PathBuf::from).or_else(|| crate::config::config_dir().map(|d| d.join("geonames")))
}

/// How a place-names download ended.
#[derive(Clone, Debug, PartialEq)]
pub enum DownloadOutcome {
    /// Done: this many places.
    Done(usize),
    /// Failed, in words the user can act on.
    Failed(String),
    Cancelled,
}

/// Something a finished download has to say beyond "done" (a closed list: the UI words each one itself).
#[derive(Clone, Debug, PartialEq)]
pub enum DownloadNote {
    /// An optional file (state names, country names) could not be fetched or was not text; the
    /// download still finished, so states stay blank and countries show as ISO codes until it is repeated.
    OptionalFileFailed { file: String, why: String },
    /// A list ran into its entry cap: the places or names past it are not in the index.
    Truncated,
    /// This many lines of the files could not be read and were left out.
    SkippedLines(usize),
}

impl DownloadNote {
    /// The note's `kind` in the status reply (`metadata.placeNamesStatus`, `map.geocodeStatus`): the one
    /// spelling of each, so the reply and the tests that pin it cannot drift apart. The app reads the typed
    /// notes ([`PlaceNames::notes`]), never this text.
    pub fn kind(&self) -> &'static str {
        match self {
            DownloadNote::OptionalFileFailed { .. } => "optionalFileFailed",
            DownloadNote::Truncated => "truncated",
            DownloadNote::SkippedLines(_) => "skippedLines",
        }
    }

    pub(crate) fn json(&self) -> Value {
        match self {
            DownloadNote::OptionalFileFailed { file, why } => json!({"kind": self.kind(), "file": file, "why": why}),
            DownloadNote::Truncated => json!({"kind": self.kind()}),
            DownloadNote::SkippedLines(n) => json!({"kind": self.kind(), "count": n}),
        }
    }
}

#[derive(Default)]
struct DownloadShared {
    running: bool,
    last: Option<DownloadOutcome>,
    /// What the last download that finished had to say ([`DownloadNote`]); empty after a failure.
    notes: Vec<DownloadNote>,
    /// The last outcome, until the UI has shown it ([`PlaceNames::take_outcome`]).
    unreported: Option<DownloadOutcome>,
}

/// The session's place names: the parsed gazetteer (kept while its file is unchanged) and the download state.
#[derive(Default)]
pub struct PlaceNames {
    shared: Arc<Mutex<DownloadShared>>,
    /// The parsed names of the last folder asked for, kept while its files are unchanged.
    cache: GeoNamesCache,
    /// (folder, server) a download goes to instead of `<settings>/geonames` and GeoNames. Only
    /// tests set it: no command can, so a client never chooses where the files land (#2575).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) download_to: Option<(PathBuf, String)>,
}

impl PlaceNames {
    fn lock(&self) -> std::sync::MutexGuard<'_, DownloadShared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A download that ended since the last call (the UI shows it once: an error stays readable as a toast).
    pub fn take_outcome(&self) -> Option<DownloadOutcome> {
        self.lock().unreported.take()
    }

    pub fn downloading(&self) -> bool {
        self.lock().running
    }

    /// What the last download that finished had to say (empty after a failure or before any download).
    pub fn notes(&self) -> Vec<DownloadNote> {
        self.lock().notes.clone()
    }

    /// Whether a place names download has been started in this session (running, or ended).
    #[cfg(test)]
    pub(crate) fn download_started(&self) -> bool {
        let sh = self.lock();
        sh.running || sh.last.is_some()
    }

    /// The gazetteer in `dir`, parsed once and re-read only when one of its files changes.
    pub(crate) fn load(&mut self, dir: &Path) -> std::result::Result<Arc<GeoNames>, lcc_geo::GeoError> {
        self.cache.load(dir)
    }
}

/// The place names' state: the one answer behind `metadata.placeNamesStatus` and `map.geocodeStatus`.
pub(crate) fn status_json(s: &Session, p: &Value) -> Value {
    let dir = dataset_dir(p);
    let size = dir.as_ref().and_then(|d| std::fs::metadata(d.join(GEONAMES_FILES[0])).ok()).map(|m| m.len());
    let sh = s.place_names.lock();
    let (last, error) = match &sh.last {
        None => (Value::Null, Value::Null),
        Some(DownloadOutcome::Done(n)) => (json!({"places": n}), Value::Null),
        Some(DownloadOutcome::Failed(e)) => (json!("failed"), json!(e)),
        Some(DownloadOutcome::Cancelled) => (json!("cancelled"), Value::Null),
    };
    let notes: Vec<Value> = sh.notes.iter().map(DownloadNote::json).collect();
    json!({
        "downloaded": size.is_some(), "bytes": size, "path": dir, "downloading": sh.running, "lastDownload": last, "lastError": error,
        "notes": notes, "attribution": GEONAMES_ATTRIBUTION, "source": lcc_geo::geocode::GEONAMES_BASE,
    })
}

fn status(s: &mut Session, p: &Value) -> Result<Value> {
    Ok(status_json(s, p))
}

/// One place field of a photo, seen three ways: how to read it, how to write it, and which part of a
/// looked-up [`Place`] fills it. [`PLACE_FIELDS`] lists them once; [`fill`], [`wants_place`] and Delete All
/// Location Metadata all walk that list, so a field added to it is handled by all of them.
pub(crate) struct PlaceField {
    pub get: fn(&Meta) -> &String,
    pub get_mut: fn(&mut Meta) -> &mut String,
    pub value: fn(&Place) -> &String,
}

/// Sublocation, City, State, Country and Country Code, the place fields a lookup fills.
pub(crate) const PLACE_FIELDS: [PlaceField; 5] = [
    PlaceField { get: |m| &m.location, get_mut: |m| &mut m.location, value: |p| &p.sublocation },
    PlaceField { get: |m| &m.city, get_mut: |m| &mut m.city, value: |p| &p.city },
    PlaceField { get: |m| &m.state, get_mut: |m| &mut m.state, value: |p| &p.state },
    PlaceField { get: |m| &m.country, get_mut: |m| &mut m.country, value: |p| &p.country },
    PlaceField { get: |m| &m.country_code, get_mut: |m| &mut m.country_code, value: |p| &p.iso },
];

/// Which place fields to write: a field is filled when it is empty, or always with `overwrite`; a
/// value the place lacks never blanks a field. The one rule for every place lookup (offline, online,
/// given), so `metadata.reverseGeocode` and `map.reverseGeocode` cannot disagree.
fn fill(meta: &mut Meta, place: &Place, overwrite: bool) {
    for f in &PLACE_FIELDS {
        let value = (f.value)(place);
        let field = (f.get_mut)(meta);
        if !value.is_empty() && (overwrite || field.trim().is_empty()) {
            *field = value.clone();
        }
    }
}

/// Whether a lookup could change this photo's place fields: any of them is empty (the test [`fill`] uses),
/// or `overwrite`. A network lookup skips the photos that fail it (nothing to fill, so no position is sent).
pub fn wants_place(meta: &Meta, overwrite: bool) -> bool {
    overwrite || PLACE_FIELDS.iter().any(|f| (f.get)(meta).trim().is_empty())
}

/// `maxDistance` (metres, positive and finite) or `None` when absent.
pub(crate) fn max_distance_param(p: &Value, c: &str) -> Result<Option<f64>> {
    match p.get("maxDistance") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            Ok(Some(v.as_f64().filter(|m| m.is_finite() && *m > 0.0).ok_or_else(|| bad(c, "`maxDistance` must be a positive number of metres"))?))
        }
    }
}

/// The photos among `ids` that exist and have a usable GPS position.
pub(crate) fn geotagged(s: &Session, ids: &[PhotoId]) -> Vec<(PhotoId, LatLon)> {
    ids.iter()
        .filter_map(|id| {
            let (la, lo) = s.catalog.photo(*id)?.meta.gps?;
            let at = LatLon::new(la, lo);
            at.is_valid().then_some((*id, at))
        })
        .collect()
}

/// How a lookup's places are applied.
pub(crate) struct Apply<'a> {
    pub overwrite: bool,
    /// Past this many metres from the town found City (and below) stays empty (#2242).
    pub max_distance: Option<f64>,
    /// Whether `Place::distance` means anything: an online or given place has none (it is 0), so
    /// `max_distance` does not apply to it and the reply leaves `distance` out.
    pub distance_known: bool,
    pub dry_run: bool,
    /// Where the places come from, as the reply credits it (empty: places from elsewhere, no credit).
    pub attribution: &'a str,
}

/// What looking a list of photos up found: the places, how many photos were tried, and why it ended early.
#[derive(Debug, Default)]
pub struct Collected {
    pub places: Vec<(PhotoId, Place)>,
    /// How many photos were asked about (the one whose lookup failed included).
    pub tried: usize,
    /// A lookup failed after others had worked: the error, in words. The photos past it were not asked.
    pub stopped: Option<String>,
    /// `keep_going` said stop: the places are not to be applied.
    pub cancelled: bool,
}

/// Look the photos of `todo` up one at a time with `find`. `keep_going(n)` is asked before photo `n` (it
/// says whether to go on, and is where a caller shows progress). A lookup that fails after others worked
/// ends the run there with what was found and the reason ([`Collected::stopped`]); one that fails before
/// anything was found is the error. The one loop behind every lookup that asks something per photo:
/// the offline names, the `map.reverseGeocode` online provider, and the Map panel's background Look Up.
pub fn collect_places<E: std::fmt::Display>(
    todo: &[(PhotoId, LatLon)],
    keep_going: &mut dyn FnMut(usize) -> bool,
    find: &mut dyn FnMut(LatLon) -> std::result::Result<Option<Place>, E>,
) -> std::result::Result<Collected, E> {
    let mut c = Collected::default();
    for (n, (id, at)) in todo.iter().enumerate() {
        if !keep_going(n) {
            c.cancelled = true;
            return Ok(c);
        }
        c.tried = n + 1;
        match find(*at) {
            Ok(Some(place)) => c.places.push((*id, place)),
            Ok(None) => {}
            Err(e) if c.places.is_empty() => return Err(e),
            Err(e) => {
                c.stopped = Some(e.to_string());
                break;
            }
        }
    }
    Ok(c)
}

/// A place as `map.reverseGeocode` `provider: "given"` takes it (the inverse of [`parse_given`]).
fn given_entry(id: PhotoId, p: &Place) -> Value {
    json!({"id": id.0, "sublocation": p.sublocation, "city": p.city, "state": p.state, "country": p.country, "countryCode": p.iso})
}

/// One entry of `provider: "given"`'s `places`: the photo and its place, each text cut to 256 characters.
/// `None` for an entry with no photo id, or with nothing in its place (no place at all).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn parse_given(e: &Value) -> Option<(PhotoId, Place)> {
    let id = e.get("id").and_then(Value::as_u64).map(PhotoId)?;
    let text = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").chars().take(256).collect::<String>();
    let place = Place {
        sublocation: text("sublocation"),
        city: text("city"),
        state: text("state"),
        country: text("country"),
        iso: text("countryCode"),
        distance: 0.0,
    };
    (place != Place::default()).then_some((id, place))
}

impl Collected {
    /// The places as the parameters of `map.reverseGeocode` `provider: "given"`, which applies them as
    /// one undo step on the session's own thread; `stopped` rides along and is echoed in its reply.
    pub fn given_params(&self, overwrite: bool) -> Value {
        let places: Vec<Value> = self.places.iter().map(|(id, p)| given_entry(*id, p)).collect();
        let mut p = json!({"provider": "given", "places": places, "overwrite": overwrite});
        if let (Some(why), Some(m)) = (&self.stopped, p.as_object_mut()) {
            m.insert("stopped".into(), json!(why));
        }
        p
    }
}

/// The online lookup, shared by the `map.reverseGeocode` command and the Map panel's Look Up button
/// (which runs it on a worker thread): which photos are sent, the cap, and the server loop.
#[cfg(not(target_arch = "wasm32"))]
pub mod online {
    use lcc_geo::geocode::{Consent, Nominatim};
    use lcc_geo::{GeoError, distance_m};

    use super::*;

    /// Photos per online lookup (the server takes one request a second, so this is about eight minutes).
    pub const LIMIT: usize = 500;
    /// Photos closer together than this (metres) share one request.
    pub const SHARE_WITHIN_M: f64 = 50.0;

    /// Why an online lookup was not started.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Refusal {
        /// None of the photos has a usable GPS position.
        NoPosition,
        /// More than [`LIMIT`] photos have something to fill.
        TooMany,
    }

    impl std::fmt::Display for Refusal {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Refusal::NoPosition => write!(f, "none of these photos has a GPS position"),
                Refusal::TooMany => write!(f, "online lookups are limited to {LIMIT} photos per call (one per second)"),
            }
        }
    }

    /// The photos an online lookup sends.
    #[derive(Debug)]
    pub struct Batch {
        /// Photos with a position and something left to fill, in `ids` order.
        pub todo: Vec<(PhotoId, LatLon)>,
        /// The photos of `ids` that are not in `todo` (no position, nothing to fill, or gone).
        pub not_looked: usize,
    }

    /// Which of `ids` an online lookup sends: those with a usable position ([`geotagged`]) that still have a
    /// field to fill ([`wants_place`]: a photo with nothing to fill sends no position to the server). The
    /// cap counts what is sent, so photos that are complete don't count towards it.
    pub fn batch(s: &Session, ids: &[PhotoId], overwrite: bool) -> std::result::Result<Batch, Refusal> {
        let mut todo = geotagged(s, ids);
        if todo.is_empty() {
            return Err(Refusal::NoPosition);
        }
        todo.retain(|(id, _)| s.catalog.photo(*id).is_some_and(|ph| wants_place(&ph.meta, overwrite)));
        if todo.len() > LIMIT {
            return Err(Refusal::TooMany);
        }
        let not_looked = ids.len().saturating_sub(todo.len());
        Ok(Batch { todo, not_looked })
    }

    /// A Nominatim-compatible server and the answers it has given: photos [`SHARE_WITHIN_M`] apart share one.
    pub struct Finder {
        server: Nominatim,
        consent: Consent,
        seen: Vec<(LatLon, Option<Place>)>,
    }

    impl Finder {
        pub fn new(endpoint: &str, consent: Consent) -> std::result::Result<Finder, GeoError> {
            Ok(Finder { server: Nominatim::new(endpoint)?, consent, seen: Vec::new() })
        }

        pub fn find(&mut self, at: LatLon) -> std::result::Result<Option<Place>, GeoError> {
            if let Some((_, place)) = self.seen.iter().find(|(q, _)| distance_m(*q, at) < SHARE_WITHIN_M) {
                return Ok(place.clone());
            }
            let place = self.server.reverse(self.consent, at)?;
            self.seen.push((at, place.clone()));
            Ok(place)
        }
    }

    /// [`collect_places`] against the server at `endpoint` with the user's consent given, for a caller with no
    /// session (a worker thread): apply the result with [`Collected::given_params`].
    pub fn lookup(endpoint: &str, todo: &[(PhotoId, LatLon)]) -> std::result::Result<Collected, GeoError> {
        lookup_watched(endpoint, todo, &mut |_| true)
    }

    /// [`lookup`] with `keep_going(n)` asked before photo `n` (progress, and the way to stop: `false` ends the run
    /// with [`Collected::cancelled`] set, and nothing is to be applied).
    pub fn lookup_watched(
        endpoint: &str,
        todo: &[(PhotoId, LatLon)],
        keep_going: &mut dyn FnMut(usize) -> bool,
    ) -> std::result::Result<Collected, GeoError> {
        let mut finder = Finder::new(endpoint, Consent::Granted)?;
        collect_places(todo, keep_going, &mut |at| finder.find(at))
    }
}

/// Look every photo of `todo` up with `find` ([`collect_places`]), then apply the places (see
/// [`apply_places`]). A list of more than one shows in the activity stack and can be stopped (nothing is
/// applied then). A lookup that fails after others succeeded stops there: the places found so far are
/// still applied and the reply says why it stopped (`stopped`), instead of discarding them. `not_looked`
/// is the photos the caller left out before `todo`.
pub(crate) fn lookup_and_apply(
    s: &mut Session,
    c: &str,
    o: &Apply,
    todo: &[(PhotoId, LatLon)],
    not_looked: usize,
    find: &mut dyn FnMut(LatLon) -> Result<Option<Place>>,
) -> Result<Value> {
    let task = (todo.len() > 1).then(|| s.activity.start("geocode", "Looking up places", Cancel::Yes));
    let collected = collect_places(
        todo,
        &mut |n| match &task {
            Some(t) if t.cancel_flag().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)) => false,
            Some(t) => {
                t.progress(n as u64, todo.len() as u64);
                true
            }
            None => true,
        },
        find,
    );
    drop(task);
    let found = collected?;
    if found.cancelled {
        return Err(bad(c, "cancelled"));
    }
    let skipped = not_looked.saturating_add(todo.len().saturating_sub(found.tried));
    let mut r = apply_places(s, o, found.tried, skipped, found.places)?;
    if let (Some(why), Some(m)) = (found.stopped, r.as_object_mut()) {
        m.insert("stopped".into(), json!(why));
    }
    Ok(r)
}

/// Apply looked-up places to their photos in one undo step: past `max_distance` State and Country
/// still hold, City (and below) doesn't; fields are filled by [`fill`]. Returns `{looked, found,
/// changed, skipped, photos: [{id, place, nearestCity?}], attribution}`. `looked` photos were asked
/// about and `skipped` were not (`not_looked`: no position, nothing to fill, a place with nothing in
/// it, not reached; and photos gone from the catalog, which also leave `looked`), so `looked + skipped`
/// is every photo the call was about; `found` of the looked photos had a place, `changed` of those
/// changed.
pub(crate) fn apply_places(s: &mut Session, o: &Apply, looked: usize, not_looked: usize, places: Vec<(PhotoId, Place)>) -> Result<Value> {
    let mut ops = Vec::new();
    let mut found = Vec::new();
    let mut skipped = not_looked;
    let mut looked = looked;
    for (id, mut place) in places {
        // too far from the town found: State and Country still hold, City (and below) doesn't
        let too_far = o.distance_known && o.max_distance.is_some_and(|m| place.distance > m);
        let nearest_city = too_far.then(|| std::mem::take(&mut place.city));
        if too_far {
            place.sublocation.clear();
        }
        let Some(ph) = s.catalog.photo(id) else {
            skipped += 1;
            looked = looked.saturating_sub(1);
            continue;
        };
        let mut meta = ph.meta.clone();
        fill(&mut meta, &place, o.overwrite);
        if meta != ph.meta {
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        let mut shown = json!(place);
        if let (false, Some(m)) = (o.distance_known, shown.as_object_mut()) {
            m.remove("distance");
        }
        let mut entry = json!({"id": id.0, "place": shown});
        if let Some(city) = nearest_city {
            entry["nearestCity"] = json!(city);
        }
        found.push(entry);
    }
    let changed = ops.len();
    if !o.dry_run && changed > 0 {
        s.commit("Reverse Geocode", Op::Batch { ops })?;
    }
    let mut r = json!({"looked": looked, "found": found.len(), "changed": changed, "skipped": skipped, "photos": found});
    if let (false, Some(m)) = (o.attribution.is_empty(), r.as_object_mut()) {
        m.insert("attribution".into(), json!(o.attribution));
    }
    Ok(r)
}

/// The session's parsed place names for a lookup, or the error that says to download them first.
pub(crate) fn offline_names(s: &mut Session, p: &Value, c: &str) -> Result<Arc<GeoNames>> {
    let dir = dataset_dir(p).ok_or_else(|| bad(c, "no settings folder: give `dataset`"))?;
    s.place_names.load(&dir).map_err(|e| bad(c, format!("{e}: download the place names first (Photo ▸ Download Place Names)")))
}

fn reverse(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.reverseGeocode";
    let overwrite = bool_or(p, "overwrite", false);
    // the place list holds towns of 15 000 people or more: a photo in a smaller one finds the nearest
    // larger town, which may be another municipality; past this many metres City is left empty (#2242)
    let max_distance = max_distance_param(p, C)?;
    let ids = s.targets(p)?;
    let todo = geotagged(s, &ids);
    if todo.is_empty() {
        return Err(bad(C, "none of these photos has a GPS position"));
    }
    let names = offline_names(s, p, C)?;
    let apply = Apply { overwrite, max_distance, distance_known: true, dry_run: bool_or(p, "dryRun", false), attribution: GEONAMES_ATTRIBUTION };
    lookup_and_apply(s, C, &apply, &todo, ids.len().saturating_sub(todo.len()), &mut |at| Ok(names.reverse(at)))
}

#[cfg(not(target_arch = "wasm32"))]
mod download {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use lcc_geo::geocode::{GEONAMES_BASE, GEONAMES_ZIP};

    use super::*;
    use crate::activity::Unit;

    const MAX_ZIP: u64 = 64 * 1024 * 1024;

    fn get(name: &str, base: &str, dir: &Path, cancel: &AtomicBool, task: &crate::activity::TaskHandle) -> std::result::Result<(), String> {
        let _ = std::fs::remove_file(dir.join(name));
        let file = lcc_fetch::FileSpec { name, size: None, sha256: None, max: MAX_ZIP };
        lcc_fetch::download_url(&file, &format!("{base}{name}"), dir, &lcc_fetch::Options::default(), cancel, &mut |pr| {
            task.progress(pr.done, pr.total.max(pr.done))
        })
        .map_err(|e| e.to_string())
    }

    /// A downloaded dump file as text (the loader refuses anything else, so a file that is not
    /// valid UTF-8 is not saved).
    fn text(bytes: Vec<u8>, name: &str) -> std::result::Result<String, String> {
        String::from_utf8(bytes).map_err(|_| format!("{name} is not valid text"))
    }

    /// Fetch and unpack the place names into `dir`; the new files replace the old ones only when
    /// everything needed is complete. What the finished download has to say comes back with the
    /// place count ([`DownloadNote`]). A cancel at any point ends it with an error, nothing replaced.
    pub(super) fn run(
        base: &str,
        dir: &Path,
        cancel: &AtomicBool,
        task: &crate::activity::TaskHandle,
    ) -> std::result::Result<(usize, Vec<DownloadNote>), String> {
        let staging = dir.join(".download");
        std::fs::create_dir_all(&staging).map_err(|e| format!("could not create {}: {e}", staging.display()))?;
        // the staging folder goes however this ends (it held up to a 64 MB archive)
        let r = fetch_and_install(base, dir, &staging, cancel, task);
        let _ = std::fs::remove_dir_all(&staging);
        r
    }

    fn fetch_and_install(
        base: &str,
        dir: &Path,
        staging: &Path,
        cancel: &AtomicBool,
        task: &crate::activity::TaskHandle,
    ) -> std::result::Result<(usize, Vec<DownloadNote>), String> {
        get(GEONAMES_ZIP, base, staging, cancel, task)?;
        let zip = std::fs::read(staging.join(GEONAMES_ZIP)).map_err(|e| e.to_string())?;
        let cities = lcc_geo::unzip::extract(&zip, GEONAMES_FILES[0], lcc_geo::geocode::MAX_FILE_BYTES).map_err(|e| e.to_string())?;
        drop(zip);
        let _ = std::fs::remove_file(staging.join(GEONAMES_ZIP));
        let cities = text(cities, GEONAMES_FILES[0])?;
        let mut notes = Vec::new();
        // optional: without them states stay blank and countries are ISO codes. A failure is reported, a
        // cancel is not a failure to shrug off
        let mut optional: Vec<(&str, String)> = Vec::new();
        for name in &GEONAMES_FILES[1..] {
            let got = get(name, base, staging, cancel, task)
                .and_then(|()| std::fs::read(staging.join(name)).map_err(|e| e.to_string()))
                .and_then(|b| text(b, name));
            let _ = std::fs::remove_file(staging.join(name));
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            match got {
                Ok(t) => optional.push((name, t)),
                Err(why) => {
                    log::warn!("place names: {name}: {why}");
                    notes.push(DownloadNote::OptionalFileFailed { file: (*name).to_string(), why });
                }
            }
        }
        let of = |name: &str| optional.iter().find(|(n, _)| *n == name).map(|(_, t)| t.as_str());
        let names = GeoNames::parse(&cities, of(GEONAMES_FILES[1]), of(GEONAMES_FILES[2]));
        let places = names.len();
        if places == 0 {
            return Err("the downloaded place list is empty".into());
        }
        if names.truncated() {
            notes.push(DownloadNote::Truncated);
        }
        if names.skipped_lines() > 0 {
            notes.push(DownloadNote::SkippedLines(names.skipped_lines()));
        }
        // a temp file renamed over the old one: never half-written, and a link in its place is
        // replaced, not written through (#2575); not synced, as a download can always be repeated
        let write = |name: &str, data: &str| {
            let path = dir.join(name);
            // the fork's atomic write goes through links on purpose; a link here is removed first
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                std::fs::remove_file(&path).map_err(|e| format!("could not replace the link {name}: {e}"))?;
            }
            lcc_catalog::safe_file::write_atomic_nosync(&path, data.as_bytes()).map_err(|e| format!("could not save {name}: {e}"))
        };
        for (name, t) in &optional {
            write(name, t)?;
        }
        write(GEONAMES_FILES[0], &cities)?;
        Ok((places, notes))
    }

    /// A download base: https, or plain http to this machine's loopback address only (a test
    /// server). The URL is parsed and its real host checked (a prefix match let
    /// `http://127.0.0.1:80@evil.example/` through); user info is refused outright.
    pub(super) fn base_allowed(base: &str) -> bool {
        match lcc_net::Url::parse(base) {
            Ok(u) => u.tls || u.host == "127.0.0.1",
            Err(_) => false,
        }
    }

    /// `metadata.downloadPlaceNames`: starts a background download (shown in the activity stack, cancellable).
    /// The files always go to `<settings>/geonames`, from GeoNames: a control or MCP client naming a
    /// folder (`dataset`) or a server (`base`) could have written a server's bytes into any folder (#2575).
    pub(super) fn start(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "metadata.downloadPlaceNames";
        if p.get("dataset").is_some() || p.get("base").is_some() {
            return Err(bad(C, "the place names always download from GeoNames into the settings folder: `dataset` and `base` are not accepted"));
        }
        let target = s.place_names.download_to.clone();
        let (dir, base) = match target {
            Some(t) => t,
            None => (
                crate::config::config_dir().ok_or_else(|| bad(C, "no settings folder to save the place names in"))?.join("geonames"),
                GEONAMES_BASE.to_string(),
            ),
        };
        if !base_allowed(&base) {
            return Err(bad(C, "`base` must be an https:// address"));
        }
        let shared = s.place_names.shared.clone();
        {
            let mut sh = s.place_names.lock();
            if sh.running {
                return Err(bad(C, "the place names are already downloading"));
            }
            sh.running = true;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let task = s.activity.start("download", "Downloading place names", Cancel::Flag(cancel.clone()));
        task.set_unit(Unit::Bytes);
        task.detail("GeoNames");
        let handle = task.handle();
        let thread_dir = dir.clone();
        let thread_shared = shared.clone();
        let spawned = std::thread::Builder::new().name("place-names-download".into()).spawn(move || {
            // the activity row goes when the thread ends, however it ends
            let _task = task;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&base, &thread_dir, &cancel, &handle)));
            let mut done_notes = Vec::new();
            let outcome = match outcome {
                Ok(Ok((n, notes))) => {
                    done_notes = notes;
                    DownloadOutcome::Done(n)
                }
                _ if cancel.load(std::sync::atomic::Ordering::Relaxed) => DownloadOutcome::Cancelled,
                Ok(Err(e)) => DownloadOutcome::Failed(format!("Could not download the place names: {e}. Check the connection and try again.")),
                Err(_) => DownloadOutcome::Failed("The place names download stopped unexpectedly. Try again.".into()),
            };
            if let DownloadOutcome::Failed(e) = &outcome {
                log::warn!("{e}");
            }
            let mut sh = thread_shared.lock().unwrap_or_else(PoisonError::into_inner);
            sh.running = false;
            sh.notes = done_notes;
            sh.last = Some(outcome.clone());
            sh.unreported = Some(outcome);
        });
        if let Err(e) = spawned {
            shared.lock().unwrap_or_else(PoisonError::into_inner).running = false;
            return Err(bad(C, format!("could not start the download: {e}")));
        }
        Ok(json!({"started": true, "path": dir, "attribution": GEONAMES_ATTRIBUTION}))
    }
}

pub fn specs() -> Vec<CommandSpec> {
    #[allow(unused_mut)]
    let mut v = vec![
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "metadata.reverseGeocode",
                "Fill Location from GPS",
                ["Metadata"],
                None,
                "{ids?, overwrite?: bool (also replace place fields that already have text; default false: only empty ones are filled), dryRun?, dataset?: folder, maxDistance?: metres (past this distance from the town found, City is left empty and the town is given as nearestCity)} → {looked, found, changed, skipped, photos: [{id, place: {sublocation, city, state, country, iso, distance}, nearestCity?}], attribution}: fills City / State / Country (and Sublocation when known) from GPS with the offline GeoNames place names (download them first); one undo step. `looked` photos had a position and were looked up, `found` of them had a place, `changed` of those had a field filled; `skipped` is the photos without a position (looked + skipped = the photos asked about). The place names list towns of 15 000 people or more (GeoNames cities15000): a photo taken in a smaller town gets the nearest larger one, up to 50 km away (`distance` says how far); `maxDistance` keeps such a town out of City",
                has_selection,
                reverse
            )
        },
        cmd!(query "metadata.placeNamesStatus", "Place Names Status", [], None, "{dataset?: folder} → {downloaded, bytes, path, downloading, lastDownload, lastError, notes: [{kind: optionalFileFailed (file, why) | truncated | skippedLines (count)}], attribution, source}: `notes` is what the last finished download had to say", always, status),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    v.push(cmd!(
        "metadata.downloadPlaceNames",
        "Download Place Names (GeoNames)",
        ["Metadata"],
        None,
        "{} → {started, path, attribution}: downloads the GeoNames cities list (CC-BY 4.0, ~3 MB, from download.geonames.org) in the background for Fill Location from GPS, always into `geonames` in the settings folder (a folder or server named by the caller is refused); no photo data is sent",
        always,
        download::start
    ));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const CITIES: &str = "2988507\tParis\tParis\t\t48.85341\t2.3488\tP\tPPLC\tFR\t\t11\t75\t\t\t2138551\t\t42\tEurope/Paris\t2024-01-01\n\
                          2643743\tLondon\tLondon\t\t51.50853\t-0.12574\tP\tPPLC\tGB\t\tENG\t\t\t\t8961989\t\t25\tEurope/London\t2024-01-01\n";

    fn dataset(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("app-geocode-cmd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[0]), CITIES).unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[1]), "FR.11\tÎle-de-France\nGB.ENG\tEngland\n").unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[2]), "#c\nFR\tFRA\t250\tFR\tFrance\nGB\tGBR\t826\tUK\tUnited Kingdom\n").unwrap();
        dir
    }

    fn set_gps(s: &mut Session, id: PhotoId, gps: Option<(f64, f64)>, city: &str) {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.gps = gps;
        meta.city = city.into();
        meta.state.clear();
        meta.country.clear();
        meta.location.clear();
        s.commit("test", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }

    #[test]
    fn reverse_geocode_fills_empty_fields_within_max_distance_and_explains_what_is_missing() {
        // fills empty fields keeps typed ones and undoes
        {
            let mut s = Session::with_demo();
            let ids = s.visible_cloned();
            let dir = dataset("fill");
            set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
            set_gps(&mut s, ids[1], Some((51.5, -0.1)), "Westminster");
            // a position that isn't a number can't be stored at all (the catalog refuses the edit), so this photo
            // has none and isn't looked up
            let mut meta = s.catalog.photo(ids[2]).unwrap().meta.clone();
            meta.gps = Some((f64::NAN, 0.0));
            assert!(s.commit("test", Op::SetMeta { id: ids[2], meta: Box::new(meta) }).is_err());
            set_gps(&mut s, ids[2], None, "");
            set_gps(&mut s, ids[3], Some((0.0, 0.0)), "");
            let r = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0, ids[2].0, ids[3].0], "dataset": dir})).unwrap();
            assert_eq!((r["looked"].as_u64(), r["found"].as_u64(), r["changed"].as_u64()), (Some(3), Some(2), Some(2)), "{r}");
            let m0 = s.catalog.photo(ids[0]).unwrap().meta.clone();
            assert_eq!((m0.city.as_str(), m0.state.as_str(), m0.country.as_str()), ("Paris", "Île-de-France", "France"));
            let m1 = s.catalog.photo(ids[1]).unwrap().meta.clone();
            assert_eq!((m1.city.as_str(), m1.state.as_str(), m1.country.as_str()), ("Westminster", "England", "United Kingdom"));
            assert!(s.activity.list().is_empty(), "the activity row ends with the command");
            // one undo step
            s.undo_step().unwrap();
            assert!(s.catalog.photo(ids[0]).unwrap().meta.city.is_empty());
            assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "Westminster");
            // overwrite replaces typed text
            s.execute("metadata.reverseGeocode", &json!({"ids": [ids[1].0], "dataset": dir, "overwrite": true})).unwrap();
            assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "London");
            let _ = std::fs::remove_dir_all(&dir);
        }
        // max distance leaves a far town out of city
        // Issue #2242: the place names hold only towns of 15 000 people or more, so a photo in a
        // village finds the nearest larger town. `maxDistance` leaves City empty past that distance
        // (State and Country still fill) and says which town it was.
        {
            let mut s = Session::with_demo();
            let ids = s.visible_cloned();
            let dir = dataset("maxdist");
            // about 5 km north of Paris (like Portofino and Rapallo in the issue), and right in Paris
            set_gps(&mut s, ids[0], Some((48.90, 2.35)), "");
            set_gps(&mut s, ids[1], Some((48.855, 2.35)), "");
            let r = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0], "dataset": dir, "maxDistance": 2000})).unwrap();
            let m0 = s.catalog.photo(ids[0]).unwrap().meta.clone();
            assert_eq!((m0.city.as_str(), m0.state.as_str(), m0.country.as_str()), ("", "Île-de-France", "France"));
            assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "Paris", "close enough");
            let far = r["photos"].as_array().unwrap().iter().find(|p| p["id"] == json!(ids[0].0)).unwrap();
            assert_eq!((far["place"]["city"].as_str(), far["nearestCity"].as_str()), (Some(""), Some("Paris")), "{far}");
            assert!(far["place"]["distance"].as_f64().unwrap() > 2000.0);
            // without it, the nearest town fills City as before
            s.undo_step().unwrap();
            s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir})).unwrap();
            assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city, "Paris");
            // hostile values are refused, not taken as "no limit"
            for bad in [json!(-1), json!(0), json!("far"), json!(true)] {
                let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir, "maxDistance": bad})).unwrap_err();
                assert!(e.to_string().contains("maxDistance"), "{e}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        // explains missing data and gps
        {
            let mut s = Session::with_demo();
            let ids = s.visible_cloned();
            set_gps(&mut s, ids[0], None, "");
            let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0]})).unwrap_err();
            assert!(e.to_string().contains("GPS"), "{e}");
            set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
            let missing = std::env::temp_dir().join(format!("app-geocode-none-{}", std::process::id()));
            let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": missing})).unwrap_err();
            assert!(e.to_string().contains("download"), "{e}");
            let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": missing})).unwrap();
            assert_eq!(st["downloaded"], false);
        }
    }

    #[test]
    fn the_gazetteer_is_cached_until_its_file_changes() {
        let dir = dataset("cache");
        let mut names = PlaceNames::default();
        let a = names.load(&dir).unwrap();
        assert!(Arc::ptr_eq(&a, &names.load(&dir).unwrap()), "unchanged file: no re-read");
        // a different size invalidates it (a new download)
        std::fs::write(dir.join(GEONAMES_FILES[0]), "1\tRome\tRome\t\t41.9\t12.5\tP\tP\tIT\t\t07\n").unwrap();
        let b = names.load(&dir).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(b.reverse(LatLon::new(41.9, 12.5)).unwrap().city, "Rome");
        std::fs::remove_file(dir.join(GEONAMES_FILES[0])).unwrap();
        assert!(names.load(&dir).is_err(), "a deleted file is not served from the cache");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A local HTTP server; the first path segment picks the behaviour: `good` (the synthetic dump), `garbage` (a zip
    /// that isn't one), `short` (the body ends before its Content-Length), anything else 404.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve() -> String {
        serve_with(None)
    }

    /// [`serve`], where a request for the state names also raises `on_admin1` (a user cancelling during the optional files).
    /// `junk` is the dump with a line that is not a place; `utf8` a dump that is not text; `badadmin` a good dump whose
    /// state names are not text.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve_with(on_admin1: Option<Arc<std::sync::atomic::AtomicBool>>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let zip = lcc_geo::unzip::make(GEONAMES_FILES[0], CITIES.as_bytes());
        let junk = lcc_geo::unzip::make(GEONAMES_FILES[0], format!("{CITIES}this line is not a place\n").as_bytes());
        let utf8 = lcc_geo::unzip::make(GEONAMES_FILES[0], b"\xff\xfe not text");
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut line = String::new();
                let _ = r.read_line(&mut line);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                if let (Some(flag), true) = (&on_admin1, path.contains("admin1")) {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let (status, body, len): (&str, Vec<u8>, Option<usize>) = match (path.split('/').nth(1).unwrap_or(""), path.ends_with(".zip")) {
                    ("good" | "badadmin", true) => ("200 OK", zip.clone(), None),
                    ("badadmin", false) if path.contains("admin1") => ("200 OK", b"FR.11\t\xff\xfe not text\n".to_vec(), None),
                    ("badadmin", false) if path.contains("countryInfo") => ("200 OK", b"FR\tFRA\t250\tFR\tFrance\n".to_vec(), None),
                    ("junk", true) => ("200 OK", junk.clone(), None),
                    ("utf8", true) => ("200 OK", utf8.clone(), None),
                    ("good" | "junk", false) if path.contains("countryInfo") => ("200 OK", b"FR\tFRA\t250\tFR\tFrance\n".to_vec(), None),
                    ("garbage", true) => ("200 OK", b"<html>not a zip</html>".to_vec(), None),
                    ("short", true) => ("200 OK", zip[..zip.len() / 2].to_vec(), Some(zip.len())),
                    _ => ("404 Not Found", b"nope".to_vec(), None),
                };
                let n = len.unwrap_or(body.len());
                let _ = c.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n").as_bytes());
                let _ = c.write_all(&body);
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn download(s: &mut Session, base: &str, dir: &Path) -> DownloadOutcome {
        download_with(s, base, dir, "metadata.downloadPlaceNames", &json!({}))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn download_with(s: &mut Session, base: &str, dir: &Path, command: &str, params: &Value) -> DownloadOutcome {
        s.place_names.download_to = Some((dir.to_path_buf(), base.to_string()));
        s.execute(command, params).unwrap();
        assert!(s.place_names.downloading() || s.place_names.lock().unreported.is_some());
        let started = std::time::Instant::now();
        loop {
            if let Some(o) = s.place_names.take_outcome() {
                // the activity row ends with the thread
                while !s.activity.list().is_empty() && started.elapsed().as_secs() < 30 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(s.activity.list().is_empty());
                return o;
            }
            assert!(started.elapsed().as_secs() < 60, "the download never ended");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn download_end_to_end_and_its_failures() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        let base = serve();
        let dir = std::env::temp_dir().join(format!("app-geocode-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        s.place_names.download_to = Some((dir.clone(), "http://example.com/".into()));
        assert!(s.execute("metadata.downloadPlaceNames", &json!({})).is_err(), "plain http to another machine");

        for bad in ["missing", "garbage", "short"] {
            let o = download(&mut s, &format!("{base}/{bad}/"), &dir);
            let DownloadOutcome::Failed(e) = o else { panic!("{bad}: {o:?}") };
            assert!(e.contains("try again"), "{bad}: {e}");
            let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
            assert_eq!((st["downloaded"].as_bool(), st["lastDownload"].as_str()), (Some(false), Some("failed")), "{bad}: {st}");
            assert_eq!(st["lastError"].as_str(), Some(e.as_str()));
            assert!(s.place_names.take_outcome().is_none(), "reported once");
            // the staging folder (up to a 64 MB archive) doesn't outlive a failed download
            assert!(!dir.join(".download").exists(), "{bad}: the staging folder is left behind");
        }

        assert_eq!(download(&mut s, &format!("{base}/good/"), &dir), DownloadOutcome::Done(2));
        let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
        assert_eq!((st["downloaded"].as_bool(), st["lastError"].is_null(), st["lastDownload"]["places"].as_u64()), (Some(true), true, Some(2)));
        set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
        s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir})).unwrap();
        let m = s.catalog.photo(ids[0]).unwrap().meta.clone();
        // admin1 was a 404 (optional): the state stays blank, the rest is filled
        assert_eq!((m.city.as_str(), m.state.as_str(), m.country.as_str()), ("Paris", "", "France"));
        // ... and the status says so, instead of "done" and nothing else
        assert_eq!(
            st["notes"].as_array().map(|n| n.iter().map(|n| (n["kind"].as_str(), n["file"].as_str())).collect::<Vec<_>>()),
            Some(vec![(Some("optionalFileFailed"), Some("admin1CodesASCII.txt"))]),
            "{st}"
        );
        assert!(!dir.join(".download").exists(), "the staging folder is removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cancel during the optional files is a cancel, not "done": nothing is replaced (the old cities file stays).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_cancel_during_the_optional_files_is_not_a_finished_download() {
        use std::sync::atomic::AtomicBool;
        let s = Session::with_demo();
        let flag = Arc::new(AtomicBool::new(false));
        let base = serve_with(Some(flag.clone()));
        let dir = std::env::temp_dir().join(format!("app-geocode-dl-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[0]), "old").unwrap();
        let task = s.activity.start("download", "test", Cancel::Flag(flag.clone()));
        let handle = task.handle();
        let r = download::run(&format!("{base}/good/"), &dir, &flag, &handle);
        assert!(r.is_err(), "cancelled, not Done: {r:?}");
        assert_eq!(std::fs::read_to_string(dir.join(GEONAMES_FILES[0])).unwrap(), "old", "nothing was replaced");
        assert!(!dir.join(".download").exists());
        drop(task);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the files held that could not be used is reported (lines left out), and a dump that is not text is refused
    /// instead of being saved for the loader to refuse later.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_download_reports_unreadable_lines_and_refuses_text_that_is_not_text() {
        let mut s = Session::with_demo();
        let base = serve();
        let dir = std::env::temp_dir().join(format!("app-geocode-dl-junk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(download(&mut s, &format!("{base}/junk/"), &dir), DownloadOutcome::Done(2));
        let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
        let notes: Vec<(Option<&str>, Option<u64>)> =
            st["notes"].as_array().unwrap().iter().map(|n| (n["kind"].as_str(), n["count"].as_u64())).collect();
        assert!(notes.contains(&(Some("skippedLines"), Some(1))), "{st}");
        let _ = std::fs::remove_dir_all(&dir);
        let DownloadOutcome::Failed(e) = download(&mut s, &format!("{base}/utf8/"), &dir) else { panic!("a dump that isn't text was accepted") };
        assert!(e.contains("not valid text"), "{e}");
        assert!(!dir.join(GEONAMES_FILES[0]).exists(), "nothing saved");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The two optional files are held to the same rule as the cities list: one that is not text is not saved (the loader
    /// refuses it, which would switch every offline lookup off until the next download), and the download says so in a
    /// note, typed ([`PlaceNames::notes`], what the app reads) and in the status reply (what agents read).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_optional_file_that_is_not_text_is_not_saved_and_is_reported() {
        let mut s = Session::with_demo();
        let base = serve();
        let dir = std::env::temp_dir().join(format!("app-geocode-dl-badadmin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(download(&mut s, &format!("{base}/badadmin/"), &dir), DownloadOutcome::Done(2), "the download itself finishes");
        assert!(!dir.join(GEONAMES_FILES[1]).exists(), "the state names that are not text are not saved");
        assert!(dir.join(GEONAMES_FILES[2]).exists(), "the country names are");
        let notes = s.place_names.notes();
        assert!(
            matches!(notes.as_slice(), [DownloadNote::OptionalFileFailed { file, why }] if file == GEONAMES_FILES[1] && why.contains("not valid text")),
            "{notes:?}"
        );
        let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
        assert_eq!(st["notes"], json!([notes[0].json()]), "the reply is the typed notes");
        // the folder it wrote loads, and a lookup uses it
        let ids = s.visible_cloned();
        set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
        s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir})).unwrap();
        assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city, "Paris");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The note vocabulary of the status reply: each kind's spelling is pinned here (the app reads the typed notes, so
    /// no other crate repeats these strings), and a new kind has to be added to this list to compile.
    #[test]
    fn download_notes_are_spelled_once_in_the_status_reply() {
        let notes = [
            DownloadNote::OptionalFileFailed { file: "admin1CodesASCII.txt".into(), why: "404".into() },
            DownloadNote::Truncated,
            DownloadNote::SkippedLines(3),
        ];
        let expected = [
            json!({"kind": "optionalFileFailed", "file": "admin1CodesASCII.txt", "why": "404"}),
            json!({"kind": "truncated"}),
            json!({"kind": "skippedLines", "count": 3}),
        ];
        for (n, want) in notes.iter().zip(expected.clone()) {
            assert_eq!(n.json(), want);
            assert_eq!(n.json()["kind"], n.kind());
            // compile-time list of every kind: adding one makes this match non-exhaustive
            match n {
                DownloadNote::OptionalFileFailed { .. } | DownloadNote::Truncated | DownloadNote::SkippedLines(_) => {}
            }
        }
        // what a finished download had to say is what the status reply says
        let s = Session::with_demo();
        s.place_names.lock().notes = notes.to_vec();
        assert_eq!(s.place_names.notes(), notes);
        assert_eq!(status_json(&s, &json!({}))["notes"], json!(expected));
    }

    /// Delete All Location Metadata, Fill Location (`wants_place`) and the fill itself walk one list of place fields. A
    /// field that a lookup fills must be one that `wants_place` looks at (so a photo missing only that one is sent), and
    /// every text of a `Place` is on the list.
    #[test]
    fn the_place_fields_are_one_list_for_fill_and_wants_place() {
        let full = Place { sublocation: "S".into(), city: "C".into(), state: "T".into(), country: "N".into(), iso: "ISO".into(), distance: 0.0 };
        assert_eq!(
            json!(full).as_object().map(|o| o.len().saturating_sub(1)),
            Some(PLACE_FIELDS.len()),
            "every text field of a Place (all but `distance`) has an entry in PLACE_FIELDS"
        );
        let mut complete = Meta::default();
        for f in &PLACE_FIELDS {
            *(f.get_mut)(&mut complete) = "typed".into();
        }
        assert!(!wants_place(&complete, false));
        let mut untouched = complete.clone();
        fill(&mut untouched, &full, false);
        assert_eq!(untouched, complete, "a complete photo is not changed by fill");
        for (i, f) in PLACE_FIELDS.iter().enumerate() {
            for blank in ["", "   "] {
                let mut m = complete.clone();
                *(f.get_mut)(&mut m) = blank.into();
                assert!(wants_place(&m, false), "field {i} is {blank:?}: the photo is sent");
                let mut filled = m.clone();
                fill(&mut filled, &full, false);
                for (j, g) in PLACE_FIELDS.iter().enumerate() {
                    let want = if i == j { (f.value)(&full) } else { "typed" };
                    assert_eq!((g.get)(&filled), want, "field {i} empty: field {j}");
                }
            }
        }
        // overwrite replaces all of them, and a place that lacks a value blanks nothing
        let mut all = complete.clone();
        fill(&mut all, &full, true);
        assert!(PLACE_FIELDS.iter().all(|f| (f.get)(&all) == (f.value)(&full)));
        let mut kept = complete.clone();
        fill(&mut kept, &Place::default(), true);
        assert_eq!(kept, complete);
    }

    /// `collect_places`: the loop behind every lookup. It asks `keep_going` before each photo (cancel stops it with nothing
    /// kept), counts the photos tried, and a failure after a success ends the run with what was found.
    #[test]
    fn collect_places_stops_on_cancel_and_keeps_what_was_found_before_a_failure() {
        let todo: Vec<(PhotoId, LatLon)> = (0..4).map(|i| (PhotoId(i + 1), LatLon::new(10.0 + i as f64, 10.0))).collect();
        let town = |name: &str| Place { city: name.into(), ..Place::default() };
        // no photos: nothing asked, nothing found
        let c = collect_places::<String>(&[], &mut |_| panic!("no photo to ask about"), &mut |_| panic!("nothing to find")).unwrap();
        assert_eq!((c.tried, c.places.len(), c.cancelled, c.stopped), (0, 0, false, None));
        // a "no place here" answer is not a failure
        let mut calls = 0;
        let c = collect_places::<String>(&todo, &mut |_| true, &mut |_| {
            calls += 1;
            Ok((calls % 2 == 0).then(|| town("T")))
        })
        .unwrap();
        assert_eq!((c.tried, c.places.len(), c.stopped), (4, 2, None));
        // `keep_going` is asked with the index of the photo about to be looked up, and `false` ends it before that photo
        let mut asked = Vec::new();
        let mut found = 0;
        let c = collect_places::<String>(
            &todo,
            &mut |n| {
                asked.push(n);
                n < 2
            },
            &mut |_| {
                found += 1;
                Ok(Some(town("T")))
            },
        )
        .unwrap();
        assert_eq!((asked, found, c.tried, c.cancelled), (vec![0, 1, 2], 2, 2, true));
        // the first lookup failing is the error; a later one is a stop that keeps what was found (and tries nothing further)
        let e = collect_places(&todo, &mut |_| true, &mut |_| Err::<Option<Place>, _>("down".to_string())).unwrap_err();
        assert_eq!(e, "down");
        let mut calls = 0;
        let c = collect_places(&todo, &mut |_| true, &mut |_| {
            calls += 1;
            if calls == 3 { Err("went away".to_string()) } else { Ok(Some(town("T"))) }
        })
        .unwrap();
        assert_eq!((c.tried, c.places.len(), c.stopped.as_deref(), calls), (3, 2, Some("went away"), 3));
    }

    /// `lookup_and_apply`'s Stop: a cancel asked while the photos are being looked up ends the call with an error and applies
    /// nothing; a cancel that arrives during the very last lookup has nothing left to stop, so that lookup's places are
    /// applied (stated so it can't change unseen). A single photo shows no activity row, two or more do.
    #[test]
    fn a_stop_during_a_lookup_applies_nothing_but_a_stop_during_the_last_one_is_too_late() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        for (i, id) in ids.iter().take(3).enumerate() {
            photo_at(&mut s, *id, (10.0 + i as f64, 10.0), ["", "", "", "", ""]);
        }
        let todo = |n: usize| -> Vec<(PhotoId, LatLon)> { (0..n).map(|i| (ids[i], LatLon::new(10.0 + i as f64, 10.0))).collect() };
        let apply = Apply { overwrite: false, max_distance: None, distance_known: false, dry_run: false, attribution: "" };
        let town = Place { city: "Town".into(), ..Place::default() };
        let activity = s.activity.clone();
        // the activity row: none for one photo (a lookup of a moment), one for two (the boundary is `> 1`)
        for (n, rows) in [(1usize, 0usize), (2, 1), (3, 1)] {
            let seen = std::cell::Cell::new(usize::MAX);
            let mut find = |_: LatLon| -> Result<Option<Place>> {
                seen.set(activity.list().len());
                Ok(Some(town.clone()))
            };
            lookup_and_apply(&mut s, "test", &Apply { dry_run: true, ..apply_copy(&apply) }, &todo(n), 0, &mut find).unwrap();
            assert_eq!(seen.get(), rows, "{n} photos");
            assert!(s.activity.list().is_empty(), "the row ends with the call");
        }
        // Stop after the first of three: an error, nothing applied, the row gone
        let mut calls = 0;
        let mut find = |_: LatLon| -> Result<Option<Place>> {
            calls += 1;
            if calls == 1 {
                assert_eq!(activity.cancel_all(), 1, "the lookup is cancellable");
            }
            Ok(Some(town.clone()))
        };
        let e = lookup_and_apply(&mut s, "test", &apply, &todo(3), 0, &mut find).unwrap_err().to_string();
        assert!(e.contains("cancelled"), "{e}");
        assert_eq!(calls, 1, "no photo is looked up after the Stop");
        assert!(ids.iter().take(3).all(|id| s.catalog.photo(*id).unwrap().meta.city.is_empty()), "nothing applied");
        assert!(s.activity.list().is_empty());
        // Stop during the last lookup: it is too late, the places are applied
        let mut calls = 0;
        let mut find = |_: LatLon| -> Result<Option<Place>> {
            calls += 1;
            if calls == 2 {
                activity.cancel_all();
            }
            Ok(Some(town.clone()))
        };
        let r = lookup_and_apply(&mut s, "test", &apply, &todo(2), 0, &mut find).unwrap();
        assert_eq!(r["changed"], 2, "{r}");
        assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "Town");
    }

    fn apply_copy<'a>(a: &Apply<'a>) -> Apply<'a> {
        Apply {
            overwrite: a.overwrite,
            max_distance: a.max_distance,
            distance_known: a.distance_known,
            dry_run: a.dry_run,
            attribution: a.attribution,
        }
    }

    /// The given-places text: what the Map panel's worker thread sends (`Collected::given_params`) is read back as the same
    /// places by `parse_given`, `stopped` rides along, and entries with no photo or no place are not places.
    #[test]
    fn given_places_round_trip_and_hostile_entries_are_no_place() {
        let places = vec![
            (
                PhotoId(7),
                Place {
                    sublocation: "Louvre".into(),
                    city: "Paris".into(),
                    state: "IDF".into(),
                    country: "France".into(),
                    iso: "FR".into(),
                    distance: 0.0,
                },
            ),
            (PhotoId(8), Place { city: "Rome".into(), ..Place::default() }),
        ];
        let c = Collected { places: places.clone(), tried: 3, stopped: Some("down".into()), cancelled: false };
        let p = c.given_params(true);
        assert_eq!((p["provider"].as_str(), p["overwrite"].as_bool(), p["stopped"].as_str()), (Some("given"), Some(true), Some("down")));
        let back: Vec<_> = p["places"].as_array().unwrap().iter().filter_map(parse_given).collect();
        assert_eq!(back, places);
        assert!(Collected::default().given_params(false).get("stopped").is_none());
        for hostile in [
            json!({}),
            json!({"id": 1}),
            json!({"id": "1", "city": "x"}),
            json!({"id": -1, "city": "x"}),
            json!({"city": "x"}),
            json!(5),
            Value::Null,
        ] {
            assert!(parse_given(&hostile).is_none(), "{hostile}");
        }
        let long = parse_given(&json!({"id": 1, "city": "é".repeat(1000)})).unwrap().1;
        assert_eq!(long.city.chars().count(), 256, "cut on a character boundary");
    }

    /// `map.geonamesDownload` is the same download under the Map module's name: with the opt-in it starts it (into the
    /// settings folder from GeoNames, here the test's server), without `dataset` and `base`.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_map_modules_download_is_the_same_download() {
        let mut s = Session::with_demo();
        let base = serve();
        let dir = std::env::temp_dir().join(format!("app-geocode-dl-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            download_with(&mut s, &format!("{base}/good/"), &dir, "map.geonamesDownload", &json!({"consent": true})),
            DownloadOutcome::Done(2)
        );
        assert!(dir.join(GEONAMES_FILES[0]).exists());
        // the Map module's status is the engine's status
        let m = s.execute("map.geocodeStatus", &json!({"dataset": dir})).unwrap();
        let e = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
        assert_eq!(m["offline"], e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #2575: a control or MCP client named the folder (`dataset`) and the server (`base`),
    /// so it could have a server's bytes written as `cities15000.txt`, `admin1CodesASCII.txt` and
    /// `countryInfo.txt` into any folder. Both are refused now, before anything starts.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_client_cannot_choose_where_the_place_names_download_to() {
        let mut s = Session::with_demo();
        let dir = std::env::temp_dir().join(format!("lcc-geocode-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for p in [json!({"dataset": dir}), json!({"base": "https://example.com/"}), json!({"dataset": dir, "base": "https://example.com/"})] {
            let e = s.execute("metadata.downloadPlaceNames", &p).unwrap_err().to_string();
            assert!(e.contains("not accepted"), "{p}: {e}");
        }
        assert!(!s.place_names.downloading() && s.activity.list().is_empty(), "nothing started");
        assert!(!dir.exists(), "nothing written");
    }

    /// The downloaded files replace what is there by renaming a complete temp file over it, so a
    /// link planted under one of their names is replaced, not followed to the file it points at.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_download_replaces_a_planted_link_instead_of_writing_through_it() {
        let mut s = Session::with_demo();
        let base = serve();
        let root = std::env::temp_dir().join(format!("lcc-geocode-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("geonames");
        std::fs::create_dir_all(&dir).unwrap();
        let victim = root.join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        let link = dir.join("countryInfo.txt");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&victim, &link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&victim, &link);
        if let Err(e) = linked {
            lcc_testkit::skip!(System, "can't create a symbolic link here: {e}");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        assert_eq!(download(&mut s, &format!("{base}/good/"), &dir), DownloadOutcome::Done(2));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me", "the link's target is untouched");
        assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is now the downloaded file");
        assert!(std::fs::read_to_string(&link).unwrap().contains("France"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn photo_at(s: &mut Session, id: PhotoId, gps: (f64, f64), fields: [&str; 5]) {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.gps = Some(gps);
        [meta.location, meta.city, meta.state, meta.country, meta.country_code] = fields.map(String::from);
        s.commit("test", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }

    /// `map.reverseGeocode` (offline) and `metadata.reverseGeocode` are one lookup: the same answer and the same photo fields
    /// for the same input, whatever the options (a typed Sublocation survives `overwrite`, `maxDistance` applies, a photo
    /// with typed fields keeps them without `overwrite`).
    #[test]
    fn the_map_and_metadata_reverse_geocode_commands_agree() {
        let dir = dataset("parity");
        let cases = [
            json!({}),
            json!({"overwrite": true}),
            json!({"maxDistance": 2000}),
            json!({"overwrite": true, "maxDistance": 2000}),
            json!({"overwrite": true, "dryRun": true}),
        ];
        for params in cases {
            let mut metas = Vec::new();
            let mut answers = Vec::new();
            for command in ["metadata.reverseGeocode", "map.reverseGeocode"] {
                let mut s = Session::with_demo();
                let ids = s.visible_cloned();
                // a village 5 km from Paris with a typed Sublocation and City, Paris itself with nothing, a typed State
                photo_at(&mut s, ids[0], (48.90, 2.35), ["Louvre", "Typed", "", "", ""]);
                photo_at(&mut s, ids[1], (48.855, 2.35), ["", "", "", "", ""]);
                photo_at(&mut s, ids[2], (51.5, -0.1), ["", "", "Typed State", "", ""]);
                let mut p = params.clone();
                p["ids"] = json!([ids[0].0, ids[1].0, ids[2].0]);
                p["dataset"] = json!(dir);
                let mut r = s.execute(command, &p).unwrap();
                r.as_object_mut().unwrap().remove("attribution");
                answers.push(r);
                metas.push(ids.iter().take(3).map(|id| s.catalog.photo(*id).unwrap().meta.clone()).collect::<Vec<_>>());
            }
            assert_eq!(answers[0], answers[1], "{params}: the answers differ");
            assert_eq!(metas[0], metas[1], "{params}: the photos differ");
            // the Sublocation typed by hand is not blanked by a place that has none (the offline names never do)
            assert_eq!(metas[1][0].location, "Louvre", "{params}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_reverse_geocode_applies_max_distance_and_rounds_distance_like_the_metadata_command() {
        let dir = dataset("mapmax");
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        photo_at(&mut s, ids[0], (48.90, 2.35), ["", "", "", "", ""]);
        let r = s.execute("map.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir, "maxDistance": 2000})).unwrap();
        let m = s.catalog.photo(ids[0]).unwrap().meta.clone();
        assert_eq!((m.city.as_str(), m.state.as_str()), ("", "Île-de-France"), "{r}");
        assert_eq!(r["photos"][0]["nearestCity"], "Paris", "{r}");
        let d = r["photos"][0]["place"]["distance"].as_f64().unwrap();
        assert_eq!(d, d.round(), "whole metres");
        // hostile values are refused, not taken as "no limit"
        for bad in [json!(-1), json!(0), json!("far"), json!(true)] {
            let e = s.execute("map.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir, "maxDistance": bad})).unwrap_err();
            assert!(e.to_string().contains("maxDistance"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Photos that were not looked up are counted, not just left out of `looked`.
    #[test]
    fn photos_without_a_position_are_counted_as_skipped() {
        let dir = dataset("skipped");
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        photo_at(&mut s, ids[0], (48.86, 2.34), ["", "", "", "", ""]);
        set_gps(&mut s, ids[1], None, "");
        for command in ["metadata.reverseGeocode", "map.reverseGeocode"] {
            let r = s.execute(command, &json!({"ids": [ids[0].0, ids[1].0, 999_999], "dataset": dir, "dryRun": true})).unwrap();
            assert_eq!((r["looked"].as_u64(), r["skipped"].as_u64()), (Some(1), Some(2)), "{command}: {r}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A lookup that fails after others worked keeps what it found and says why it stopped (it used to drop them all).
    #[test]
    fn a_lookup_that_fails_midway_applies_the_places_it_found_and_says_why() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        for (i, id) in ids.iter().take(3).enumerate() {
            photo_at(&mut s, *id, (10.0 + i as f64, 10.0), ["", "", "", "", ""]);
        }
        let todo: Vec<(PhotoId, LatLon)> = ids.iter().take(3).enumerate().map(|(i, id)| (*id, LatLon::new(10.0 + i as f64, 10.0))).collect();
        let mut calls = 0;
        let mut find = |_: LatLon| -> Result<Option<Place>> {
            calls += 1;
            if calls == 2 { Err(bad("test", "the server said no")) } else { Ok(Some(Place { city: "Town".into(), ..Place::default() })) }
        };
        let apply = Apply { overwrite: false, max_distance: None, distance_known: false, dry_run: false, attribution: "" };
        let r = lookup_and_apply(&mut s, "test", &apply, &todo, 0, &mut find).unwrap();
        assert_eq!((r["looked"].as_u64(), r["found"].as_u64(), r["changed"].as_u64()), (Some(2), Some(1), Some(1)), "{r}");
        assert!(r["stopped"].as_str().unwrap().contains("the server said no"), "{r}");
        assert_eq!(r["skipped"], 1, "the photo never reached is counted");
        assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city, "Town");
        assert!(r["photos"][0]["place"].get("distance").is_none(), "no distance where there is none: {r}");
        // the very first lookup failing is an error, as before
        let mut find = |_: LatLon| -> Result<Option<Place>> { Err(bad("test", "down")) };
        assert!(lookup_and_apply(&mut s, "test", &apply, &todo, 0, &mut find).is_err());
    }

    #[test]
    fn wants_place_is_false_only_when_every_field_is_filled_and_nothing_overwrites() {
        let mut m = Meta::default();
        assert!(wants_place(&m, false), "all empty");
        [m.location, m.city, m.state, m.country, m.country_code] = ["a", "b", "c", "d", "e"].map(String::from);
        assert!(!wants_place(&m, false), "complete");
        assert!(wants_place(&m, true), "overwrite wants every photo");
        m.state = "  ".into();
        assert!(wants_place(&m, false), "a blank field counts as empty, as fill() does");
    }

    #[test]
    fn download_base_is_https_or_loopback_only() {
        assert!(download::base_allowed("https://download.geonames.org/export/dump/"));
        assert!(download::base_allowed("http://127.0.0.1:8080"));
        assert!(download::base_allowed("http://127.0.0.1/dump"));
        assert!(!download::base_allowed("http://127.0.0.1.example.com/"));
        assert!(!download::base_allowed("http://127.0.0.1@example.com/"));
        assert!(!download::base_allowed("http://download.geonames.org/"));
        for bad in [
            "http://127.0.0.1:80@evil.example/",
            "https://127.0.0.1@evil.example/",
            "http://127.0.0.1:x@evil.example",
            "http://evil.example#@127.0.0.1",
            "http://evil.example?http://127.0.0.1",
            "http://127.0.0.1:0/",
            "ftp://127.0.0.1/",
        ] {
            assert!(!download::base_allowed(bad), "{bad}");
        }
    }
}
