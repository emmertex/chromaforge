//! The plug-in marketplace behind engine commands: the index is fetched as it is now (no version
//! is pinned in the app), listed and searched, and an entry's module is downloaded, checked
//! against the entry and installed through `plugin.install`'s path. See docs/plugins.md →
//! Marketplace.
//!
//! What is kept ([`lcc_plugins::marketplace::Store`], `marketplace.json` in the plug-ins folder):
//! the user's choice (community entries shown) and the last index fetched. Automatic updates are one setting per plug-in, kept with its entry in `plugins.json` (`plugin.setAutoUpdate`).
//!
//! The network is only touched by [`refresh`] and [`download`], which hold no lock while they
//! wait, so the UI runs them on a worker; [`install_downloaded`] needs the session and runs where
//! commands do.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use lcc_plugins::marketplace::{Entry, Kind, MAX_INDEX_BYTES, Store, Tier, Waiting, newer, platform, sha256_hex};
use lcc_plugins::{Manager, SignerAnswer};
use serde_json::{Value, json};

use super::plugins::{Loaded, install_module, manager, signed_as_pinned, signer_answer};
use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::{Result, Session};
use lcc_plugins::updates::Offer;

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// The marketplace's store, opened on first use beside the plug-ins (in memory when they are).
fn store() -> MutexGuard<'static, Option<Store>> {
    // the manager's lock is taken and dropped first: the two are never held together
    let dir = {
        let g = STORE.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_some() {
            return g;
        }
        drop(g);
        manager().as_ref().and_then(|m| m.dir().map(std::path::Path::to_path_buf))
    };
    let mut g = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    if g.is_none() {
        *g = Some(match dir {
            Some(d) => {
                let (s, why) = Store::open(&d);
                if let Some(why) = why {
                    log::warn!("marketplace: the saved state can't be read and starts empty: {why}");
                }
                s
            }
            None => Store::in_memory(),
        });
    }
    g
}

fn with_store<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut g = store();
    f(g.get_or_insert_with(Store::in_memory))
}

/// Forgets everything the marketplace keeps, for a test that starts from nothing.
pub fn reset_for_test() {
    *STORE.lock().unwrap_or_else(PoisonError::into_inner) = Some(Store::in_memory());
}

/// The index's address: `<PREFIX>_MARKETPLACE` for this run, else `brand.toml`'s. `None`: this
/// build has no marketplace.
pub fn index_url() -> Option<String> {
    lcc_brand::env("MARKETPLACE")
        .or_else(|| Some(lcc_brand::PLUGINS_MARKETPLACE_INDEX.to_string()))
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
}

const NONE: &str = "this build has no plug-in marketplace";

/// What is installed under each id: its version, and whether a pixel filter holds it.
fn installed() -> BTreeMap<String, (String, Kind)> {
    let mut out = BTreeMap::new();
    if let Some(m) = manager().as_ref() {
        for p in m.list() {
            let man = p.plugin.manifest();
            out.insert(man.id.clone(), (man.version.clone(), Kind::Plugin));
        }
    }
    for f in crate::filter_plugins::registry().list() {
        out.insert(f.id().to_string(), (f.manifest().version.clone(), Kind::Filter));
    }
    out
}

/// Where an installed plug-in's update comes from: its own feed (`updateUrl`) when it has one,
/// otherwise the marketplace index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Feed,
    Index,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Feed => "feed",
            Source::Index => "index",
        }
    }
}

/// What the manager knows about an installed plug-in's updates (no pixel filters: they have no
/// feed and no automatic updates).
#[derive(Clone, Debug)]
struct PluginUpdates {
    name: String,
    version: String,
    /// Its manifest names a feed and its file is stamped and signed by the pinned key.
    has_feed: bool,
    /// The update its feed's last check found.
    offer: Option<Offer>,
    auto: bool,
    /// The version the user went back from: the automatic pass leaves it alone.
    declined: Option<String>,
}

fn plugin_updates() -> BTreeMap<String, PluginUpdates> {
    let mut out = BTreeMap::new();
    if let Some(m) = manager().as_ref() {
        for p in m.list() {
            let man = p.plugin.manifest();
            let has_feed = p.update_feed().is_ok();
            out.insert(
                man.id.clone(),
                PluginUpdates {
                    name: man.name.clone(),
                    version: man.version.clone(),
                    has_feed,
                    offer: p.feed_offer().cloned(),
                    auto: p.auto_update(),
                    declined: p.declined().map(str::to_string),
                },
            );
        }
    }
    out
}

fn features() -> Vec<String> {
    manager().as_ref().map(|m| m.features().to_vec()).unwrap_or_default()
}

/// Fetches the index now and keeps it (or why it couldn't be read: the last good one stays).
/// Waits for the network, holding no lock: the UI runs it on a worker. A fetch that never reached
/// the host isn't the day's fetch, so the index stays due.
pub fn refresh() -> std::result::Result<(), String> {
    refresh_until(&std::sync::atomic::AtomicBool::new(false))
}

/// [`refresh`] that stops early when `cancel` goes up, and ends within the index deadline.
pub fn refresh_until(cancel: &std::sync::atomic::AtomicBool) -> std::result::Result<(), String> {
    let url = index_url().ok_or(NONE)?;
    let fetcher = {
        let mut g = manager();
        g.get_or_insert_with(Manager::in_memory).fetcher()
    };
    let fetched = fetcher.get_within(&url, MAX_INDEX_BYTES, lcc_plugins::updates::INDEX_DEADLINE, cancel);
    // stopped by the user: nothing was learned, so nothing is recorded (the index stays due)
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("the fetch was cancelled".to_string());
    }
    let mut log = Vec::new();
    let r = with_store(|s| {
        match fetched {
            Err(e) if e.unreachable => s.record_unreachable(&e.message),
            fetched => s.record_fetch(chrono::Utc::now().timestamp(), fetched.map_err(|e| e.message), &mut log),
        }
        if let Err(e) = s.save() {
            log::warn!("marketplace: {e}");
        }
        s.saved.error.clone()
    });
    for line in log {
        log::warn!("{line}");
    }
    r.map_or(Ok(()), Err)
}

/// Whether recent requests of any feature say the internet can't be reached (they report to
/// `lcc_net::reach`; nothing is sent to find out). The Plug-in Manager then uses what is saved
/// instead of starting fetches that would only wait.
pub fn network_unreachable() -> bool {
    let fetcher = manager().as_ref().map(Manager::fetcher);
    fetcher.map_or_else(lcc_plugins::updates::network_unreachable, |f| f.network_unreachable())
}

/// An index older than this with no fetch error since is called out-of-date too.
const STALE_AFTER_SECS: i64 = 3 * 24 * 60 * 60;

/// Why the updates the index offers may be out of date, for the Installed tab: the last fetch's
/// error, or the age of the index when it hasn't been fetched for a few days. `None` when the
/// index is current (or has never been fetched: nothing is stale yet).
pub fn index_notice() -> Option<String> {
    index_url()?;
    let now = chrono::Utc::now().timestamp();
    with_store(|s| {
        if let Some(e) = &s.saved.error {
            return Some(e.clone());
        }
        let at = s.saved.fetched_at?;
        let days = now.saturating_sub(at) / (24 * 60 * 60);
        (now.saturating_sub(at) >= STALE_AFTER_SECS).then(|| format!("it was last fetched {days} days ago"))
    })
}

/// One entry as `marketplace.list` gives it: the index's fields, and how it stands here.
fn entry_info(
    e: &Entry,
    installed: &BTreeMap<String, (String, Kind)>,
    features: &[String],
    plugin: Option<&PluginUpdates>,
    waiting: Option<&Waiting>,
) -> Value {
    let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
    let have = installed.get(&e.id);
    let missing = e.missing(features);
    let supported = e.supports(platform());
    if let Some(o) = v.as_object_mut() {
        o.insert("installed".into(), json!(have.map(|(version, _)| version)));
        // an id the other kind of module holds here can't be installed over
        o.insert("conflict".into(), json!(have.is_some_and(|(_, kind)| *kind != e.kind)));
        // the plug-in's own feed decides when it has one: the index's newer version is not offered over it
        let source = update_source(e, have, plugin);
        o.insert("update".into(), json!(source.is_some()));
        o.insert("updateSource".into(), json!(source.map(Source::name)));
        o.insert("supported".into(), json!(supported));
        o.insert("installable".into(), json!(supported && missing.is_empty()));
        o.insert("missing".into(), json!(missing));
        o.insert("autoUpdate".into(), json!(plugin.is_some_and(|p| p.auto)));
        let offered = plugin.filter(|p| p.has_feed).and_then(|p| p.offer.as_ref()).map_or(e.version.as_str(), |o| o.version.as_str());
        o.insert("waiting".into(), json!(waiting.filter(|w| w.version == offered)));
    }
    v
}

/// Where entry `e`'s update would come from, if it has one: the installed plug-in's feed when it
/// has one (and its last check found an update), else the index when it lists a newer version.
fn update_source(e: &Entry, have: Option<&(String, Kind)>, plugin: Option<&PluginUpdates>) -> Option<Source> {
    let (version, kind) = have?;
    if *kind != e.kind {
        return None;
    }
    match plugin {
        Some(p) if p.has_feed => p.offer.as_ref().map(|_| Source::Feed),
        _ => newer(&e.version, version).then_some(Source::Index),
    }
}

fn list(_: &mut Session, p: &Value) -> Result<Value> {
    Ok(listing(p))
}

/// `marketplace.list`: the last index fetched, filtered. Fetches nothing.
pub fn listing(p: &Value) -> Value {
    let (installed, features, plugins) = (installed(), features(), plugin_updates());
    let query = str_param(p, "query").unwrap_or("");
    let only_installed = bool_or(p, "installed", false);
    let only_updates = bool_or(p, "updates", false);
    with_store(|s| {
        let saved = &s.saved;
        let community = p.get("community").and_then(Value::as_bool).unwrap_or(saved.community);
        let all: &[Entry] = saved.index.as_ref().map(|i| i.entries.as_slice()).unwrap_or_default();
        let mut hidden = 0usize;
        let mut updates = 0usize;
        let mut entries = Vec::new();
        for e in all {
            let have = installed.contains_key(&e.id);
            let info = entry_info(e, &installed, &features, plugins.get(&e.id), saved.waiting.get(&e.id));
            let update = info["update"] == json!(true);
            updates = updates.saturating_add(usize::from(update));
            // what is installed is always listed: it can be updated and removed whatever the tier shown
            if e.tier == Tier::Community && !community && !have {
                hidden = hidden.saturating_add(usize::from(e.matches(query)));
                continue;
            }
            if !e.matches(query) || (only_installed && !have) || (only_updates && !update) {
                continue;
            }
            entries.push(info);
        }
        // installed plug-ins whose feed offers an update and the index doesn't list at all: the
        // marketplace window has no row for them, so they are named here for agents
        let feed_only: Vec<Value> = plugins
            .iter()
            .filter(|(id, p)| p.has_feed && p.offer.is_some() && !all.iter().any(|e| &e.id == *id))
            .filter_map(|(id, p)| {
                let o = p.offer.as_ref()?;
                Some(json!({"id": id, "name": p.name, "installed": p.version, "version": o.version, "updateSource": "feed", "autoUpdate": p.auto,
                    "waiting": saved.waiting.get(id).filter(|w| w.version == o.version)}))
            })
            .collect();
        updates = updates.saturating_add(feed_only.len());
        json!({
            "available": index_url().is_some(), "fetchedAt": saved.fetched_at, "generated": saved.index.as_ref().map(|i| i.generated.as_str()),
            "error": saved.error, "community": saved.community, "platform": platform(),
            "source": saved.index.as_ref().and_then(|i| i.source.clone()).or_else(|| Some(lcc_brand::PLUGINS_MARKETPLACE.to_string()).filter(|s| !s.is_empty())),
            "entries": entries, "feedOnly": feed_only, "hiddenCommunity": hidden, "updates": updates, "total": all.len(),
        })
    })
}

fn refresh_cmd(_: &mut Session, p: &Value) -> Result<Value> {
    refresh().map_err(|e| bad("marketplace.refresh", e))?;
    Ok(listing(p))
}

fn set_community(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "marketplace.setCommunity";
    let Some(on) = p.get("on").and_then(Value::as_bool) else { return Err(bad(C, "missing `on`: true or false")) };
    with_store(|s| {
        s.saved.community = on;
        s.save()
    })
    .map_err(|e| bad(C, e))?;
    Ok(json!({"community": on}))
}

/// An entry's module, downloaded and checked against the entry's SHA-256.
#[derive(Clone, Debug)]
pub struct Download {
    pub entry: Entry,
    pub bytes: Vec<u8>,
}

/// Downloads entry `id`'s module (the first half of an install or update), holding no lock while
/// it waits. Refused before anything is fetched: an id the index doesn't list, a platform it
/// doesn't support, host features this version lacks. Refused after: a file that isn't the one
/// the index names (its SHA-256).
pub fn download(id: &str) -> std::result::Result<Download, String> {
    index_url().ok_or(NONE)?;
    let entry = with_store(|s| s.saved.index.as_ref().and_then(|i| i.get(id)).cloned())
        .ok_or_else(|| format!("the marketplace doesn't list {id:?} (marketplace.refresh fetches the list again)"))?;
    if !entry.supports(platform()) {
        return Err(format!("{} isn't available on this system ({})", entry.name, entry.platforms.join(", ")));
    }
    let (fetcher, max, features) = {
        let mut g = manager();
        let m = g.get_or_insert_with(Manager::in_memory);
        (m.fetcher(), m.limits().max_module_bytes as u64, m.features().to_vec())
    };
    let missing = entry.missing(&features);
    if !missing.is_empty() {
        return Err(format!("{} needs {}, which this version of the app doesn't have: update the app", entry.name, missing.join(", ")));
    }
    let bytes = fetcher.get(&entry.url, max).map_err(|e| format!("the download failed: {e}"))?;
    let got = sha256_hex(&bytes);
    if got != entry.sha256 {
        return Err(format!(
            "the downloaded file isn't the one the marketplace lists (SHA-256 {}…, listed {}…): nothing was installed. Try again in an hour, when the list has been rebuilt",
            got.get(..12).unwrap_or(&got),
            entry.sha256.get(..12).unwrap_or(&entry.sha256)
        ));
    }
    Ok(Download { entry, bytes })
}

/// Who answers for an install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallAs {
    /// The user's own click in the marketplace window (an update then keeps the programs they
    /// allowed, as an install from the Plug-in Manager does).
    pub by_user: bool,
    /// The automatic pass: installs only what asks for nothing the installed version didn't.
    pub auto: bool,
    /// The answer to a file that isn't signed by the key pinned for its plug-in.
    pub signer: SignerAnswer,
    /// Yes to whoever signed this file, or to nobody having (the window's Install Anyway, which
    /// showed both signers).
    pub any_signer: bool,
}

/// The author signature of plug-in module `bytes`, and the pin of `id` (`None`: not installed).
fn signer_state(bytes: &[u8], id: &str) -> std::result::Result<(lcc_plugins::Signature, Option<lcc_plugins::Pin>), String> {
    let inspected = lcc_plugins::Plugin::inspect(bytes, lcc_plugins::Limits::default(), false).map_err(|e| e.to_string())?;
    let pin = manager().as_ref().and_then(|m| m.pin(id));
    Ok((inspected.signature, pin))
}

/// Installs a downloaded module (the second half of an install or update), as `plugin.install`
/// does: nothing is granted, and only the user's own click (`how.by_user`) keeps what they allowed
/// across a change of code. The file must be the plug-in,
/// kind and version its entry names. → `{installed: true, plugin, from: the version replaced |
/// null}`, or, when the file isn't signed as the installed plug-in is ([`signed_as_pinned`]; the
/// user's own click also takes a signed file over an unsigned one) and `how`
/// doesn't say yes, `{installed: false, needs: "signer", reason, signer, pinned}` with nothing
/// installed. With `how.auto`, an update that asks for anything the installed version didn't, or
/// isn't signed as it is, is an error (the automatic pass leaves it for the user).
pub fn install_downloaded(s: &mut Session, d: &Download, how: &InstallAs) -> Result<Value> {
    const C: &str = "marketplace.install";
    let e = &d.entry;
    let is_filter = lcc_filters::is_filter_module(&d.bytes);
    if is_filter != (e.kind == Kind::Filter) {
        return Err(bad(
            C,
            format!(
                "{} is listed as a {} but the file is a {}",
                e.name,
                kind_name(e.kind),
                kind_name(if is_filter { Kind::Filter } else { Kind::Plugin })
            ),
        ));
    }
    let from = installed().get(&e.id).map(|(version, _)| version.clone());
    let mut signer = how.signer.clone();
    let mut by_user = how.by_user;
    if !is_filter {
        let (signature, pin) = signer_state(&d.bytes, &e.id).map_err(|e| bad(C, e))?;
        let matches = pin.as_ref().is_none_or(|p| signed_as_pinned(p, &signature));
        let unsigned_before = matches!(pin, Some(lcc_plugins::Pin::None));
        let pinned = pin.as_ref().and_then(lcc_plugins::Pin::signer).map(|s| s.fingerprint());
        if let lcc_plugins::Signature::Invalid(why) = &signature {
            return Err(bad(C, format!("the file's author signature doesn't hold up ({why}): nothing was installed")));
        }
        // the user's own click pins the signer of a file over an unsigned install without asking,
        // as their own `plugin.install` does
        let own_pick = how.by_user && !how.auto && unsigned_before;
        if !matches && !own_pick && signer == SignerAnswer::None {
            if how.any_signer && !how.auto {
                signer = signature.signer().map_or(SignerAnswer::Unsigned, |s| SignerAnswer::Signer(s.to_base64()));
            } else {
                let file = signature.signer().map(|s| s.fingerprint());
                let is = file.as_ref().map_or("not signed".to_string(), |f| format!("signed by {f}"));
                let reason = if unsigned_before {
                    format!(
                        "{} {} is {is}, but the installed version was installed unsigned: install it only if you trust where it came from",
                        e.name, e.version
                    )
                } else {
                    format!(
                        "{} {} is {is}, but the installed version is signed by {}: install it only if you expect its author to have changed keys",
                        e.name,
                        e.version,
                        pinned.as_deref().unwrap_or("a key that can't be read"),
                    )
                };
                if how.auto {
                    return Err(bad(C, reason));
                }
                return Ok(json!({"installed": false, "needs": "signer", "reason": reason, "signer": file, "pinned": pinned}));
            }
        }
        // the automatic pass keeps what the user allowed only for an author it can tell is the
        // same one: a file signed by the pinned key. A signed file over an unsigned install has
        // no key to match, so it waits for the user like any other change
        if how.auto {
            by_user = matches && pinned.is_some() && signature.signer().is_some() && from.is_some();
        }
    }
    let auto = how.auto;
    let check = |loaded: Loaded<'_>| -> std::result::Result<(), String> {
        let (id, version) = match &loaded {
            Loaded::Plugin(_, p) => (p.manifest().id.as_str(), p.manifest().version.as_str()),
            Loaded::Filter(f) => (f.id(), f.manifest().version.as_str()),
        };
        if id != e.id || version != e.version {
            return Err(format!("the file is {id} {version}, not {} {} as the marketplace lists: nothing was installed", e.id, e.version));
        }
        if let (true, Loaded::Plugin(m, p)) = (auto, &loaded) {
            let Some(old) = m.get(id) else { return Err("it isn't installed".into()) };
            if m.is_busy(id) {
                return Err("it has a call running".into());
            }
            if old.declined() == Some(version) {
                return Err(format!("you went back from version {version}, so it isn't installed automatically; install it by hand to take it"));
            }
            if let Some(more) = p.manifest().permissions.more_than(&old.plugin.manifest().permissions) {
                return Err(format!("version {version} asks for more than the installed version does ({more})"));
            }
        }
        Ok(())
    };
    let plugin = install_module(s, C, &d.bytes, None, false, by_user, &signer, &check)?;
    with_store(|st| {
        if st.saved.waiting.remove(&e.id).is_some()
            && let Err(e) = st.save()
        {
            log::warn!("marketplace: {e}");
        }
    });
    Ok(json!({"installed": true, "plugin": plugin, "from": from}))
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Plugin => "plug-in",
        Kind::Filter => "pixel filter",
    }
}

fn install(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "marketplace.install";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    let signer = signer_answer(p, C)?;
    let d = download(id).map_err(|e| bad(C, e))?;
    install_downloaded(s, &d, &InstallAs { signer, ..InstallAs::default() })
}

/// The installed plug-ins that have an update this version can install, and where each comes
/// from ([`Source`]): the plug-in's own feed when it has one, else the index. With `auto`, only
/// those set to update by themselves that the automatic pass hasn't already left for the user at
/// that version (pixel filters never update by themselves).
pub fn update_candidates(auto: bool) -> Vec<(String, Source)> {
    update_candidates_with(auto, true)
}

/// [`update_candidates`], with the index's updates left out when `use_index` is false (the
/// automatic pass, when it couldn't fetch the index: a saved index can be stale, and its host may
/// be the very thing that is down).
pub fn update_candidates_with(auto: bool, use_index: bool) -> Vec<(String, Source)> {
    let (installed, features, plugins) = (installed(), features(), plugin_updates());
    with_store(|s| {
        let waiting = |id: &str, version: &str| s.saved.waiting.get(id).is_some_and(|w| w.version == version);
        let wanted = |id: &str, version: &str| {
            !auto || (plugins.get(id).is_some_and(|p| p.auto && p.declined.as_deref() != Some(version)) && !waiting(id, version))
        };
        let mut out = Vec::new();
        for (id, p) in &plugins {
            if let (true, Some(o)) = (p.has_feed, &p.offer)
                && o.missing(&features).is_empty()
                && wanted(id, &o.version)
            {
                out.push((id.clone(), Source::Feed));
            }
        }
        let all: &[Entry] = s.saved.index.as_ref().filter(|_| use_index).map(|i| i.entries.as_slice()).unwrap_or_default();
        out.extend(
            all.iter()
                .filter(|e| installed.get(&e.id).is_some_and(|(version, kind)| *kind == e.kind && newer(&e.version, version)))
                .filter(|e| !plugins.get(&e.id).is_some_and(|p| p.has_feed))
                .filter(|e| e.supports(platform()) && e.missing(&features).is_empty())
                .filter(|e| wanted(&e.id, &e.version))
                .map(|e| (e.id.clone(), Source::Index)),
        );
        out
    })
}

/// Fills in `plugin.list`'s `updates` of each installed plug-in or pixel filter (`plugins`: its
/// rows) from the one source the Installed tab reads: its feed's offer when it has a feed, else the
/// index's newer version; and the update the automatic pass left for the user. Call it after the
/// manager's lock is released.
pub fn annotate_updates(plugins: &mut [Value]) {
    let features = features();
    with_store(|s| {
        let all: &[Entry] = s.saved.index.as_ref().map(|i| i.entries.as_slice()).unwrap_or_default();
        for v in plugins {
            let (Some(id), Some(version)) = (v["id"].as_str().map(str::to_string), v["version"].as_str().map(str::to_string)) else { continue };
            let kind = if v["kind"] == json!("filter") { Kind::Filter } else { Kind::Plugin };
            let mut up = match v.get("updates") {
                Some(u) if u.is_object() => u.clone(),
                _ => json!({"auto": false, "available": false, "reason": "pixel filters have no update feed"}),
            };
            if up["available"] == json!(true) {
                if !up["offer"].is_null() {
                    up["offer"]["source"] = json!("feed");
                    up["source"] = json!("feed");
                }
            } else if let Some(e) = all.iter().find(|e| e.id == id && e.kind == kind && newer(&e.version, &version)) {
                up["offer"] = json!({
                    "version": e.version, "source": "index", "changelog": e.changelog, "notes": e.summary, "adds": [],
                    "missing": e.missing(&features), "supported": e.supports(platform()),
                });
                up["source"] = json!("index");
            }
            let offered = up["offer"]["version"].as_str().map(str::to_string);
            up["waiting"] = json!(s.saved.waiting.get(&id).filter(|w| Some(&w.version) == offered.as_ref()));
            v["updates"] = up;
        }
    });
}

/// Whether any installed plug-in is set to update by itself: only then does the app look for
/// updates without the Plug-in Manager being open.
pub fn auto_update_wanted() -> bool {
    index_url().is_some() && plugin_updates().values().any(|p| p.auto)
}

/// Whether the automatic pass should fetch the index again now (a day after the last fetch).
pub fn refresh_due() -> bool {
    with_store(|s| s.saved.refresh_due(chrono::Utc::now().timestamp()))
}

/// Whether the last fetch failed for want of a network: the automatic pass then waits for the next start or Plug-in
/// Manager opening rather than trying every half hour.
pub fn last_fetch_offline() -> bool {
    with_store(|s| s.saved.offline)
}

/// Records that the automatic pass left plug-in `id`'s update to `version` for the user, and why.
pub fn set_waiting(id: &str, version: &str, why: &str, feed: bool) {
    with_store(|s| {
        if s.saved.waiting.len() < lcc_plugins::marketplace::MAX_ENTRIES || s.saved.waiting.contains_key(id) {
            s.saved.waiting.insert(id.to_string(), Waiting { version: version.to_string(), why: lcc_plugins::marketplace::plain(why, 400), feed });
        }
        if let Err(e) = s.save() {
            log::warn!("marketplace: {e}");
        }
    });
}

/// An update fetched from the plug-in's own feed (the file is checked against the feed's SHA-256
/// as it is installed).
#[derive(Clone, Debug)]
pub struct FeedDownload {
    pub id: String,
    pub name: String,
    pub version: String,
    pub from: String,
    pub bytes: Vec<u8>,
}

/// An update's file, from wherever its source gets it.
#[derive(Clone, Debug)]
pub enum Fetched {
    Index(Box<Download>),
    Feed(FeedDownload),
}

impl Fetched {
    pub fn id(&self) -> &str {
        match self {
            Fetched::Index(d) => &d.entry.id,
            Fetched::Feed(d) => &d.id,
        }
    }
}

/// Downloads plug-in `id`'s update from `source` (holding no lock while it waits).
pub fn download_from(id: &str, source: Source) -> std::result::Result<Fetched, String> {
    match source {
        Source::Index => download(id).map(|d| Fetched::Index(Box::new(d))),
        Source::Feed => {
            let (name, from, version) = {
                let g = manager();
                let m = g.as_ref().ok_or("no plug-ins are installed")?;
                let offer = m.update_offer(id).map_err(|e| e.to_string())?;
                let p = m.get(id).ok_or_else(|| format!("no plug-in {id:?} is installed"))?;
                (p.plugin.manifest().name.clone(), p.plugin.manifest().version.clone(), offer.version)
            };
            let bytes = super::plugins::download_update(id).map_err(|e| e.to_string())?;
            Ok(Fetched::Feed(FeedDownload { id: id.to_string(), name, version, from, bytes }))
        }
    }
}

/// Where plug-in `id`'s update would come from, when it has one this version can install.
pub fn update_source_of(id: &str) -> Option<Source> {
    update_candidates(false).into_iter().find(|(c, _)| c == id).map(|(_, s)| s)
}

/// Installs a feed update as the automatic pass or an Update All does (never asking: a file that
/// asks for permission groups its feed didn't declare waits for the user) →
/// `{installed: true, plugin, from}`, or `{installed: false, reason}`. `by_user` — the user's own
/// Update All click, or the automatic pass, whose files are always signed by the pinned key and
/// never ask for more than the installed version does — keeps the programs the user allowed even
/// when the code changes; `false` (the control channel's Update All) installs as if no one clicked:
/// an update whose code changes starts without the programs allowed before it.
fn install_feed(s: &mut Session, d: &FeedDownload, auto: bool, by_user: bool) -> Result<Value> {
    let r = super::plugins::install_update(s, &d.id, &d.bytes, false, by_user, auto)?;
    if r["updated"] == json!(true) {
        with_store(|st| {
            if st.saved.waiting.remove(&d.id).is_some()
                && let Err(e) = st.save()
            {
                log::warn!("marketplace: {e}");
            }
        });
        return Ok(json!({"installed": true, "plugin": r["plugin"], "from": d.from}));
    }
    Ok(json!({"installed": false, "reason": r["reason"]}))
}

/// Installs the downloads of an update pass → `{updated: [{id, name, version, from, was}], waiting:
/// [{id, name, version, why}], busy: [{id, name, version}]}` (`was`: the version it replaced). With
/// `auto`, an update that can't install unasked waits for the user ([`set_waiting`]) and isn't tried
/// again until its source offers another version; one whose plug-in has a call running is left for
/// the next pass (`busy`), and each install is noted in the plug-in's log.
/// `by_user` says whose it is: the user's own Update All click keeps the programs they allowed
/// (for an index update, [`InstallAs::by_user`]; the automatic pass recomputes it there from the
/// pinned key); anything else installs as if no one clicked.
pub fn install_updates(s: &mut Session, downloads: &[std::result::Result<Fetched, (String, String)>], auto: bool, by_user: bool) -> Value {
    let (mut updated, mut waiting, mut busy) = (Vec::new(), Vec::new(), Vec::new());
    for d in downloads {
        match d {
            Ok(f) => {
                let (id, name, version, feed) = match f {
                    Fetched::Index(d) => (d.entry.id.as_str(), d.entry.name.as_str(), d.entry.version.as_str(), false),
                    Fetched::Feed(d) => (d.id.as_str(), d.name.as_str(), d.version.as_str(), true),
                };
                let was = installed_version(id);
                if auto && plugin_busy(id) {
                    busy.push(json!({"id": id, "name": name, "version": version}));
                    continue;
                }
                let installed = match f {
                    Fetched::Index(d) => install_downloaded(s, d, &InstallAs { auto, by_user, ..InstallAs::default() }),
                    Fetched::Feed(d) => install_feed(s, d, auto, by_user),
                };
                let r = installed.map_err(|e| e.to_string()).and_then(|v| match v["installed"] == json!(true) {
                    true => Ok(v),
                    false => Err(v["reason"].as_str().unwrap_or("it needs your answer").to_string()),
                });
                match r {
                    Ok(v) => {
                        if auto {
                            note_auto_update(id, was.as_deref(), version);
                        }
                        updated.push(json!({"id": id, "name": name, "version": version, "from": v["from"], "was": was}));
                    }
                    // a call that began after the check above: the plug-in is tried again next pass
                    Err(_) if auto && plugin_busy(id) => busy.push(json!({"id": id, "name": name, "version": version})),
                    Err(why) => {
                        if auto {
                            set_waiting(id, version, &why, feed);
                        }
                        waiting.push(json!({"id": id, "name": name, "version": version, "why": why}));
                    }
                }
            }
            // a download that failed is tried again next time: nothing about it needs the user
            Err((id, why)) => waiting.push(json!({"id": id, "why": why})),
        }
    }
    json!({"updated": updated, "waiting": waiting, "busy": busy})
}

/// The version of plug-in `id` installed now.
fn installed_version(id: &str) -> Option<String> {
    manager().as_ref()?.get(id).map(|p| p.plugin.manifest().version.clone())
}

/// Whether plug-in `id` has a call running (its data is lent to it): an install must wait.
fn plugin_busy(id: &str) -> bool {
    manager().as_ref().is_some_and(|m| m.is_busy(id))
}

/// Adds a line to plug-in `id`'s log saying the automatic pass updated it.
fn note_auto_update(id: &str, was: Option<&str>, now: &str) {
    if let Some(m) = manager().as_mut() {
        m.log_line(id, was.map_or_else(|| format!("updated automatically to {now}"), |w| format!("updated automatically from {w} to {now}")));
    }
}

/// Downloads every update of [`update_candidates`], each one's failure kept with its id.
pub fn download_updates(auto: bool) -> Vec<std::result::Result<Fetched, (String, String)>> {
    download_updates_with(auto, true)
}

/// [`download_updates`] over [`update_candidates_with`].
pub fn download_updates_with(auto: bool, use_index: bool) -> Vec<std::result::Result<Fetched, (String, String)>> {
    update_candidates_with(auto, use_index).into_iter().map(|(id, source)| download_from(&id, source).map_err(|e| (id, e))).collect()
}

/// The feed checks that are due ([`super::plugins::check_updates`]: every plug-in with a feed,
/// a day after its last check), stopping between feeds once `stopped()` says so. A failure is
/// kept in the plug-in's own log, so it only says here.
pub fn check_feeds_due(stopped: &dyn Fn() -> bool) {
    if let Err(e) = super::plugins::check_updates_until(None, true, stopped) {
        log::info!("plug-in update feeds: {e}");
    }
}

fn update_all(s: &mut Session, _: &Value) -> Result<Value> {
    index_url().ok_or_else(|| bad("marketplace.updateAll", NONE))?;
    let downloads = download_updates(false);
    // no click behind it (the control channel, the CLI): an update starts without the programs
    // allowed before it, as the index branch of an install always did
    Ok(install_updates(s, &downloads, false, false))
}

fn auto_update(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "marketplace.autoUpdate";
    index_url().ok_or_else(|| bad(C, NONE))?;
    let wanted = bool_or(p, "refresh", true);
    // a failed fetch doesn't stop the pass: the feeds still answer for themselves, but updates are
    // installed from an index only when this pass fetched it (`refresh: false` uses the saved one)
    let mut refresh_error = None;
    let refreshed = wanted && {
        let fetched = refresh();
        refresh_error = fetched.as_ref().err().cloned();
        check_feeds_due(&|| false);
        fetched.is_ok()
    };
    let downloads = download_updates_with(true, refreshed || !wanted);
    // the automatic pass keeps what the user allowed for a file signed by the pinned key, as a feed
    // file always is; it is refused ([`set_waiting`]) when it asks for more than the installed version does
    let mut r = install_updates(s, &downloads, true, true);
    r["refreshed"] = json!(refreshed);
    r["refreshError"] = json!(refresh_error);
    Ok(r)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "marketplace.list", "Plug-in Marketplace", [], None, "{query?: words every one of which is in the name, id, author, summary, description or tags, community?: bool (default: the saved choice), installed?: bool = false (only what is installed), updates?: bool = false (only what has an update)}: the plug-ins and pixel filters the marketplace lists, from the index last fetched (it fetches nothing; marketplace.refresh does) → {available: this build has a marketplace, fetchedAt: seconds since 1970 | null (never), generated: when the index last changed, error: why the last fetch failed | null (the last good index stays), community: community entries are listed, platform: macos|windows|linux|android, source: the marketplace's page, entries: [{id, name, version, kind: plugin|filter, tier: vetted (a maintainer read its source) | community (automatic checks only), summary, description, author, tags, platforms: where it can be installed, url, sha256, size, requires, permissions: the groups it may ask for as the index declares them, network, fs, programs, signer: the author key's fingerprint | null, license, homepage, repository, changelog, released, reviewedBy, reviewedOn, installed: the version installed | null, update: it has an update (its feed's when it has one, else a listed version above it), updateSource: feed | index | null, supported: on this platform, missing: host features this version lacks, installable, conflict: the other kind of module has this id here, autoUpdate: it updates by itself (plugin.setAutoUpdate), waiting: {version, why} an update the automatic pass left for the user | null}], feedOnly: [{id, name, installed, version, updateSource: feed, autoUpdate, waiting}]: installed plug-ins the index doesn't list whose own feed offers an update, hiddenCommunity: matching community entries not listed, updates: how many installed plug-ins and filters have an update (feedOnly counted), total}. Installed entries are listed whatever the tier shown", always, list),
        cmd!(query "marketplace.refresh", "Refresh Plug-in Marketplace", [], None, "{…marketplace.list's filters}: fetches the index now (https only, at most 8 MB) and keeps it; the index always says the newest release of each plug-in, and no version is pinned in the app. An index that can't be fetched or read is an error and the last good one stays. It waits for the network; the marketplace window runs it on a worker → as marketplace.list", always, refresh_cmd),
        cmd!(query "marketplace.setCommunity", "Show Community Plug-ins", [], None, "{on: bool}: lists community entries too (off by default: only vetted ones). Community entries passed automatic checks only; nobody vouches for what they do. Every plug-in, of either tier, runs in the sandbox with no permission the user didn't allow → {community}", always, set_community),
        cmd!(query "marketplace.install", "Install from Plug-in Marketplace", [], None, "{id, acceptSigner?: the file's signerKey or fingerprint, acceptUnsigned?: bool = false}: downloads the listed version of entry `id` and installs it, or updates the installed one to it, as plugin.install does: nothing is granted (a plug-in asks the user for each permission as it needs it), an update the user asks for in the Plug-in Manager keeps what they allowed, while this command keeps none of it for different code (as plugin.install); the version replaced is kept for plugin.rollback. Refused, installing nothing: an id the index doesn't list, a platform the entry doesn't support, host features this version lacks, a file whose SHA-256 isn't the entry's, that is another plug-in, kind or version than listed, an invalid author signature, an older version than the installed one. A file not signed by the key pinned for the installed plug-in installs nothing and gives {installed: false, needs: \"signer\", reason, signer, pinned} until called again with acceptSigner or acceptUnsigned. It waits for the download (at most 5 minutes) → {installed: true, plugin, from: the version replaced | null}. Remove one with plugin.uninstall", always, install),
        cmd!(query "marketplace.updateAll", "Update All Plug-ins", [], None, "{}: installs every update found for installed plug-ins and pixel filters (the plug-in's own feed when it has one, as last checked; else the index last fetched), each as marketplace.install does but with no click behind it: an update whose code changes starts with nothing the user had allowed, and a feed update never answers its question about permission groups the feed didn't declare (it waits). One that needs an answer (another signer) or fails is left, with why → {updated: [{id, name, version, from, was: the version it replaced}], waiting: [{id, name?, version?, why}], busy: [{id, name, version}]: plug-ins with a call running, left for the next automatic pass}", always, update_all),
        cmd!(query "marketplace.autoUpdate", "Run Automatic Plug-in Updates", [], None, "{refresh?: bool = true}: what the app runs by itself when automatic updates are on: fetches the index and checks the plug-in update feeds that are a day old (a failed fetch doesn't stop it: the feeds still run, and only the index's updates are left for another time), then installs the updates of plug-ins set to update automatically (plugin.setAutoUpdate) that may install unasked. Each one left is recorded with why and not tried again until its source offers another version → {refreshed, refreshError: why the index couldn't be fetched | null, updated: [{id, name, version, from, was: the version it replaced}], waiting: [{id, name?, version?, why}], busy: [{id, name, version}]: plug-ins with a call running, left for the next automatic pass}", always, auto_update),
    ]
}
