//! Opt-in reverse geocoding: offline GeoNames (`cities15000`, CC-BY 4.0) or online Nominatim (1 req/s, requires `Consent::Granted`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde::Serialize;

use crate::GeoError;
use crate::mercator::{LatLon, distance_m};

pub const OFFLINE_MAX_KM: f64 = 50.0;
pub const GEONAMES_FILES: [&str; 3] = ["cities15000.txt", "admin1CodesASCII.txt", "countryInfo.txt"];
/// The archive the cities list is published in.
pub const GEONAMES_ZIP: &str = "cities15000.zip";
pub const GEONAMES_BASE: &str = "https://download.geonames.org/export/dump/";
pub const GEONAMES_ATTRIBUTION: &str = "Place names: GeoNames (geonames.org), CC-BY 4.0";
pub const NOMINATIM_DEFAULT: &str = "https://nominatim.openstreetmap.org/reverse";
pub const NOMINATIM_ATTRIBUTION: &str = "Place names: © OpenStreetMap contributors (Nominatim)";
/// Caps for a hostile or damaged dump: places kept, characters per name, bytes per file read,
/// and the columns of a line looked at (a line of a million tabs splits into eleven fields).
const MAX_PLACES: usize = 2_000_000;
/// Entries kept from each of the admin1 and country lists (the real files hold ~4 000 and ~250).
const MAX_LOOKUPS: usize = 100_000;
const MAX_NAME_CHARS: usize = 200;
/// Bytes read from one dump file; the download unpacks to the same limit, so a caller that
/// unpacks the cities list should use this constant rather than a copy of it.
pub const MAX_FILE_BYTES: u64 = 256 << 20;
const COLUMNS_USED: usize = 11;

/// The entry-count caps [`GeoNames::parse`] applies (a parameter so tests can use tiny ones).
#[derive(Clone, Copy)]
struct Caps {
    places: usize,
    lookups: usize,
}
const CAPS: Caps = Caps { places: MAX_PLACES, lookups: MAX_LOOKUPS };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Consent {
    Granted,
    Denied,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Place {
    /// Empty from the offline place names.
    pub sublocation: String,
    pub city: String,
    pub state: String,
    pub country: String,
    /// ISO 3166-1 alpha-2, upper case.
    pub iso: String,
    /// Whole metres from the position asked about to the town found (offline); 0 from an online lookup.
    pub distance: f64,
}

#[derive(Clone, Debug)]
struct City {
    name: String,
    at: LatLon,
    country: String,
    admin1: String,
}

#[derive(Clone, Debug, Default)]
pub struct GeoNames {
    cities: Vec<City>,
    cells: HashMap<(i32, i32), Vec<u32>>,
    admin1: HashMap<String, String>,
    countries: HashMap<String, String>,
    /// A list ran into its entry cap and the rest of it was ignored.
    truncated: bool,
    /// Non-blank lines (of all three lists) that could not be read and were left out.
    skipped_lines: usize,
}

/// The 1° cell a position is indexed under, longitude wrapped into -180..=179.
fn cell(p: LatLon) -> (i32, i32) {
    (p.lat.floor() as i32, wrap_lon(p.lon.floor() as i32))
}

fn wrap_lon(x: i32) -> i32 {
    (x + 180).rem_euclid(360) - 180
}

/// A dump field as kept: trimmed and at most [`MAX_NAME_CHARS`] characters (cut on a char boundary).
fn field(s: &str) -> String {
    s.trim().chars().take(MAX_NAME_CHARS).collect()
}

/// A dump file as text: a regular file of at most `max` bytes holding valid UTF-8 (a device, a
/// huge file or a damaged one is refused rather than read lossily).
fn read_capped(path: &Path, max: u64) -> std::io::Result<String> {
    // (looked at before it is opened: a FIFO named for a dump file is not opened, which would block)
    let bytes = lcc_readcap::read(path, max).map_err(|e| match e {
        lcc_readcap::ReadError::NotAFile => std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"),
        lcc_readcap::ReadError::TooLarge(_) => std::io::Error::new(std::io::ErrorKind::InvalidData, format!("larger than {} MB", max >> 20)),
        lcc_readcap::ReadError::Io(e) => e,
    })?;
    String::from_utf8(bytes).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not valid UTF-8 text"))
}

/// One cities line as a [`City`]; `None` for too few columns, a bad position or an empty name.
fn parse_city(line: &str) -> Option<City> {
    let f: Vec<&str> = line.split('\t').take(COLUMNS_USED).collect();
    // 1 name, 4 latitude, 5 longitude, 8 country code, 10 admin1 code
    let (name, lat, lon, cc) = (f.get(1)?, f.get(4)?, f.get(5)?, f.get(8)?);
    let at = LatLon::new(lat.trim().parse::<f64>().ok()?, lon.trim().parse::<f64>().ok()?);
    let name = field(name);
    if !at.is_valid() || name.is_empty() {
        return None;
    }
    Some(City { name, at, country: field(cc).to_ascii_uppercase(), admin1: f.get(10).map(|a| field(a)).unwrap_or_default() })
}

/// Whether a town `d` metres away is near enough to report.
fn in_range(d: f64) -> bool {
    d <= OFFLINE_MAX_KM * 1000.0
}

impl GeoNames {
    /// Index a GeoNames dump (tab-separated; malformed lines are skipped, never an error, and
    /// counted in [`GeoNames::skipped_lines`]; a list past its cap sets [`GeoNames::truncated`]).
    pub fn parse(cities: &str, admin1: Option<&str>, countries: Option<&str>) -> GeoNames {
        Self::parse_with(cities, admin1, countries, CAPS)
    }

    fn parse_with(cities: &str, admin1: Option<&str>, countries: Option<&str>, caps: Caps) -> GeoNames {
        let mut g = GeoNames::default();
        for line in cities.lines().filter(|l| !l.trim().is_empty()) {
            if g.cities.len() >= caps.places {
                g.truncated = true;
                break;
            }
            let Some(city) = parse_city(line) else {
                g.skipped_lines += 1;
                continue;
            };
            let Ok(i) = u32::try_from(g.cities.len()) else {
                g.truncated = true;
                break;
            };
            g.cells.entry(cell(city.at)).or_default().push(i);
            g.cities.push(city);
        }
        for line in admin1.unwrap_or("").lines().filter(|l| !l.trim().is_empty()) {
            if g.admin1.len() >= caps.lookups {
                g.truncated = true;
                break;
            }
            let mut f = line.split('\t');
            match (f.next(), f.next()) {
                (Some(code), Some(name)) => {
                    g.admin1.insert(field(code), field(name));
                }
                _ => g.skipped_lines += 1,
            }
        }
        for line in countries.unwrap_or("").lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
            if g.countries.len() >= caps.lookups {
                g.truncated = true;
                break;
            }
            let f: Vec<&str> = line.split('\t').take(5).collect();
            match (f.first(), f.get(4)) {
                (Some(iso), Some(name)) => {
                    g.countries.insert(field(iso).to_ascii_uppercase(), field(name));
                }
                _ => g.skipped_lines += 1,
            }
        }
        g
    }

    /// Read [`GEONAMES_FILES`] from `dir` (the admin1 and country files are optional: absent is
    /// fine, unreadable is an error). A missing or empty cities list is an error that says so.
    pub fn load(dir: &Path) -> Result<GeoNames, GeoError> {
        Self::load_capped(dir, MAX_FILE_BYTES)
    }

    fn load_capped(dir: &Path, max: u64) -> Result<GeoNames, GeoError> {
        let unreadable = |n: &str, e: &std::io::Error| GeoError::Io(format!("{n} can't be read ({e})"));
        let optional = |n: &str| match read_capped(&dir.join(n), max) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(unreadable(n, &e)),
        };
        let cities = match read_capped(&dir.join(GEONAMES_FILES[0]), max) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GeoError::Io(format!("the place names aren't downloaded ({e})"))),
            Err(e) => return Err(unreadable(GEONAMES_FILES[0], &e)),
        };
        let g = GeoNames::parse(&cities, optional(GEONAMES_FILES[1])?.as_deref(), optional(GEONAMES_FILES[2])?.as_deref());
        if g.is_empty() {
            return Err(GeoError::Invalid("the place names file holds no places".into()));
        }
        Ok(g)
    }

    /// A list hit its entry cap: the places (or names) past it are not in this index.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Lines that could not be read and were left out (blank lines and `#` comments are not counted).
    pub fn skipped_lines(&self) -> usize {
        self.skipped_lines
    }

    pub fn len(&self) -> usize {
        self.cities.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cities.is_empty()
    }

    /// The nearest town within [`OFFLINE_MAX_KM`]; `None` for an invalid position or open country.
    pub fn reverse(&self, p: LatLon) -> Option<Place> {
        if !p.is_valid() {
            return None;
        }
        let (cy, _) = cell(p);
        // a degree of latitude is ~111 km, so ±1 cell row covers the radius; a degree of longitude
        // shrinks with cos(latitude), so the columns searched widen towards the poles (all of them
        // once the radius reaches round the pole)
        let reach = (OFFLINE_MAX_KM * 1000.0 / crate::mercator::EARTH_RADIUS_M).sin();
        let shrink = p.lat.to_radians().cos();
        let (x0, x1) = if shrink <= reach {
            (-180, 179)
        } else {
            let half = (reach / shrink).asin().to_degrees();
            ((p.lon - half).floor() as i32, (p.lon + half).floor() as i32)
        };
        let mut best: Option<(f64, &City)> = None;
        for y in cy.saturating_sub(1)..=cy.saturating_add(1) {
            for x in x0..=x1 {
                for &i in self.cells.get(&(y, wrap_lon(x))).into_iter().flatten() {
                    let Some(c) = self.cities.get(i as usize) else { continue };
                    let d = distance_m(p, c.at);
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, c));
                    }
                }
            }
        }
        let (d, c) = best?;
        in_range(d).then(|| Place {
            sublocation: String::new(),
            city: c.name.clone(),
            state: self.admin1.get(&format!("{}.{}", c.country, c.admin1)).cloned().unwrap_or_default(),
            country: self.countries.get(&c.country).cloned().unwrap_or_else(|| c.country.clone()),
            iso: c.country.clone(),
            distance: d.round(),
        })
    }
}

/// What a place-names folder looked like when it was read: the size and time of each of
/// [`GEONAMES_FILES`] (`None` for a file that isn't there).
type Stamp = [Option<(u64, Option<std::time::SystemTime>)>; 3];

fn stamp(dir: &Path) -> Stamp {
    GEONAMES_FILES.map(|n| std::fs::metadata(dir.join(n)).ok().map(|m| (m.len(), m.modified().ok())))
}

/// The one loader every reader of the place names shares (the engine's lookups and the Map module's
/// overlay): the parsed [`GeoNames`] of a folder, kept while none of its three files changes in size or
/// time, so a new download is picked up and a damaged folder is not re-parsed on every call. A failure
/// is kept the same way (and handed back as the same error) until the folder changes.
#[derive(Default)]
pub struct GeoNamesCache {
    held: Option<(std::path::PathBuf, Stamp, Result<Arc<GeoNames>, GeoError>)>,
    /// Names that stand in for a folder (a caller that parsed them itself): [`GeoNamesCache::pinned`].
    pinned: Option<Arc<GeoNames>>,
}

impl GeoNamesCache {
    /// A cache that answers `names` for every folder and reads nothing.
    pub fn pinned(names: Arc<GeoNames>) -> GeoNamesCache {
        GeoNamesCache { held: None, pinned: Some(names) }
    }

    /// The names this cache was given with [`GeoNamesCache::pinned`], if any (what a caller with no folder shows).
    pub fn pinned_names(&self) -> Option<Arc<GeoNames>> {
        self.pinned.clone()
    }

    /// The names a folder holds ([`GeoNames::load`]), re-read only when it changed since the last call.
    pub fn load(&mut self, dir: &Path) -> Result<Arc<GeoNames>, GeoError> {
        self.load_with(dir, GeoNames::load)
    }

    fn load_with(&mut self, dir: &Path, read: impl FnOnce(&Path) -> Result<GeoNames, GeoError>) -> Result<Arc<GeoNames>, GeoError> {
        if let Some(n) = &self.pinned {
            return Ok(n.clone());
        }
        let now = stamp(dir);
        if let Some((d, s, r)) = &self.held
            && d == dir
            && *s == now
        {
            return r.clone();
        }
        let r = read(dir).map(Arc::new);
        self.held = Some((dir.to_path_buf(), now, r.clone()));
        r
    }
}

/// Parse a Nominatim `/reverse?format=jsonv2` answer.
pub fn parse_nominatim(v: &serde_json::Value) -> Option<Place> {
    let a = v.get("address")?;
    let s =
        |keys: &[&str]| keys.iter().find_map(|k| a.get(*k).and_then(serde_json::Value::as_str).filter(|v| !v.is_empty())).unwrap_or("").to_string();
    let p = Place {
        sublocation: s(&["suburb", "neighbourhood", "quarter", "hamlet", "road"]),
        city: s(&["city", "town", "village", "municipality"]),
        state: s(&["state", "region", "province"]),
        country: s(&["country"]),
        iso: s(&["country_code"]).to_ascii_uppercase(),
        distance: 0.0,
    };
    (p != Place::default()).then_some(p)
}

/// Parse a Nominatim `/search?format=jsonv2` answer: `(display name, position)`.
pub fn parse_search(v: &serde_json::Value) -> Vec<(String, LatLon)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let f = |k: &str| r.get(k).and_then(|x| x.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| x.as_f64()));
            let p = LatLon::new(f("lat")?, f("lon")?);
            let name = r.get("display_name").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
            p.is_valid().then_some((name, p))
        })
        .take(5)
        .collect()
}

/// Percent-encode a query string value.
pub fn encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub use online::*;

#[cfg(not(target_arch = "wasm32"))]
mod online {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use lcc_net::{Client, ClientConfig};

    use super::*;

    /// A Nominatim-compatible endpoint (`…/reverse`), rate-limited to one request per `interval`.
    #[derive(Debug)]
    pub struct Nominatim {
        client: Client,
        pub endpoint: String,
        pub interval: Duration,
        pub language: String,
        last: Mutex<Option<Instant>>,
    }

    impl Nominatim {
        pub fn new(endpoint: &str) -> Result<Nominatim, GeoError> {
            if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
                return Err(GeoError::Invalid("the geocoding endpoint starts with https:// (or http://)".into()));
            }
            let client = Client::new(ClientConfig { max_body: 1024 * 1024, stall_timeout: Duration::from_secs(20), ..ClientConfig::default() })
                .map_err(|e| GeoError::Net(e.to_string()))?;
            Ok(Nominatim { client, endpoint: endpoint.to_string(), interval: Duration::from_secs(1), language: "en".into(), last: Mutex::new(None) })
        }

        /// Sleep until the rate limit allows the next request.
        fn wait_turn(&self) {
            let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(t) = *last {
                let since = t.elapsed();
                if since < self.interval {
                    std::thread::sleep(self.interval.saturating_sub(since));
                }
            }
            *last = Some(Instant::now());
        }

        /// One lookup. Refuses without consent; waits to respect the rate limit.
        pub fn reverse(&self, consent: Consent, p: LatLon) -> Result<Option<Place>, GeoError> {
            if consent != Consent::Granted {
                return Err(GeoError::NoConsent);
            }
            if !p.is_valid() {
                return Ok(None);
            }
            self.wait_turn();
            let sep = if self.endpoint.contains('?') { '&' } else { '?' };
            let url = format!("{}{sep}format=jsonv2&zoom=14&addressdetails=1&lat={:.6}&lon={:.6}", self.endpoint, p.lat, p.lon);
            let v: serde_json::Value = self
                .client
                .get(&url)
                .header("Accept-Language", &self.language)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| GeoError::Net(format!("reverse geocoding: {e}")))?;
            Ok(parse_nominatim(&v))
        }
    }

    /// Longest search text sent, in bytes.
    const MAX_QUERY_BYTES: usize = 300;

    impl Nominatim {
        /// The `/search` URL for `query`: the endpoint's `/reverse` is swapped for `/search` (any
        /// `?…` the endpoint carries is kept). An empty or over-long text, or an endpoint that is
        /// not a `…/reverse` one, is an error rather than an empty answer.
        fn search_url(&self, query: &str) -> Result<String, GeoError> {
            let q = query.trim();
            if q.is_empty() {
                return Err(GeoError::Invalid("the search text is empty".into()));
            }
            if q.len() > MAX_QUERY_BYTES {
                return Err(GeoError::Invalid(format!("the search text is longer than {MAX_QUERY_BYTES} bytes")));
            }
            let (path, extra) = match self.endpoint.split_once('?') {
                Some((p, rest)) => (p, Some(rest)),
                None => (self.endpoint.as_str(), None),
            };
            let Some(base) = path.strip_suffix("/reverse") else {
                return Err(GeoError::Invalid("place search needs a geocoding endpoint that ends in /reverse".into()));
            };
            let mut url = format!("{base}/search?format=jsonv2&limit=5&q={}", encode_query(q));
            if let Some(rest) = extra {
                url.push('&');
                url.push_str(rest);
            }
            Ok(url)
        }

        /// Forward search (the map's search box): `query` → up to 5 `(display name, position)`.
        /// The endpoint's `/reverse` is swapped for `/search`. Consent and rate limit as
        /// [`Nominatim::reverse`]; a bad query or endpoint is an error, no results is `Ok(vec![])`.
        pub fn search(&self, consent: Consent, query: &str) -> Result<Vec<(String, LatLon)>, GeoError> {
            if consent != Consent::Granted {
                return Err(GeoError::NoConsent);
            }
            let url = self.search_url(query)?;
            self.wait_turn();
            let v: serde_json::Value = self
                .client
                .get(&url)
                .header("Accept-Language", &self.language)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| GeoError::Net(format!("place search: {e}")))?;
            Ok(parse_search(&v))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn at(endpoint: &str) -> Nominatim {
            Nominatim::new(endpoint).unwrap()
        }

        #[test]
        fn search_text_boundaries_are_errors_not_empty_answers() {
            let n = at("https://example.test/reverse");
            for q in ["", "   ", "\t\n"] {
                assert!(matches!(n.search(Consent::Granted, q), Err(GeoError::Invalid(_))), "{q:?}");
            }
            // 300 bytes is the longest sent, 301 the first refused (trimmed first, counted in bytes)
            assert!(n.search_url(&"a".repeat(MAX_QUERY_BYTES)).is_ok());
            assert!(n.search_url(&format!("  {}  ", "a".repeat(MAX_QUERY_BYTES))).is_ok());
            assert!(matches!(n.search(Consent::Granted, &"a".repeat(MAX_QUERY_BYTES + 1)), Err(GeoError::Invalid(_))));
            // 150 two-byte characters is 300 bytes; 151 is over
            assert!(n.search_url(&"é".repeat(150)).is_ok());
            assert!(n.search_url(&"é".repeat(151)).is_err());
            // consent is checked before the text
            assert_eq!(n.search(Consent::Denied, ""), Err(GeoError::NoConsent));
        }

        #[test]
        fn search_url_swaps_reverse_for_search() {
            assert_eq!(
                at("https://example.test/nominatim/reverse").search_url(" São Paulo ").unwrap(),
                "https://example.test/nominatim/search?format=jsonv2&limit=5&q=S%C3%A3o+Paulo"
            );
            // a query string on the endpoint is kept, and does not hide the /reverse suffix
            assert_eq!(
                at("https://example.test/reverse?email=a%40b.c").search_url("x").unwrap(),
                "https://example.test/search?format=jsonv2&limit=5&q=x&email=a%40b.c"
            );
            // an endpoint that is not a /reverse one is refused rather than sent a search
            for e in ["https://example.test/geocode", "https://example.test/reverse/", "https://example.test/x?next=/reverse"] {
                assert!(matches!(at(e).search_url("x"), Err(GeoError::Invalid(_))), "{e}");
            }
        }

        #[test]
        fn requests_wait_for_the_rate_limit() {
            let mut n = at("https://example.test/reverse");
            n.interval = Duration::from_millis(80);
            let t0 = Instant::now();
            n.wait_turn();
            n.wait_turn();
            assert!(t0.elapsed() >= Duration::from_millis(80), "{:?}", t0.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CITIES: &str = "2988507\tParis\tParis\t\t48.85341\t2.3488\tP\tPPLC\tFR\t\t11\t75\t\t\t2138551\t\t42\tEurope/Paris\t2024-01-01\n\
                          2643743\tLondon\tLondon\t\t51.50853\t-0.12574\tP\tPPLC\tGB\t\tENG\t\t\t\t8961989\t\t25\tEurope/London\t2024-01-01\n\
                          bad line\n\
                          1\tNowhere\tx\t\tNaN\t0\tP\tP\tXX\n";

    #[test]
    fn offline_nearest_place() {
        let g = GeoNames::parse(CITIES, Some("FR.11\tÎle-de-France\nGB.ENG\tEngland\n"), Some("#ISO\tx\nFR\tFRA\t250\tFR\tFrance\n"));
        assert_eq!(g.len(), 2);
        let p = g.reverse(LatLon::new(48.86, 2.34)).unwrap();
        assert_eq!(
            p,
            Place {
                sublocation: String::new(),
                city: "Paris".into(),
                state: "Île-de-France".into(),
                country: "France".into(),
                iso: "FR".into(),
                distance: p.distance
            }
        );
        assert!(p.distance > 0.0 && p.distance < 2_000.0, "{}", p.distance);
        assert_eq!(p.distance, p.distance.round(), "whole metres");
        let l = g.reverse(LatLon::new(51.5, -0.1)).unwrap();
        assert_eq!((l.city.as_str(), l.state.as_str(), l.country.as_str()), ("London", "England", "GB"));
        assert!(g.reverse(LatLon::new(0.0, 0.0)).is_none());
        assert!(g.reverse(LatLon::new(f64::NAN, 0.0)).is_none());
        // across the antimeridian cell boundary
        let fiji = GeoNames::parse("1\tX\tX\t\t-17.0\t179.9\tP\tP\tFJ\t\t\n", None, None);
        assert!(fiji.reverse(LatLon::new(-17.0, -179.95)).is_some());
    }

    /// Near the poles a degree of longitude is a few kilometres: a town 40 km east, several cells
    /// away, is still found (Longyearbyen at 78° N is ~1.8° of longitude from a point 40 km west).
    #[test]
    fn high_latitude_towns_are_found_across_many_cells() {
        let g = GeoNames::parse("1\tLongyearbyen\tx\t\t78.2232\t15.6267\tP\tP\tSJ\t\t\n", None, None);
        let west = LatLon::new(78.2232, 15.6267 - 1.75);
        let p = g.reverse(west).unwrap();
        assert_eq!(p.city, "Longyearbyen");
        assert!(p.distance < OFFLINE_MAX_KM * 1000.0);
        // at the pole every column is searched; nothing panics
        assert!(g.reverse(LatLon::new(90.0, 0.0)).is_none());
        assert!(g.reverse(LatLon::new(-90.0, 180.0)).is_none());
    }

    /// A town `km` kilometres due north of `from` (the same sphere `distance_m` measures on).
    fn north(from: LatLon, km: f64) -> LatLon {
        LatLon::new(from.lat + (km * 1000.0 / crate::mercator::EARTH_RADIUS_M).to_degrees(), from.lon)
    }

    fn one_town(at: LatLon) -> GeoNames {
        GeoNames::parse(&format!("1\tTown\tx\t\t{}\t{}\tP\tP\tNO\t\t\n", at.lat, at.lon), None, None)
    }

    /// The 50 km cut-off at 49 / 51 km, with the town in the query's own cell row, the row above
    /// and the row below (a `cy..=cy` search misses the last two).
    #[test]
    fn the_radius_is_fifty_kilometres_in_every_cell_row() {
        assert_eq!(OFFLINE_MAX_KM, 50.0);
        for (lat, label) in [(10.5, "same row"), (10.99, "town in the row above"), (10.01, "town in the row below")] {
            let q = LatLon::new(lat, 10.5);
            let sign = if lat < 10.5 { -1.0 } else { 1.0 };
            for (km, found) in [(49.0, true), (51.0, false)] {
                let town = north(q, sign * km);
                let d = distance_m(q, town);
                assert!((d / 1000.0 - km).abs() < 0.01, "{label}: fixture is {d} m");
                let r = one_town(town).reverse(q);
                assert_eq!(r.is_some(), found, "{label}: {km} km");
                if let Some(p) = r {
                    assert_eq!(p.distance, d.round());
                }
            }
        }
        // the comparison is `<=`: exactly the radius is in, a hair past it is out
        assert!(in_range(50_000.0));
        assert!(in_range(49_999.999));
        assert!(!in_range(50_000.001));
    }

    /// A town in the next row north or south, a few km away, is found from either side.
    #[test]
    fn neighbouring_cell_rows_are_searched_both_ways() {
        let t = LatLon::new(49.02, 5.5);
        assert_eq!(one_town(t).reverse(LatLon::new(48.98, 5.5)).map(|p| p.city).as_deref(), Some("Town"));
        let t = LatLon::new(48.98, 5.5);
        assert_eq!(one_town(t).reverse(LatLon::new(49.02, 5.5)).map(|p| p.city).as_deref(), Some("Town"));
        // negative latitudes floor the other way: -0.02 is row -1, +0.02 is row 0
        assert!(one_town(LatLon::new(-0.02, 5.5)).reverse(LatLon::new(0.02, 5.5)).is_some());
        assert!(one_town(LatLon::new(0.02, 5.5)).reverse(LatLon::new(-0.02, 5.5)).is_some());
    }

    /// Towns west and east of the query, several cells away at high latitude, near the antimeridian
    /// both ways, and near the pole (where every column is searched).
    #[test]
    fn high_latitude_towns_are_found_from_both_sides_and_across_the_antimeridian() {
        let city = |lat: f64, lon: f64| GeoNames::parse(&format!("1\tX\tX\t\t{lat}\t{lon}\tP\tP\tNO\t\t\n"), None, None);
        // 70 N: a degree of longitude is ~38 km, so 1.2 degrees (45.6 km) is two cells either way
        assert_eq!(city(70.0, 0.9).reverse(LatLon::new(70.0, 2.1)).unwrap().city, "X", "town west of the query");
        assert_eq!(city(70.0, 2.1).reverse(LatLon::new(70.0, 0.9)).unwrap().city, "X", "town east of the query");
        // 64 N: 1.02 degrees is ~49.7 km and two cells apart
        assert_eq!(city(64.0, 0.99).reverse(LatLon::new(64.0, 2.01)).unwrap().city, "X");
        assert_eq!(city(64.0, 2.01).reverse(LatLon::new(64.0, 0.99)).unwrap().city, "X");
        // across the antimeridian, two cells apart, both ways
        assert_eq!(city(70.0, 178.9).reverse(LatLon::new(70.0, -179.9)).unwrap().city, "X");
        assert_eq!(city(70.0, -179.9).reverse(LatLon::new(70.0, 178.9)).unwrap().city, "X");
        // ~80 km away is out
        assert!(city(70.0, 0.0).reverse(LatLon::new(70.0, 2.1)).is_none());
        assert!(city(70.0, 2.1).reverse(LatLon::new(70.0, 0.0)).is_none());
        // very near the pole every longitude is close; a little further out they are not
        assert_eq!(city(89.9, 0.5).reverse(LatLon::new(89.9, 100.0)).unwrap().city, "X");
        assert!(city(89.4, 0.0).reverse(LatLon::new(89.4, 60.0)).is_none(), "~67 km apart on the 89.4 parallel");
        assert_eq!(city(89.4, 0.0).reverse(LatLon::new(89.4, 40.0)).unwrap().city, "X", "~46 km apart");
        // a town on the antimeridian from either side
        let g = GeoNames::parse("1\tTaveuni\tx\t\t0.0\t180.0\tP\tP\tFJ\t\t\n", None, None);
        for lon in [179.9, -179.9, 180.0, -180.0] {
            assert_eq!(g.reverse(LatLon::new(0.0, lon)).map(|p| p.city).as_deref(), Some("Taveuni"), "from {lon}");
        }
    }

    /// The entry caps: one below, at, and one above, for the places and for both lookup lists; a
    /// list that ends exactly at its cap is not truncated, and skipped lines are counted.
    #[test]
    fn entry_caps_set_the_truncated_flag_only_when_something_was_left_out() {
        let caps = Caps { places: 3, lookups: 2 };
        let town = |i: usize| format!("{i}\tT{i}\tx\t\t10\t{i}\tP\tP\tFR\t\t1\n");
        for (n, cut) in [(2, false), (3, false), (4, true)] {
            let text: String = (0..n).map(town).collect::<String>() + "\n";
            let g = GeoNames::parse_with(&text, None, None, caps);
            assert_eq!((g.len(), g.truncated()), (n.min(3), cut), "{n} places");
        }
        for (n, cut) in [(1, false), (2, false), (3, true)] {
            let list: String = (0..n).map(|i| format!("FR.{i}\tName {i}\n")).collect();
            let g = GeoNames::parse_with(&town(0), Some(&list), None, caps);
            assert_eq!((g.admin1.len(), g.truncated()), (n.min(2), cut), "{n} admin1 rows");
            let list: String = (0..n).map(|i| format!("C{i}\tCCC\t1\tC{i}\tCountry {i}\n")).collect();
            let g = GeoNames::parse_with(&town(0), None, Some(&format!("#header\n{list}")), caps);
            assert_eq!((g.countries.len(), g.truncated()), (n.min(2), cut), "{n} country rows");
        }
        // the real size is the documented cap
        assert!(!GeoNames::parse(&town(1), None, None).truncated());
        // unreadable lines are counted; blank lines and # comments are not
        let g = GeoNames::parse("bad\n\n1\tNowhere\tx\t\tNaN\t0\tP\tP\tXX\n   \n", Some("lonely\n\nFR.1\tName\n"), Some("#c\n\nFR\tFRA\n"));
        assert_eq!((g.len(), g.skipped_lines()), (0, 4));
    }

    /// `read_capped` at, below and above its cap; a device, a folder, text that is not UTF-8.
    #[test]
    fn read_capped_refuses_what_is_over_the_cap_or_not_text() {
        let dir = std::env::temp_dir().join(format!("lcc-geo-capped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("dump.txt");
        std::fs::write(&f, "0123456789").unwrap();
        assert_eq!(read_capped(&f, 10).unwrap(), "0123456789", "at the cap");
        assert_eq!(read_capped(&f, 11).unwrap(), "0123456789", "below the cap");
        let e = read_capped(&f, 9).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "one byte over: {e}");
        assert!(e.to_string().contains("larger than"), "{e}");
        std::fs::write(&f, "").unwrap();
        assert_eq!(read_capped(&f, 0).unwrap(), "", "an empty file under a zero cap");
        std::fs::write(&f, b"Z\xFCrich\xFF\n").unwrap();
        let e = read_capped(&f, 100).unwrap_err();
        assert!(e.to_string().contains("UTF-8"), "{e}");
        assert!(read_capped(&dir, 100).is_err(), "a folder");
        assert_eq!(read_capped(&dir.join("missing"), 100).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        #[cfg(unix)]
        assert!(read_capped(Path::new("/dev/zero"), 10).is_err(), "a device");
        // the real cap is the one callers unpack to
        assert_eq!(MAX_FILE_BYTES, 256 << 20);

        // load: the cities file over the cap, and an optional file that is there but unreadable
        let cities = "1\tParis\tx\t\t48.85\t2.35\tP\tP\tFR\t\t11\n";
        std::fs::write(dir.join(GEONAMES_FILES[0]), cities).unwrap();
        assert_eq!(GeoNames::load_capped(&dir, 1000).unwrap().len(), 1, "optional files may be absent");
        let cap = u64::try_from(cities.len()).unwrap();
        assert!(GeoNames::load_capped(&dir, cap).is_ok());
        let e = GeoNames::load_capped(&dir, cap - 1).unwrap_err().to_string();
        assert!(e.contains(GEONAMES_FILES[0]) && e.contains("larger than") && !e.contains("aren't downloaded"), "{e}");
        std::fs::create_dir(dir.join(GEONAMES_FILES[1])).unwrap();
        let e = GeoNames::load_capped(&dir, 1000).unwrap_err().to_string();
        assert!(e.contains(GEONAMES_FILES[1]), "a folder in place of admin1 is reported: {e}");
        std::fs::remove_dir(dir.join(GEONAMES_FILES[1])).unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[2]), "x".repeat(2000)).unwrap();
        assert!(GeoNames::load_capped(&dir, 1000).unwrap_err().to_string().contains(GEONAMES_FILES[2]), "an oversize country list is reported");
        // text that is not UTF-8 in an optional file is an error naming it, not a lossy read or a silent skip (the
        // download refuses the same files, so a folder it wrote always loads)
        for optional in [GEONAMES_FILES[1], GEONAMES_FILES[2]] {
            std::fs::write(dir.join(GEONAMES_FILES[2]), "FR\tFRA\t250\tFR\tFrance\n").unwrap();
            std::fs::write(dir.join(GEONAMES_FILES[1]), "FR.11\tIle\n").unwrap();
            assert!(GeoNames::load_capped(&dir, 1000).is_ok(), "{optional}: both optional files are fine first");
            std::fs::write(dir.join(optional), b"FR\xFF\xFE\n").unwrap();
            let e = GeoNames::load_capped(&dir, 1000).unwrap_err().to_string();
            assert!(e.contains(optional) && e.contains("UTF-8"), "{optional}: {e}");
        }
        // the missing cities file keeps its plain message
        std::fs::remove_file(dir.join(GEONAMES_FILES[0])).unwrap();
        assert!(GeoNames::load(&dir).unwrap_err().to_string().contains("aren't downloaded"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The shared loader reads a folder once while it is unchanged, hands back a failure as the same error without
    /// re-reading, and reads again as soon as any of the three files changes (a new download, a repaired file).
    #[test]
    fn the_cache_reads_again_only_when_the_folder_changes() {
        let dir = std::env::temp_dir().join(format!("lcc-geo-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = GeoNamesCache::default();
        let reads = std::cell::Cell::new(0);
        let load = |cache: &mut GeoNamesCache| {
            cache.load_with(&dir, |d| {
                reads.set(reads.get() + 1);
                GeoNames::load(d)
            })
        };
        // nothing there: an error, and the same error again without a second read
        let first = load(&mut cache).unwrap_err();
        assert_eq!(load(&mut cache).unwrap_err(), first);
        assert_eq!(reads.get(), 1, "a failure is kept until the folder changes");
        // the cities arrive: read again, then kept
        std::fs::write(dir.join(GEONAMES_FILES[0]), "1\tParis\tx\t\t48.85\t2.35\tP\tP\tFR\t\t11\n").unwrap();
        let a = load(&mut cache).unwrap();
        assert!(Arc::ptr_eq(&a, &load(&mut cache).unwrap()));
        assert_eq!(reads.get(), 2);
        // an optional file appearing or changing is a change too (one byte more)
        std::fs::write(dir.join(GEONAMES_FILES[2]), "FR\tFRA\t250\tFR\tFrance\n").unwrap();
        let b = load(&mut cache).unwrap();
        assert!(!Arc::ptr_eq(&a, &b) && reads.get() == 3);
        std::fs::write(dir.join(GEONAMES_FILES[2]), "FR\tFRA\t250\tFR\tFrance!\n").unwrap();
        assert!(!Arc::ptr_eq(&b, &load(&mut cache).unwrap()) && reads.get() == 4);
        // another folder is not served from this one's entry
        let other = std::env::temp_dir().join(format!("lcc-geo-cache-other-{}", std::process::id()));
        assert!(cache.load_with(&other, |_| Err(GeoError::Io("elsewhere".into()))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        // pinned names answer for any folder and read nothing
        let mut pinned = GeoNamesCache::pinned(a.clone());
        assert!(Arc::ptr_eq(&a, &pinned.load(&other).unwrap()));
    }

    /// Hostile dumps: a line of tabs, endless names, huge or missing files, a folder in place of
    /// a file. All are handled as data, never a panic or an unbounded allocation.
    #[test]
    fn hostile_dumps_are_contained() {
        let tabs = format!("1\tX\tx\t\t10\t10\tP\tP\tFR\t\t1{}\n", "\t".repeat(1_000_000));
        assert_eq!(GeoNames::parse(&tabs, None, None).len(), 1);
        let long = format!("1\t{}\tx\t\t10\t10\tP\tP\tFR\t\t1\n", "é".repeat(10_000));
        let g = GeoNames::parse(&long, None, None);
        assert_eq!(g.reverse(LatLon::new(10.0, 10.0)).unwrap().city.chars().count(), MAX_NAME_CHARS);
        assert!(GeoNames::parse("\t\t\t\t\t\t\n junk \n", None, None).is_empty());
        let dir = std::env::temp_dir().join(format!("lcc-geo-hostile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(GEONAMES_FILES[0])).unwrap();
        assert!(GeoNames::load(&dir).is_err(), "a folder named like the file");
        std::fs::remove_dir(dir.join(GEONAMES_FILES[0])).unwrap();
        assert!(GeoNames::load(&dir).is_err(), "missing");
        std::fs::write(dir.join(GEONAMES_FILES[0]), "no places here\n").unwrap();
        assert!(matches!(GeoNames::load(&dir), Err(GeoError::Invalid(_))), "empty list");
        std::fs::write(dir.join(GEONAMES_FILES[0]), "1\tParis\tx\t\t48.85\t2.35\tP\tP\tFR\t\t11\n").unwrap();
        assert_eq!(GeoNames::load(&dir).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nominatim_answers() {
        let v = serde_json::json!({"address": {"suburb": "Le Marais", "city": "Paris", "state": "Île-de-France", "country": "France", "country_code": "fr"}});
        let p = parse_nominatim(&v).unwrap();
        assert_eq!((p.sublocation.as_str(), p.iso.as_str()), ("Le Marais", "FR"));
        assert!(parse_nominatim(&serde_json::json!({"error": "Unable to geocode"})).is_none());
        let r = parse_search(&serde_json::json!([{"lat": "48.85", "lon": "2.35", "display_name": "Paris"}, {"lat": "x"}]));
        assert_eq!(r, vec![("Paris".to_string(), LatLon::new(48.85, 2.35))]);
        assert_eq!(encode_query("São Paulo & co"), "S%C3%A3o+Paulo+%26+co");
    }

    /// Which address key wins, an empty one never hides a later one, and `{}` is no place at all.
    #[test]
    fn nominatim_key_precedence() {
        let city = |a: serde_json::Value| parse_nominatim(&serde_json::json!({ "address": a })).map(|p| p.city);
        assert_eq!(city(serde_json::json!({"city": "C", "town": "T", "village": "V", "municipality": "M"})).as_deref(), Some("C"));
        assert_eq!(city(serde_json::json!({"town": "T", "village": "V"})).as_deref(), Some("T"));
        assert_eq!(city(serde_json::json!({"village": "V", "municipality": "M"})).as_deref(), Some("V"));
        assert_eq!(city(serde_json::json!({"municipality": "M"})).as_deref(), Some("M"));
        assert_eq!(city(serde_json::json!({"city": "", "town": "T"})).as_deref(), Some("T"), "an empty city does not hide the town");
        assert_eq!(city(serde_json::json!({"city": 7, "town": "T"})).as_deref(), Some("T"), "a non-string is skipped");
        assert_eq!(city(serde_json::json!({"country": "France"})).as_deref(), Some(""));
        assert!(city(serde_json::json!({})).is_none());
        assert!(city(serde_json::json!({"city": ""})).is_none(), "all-empty is no place");
        assert!(parse_nominatim(&serde_json::json!({"address": "x"})).is_none(), "an address that is not an object");
    }

    /// A search answer keeps its first five rows (4 and 5 kept, 6 and 7 not).
    #[test]
    fn search_answers_keep_five_rows() {
        let rows = |n: usize| {
            serde_json::Value::Array((0..n).map(|i| serde_json::json!({"lat": "1", "lon": "2", "display_name": format!("P{i}")})).collect())
        };
        assert_eq!(parse_search(&rows(4)).len(), 4);
        assert_eq!(parse_search(&rows(5)).len(), 5);
        let six = parse_search(&rows(6));
        assert_eq!(six.len(), 5);
        assert_eq!(six.last().map(|r| r.0.as_str()), Some("P4"));
        assert!(parse_search(&serde_json::json!({"not": "an array"})).is_empty());
    }

    #[test]
    fn query_encoding() {
        assert_eq!(encode_query("a+b"), "a%2Bb");
        assert_eq!(encode_query("a b"), "a+b");
        assert_eq!(encode_query("~-_."), "~-_.");
        assert_eq!(encode_query("é"), "%C3%A9");
        assert_eq!(encode_query("日"), "%E6%97%A5");
        assert_eq!(encode_query(""), "");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn online_needs_consent_and_works_against_a_fake_server() {
        use std::io::{BufRead, BufReader, Write};
        let n = Nominatim::new(NOMINATIM_DEFAULT).unwrap();
        assert_eq!(n.reverse(Consent::Denied, LatLon::new(1.0, 1.0)), Err(GeoError::NoConsent));
        assert_eq!(n.search(Consent::Denied, "Paris"), Err(GeoError::NoConsent));
        assert!(Nominatim::new("ftp://x").is_err());

        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        // serves a reverse, a second reverse and a search; returns the request lines it saw
        let h = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let (mut s, _) = l.accept().unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                }
                let body = if line.contains("/search") {
                    br#"[{"lat":"48.85","lon":"2.35","display_name":"Paris, France"}]"#.to_vec()
                } else {
                    br#"{"address":{"city":"Paris","country":"France","country_code":"fr"}}"#.to_vec()
                };
                seen.push(line);
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
                let _ = s.write_all(&body);
            }
            seen
        });
        let mut n = Nominatim::new(&format!("http://127.0.0.1:{port}/reverse")).unwrap();
        n.interval = std::time::Duration::from_millis(1);
        let p = n.reverse(Consent::Granted, LatLon::new(48.86, 2.34)).unwrap().unwrap();
        assert_eq!((p.city.as_str(), p.iso.as_str()), ("Paris", "FR"));
        assert_eq!(n.reverse(Consent::Granted, LatLon::new(48.86, 2.34)).unwrap(), Some(p));
        assert_eq!(n.search(Consent::Granted, "Paris & co").unwrap(), vec![("Paris, France".to_string(), LatLon::new(48.85, 2.35))]);
        let seen = h.join().unwrap();
        for l in &seen[..2] {
            assert!(l.contains("/reverse?") && l.contains("lat=48.860000") && l.contains("format=jsonv2"), "{l}");
        }
        assert!(seen[2].starts_with("GET /search?format=jsonv2&limit=5&q=Paris+%26+co "), "{}", seen[2]);
    }

    #[test]
    fn a_fifo_named_for_a_dump_file_is_refused_without_being_opened() {
        let dir = lcc_testkit::TempDir::new("lc-geo-fifo");
        let fifo = dir.join("cities1000.txt");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let got = lcc_testkit::within(10, move || read_capped(&fifo, 1 << 20)).expect("a FIFO must not be opened");
        assert_eq!(got.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }
}
