//! Opt-in reverse geocoding: offline GeoNames (`cities15000`, CC-BY 4.0) or online Nominatim (1 req/s, requires `Consent::Granted`).

use std::collections::HashMap;
use std::path::Path;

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
const MAX_NAME_CHARS: usize = 200;
const MAX_FILE_BYTES: u64 = 256 << 20;
const COLUMNS_USED: usize = 11;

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
    /// Metres from the position asked about to the town found (offline); 0 from an online lookup.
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

/// A dump file as text: a regular file of at most [`MAX_FILE_BYTES`] (a device or a huge file is refused).
fn read_capped(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("larger than {} MB", MAX_FILE_BYTES >> 20)));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl GeoNames {
    /// Index a GeoNames dump (tab-separated; malformed lines are skipped, never an error).
    pub fn parse(cities: &str, admin1: Option<&str>, countries: Option<&str>) -> GeoNames {
        let mut g = GeoNames::default();
        for line in cities.lines() {
            if g.cities.len() >= MAX_PLACES {
                break;
            }
            let f: Vec<&str> = line.split('\t').take(COLUMNS_USED).collect();
            // 1 name, 4 latitude, 5 longitude, 8 country code, 10 admin1 code
            let (Some(name), Some(lat), Some(lon), Some(cc)) = (f.get(1), f.get(4), f.get(5), f.get(8)) else { continue };
            let (Ok(lat), Ok(lon)) = (lat.trim().parse::<f64>(), lon.trim().parse::<f64>()) else { continue };
            let at = LatLon::new(lat, lon);
            let name = field(name);
            if !at.is_valid() || name.is_empty() {
                continue;
            }
            let Ok(i) = u32::try_from(g.cities.len()) else { break };
            g.cells.entry(cell(at)).or_default().push(i);
            g.cities.push(City { name, at, country: field(cc).to_ascii_uppercase(), admin1: f.get(10).map(|a| field(a)).unwrap_or_default() });
        }
        for line in admin1.unwrap_or("").lines() {
            let mut f = line.split('\t');
            if let (Some(code), Some(name)) = (f.next(), f.next()) {
                g.admin1.insert(field(code), field(name));
            }
        }
        for line in countries.unwrap_or("").lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<&str> = line.split('\t').take(5).collect();
            if let (Some(iso), Some(name)) = (f.first(), f.get(4)) {
                g.countries.insert(field(iso).to_ascii_uppercase(), field(name));
            }
        }
        g
    }

    /// Read [`GEONAMES_FILES`] from `dir` (the admin1 and country files are optional). A missing
    /// or empty cities list is an error that says so.
    pub fn load(dir: &Path) -> Result<GeoNames, GeoError> {
        let read = |n: &str| read_capped(&dir.join(n));
        let cities = read(GEONAMES_FILES[0]).map_err(|e| GeoError::Io(format!("the place names aren't downloaded ({e})")))?;
        let g = GeoNames::parse(&cities, read(GEONAMES_FILES[1]).ok().as_deref(), read(GEONAMES_FILES[2]).ok().as_deref());
        if g.is_empty() {
            return Err(GeoError::Invalid("the place names file holds no places".into()));
        }
        Ok(g)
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
        (d <= OFFLINE_MAX_KM * 1000.0).then(|| Place {
            sublocation: String::new(),
            city: c.name.clone(),
            state: self.admin1.get(&format!("{}.{}", c.country, c.admin1)).cloned().unwrap_or_default(),
            country: self.countries.get(&c.country).cloned().unwrap_or_else(|| c.country.clone()),
            iso: c.country.clone(),
            distance: d,
        })
    }
}

/// Parse a Nominatim `/reverse?format=jsonv2` answer.
pub fn parse_nominatim(v: &serde_json::Value) -> Option<Place> {
    let a = v.get("address")?;
    let s = |keys: &[&str]| keys.iter().find_map(|k| a.get(*k).and_then(serde_json::Value::as_str)).unwrap_or("").to_string();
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
                return Err(GeoError::Invalid("the geocoding endpoint starts with https://".into()));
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

    impl Nominatim {
        /// Forward search (the map's search box): `query` → up to 5 `(display name, position)`.
        /// The endpoint's `/reverse` is swapped for `/search`. Consent and rate limit as
        /// [`Nominatim::reverse`].
        pub fn search(&self, consent: Consent, query: &str) -> Result<Vec<(String, LatLon)>, GeoError> {
            if consent != Consent::Granted {
                return Err(GeoError::NoConsent);
            }
            let q = query.trim();
            if q.is_empty() || q.len() > 300 {
                return Ok(Vec::new());
            }
            self.wait_turn();
            let base = self.endpoint.strip_suffix("/reverse").map(|b| format!("{b}/search")).unwrap_or_else(|| self.endpoint.clone());
            let sep = if base.contains('?') { '&' } else { '?' };
            let url = format!("{base}{sep}format=jsonv2&limit=5&q={}", encode_query(q));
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
        let h = std::thread::spawn(move || {
            for _ in 0..2 {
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
                assert!(line.contains("/reverse") && line.contains("lat=48.860000") && line.contains("format=jsonv2"), "{line}");
                let body = br#"{"address":{"city":"Paris","country":"France","country_code":"fr"}}"#.to_vec();
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
                let _ = s.write_all(&body);
            }
        });
        let mut n = Nominatim::new(&format!("http://127.0.0.1:{port}/reverse")).unwrap();
        n.interval = std::time::Duration::from_millis(1);
        let p = n.reverse(Consent::Granted, LatLon::new(48.86, 2.34)).unwrap().unwrap();
        assert_eq!((p.city.as_str(), p.iso.as_str()), ("Paris", "FR"));
        // one more connection for the thread to finish
        let _ = n.reverse(Consent::Granted, LatLon::new(48.86, 2.34));
        h.join().unwrap();
    }
}
