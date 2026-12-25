//! LRC-LIB-CATALOG-IMPORT: what a Lightroom Classic catalog published, brought into a library that already holds its photos
//! (`library.importLightroomPublish`). Lightroom keeps, per publish service, its published collections and, per photo
//! and collection, the remote id the photo was published as (`AgRemotePhoto`). Without that record every photo looks
//! unpublished, and for Immich the link pass can't find it either: a plug-in that uploaded rendered exports left
//! assets whose checksum is not the original's.
//!
//! Only publish data is read and written: photos, their metadata and develop settings are left as they are, so this
//! runs on a library imported earlier without importing the catalog again. A photo is found as the catalog import
//! finds it on a re-import: by the import index (`Interop/lightroom-index.json`), checked against the photo's path,
//! else, for a master, by its original's path.
//!
//! Services published through the Immich plug-in (`lrc-immich-plugin`) become an Immich publish service of the
//! library: each published collection becomes a published collection with the same photos, each published photo is
//! recorded as published with its asset as the render (`r:<asset id>`), and a photo Lightroom lists under "Modified
//! Photos to Re-Publish" comes across as modified. The collection's Immich album id is remembered, so a publish run
//! uses the same album. A smart published collection stays smart where its rules can be expressed
//! (`lightroom_smart`) and still find most of the photos published in it; otherwise it holds those photos, with a
//! warning. Other services are counted in
//! the report and left out.
//!
//! The service's settings are read for the plug-in's name and server address only; the rest (which can hold the
//! plug-in's credentials) is never kept, logged or reported.
//!
//! It runs in two parts: [`prepare`] reads the catalog (opened once: the publish tables, then the tables the catalog
//! import reads to find each image) and needs no session, so the app runs it on a worker thread with a row in the
//! activity stack that can stop it ([`LABEL`]); [`apply`] then makes the services on the owner thread. The command
//! itself runs both in place, holding the same row, so `activity.cancel` stops it while the catalog is read. A
//! service that fails partway is taken away again (its collections, sets, links and remembered album ids), so the
//! next run finds no half-made service under its name.
//!
//! Sources: own design; the catalog's tables as read from a Lightroom Classic catalog.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lcc_catalog::{AlbumId, Catalog, Op, PhotoId, RemoteIdentity, SyncState};
use serde_json::{Value, json};

use crate::lightroom_catalog::{self as lrcat, Row};
use crate::preset_import::{Lua, parse_lua};

pub const COMMAND: &str = "library.importLightroomPublish";
/// The activity row's kind: a Lightroom catalog task, as the catalog import's (one runs at a time).
pub const KIND: &str = "lightroom";
/// The activity row's label (translated by the app).
pub const LABEL: &str = "Importing Lightroom publish services";
/// The publish tables [`prepare`] reads before the catalog import's own, for the row's count.
const PUBLISH_TABLES: usize = 5;
/// The tables (and validation stage) the catalog import counts (`lightroom_catalog::read_with_progress`).
const CATALOG_TABLES: usize = 15;
/// `AgLibraryPublishedCollection.creationId` of a publish service (its collections sit below it).
const SERVICE_ROW: &str = "com.adobe.ag.export.service.connection";
/// `AgLibraryPublishedCollectionContent.owningModule` of a smart published collection's rules.
const SMART_RULES: &str = "ag.library.smart_collection";
/// The Immich plug-in's `exportServiceProvider` (a version suffix follows: `lrc-immich-plugin.2`).
const IMMICH_PLUGIN: &str = "lrc-immich-plugin";
/// The deepest collection-set nesting followed below a service.
const MAX_DEPTH: usize = 32;
/// The longest remote id kept (an Immich asset id is a 36-character UUID).
const MAX_REMOTE_ID: usize = 64;

fn error(why: impl Into<String>) -> crate::EngineError {
    crate::EngineError::BadParams { cmd: COMMAND.into(), msg: why.into() }
}

fn text<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(Value::as_str).unwrap_or("")
}

/// A whole-number id in column `k` (NULL, text, fractions and out-of-range values name nothing).
fn id(r: &Row, k: &str) -> Option<i64> {
    let n = r.get(k)?.as_number()?;
    if let Some(i) = n.as_i64() {
        return Some(i);
    }
    let f = n.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15)?;
    Some(f as i64)
}

/// A remote id as text: Lightroom stores it as text, a plug-in may have stored a number.
fn remote_text(r: &Row) -> Option<String> {
    let v = r.get("remoteId")?;
    let s = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.as_i64().map(|i| i.to_string())?,
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

/// An Immich id as the app stores it in links and album state files.
fn immich_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_REMOTE_ID && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `scheme://host[:port]` of a URL, lower case, for matching a server address against a connected account.
fn origin(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    (!scheme.is_empty() && !host.is_empty()).then(|| format!("{}://{}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

/// One publish service of the catalog.
#[derive(Clone, Debug, Default)]
pub(crate) struct LrService {
    pub(crate) id: i64,
    pub(crate) name: String,
    /// The plug-in's `exportServiceProvider` (empty when the settings couldn't be read).
    pub(crate) provider: String,
    /// The server address the Immich plug-in was set to publish to.
    pub(crate) url: Option<String>,
}

/// A published collection or collection set below a service.
#[derive(Clone, Debug, Default)]
pub(crate) struct LrCollection {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) parent: Option<i64>,
    pub(crate) service: i64,
    pub(crate) smart: bool,
    /// A collection set (other collections name it as their parent).
    pub(crate) set: bool,
    /// The remote album (`remoteCollectionId`), when the plug-in recorded one.
    pub(crate) remote_album: Option<String>,
    /// A smart collection's rules (Lua, as `AgLibraryCollectionContent` holds an ordinary smart collection's).
    pub(crate) rules: Option<String>,
}

/// One photo published in one collection.
#[derive(Clone, Debug)]
pub(crate) struct LrLink {
    pub(crate) image: i64,
    pub(crate) collection: i64,
    pub(crate) remote_id: String,
    pub(crate) url: String,
    /// Lightroom lists it under "Modified Photos to Re-Publish".
    pub(crate) needs_update: bool,
    /// The develop settings are still the ones it was published with (`developSettingsDigest` against the image's
    /// current `Adobe_imageDevelopSettings.digest`): a photo to re-publish for its metadata only.
    pub(crate) develop_unchanged: bool,
}

/// What a catalog published.
#[derive(Clone, Debug, Default)]
pub(crate) struct LrPublish {
    pub(crate) services: Vec<LrService>,
    pub(crate) collections: Vec<LrCollection>,
    pub(crate) links: Vec<LrLink>,
    /// (collection, image) of regular published collections.
    pub(crate) members: Vec<(i64, i64)>,
    pub(crate) warnings: Vec<String>,
}

/// The service a row sits below, following `parent` (bounded, cycle-safe).
fn service_of(rows: &HashMap<i64, &Row>, services: &HashSet<i64>, start: i64) -> Option<i64> {
    let mut at = id(rows.get(&start)?, "parent");
    let mut seen = HashSet::new();
    while let Some(p) = at {
        if services.contains(&p) {
            return Some(p);
        }
        if seen.len() >= MAX_DEPTH || !seen.insert(p) {
            return None;
        }
        at = rows.get(&p).and_then(|r| id(r, "parent"));
    }
    None
}

/// The plug-in name and (for the Immich plug-in) server address in a service's settings. The settings are Lua text
/// that can hold the plug-in's credentials: nothing else is read from them.
fn service_settings(content: &str) -> Result<(String, Option<String>), String> {
    let root = parse_lua(content)?;
    let provider = root.get("exportServiceProvider").and_then(Lua::str).unwrap_or("").trim().to_string();
    let url = if provider.starts_with(IMMICH_PLUGIN) {
        root.get(&format!("{IMMICH_PLUGIN}_url")).and_then(Lua::str).map(|u| u.trim().to_string()).filter(|u| !u.is_empty())
    } else {
        None
    };
    Ok((provider, url))
}

/// What [`prepare`] read from a catalog: its publish data and the images the catalog import would find.
pub struct Prepared {
    publish: LrPublish,
    catalog: lrcat::CatalogImport,
}

/// Read the catalog at `path` for [`apply`], opened once (read-only): its publish tables (a catalog without them has
/// published nothing), then what the catalog import reads to find each image. Needs no session, so it can run on a
/// worker thread; counts the tables read in `total` / `done` and stops when `cancel` is set.
pub fn prepare(path: &Path, cancel: &AtomicBool, total: &AtomicUsize, done: &AtomicUsize) -> Result<Prepared, String> {
    if crate::capture_one_catalog::is_capture_one(path) {
        return Err("a Capture One catalog has no Lightroom publish services".into());
    }
    total.store(PUBLISH_TABLES + CATALOG_TABLES, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);
    let (reader, guard) = lrcat::open_catalog(path, cancel)?;
    let publish = read_tables(&reader, cancel, done)?;
    // checks, as it ends, that the catalog didn't change while either part was read
    let catalog = lrcat::read_lightroom(path, reader, guard, cancel, done)?;
    Ok(Prepared { publish, catalog })
}

/// The publish tables of an open catalog.
fn read_tables(reader: &lrcat::Reader, cancel: &AtomicBool, done: &AtomicUsize) -> Result<LrPublish, String> {
    let table = |name: &str| -> Result<Vec<Row>, String> {
        lrcat::ensure_read_active(cancel)?;
        let rows = reader.table(name, false, cancel)?;
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let rows = table("AgLibraryPublishedCollection")?;
    let contents = table("AgLibraryPublishedCollectionContent")?;
    let remote = table("AgRemotePhoto")?;
    let images = table("AgLibraryPublishedCollectionImage")?;
    // each image's current develop settings digest (the settings text itself is dropped row by row)
    let mut digests: HashMap<i64, String> = HashMap::new();
    let mut published: HashSet<i64> = remote.iter().filter_map(|r| id(r, "photo")).collect();
    published.shrink_to_fit();
    lrcat::ensure_read_active(cancel)?;
    reader.each_row("Adobe_imageDevelopSettings", false, false, cancel, |r, _| {
        if let Some(image) = id(&r, "image").filter(|i| published.contains(i)) {
            let d = text(&r, "digest");
            if !d.is_empty() {
                digests.insert(image, d.to_string());
            }
        }
        Ok(())
    })?;
    done.fetch_add(1, Ordering::Relaxed);
    let mut out = LrPublish::default();
    let by_id: HashMap<i64, &Row> = rows.iter().filter_map(|r| Some((id(r, "id_local")?, r))).collect();
    let service_ids: HashSet<i64> = rows.iter().filter(|r| text(r, "creationId") == SERVICE_ROW).filter_map(|r| id(r, "id_local")).collect();
    let mut settings: HashMap<i64, (String, Option<String>)> = HashMap::new();
    for c in contents.iter().filter(|c| text(c, "owningModule") == SERVICE_ROW) {
        let Some(svc) = id(c, "collection").filter(|s| service_ids.contains(s)) else { continue };
        match service_settings(text(c, "content")) {
            Ok(s) => {
                settings.insert(svc, s);
            }
            // the parser's message names a byte offset, never the settings' text
            Err(e) => out.warnings.push(format!("publish service {svc}: settings can't be read ({e})")),
        }
    }
    let mut ids: Vec<i64> = service_ids.iter().copied().collect();
    ids.sort_unstable();
    for svc in ids {
        let Some(r) = by_id.get(&svc) else { continue };
        let (provider, url) = settings.remove(&svc).unwrap_or_default();
        out.services.push(LrService { id: svc, name: text(r, "name").trim().to_string(), provider, url });
    }
    let parents: HashSet<i64> = rows.iter().filter_map(|r| id(r, "parent")).collect();
    for r in &rows {
        let Some(cid) = id(r, "id_local").filter(|c| !service_ids.contains(c)) else { continue };
        let Some(service) = service_of(&by_id, &service_ids, cid) else { continue };
        let kind = text(r, "creationId");
        let remote_album = r
            .get("remoteCollectionId")
            .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|i| i.to_string())))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.collections.push(LrCollection {
            id: cid,
            name: text(r, "name").trim().to_string(),
            parent: id(r, "parent").filter(|p| *p != service),
            service,
            smart: kind.contains("smart"),
            set: parents.contains(&cid) && !kind.contains("smart") && !kind.contains("collection.published"),
            remote_album,
            rules: None,
        });
    }
    let known: HashSet<i64> = out.collections.iter().map(|c| c.id).collect();
    for c in contents.iter().filter(|c| text(c, "owningModule") == SMART_RULES) {
        let Some(cid) = id(c, "collection").filter(|x| known.contains(x)) else { continue };
        if let Some(coll) = out.collections.iter_mut().find(|x| x.id == cid && x.smart) {
            coll.rules = Some(text(c, "content").to_string());
        }
    }
    let mut unkeyed = 0usize;
    for r in &remote {
        match (id(r, "photo"), id(r, "collection").filter(|c| known.contains(c)), remote_text(r)) {
            (Some(image), Some(collection), Some(remote_id)) => out.links.push(LrLink {
                image,
                collection,
                remote_id,
                url: text(r, "url").to_string(),
                needs_update: r.get("photoNeedsUpdating").and_then(Value::as_f64).is_some_and(|n| n > 0.0),
                develop_unchanged: {
                    let sent = text(r, "developSettingsDigest");
                    !sent.is_empty() && digests.get(&image).is_some_and(|d| d == sent)
                },
            }),
            _ => unkeyed += 1,
        }
    }
    if unkeyed > 0 {
        out.warnings.push(format!("AgRemotePhoto: {unkeyed} rows name no photo, collection or remote id; left out"));
    }
    out.members = images.iter().filter_map(|r| Some((id(r, "collection").filter(|c| known.contains(c))?, id(r, "image")?))).collect();
    Ok(out)
}

/// Catalog image id → library photo, as the catalog import finds an image on a re-import: by what the imports of this
/// library recorded, or for an image they did not have by the import index of older ones (the photo must still have that
/// original), else, for a master, by its original's path. Deleted photos are left out.
pub(crate) fn photo_map(s: &crate::Session, data: &lrcat::CatalogImport) -> crate::Result<HashMap<i64, PhotoId>> {
    let index_path = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(lcc_catalog::library_files::LIGHTROOM_INDEX));
    let index = lrcat::load_index(index_path.as_deref())?;
    let recorded = crate::lightroom_stream::photos_by_identity(&s.catalog, None);
    let live = |id: PhotoId| s.catalog.photo(id).is_some_and(|p| !p.deleted);
    let by_path: HashMap<String, PhotoId> = s
        .catalog
        .photos()
        .filter(|p| p.copy_of.is_none() && !p.deleted)
        .filter_map(|p| lrcat::source_path(p).map(|path| (lrcat::key(path), p.id)))
        .collect();
    let mut out = HashMap::new();
    for src in &data.photos {
        let identity = lrcat::identity(data, src);
        let there =
            |id: &PhotoId| s.catalog.photo(*id).is_some_and(|p| lrcat::source_path(p).is_some_and(|path| lrcat::key(path) == lrcat::key(&src.path)));
        let named = recorded
            .get(&identity)
            .and_then(|ids| ids.iter().rev().copied().find(there))
            .or_else(|| index.photos.get(&identity).copied().map(PhotoId).filter(there));
        let master = src.image.get("masterImage").and_then(Value::as_f64).is_some_and(|m| m != 0.0);
        let found = named.or_else(|| if master { None } else { by_path.get(&lrcat::key(&src.path)).copied() });
        if let Some(id) = found.filter(|id| live(*id)) {
            out.insert(src.source_id, id);
        }
    }
    Ok(out)
}

/// What happens to one Lightroom service.
struct ServicePlan {
    lr: LrService,
    kind: Option<&'static str>,
    account: Option<String>,
    skip: Option<String>,
    collections: Vec<LrCollection>,
    links: usize,
    matched: usize,
    modified: usize,
    /// Of `modified`, the photos whose develop settings are the ones Lightroom published.
    metadata_only: usize,
    hosts: BTreeMap<String, usize>,
}

/// The connected Immich account for `url` (or the one `want` names).
fn pick_account(s: &mut crate::Session, want: Option<&str>, url: Option<&str>) -> Result<String, String> {
    let accounts = s.immich_accounts()?;
    if let Some(w) = want {
        return accounts.immich.iter().find(|a| a.id == w).map(|a| a.id.clone()).ok_or_else(|| format!("no connected Immich account `{w}`"));
    }
    let origin_of = |u: &str| origin(u);
    let Some(target) = url.and_then(origin_of) else {
        return Err("the Lightroom service names no server; pass `account`".into());
    };
    let matches: Vec<&lcc_immich::Account> = accounts.immich.iter().filter(|a| origin(&a.url).as_deref() == Some(target.as_str())).collect();
    match matches.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!("no connected Immich account at {target}; connect it, or pass `account`")),
        _ => Err(format!("several connected Immich accounts at {target}; pass `account`")),
    }
}

/// The catalog `p` names, once the parameters and the library allow the import (before anything is read), and no
/// other Lightroom catalog task is running.
pub fn check(s: &crate::Session, p: &Value) -> crate::Result<PathBuf> {
    let path = p.get("path").and_then(Value::as_str).map(str::trim).filter(|x| !x.is_empty()).ok_or_else(|| error("missing path"))?;
    if !s.library.as_ref().is_some_and(|l| l.on_disk) {
        return Err(error("publish services need a catalog on disk"));
    }
    if s.activity.list().iter().any(|t| t.kind == KIND) {
        return Err(error("a Lightroom catalog task is already running"));
    }
    Ok(PathBuf::from(path))
}

/// The command in place (CLI, MCP, `wait: true`): read the catalog under an activity row whose ✕ stops the read,
/// then apply what was read.
fn run(s: &mut crate::Session, p: &Value) -> crate::Result<Value> {
    let path = check(s, p)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let row = s.activity.start(KIND, LABEL, crate::activity::Cancel::Flag(cancel.clone()));
    let (total, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let prepared = prepare(&path, &cancel, &total, &done).map_err(error)?;
    // making the services runs to the end (a service that fails partway is taken away again)
    row.set_cancellable(false);
    let r = apply(s, p, prepared);
    drop(row);
    r
}

/// Make the services [`prepare`] found (or, with `dryRun`, only report them). Runs on the owner thread.
pub fn apply(s: &mut crate::Session, p: &Value, prepared: Prepared) -> crate::Result<Value> {
    let dry = p.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let want_account = p.get("account").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty());
    let want_name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty());
    let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()).ok_or_else(|| error("publish services need a catalog on disk"))?;
    let Prepared { publish: data, catalog } = prepared;
    let photos = photo_map(s, &catalog)?;
    drop(catalog);
    let existing = lcc_publish::PublishConfig::load(&lib_dir).map_err(|e| error(e.to_string()))?;

    let mut plans = Vec::new();
    for svc in &data.services {
        let links: Vec<&LrLink> =
            data.links.iter().filter(|l| data.collections.iter().any(|c| c.id == l.collection && c.service == svc.id)).collect();
        let mut hosts = BTreeMap::new();
        for l in &links {
            *hosts.entry(origin(&l.url).unwrap_or_else(|| "(none)".into())).or_insert(0) += 1;
        }
        let immich = svc.provider.starts_with(IMMICH_PLUGIN);
        let mut plan = ServicePlan {
            lr: svc.clone(),
            kind: immich.then_some(lcc_publish::KIND_IMMICH),
            account: None,
            skip: None,
            collections: data.collections.iter().filter(|c| c.service == svc.id).cloned().collect(),
            links: links.len(),
            matched: links.iter().filter(|l| photos.contains_key(&l.image)).count(),
            modified: links.iter().filter(|l| l.needs_update && photos.contains_key(&l.image)).count(),
            metadata_only: links.iter().filter(|l| l.needs_update && l.develop_unchanged && photos.contains_key(&l.image)).count(),
            hosts,
        };
        let name = want_name.unwrap_or(&svc.name);
        if !immich {
            plan.skip = Some(if svc.provider.is_empty() {
                "unknown service".into()
            } else {
                format!("{} isn't a service the app publishes to", svc.provider)
            });
        } else if plan.matched == 0 {
            plan.skip = Some("none of its published photos are in this library".into());
        } else if existing.services.iter().any(|x| x.name.eq_ignore_ascii_case(name)) {
            plan.skip = Some(format!("a publish service is already called `{name}` (pass `name`)"));
        } else {
            match pick_account(s, want_account, svc.url.as_deref()) {
                Ok(a) => plan.account = Some(a),
                Err(e) => plan.skip = Some(e),
            }
        }
        plans.push(plan);
    }
    let importable = plans.iter().filter(|p| p.skip.is_none()).count();
    if importable > 1 && want_name.is_some() {
        return Err(error("`name` applies to one service, and the catalog has several to import"));
    }

    let mut report = Vec::new();
    let mut warnings = data.warnings.clone();
    let mut made_names: Vec<&str> = Vec::new();
    for plan in &plans {
        let mut r = json!({
            "name": plan.lr.name, "provider": plan.lr.provider, "kind": plan.kind,
            "collections": plan.collections.iter().filter(|c| !c.set).count(),
            "smartCollections": plan.collections.iter().filter(|c| c.smart).count(),
            "publishedPhotos": plan.links, "inLibrary": plan.matched, "notInLibrary": plan.links - plan.matched,
            "toRepublish": plan.modified, "toRepublishMetadataOnly": plan.metadata_only, "servers": plan.hosts,
        });
        if let Some(why) = &plan.skip {
            r["skipped"] = json!(why);
        } else {
            r["account"] = json!(plan.account);
            if !dry {
                match apply_service(s, plan, want_name, &data, &photos, &mut warnings) {
                    Ok(made) => r["service"] = made,
                    Err(e) => {
                        // the services made before it stay, saved; the report says which
                        if !made_names.is_empty() {
                            let _ = s.persist();
                        }
                        let kept =
                            if made_names.is_empty() { String::new() } else { format!("; imported before it, and kept: {}", made_names.join(", ")) };
                        return Err(error(format!("{e}{kept}")));
                    }
                }
                made_names.push(want_name.unwrap_or(&plan.lr.name));
            }
        }
        report.push(r);
    }
    if !dry && importable > 0 && s.library.as_ref().is_some_and(|l| l.on_disk) {
        s.persist()?;
    }
    Ok(json!({"dryRun": dry, "services": report, "warnings": warnings}))
}

#[cfg(test)]
thread_local! {
    /// Tests: making a service fails once its links are recorded, as a later step failing would.
    pub(crate) static FAIL_AFTER_LINKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make the publish service, its collection sets and collections, their members and the photos' publish links. A step
/// that fails takes the service away again; the error says so, or how to remove it when that fails too.
fn apply_service(
    s: &mut crate::Session,
    plan: &ServicePlan,
    want_name: Option<&str>,
    data: &LrPublish,
    photos: &HashMap<i64, PhotoId>,
    warnings: &mut Vec<String>,
) -> Result<Value, String> {
    let name = want_name.unwrap_or(&plan.lr.name);
    let account = plan.account.clone().unwrap_or_default();
    let svc = crate::cmd::publish::create_service(
        s,
        &json!({"kind": lcc_publish::KIND_IMMICH, "name": name, "settings": {"account": account, "send": "rendered", "deleteRemoved": false}}),
    )
    .map_err(|e| format!("publish service `{name}` can't be made: {e}"))?;
    let Some(svc_id) = svc.get("id").and_then(Value::as_str).map(str::to_string) else {
        return Err(format!("publish service `{name}` has no id"));
    };
    let mut state_files = Vec::new();
    let e = match fill_service(s, plan, name, &svc, &svc_id, data, photos, warnings, &mut state_files) {
        Ok(made) => return Ok(made),
        Err(e) => e,
    };
    // the album ids it remembered, then the service with its collections, sets and links
    for f in &state_files {
        let _ = std::fs::remove_file(f);
    }
    match crate::cmd::publish::delete_service(s, &json!({"service": svc_id})) {
        Ok(_) => Err(format!("publish service `{name}`: {e}; it was taken away again, so the import can run again")),
        Err(gone) => Err(format!(
            "publish service `{name}`: {e}; it couldn't be taken away again ({gone}): delete it in the Publish Services panel, then run the import again"
        )),
    }
}

/// [`apply_service`] once the service is made: its sets, collections, members and links. Each album id file it writes
/// is added to `state_files`.
#[allow(clippy::too_many_arguments)]
fn fill_service(
    s: &mut crate::Session,
    plan: &ServicePlan,
    name: &str,
    svc: &Value,
    svc_id: &str,
    data: &LrPublish,
    photos: &HashMap<i64, PhotoId>,
    warnings: &mut Vec<String>,
    state_files: &mut Vec<PathBuf>,
) -> crate::Result<Value> {
    let set = svc.get("set").and_then(Value::as_u64).map(AlbumId);
    // collection sets first (parents before children), then collections
    let mut albums: HashMap<i64, AlbumId> = HashMap::new();
    let mut pending: Vec<&LrCollection> = plan.collections.iter().filter(|c| c.set).collect();
    for _ in 0..MAX_DEPTH {
        if pending.is_empty() {
            break;
        }
        let (ready, wait): (Vec<&LrCollection>, Vec<&LrCollection>) =
            pending.into_iter().partition(|c| c.parent.is_none_or(|p| albums.contains_key(&p)));
        if ready.is_empty() {
            warnings.push(format!("{} collection sets of `{name}` sit in a loop; their collections go to the top", wait.len()));
            break;
        }
        for c in ready {
            let id = s.catalog.alloc_album_id();
            let mut al = lcc_catalog::Album::new(id, c.name.clone());
            al.folder = true;
            al.parent = c.parent.and_then(|p| albums.get(&p).copied()).or(set);
            s.commit("New Published Collection Set", Op::AddAlbum { album: al })?;
            albums.insert(c.id, id);
        }
        pending = wait;
    }
    // a smart collection's `collection` rules name the library's ordinary collections
    let named: Vec<(String, AlbumId)> = s.catalog.albums().filter(|a| !a.folder && !a.is_smart()).map(|a| (a.name.clone(), a.id)).collect();
    let named: Vec<(&str, AlbumId)> = named.iter().map(|(n, id)| (n.as_str(), *id)).collect();
    // A smart collection keeps its rules only where the app can express them and they still find the photos
    // Lightroom published in it (at least half): rules that convert but match differently here (text in another
    // Unicode form, a folder named differently) would otherwise take those photos off the service on the first run.
    // Tried without making the album (`Catalog::smart_photos`); a collection that fails holds the photos published in it.
    let mut kept_rules: HashMap<i64, Value> = HashMap::new();
    for c in plan.collections.iter().filter(|c| c.smart && !c.set) {
        let fallback = |why: String| format!("collection `{}`: {why}; it holds the photos published in it", c.name);
        let rs = match c.rules.as_deref().map(|r| crate::lightroom_smart::smart_rules(r, &named)) {
            Some(Ok(rs)) => rs,
            Some(Err(why)) => {
                warnings.push(fallback(why));
                continue;
            }
            None => {
                warnings.push(fallback("its smart rules are missing".into()));
                continue;
            }
        };
        let rules = match serde_json::to_value(&rs) {
            Ok(v) => json!({"ruleSet": v}),
            Err(e) => {
                warnings.push(fallback(e.to_string()));
                continue;
            }
        };
        let filter = lcc_catalog::Filter { rule_set: Some(rs), ..Default::default() };
        let matched: HashSet<PhotoId> = s.catalog.smart_photos(&filter).into_iter().collect();
        let linked: HashSet<PhotoId> = data.links.iter().filter(|l| l.collection == c.id).filter_map(|l| photos.get(&l.image).copied()).collect();
        let hit = linked.iter().filter(|p| matched.contains(p)).count();
        if hit.saturating_mul(2) < linked.len() {
            warnings.push(fallback(format!("its rules find {hit} of the {} photos published in it", linked.len())));
            continue;
        }
        kept_rules.insert(c.id, rules);
    }
    let mut made = Vec::new();
    let mut member_ops = Vec::new();
    let mut link_ops = Vec::new();
    for c in plan.collections.iter().filter(|c| !c.set) {
        let mut params = json!({"service": svc_id, "name": c.name});
        if let Some(parent) = c.parent.and_then(|p| albums.get(&p)) {
            params["parent"] = json!(parent.0);
        }
        let rules_kept = match kept_rules.get(&c.id) {
            Some(rules) => {
                params["rules"] = rules.clone();
                true
            }
            None => false,
        };
        let st = match crate::cmd::publish::create_collection(s, &params) {
            Ok(st) => st,
            Err(e) => {
                warnings.push(format!("collection `{}`: {e}", c.name));
                continue;
            }
        };
        let Some(album) = st.get("collection").and_then(Value::as_u64).map(AlbumId) else { continue };
        let links: Vec<&LrLink> = data.links.iter().filter(|l| l.collection == c.id).collect();
        // regular collections keep Lightroom's members (a photo published and taken out since is to remove); a smart
        // one holds the photos published in it
        let mut members: Vec<PhotoId> = Vec::new();
        let mut seen = HashSet::new();
        let source: Vec<i64> = if rules_kept {
            Vec::new()
        } else if c.smart {
            links.iter().map(|l| l.image).collect()
        } else {
            data.members.iter().filter(|m| m.0 == c.id).map(|m| m.1).collect()
        };
        for image in source {
            if let Some(p) = photos.get(&image).filter(|p| seen.insert(**p)) {
                members.push(*p);
            }
        }
        if !members.is_empty() {
            member_ops.push(Op::SetAlbumCover { id: album, cover: members.first().copied() });
            member_ops.push(Op::SetAlbumPhotos { id: album, photos: members.clone() });
        }
        let acct = lcc_publish::account_id(svc_id, album);
        let mut linked = 0usize;
        let mut bad = 0usize;
        for l in &links {
            let Some(photo) = photos.get(&l.image).and_then(|p| s.catalog.photo(*p)) else { continue };
            if !immich_id(&l.remote_id) {
                bad += 1;
                continue;
            }
            link_ops.push(Catalog::link_remote_op(RemoteIdentity {
                photo_id: photo.id,
                service: lcc_publish::SERVICE.into(),
                account_id: acct.clone(),
                remote_id: format!("r:{}", l.remote_id),
                // the fingerprint of what was published decides "published" against "modified": Lightroom's own
                // verdict is kept, as there is no fingerprint of what it sent
                remote_checksum: (!l.needs_update).then(|| lcc_publish::fingerprint(photo)),
                remote_updated_at: None,
                last_synced_at: None,
                sync_state: SyncState::Synced,
            }));
            linked += 1;
        }
        if bad > 0 {
            warnings.push(format!("collection `{}`: {bad} remote ids aren't Immich asset ids; left out", c.name));
        }
        if let Some(remote) = c.remote_album.as_deref().filter(|r| immich_id(r))
            && let Some(dir) = s.immich_dir()
        {
            let coll = lcc_publish::CollectionConfig { album, folder: String::new(), sidecars: Default::default() };
            let file = dir.join("publish").join(crate::cmd::immich::publish::state_name(svc_id, &coll));
            match file.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(&file, remote)) {
                Ok(()) => state_files.push(file),
                // not fatal: the album is found by name on the first run
                Err(e) => warnings.push(format!("collection `{}`: its Immich album id can't be kept ({e})", c.name)),
            }
        }
        let photos_now = if rules_kept { s.catalog.album_photos(album).len() } else { members.len() };
        made.push(json!({"collection": album.0, "name": c.name, "smart": rules_kept, "photos": photos_now, "published": linked}));
    }
    if !member_ops.is_empty() {
        s.commit("Import Lightroom Published Collections", Op::Batch { ops: member_ops })?;
    }
    if !link_ops.is_empty() {
        // publish links are app bookkeeping, as a publish run writes them (not an undo step)
        s.apply_system(Op::Batch { ops: link_ops })?;
    }
    #[cfg(test)]
    if FAIL_AFTER_LINKS.with(std::cell::Cell::get) {
        return Err(error("a step failed (test)"));
    }
    Ok(json!({"id": svc_id, "collections": made, "albumsRemembered": state_files.len()}))
}

pub(crate) fn specs() -> Vec<crate::cmd::CommandSpec> {
    use crate::cmd::{always, cmd};
    vec![cmd!(
        "library.importLightroomPublish",
        "Import Lightroom Publish Services",
        [],
        None,
        "{path: .lrcat, account?: Immich account id (default: the connected account at the plug-in's server), name?: service name (default Lightroom's), dryRun?: false}: for photos already in the library, Lightroom's Immich publish services become Immich publish services with their collections, and each published photo is recorded as published (its asset as the render; Lightroom's Modified Photos to Re-Publish come across as modified). Other services are reported, not imported. Nothing but publish data changes → {dryRun, services: [{name, provider, kind, collections, smartCollections, publishedPhotos, inLibrary, notInLibrary, toRepublish, toRepublishMetadataOnly, servers, skipped? | account, service?}], warnings}",
        always,
        run
    )]
}
