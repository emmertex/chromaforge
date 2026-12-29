//! Plug-in updates (host feature `updates`): the feed a manifest's `updateUrl` names and the update it offers
//! ([`read_feed`]). The feed isn't signed: it only says what to show before anything is downloaded. What installs is
//! the downloaded file, checked against the feed's SHA-256, its own stamped manifest and the author key pinned for the
//! plug-in ([`crate::Manager::install_update`]).
//!
//! A feed is one JSON object: top-level `"format": 1` ([`FORMAT`]; without it the feed offers nothing) and an entry per
//! plug-in under any key (folder name; not read by the app), matched by the entry's `id`:
//!
//! ```json
//! {"format": 1,
//!  "geotag": {"id": "org.example.geotag", "version": "1.3.0",
//!             "url": "https://example.org/geotag-1.3.0.wasm", "sha256": "<64 hex digits>",
//!             "requires": ["settings"], "permissions": ["catalog", "network"],
//!             "changelog": "https://example.org/geotag/CHANGELOG.md", "notes": "Faster lookups."}}
//! ```

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::about::link_field;
use crate::manifest::{MAX_REQUIRES, parse_version, valid_id};
use crate::permissions::{Group, Permissions, Request};
use lcc_pluginkit::text::hidden;

/// Feed format this version reads: a feed's top-level `format` must equal it.
pub const FORMAT: u64 = 1;
/// Largest feed the host reads.
pub const MAX_FEED_BYTES: u64 = 1024 * 1024;
pub const MAX_NOTES_CHARS: usize = 280;
pub const CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;
/// End-to-end fetch deadline (prevents slow-loris stalling).
pub const FETCH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// End-to-end deadline of the marketplace index fetch: the index is a few hundred kilobytes, not a
/// download.
pub const INDEX_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);
const MAX_NOTES_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub version: String,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Feed-declared permission groups (advisory only; file's own manifest is authoritative).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl Offer {
    pub fn missing(&self, features: &[String]) -> Vec<String> {
        self.requires.iter().filter(|r| !features.contains(r)).cloned().collect()
    }

    pub fn adds(&self, installed: &Permissions) -> Vec<String> {
        self.permissions.iter().filter(|g| Group::parse(g).is_some_and(|g| !installed.holds(&Request::group(g)))).cloned().collect()
    }
}

/// The update `feed` offers plug-in `id` over its `installed` version: `Ok(None)` if nothing newer. An unusable entry
/// (unparsable version, unusable field, or two entries with the id) offers nothing, with a line pushed onto `log`
/// saying why; a feed that isn't a JSON object of entries, or whose top-level `format` isn't [`FORMAT`], is an error.
pub fn read_feed(feed: &[u8], id: &str, installed: &str, log: &mut Vec<String>) -> Result<Option<Offer>, String> {
    if feed.len() as u64 > MAX_FEED_BYTES {
        return Err(format!("the update feed is {} bytes (limit {MAX_FEED_BYTES})", feed.len()));
    }
    let v: Value = serde_json::from_slice(feed).map_err(|e| format!("the update feed isn't JSON: {e}"))?;
    let Value::Object(entries) = v else { return Err("the update feed isn't a JSON object of entries".into()) };
    match entries.get("format").map(Value::as_u64) {
        Some(Some(FORMAT)) => {}
        Some(Some(f)) => return Err(format!("the update feed is format {f}; this version of the app reads format {FORMAT}: update the app")),
        Some(None) => return Err(format!("the update feed's `format` isn't a format number (it must be {FORMAT})")),
        None => return Err(format!("the update feed has no `format` (it must be {FORMAT})")),
    }
    let mut mine = entries.values().filter(|e| e.get("id").and_then(Value::as_str) == Some(id));
    let Some(entry) = mine.next() else { return Ok(None) };
    if mine.next().is_some() {
        log.push(format!("update feed: more than one entry has the id {id:?}; none is offered"));
        return Ok(None);
    }
    let installed = parse_version(installed).map_err(|e| format!("the installed version: {e}"))?;
    match read_entry(entry) {
        Ok(offer) => match parse_version(&offer.version) {
            Ok(v) if crate::manifest::version_order(&v, &installed) == std::cmp::Ordering::Greater => Ok(Some(offer)),
            Ok(_) => Ok(None),
            Err(e) => {
                log.push(format!("update feed: the entry for {id:?} is ignored: {e}"));
                Ok(None)
            }
        },
        Err(e) => {
            log.push(format!("update feed: the entry for {id:?} is ignored: {e}"));
            Ok(None)
        }
    }
}

fn read_entry(e: &Value) -> Result<Offer, String> {
    let text = |key: &str| -> Result<&str, String> { e.get(key).and_then(Value::as_str).ok_or_else(|| format!("no `{key}` text")) };
    let version = text("version")?.trim().to_string();
    let mut dropped = Vec::new();
    let url = link_field(e, "url", &mut dropped).ok_or_else(|| dropped.pop().unwrap_or_else(|| "no `url`".into()))?;
    let sha256 = text("sha256")?.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("`sha256` isn't 64 hex digits".into());
    }
    let names = |key: &str| -> Result<Vec<String>, String> {
        match e.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(a)) if a.len() <= MAX_REQUIRES => a
                .iter()
                .map(|n| n.as_str().filter(|n| valid_id(n)).map(str::to_string).ok_or_else(|| format!("`{key}` holds a name that isn't valid")))
                .collect(),
            Some(_) => Err(format!("`{key}` isn't a list of at most {MAX_REQUIRES} names")),
        }
    };
    let requires = names("requires")?;
    let mut permissions = names("permissions")?;
    permissions.retain(|g| Group::parse(g).is_some());
    permissions.dedup();
    // a changelog link the host can't use is left out, as a manifest's is
    let changelog = link_field(e, "changelog", &mut Vec::new());
    let notes = match e.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => plain_notes(s),
        Some(_) => return Err("`notes` isn't text".into()),
    };
    Ok(Offer { version, url, sha256, requires, permissions, changelog, notes })
}

/// Collapses whitespace, strips hidden/control chars, and truncates to `MAX_NOTES_CHARS` on a word boundary.
pub fn plain_notes(notes: &str) -> Option<String> {
    let head = notes.get(..notes.floor_char_boundary(MAX_NOTES_BYTES)).unwrap_or_default();
    let words: Vec<String> =
        head.split_whitespace().map(|w| w.chars().filter(|c| !hidden(*c)).collect::<String>()).filter(|w| !w.is_empty()).collect();
    let text = words.join(" ");
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= MAX_NOTES_CHARS && head.len() == notes.len() {
        return Some(text);
    }
    // room for the ellipsis; back to the last space when there is one in the second half
    let keep: String = text.chars().take(MAX_NOTES_CHARS - 1).collect();
    let cut = match keep.rfind(' ') {
        Some(i) if i >= keep.len() / 2 => keep.get(..i).unwrap_or(&keep),
        _ => &keep,
    };
    Some(format!("{}…", cut.trim_end()))
}

/// Why a fetch failed, and whether it never got through to the host (no network, a host that
/// doesn't answer) as against a host that answered badly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    pub message: String,
    pub unreachable: bool,
}

impl From<String> for FetchError {
    fn from(message: String) -> Self {
        FetchError { message, unreachable: false }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Whether recent requests of any feature say the internet can't be reached. Reads what features
/// reported; sends nothing. Always false in the web build, which has no such answer.
pub fn network_unreachable() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_net::reach::status() == lcc_net::reach::Reach::Unreachable
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Gets a URL's body: the feed, then the update's file. The app's is [`Net`]; tests serve their
/// own.
pub trait Fetch: Send + Sync + std::fmt::Debug {
    /// The body of `url` (an `https://` link), refused past `max` bytes.
    fn get(&self, url: &str, max: u64) -> Result<Vec<u8>, String>;

    /// [`Fetch::get`] that also says whether the host could not be reached. The default knows
    /// nothing of the network, so a failure is a bad answer.
    fn get_checked(&self, url: &str, max: u64) -> Result<Vec<u8>, FetchError> {
        self.get(url, max).map_err(|message| FetchError { message, unreachable: false })
    }

    /// Whether recent requests say the internet can't be reached, so a caller can use what it has
    /// saved instead of starting a fetch that would only wait. Sends nothing. The default doesn't
    /// know (false); [`Net`] reads what every feature reported to `lcc_net::reach`.
    fn network_unreachable(&self) -> bool {
        false
    }

    /// [`Fetch::get_checked`] ending within `deadline` and stopping early when `cancel` goes up.
    /// The default ignores both (a test's fetcher answers at once).
    fn get_within(
        &self,
        url: &str,
        max: u64,
        _deadline: std::time::Duration,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, FetchError> {
        self.get_checked(url, max)
    }
}

/// [`Fetch`] over the network: `https://` only (a redirect to `http://` is refused), a response
/// other than 2xx is an error, and the whole request ends within [`FETCH_DEADLINE`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Net;

#[cfg(not(target_arch = "wasm32"))]
impl Fetch for Net {
    fn get(&self, url: &str, max: u64) -> Result<Vec<u8>, String> {
        self.get_checked(url, max).map_err(|e| e.message)
    }

    fn network_unreachable(&self) -> bool {
        network_unreachable()
    }

    fn get_checked(&self, url: &str, max: u64) -> Result<Vec<u8>, FetchError> {
        self.get_within(url, max, FETCH_DEADLINE, &std::sync::atomic::AtomicBool::new(false))
    }

    fn get_within(&self, url: &str, max: u64, deadline: std::time::Duration, cancel: &std::sync::atomic::AtomicBool) -> Result<Vec<u8>, FetchError> {
        if crate::about::link_host(url).is_none() {
            let message = format!("{}: not an https:// link", url.chars().take(200).collect::<String>());
            return Err(FetchError { message, unreachable: false });
        }
        fetch(url, max, deadline, cancel)
    }
}

/// Gets `url`'s body, at most `max` bytes, the whole request ending within `deadline` (or when
/// `cancel` goes up). How it ended is reported to [`lcc_net::reach`].
#[cfg(not(target_arch = "wasm32"))]
fn fetch(url: &str, max: u64, deadline: std::time::Duration, cancel: &std::sync::atomic::AtomicBool) -> Result<Vec<u8>, FetchError> {
    use lcc_net::{Client, ClientConfig};
    let plain = |message: String| FetchError { message, unreachable: false };
    let config = ClientConfig {
        max_body: max,
        connect_timeout: std::time::Duration::from_secs(10),
        stall_timeout: std::time::Duration::from_secs(30),
        ..ClientConfig::default()
    };
    let client = Client::new(config).map_err(|e| plain(e.to_string()))?;
    within_deadline(deadline, cancel, |stop| {
        let outcome = client.get(url).cancel(stop.clone()).send().and_then(|resp| {
            if (200..300).contains(&resp.status) {
                resp.bytes().map(Ok)
            } else {
                // a host that answered with an error status was reached
                Ok(Err(format!("{url}: HTTP {}", resp.status)))
            }
        });
        lcc_net::reach::report(&outcome);
        match outcome {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(message)) => Err(plain(message)),
            Err(e) => Err(FetchError { unreachable: lcc_net::reach::network_down(&e) == Some(true), message: e.to_string() }),
        }
    })
}

/// Runs `work`, raising the cancel flag it is given once `deadline` has passed or `outer` goes up
/// (a watchdog thread that leaves as soon as `work` returns); work stopped that way is an error
/// saying why.
#[cfg(not(target_arch = "wasm32"))]
fn within_deadline<T, E: From<String>>(
    deadline: std::time::Duration,
    outer: &std::sync::atomic::AtomicBool,
    work: impl FnOnce(&std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<T, E>,
) -> Result<T, E> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    const POLL: std::time::Duration = std::time::Duration::from_millis(20);
    let cancel = Arc::new(AtomicBool::new(false));
    let finished = AtomicBool::new(false);
    let timed_out = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let (cancel_ref, finished_ref, timed_out_ref) = (&cancel, &finished, &timed_out);
        let started = std::thread::Builder::new().name("plugin-update-deadline".into()).spawn_scoped(scope, move || {
            let began = std::time::Instant::now();
            while !finished_ref.load(Ordering::Relaxed) {
                if began.elapsed() >= deadline && !finished_ref.load(Ordering::Relaxed) {
                    timed_out_ref.store(true, Ordering::Relaxed);
                    cancel_ref.store(true, Ordering::Relaxed);
                    return;
                }
                if outer.load(Ordering::Relaxed) {
                    cancel_ref.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(POLL);
            }
        });
        if let Err(e) = started {
            return Err(E::from(e.to_string()));
        }
        let result = work(&cancel);
        finished.store(true, Ordering::Relaxed);
        Ok(result)
    })?;
    if timed_out.load(Ordering::Relaxed) {
        let how = if deadline.as_secs() >= 120 {
            format!("{} minutes", deadline.as_secs() / 60)
        } else if deadline.as_secs() == 60 {
            "a minute".to_string()
        } else {
            format!("{} seconds", deadline.as_secs())
        };
        return Err(E::from(format!("it took longer than {how}")));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(E::from("cancelled".to_string()));
    }
    result
}

#[cfg(target_arch = "wasm32")]
impl Fetch for Net {
    fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
        Err("plug-in updates are not available in the web build".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn entry(version: &str) -> Value {
        json!({"id": "org.x.geo", "version": version, "url": "https://example.org/geo.wasm", "sha256": SHA})
    }

    /// Reads `feed` as plug-in `org.x.geo` would, adding top-level `"format": 1` when the feed is an object without it
    /// (the format tests call [`read_feed`] themselves).
    fn read(feed: &Value, installed: &str) -> (Result<Option<Offer>, String>, Vec<String>) {
        let mut feed = feed.clone();
        if let Some(o) = feed.as_object_mut() {
            o.entry("format").or_insert(json!(1));
        }
        let mut log = Vec::new();
        (read_feed(feed.to_string().as_bytes(), "org.x.geo", installed, &mut log), log)
    }

    /// A feed without top-level `"format": 1` offers nothing, with the reason, even with a newer entry for the plug-in.
    #[test]
    fn a_feed_without_format_1_offers_nothing_and_says_why() {
        let raw = |feed: &Value| read_feed(feed.to_string().as_bytes(), "org.x.geo", "1.0.0", &mut Vec::new());
        let missing = raw(&json!({"a": entry("2.0.0")}));
        assert!(missing.as_ref().is_err_and(|e| e.contains("no `format`")), "a feed without format: {missing:?}");
        let later = raw(&json!({"format": 2, "a": entry("2.0.0")}));
        assert!(later.as_ref().is_err_and(|e| e.contains("format 2") && e.contains("update the app")), "format 2: {later:?}");
        for odd in [json!("1"), json!(1.5), json!(-1), json!(null), json!([1])] {
            let r = raw(&json!({"format": odd, "a": entry("2.0.0")}));
            assert!(r.as_ref().is_err_and(|e| e.contains("isn't a format number")), "format {odd}: {r:?}");
        }
        let ok = raw(&json!({"format": 1, "a": entry("2.0.0")}));
        assert!(ok.is_ok_and(|o| o.is_some()), "format 1 is read");
    }

    #[test]
    fn a_newer_entry_matched_by_its_id_is_offered_whatever_its_key() {
        let feed = json!({"geo-folder": entry("1.2.0"), "other": {"id": "org.x.other", "version": "9.0.0"}, "schema": 2});
        let (offer, log) = read(&feed, "1.1.9");
        let offer = offer.unwrap().unwrap();
        assert_eq!((offer.version.as_str(), offer.url.as_str(), log.len()), ("1.2.0", "https://example.org/geo.wasm", 0));
        // the key alone is no match
        let (offer, _) = read(&json!({"org.x.geo": {"version": "2.0.0"}}), "1.0.0");
        assert_eq!(offer, Ok(None));
    }

    /// Build metadata doesn't make a version newer: the installed version with another `+build`
    /// is the same version, and nothing is offered (it would install as a repair).
    #[test]
    fn the_installed_version_with_other_build_metadata_is_not_offered() {
        for (offered, installed) in [("1.3.0+rebuild", "1.3.0"), ("1.3.0+b.2", "1.3.0+b.1"), ("1.3.0", "1.3.0+b.1")] {
            let (offer, log) = read(&json!({"e": entry(offered)}), installed);
            assert_eq!(offer, Ok(None), "{offered} offered over {installed}; log {log:?}");
        }
        let (offer, _) = read(&json!({"e": entry("1.3.1+b.1")}), "1.3.0+b.9");
        assert!(offer.is_ok_and(|o| o.is_some()), "1.3.1+b.1 is newer than 1.3.0+b.9");
    }

    /// AC-7: only a version above the installed one is offered; a stale or replayed feed offers
    /// nothing; an unparsable version and a repeated id offer nothing and say so in the log.
    #[test]
    fn only_a_newer_parsable_single_entry_is_offered() {
        for installed in ["1.2.0", "1.3.0"] {
            assert_eq!(read(&json!({"a": entry("1.2.0")}), installed), (Ok(None), vec![]), "{installed}");
        }
        let (offer, log) = read(&json!({"a": entry("2.x")}), "1.0.0");
        assert_eq!(offer, Ok(None));
        assert!(log.len() == 1 && log[0].contains("not semver"), "{log:?}");
        let (offer, log) = read(&json!({"a": entry("2.0.0"), "b": entry("3.0.0")}), "1.0.0");
        assert_eq!(offer, Ok(None));
        assert!(log.len() == 1 && log[0].contains("more than one entry"), "{log:?}");
    }

    #[test]
    fn notes_are_plain_text_cut_on_a_word_boundary() {
        assert_eq!(plain_notes("  Faster\n\n lookups.\u{202E} "), Some("Faster lookups.".into()));
        assert_eq!(plain_notes(" \u{200B} "), None);
        let long = "word ".repeat(100);
        let cut = plain_notes(&long).unwrap();
        assert!(cut.chars().count() <= MAX_NOTES_CHARS && cut.ends_with("word…"), "{cut}");
        // one long word is cut where it has to be
        let cut = plain_notes(&"x".repeat(1000)).unwrap();
        assert_eq!(cut.chars().count(), MAX_NOTES_CHARS);
        // markup and links are kept as text
        assert_eq!(plain_notes("<b>See</b> [this](https://x.org)").as_deref(), Some("<b>See</b> [this](https://x.org)"));
    }

    #[test]
    fn declared_groups_and_missing_features() {
        let mut e = entry("2.0.0");
        e["permissions"] = json!(["catalog", "network", "futureGroup"]);
        e["requires"] = json!(["settings", "teleport"]);
        let offer = read(&json!({"a": e}), "1.0.0").0.unwrap().unwrap();
        assert_eq!(offer.permissions, ["catalog", "network"], "unknown groups are left out");
        let installed = Permissions { catalog: true, ..Permissions::default() };
        assert_eq!(offer.adds(&installed), ["network"]);
        assert_eq!(offer.missing(&["settings".to_string()]), ["teleport"]);
    }

    /// A fetch that runs past its deadline (a host sending a byte now and then) is stopped.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_fetch_past_its_deadline_is_stopped_and_a_quick_one_is_not() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        // a host trickling bytes: it goes on until the flag is raised
        let slow = within_deadline(Duration::from_millis(200), &std::sync::atomic::AtomicBool::new(false), |cancel| {
            while !cancel.load(Ordering::Relaxed) {
                if t0.elapsed() > Duration::from_secs(20) {
                    return Ok("never stopped");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err("cancelled".to_string())
        });
        assert!(slow.unwrap_err().contains("took longer than"), "stopped at the deadline");
        assert!(t0.elapsed() < Duration::from_secs(10));
        let t1 = Instant::now();
        assert_eq!(within_deadline::<_, String>(Duration::from_secs(60), &std::sync::atomic::AtomicBool::new(false), |_| Ok(7)), Ok(7));
        assert!(t1.elapsed() < Duration::from_secs(5), "the watchdog leaves when the work is done");
    }

    /// A fetch the user cancels stops at once, well before its deadline, and says it was cancelled.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_cancelled_fetch_stops_before_its_deadline() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};
        let outer = AtomicBool::new(false);
        let t0 = Instant::now();
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                outer.store(true, Ordering::Relaxed);
            });
            within_deadline::<(), String>(Duration::from_secs(300), &outer, |cancel| {
                while !cancel.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err("stopped".to_string())
            })
        });
        assert_eq!(r, Err("cancelled".to_string()));
        assert!(t0.elapsed() < Duration::from_secs(10), "the cancel was not waited out");
    }

    /// A host that sends its body a byte at a time (each well inside the stall timeout) is cut off at
    /// the fetch's deadline.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_trickling_host_is_cut_off_at_the_deadline() {
        use std::io::{Read, Write};
        use std::time::{Duration, Instant};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            // 100 s of body unless the client goes
            for _ in 0..1000 {
                if s.write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let t0 = Instant::now();
        let r = fetch(
            &format!("http://127.0.0.1:{port}/feed.json"),
            MAX_FEED_BYTES,
            Duration::from_millis(800),
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(r.unwrap_err().message.contains("took longer than"), "stopped at the deadline");
        assert!(t0.elapsed() < Duration::from_secs(20), "well before the host was done: {:?}", t0.elapsed());
        let _ = server.join();
    }

    /// AC-7: a malformed feed or entry offers nothing and never panics (beside the hostile-input
    /// tests: `robust.rs` runs every truncation of a feed).
    #[test]
    fn hostile_feeds_offer_nothing() {
        let bad_feeds: [&[u8]; 6] = [b"", b"[]", b"\"x\"", b"{", b"\xff\xfe", b"{\"a\": 1}"];
        for f in bad_feeds {
            let r = read_feed(f, "org.x.geo", "1.0.0", &mut Vec::new());
            assert!(matches!(r, Err(_) | Ok(None)), "{f:?}: {r:?}");
        }
        let huge = vec![b' '; MAX_FEED_BYTES as usize + 1];
        assert!(read_feed(&huge, "org.x.geo", "1.0.0", &mut Vec::new()).is_err());
        let fields = [
            ("url", json!("http://example.org/geo.wasm")),
            ("url", json!(7)),
            ("sha256", json!("abc")),
            ("sha256", json!(null)),
            ("version", json!(2)),
            ("requires", json!("settings")),
            ("requires", json!(["bad name"])),
            ("permissions", json!(vec!["catalog"; 100])),
            ("notes", json!({"text": "x"})),
        ];
        for (key, value) in fields {
            let mut e = entry("2.0.0");
            e[key] = value.clone();
            let (offer, log) = read(&json!({"a": e}), "1.0.0");
            assert_eq!(offer, Ok(None), "{key}: {value}");
            assert_eq!(log.len(), 1, "{key}: {value}: {log:?}");
        }
    }
}
