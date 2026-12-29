//! Publish services (LRC-LIB-PUBLISH; model in `lcc-publish`). A service (Hard Drive now) holds
//! published collections, each a regular album inside a collection set named after the service;
//! `publish.run` renders the collection's new and modified photos with the service's export
//! settings, sends them, and takes removed photos off the service. What was published where is a
//! remote link (`remote_identity`, service `publish`), written as app bookkeeping (not an undo
//! step: undo can't unpublish a file).
//!
//! The app runs a publish in three steps so the slow middle runs on a worker thread:
//! [`plan`] (needs the session) → [`Plan::execute`] (render + send, no session) → [`apply`].

use std::path::PathBuf;

use lcc_catalog::{Album, AlbumId, Catalog, Op, PhotoId, RemoteIdentity, SyncState};
use lcc_publish::{CollectionConfig, PublishConfig, ServiceConfig, Upload};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::export::{ExportOptions, PreparedExport};
use crate::{Result, Session};

fn lib_dir(s: &Session, c: &str) -> Result<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()).ok_or_else(|| bad(c, "publish services need a catalog on disk"))
}

fn load(s: &Session, c: &str) -> Result<(PathBuf, PublishConfig)> {
    let dir = lib_dir(s, c)?;
    let cfg = PublishConfig::load(&dir).map_err(|e| bad(c, e.to_string()))?;
    Ok((dir, cfg))
}

/// Write `publish.json`, and tell the catalog the services' names (the Published Via rule matches on them).
fn save(s: &mut Session, dir: &std::path::Path, cfg: &PublishConfig, c: &str) -> Result<()> {
    cfg.save(dir).map_err(|e| bad(c, e.to_string()))?;
    s.catalog.set_publish_services(service_names(cfg));
    s.publish_albums = published_albums(cfg);
    s.publish_stack_tops = stack_tops_services(cfg);
    Ok(())
}

/// Each published collection's album and its service id.
fn published_albums(cfg: &PublishConfig) -> std::collections::HashMap<AlbumId, String> {
    cfg.services.iter().flat_map(|x| x.collections.iter().map(move |c| (c.album, x.id.clone()))).collect()
}

/// One place a photo is published: a publish link, with what can show it (an Immich service's web page, a Hard
/// Drive service's file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub service: String,
    pub service_name: String,
    pub kind: String,
    pub collection: AlbumId,
    /// The collection's album name (its folder or remote name when the album is gone).
    pub collection_name: String,
    /// The photo's page on the service (Immich: the rendered copy's asset page).
    pub url: Option<String>,
    /// The published file (Hard Drive).
    pub file: Option<PathBuf>,
}

/// Where `photo` is published (`publish.destinations`): its publish links in the Publish Services panel's order
/// (services as in `publish.json`, each one's collections by name). Reads
/// `publish.json` and the Immich accounts, so it's for a click, not for every frame.
pub fn destinations(s: &mut Session, photo: PhotoId) -> Vec<Destination> {
    let Some(dir) = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()) else { return Vec::new() };
    let Ok(cfg) = PublishConfig::load(&dir) else { return Vec::new() };
    let links: Vec<RemoteIdentity> = s.catalog.remote_of(photo).filter(|r| r.service == lcc_publish::SERVICE).cloned().collect();
    let immich: Vec<String> = cfg
        .services
        .iter()
        .filter(|x| x.kind == lcc_publish::KIND_IMMICH)
        .filter_map(|x| x.settings.get("account").and_then(Value::as_str).map(str::to_string))
        .collect();
    let accounts: std::collections::HashMap<String, String> = match s.immich_accounts() {
        Ok(a) => immich.iter().filter_map(|id| a.get(id).map(|x| (id.clone(), x.url.clone()))).collect(),
        Err(_) => Default::default(),
    };
    let mut out = Vec::new();
    for svc in &cfg.services {
        // collections by name, as the Publish Services panel lists them
        let mut colls: Vec<(&lcc_publish::CollectionConfig, String)> =
            svc.collections.iter().map(|c| (c, s.catalog.album(c.album).map(|a| a.name.clone()).unwrap_or_else(|| c.folder.clone()))).collect();
        colls.sort_by(|a, b| lcc_catalog::names::name_order(&a.1, &b.1));
        for (coll, collection_name) in colls {
            let acct = lcc_publish::account_id(&svc.id, coll.album);
            let Some(link) = links.iter().find(|l| l.account_id == acct) else { continue };
            let (mut url, mut file) = (None, None);
            match svc.kind.as_str() {
                lcc_publish::KIND_IMMICH => {
                    let (render, original) = lcc_immich::publish::parse_remote(&link.remote_id);
                    let render = render.or(original);
                    if let (Some(asset), Some(base)) = (render, svc.settings.get("account").and_then(Value::as_str).and_then(|a| accounts.get(a))) {
                        url = Some(lcc_immich::client::asset_web_url(base, asset));
                    }
                }
                lcc_publish::KIND_HARD_DRIVE => {
                    file = lcc_publish::hard_drive::published_file(svc, coll, &link.remote_id);
                }
                _ => {}
            }
            out.push(Destination {
                service: svc.id.clone(),
                service_name: svc.name.clone(),
                kind: svc.kind.clone(),
                collection: coll.album,
                collection_name,
                url,
                file,
            });
        }
    }
    out
}

/// The services that publish only the top photo of each stack.
fn stack_tops_services(cfg: &PublishConfig) -> std::collections::HashSet<String> {
    cfg.services.iter().filter(|x| x.stack_tops_only).map(|x| x.id.clone()).collect()
}

/// Whether `album` is a published collection: kept in memory from `publish.json` (read when the library opens,
/// updated on every change through the publish commands), so the menus can ask every frame without the disk.
pub fn is_published_collection(s: &Session, album: AlbumId) -> bool {
    s.publish_albums.contains_key(&album)
}

/// The published collection on screen, for the Publish buttons (the left panel's bottom bar, the grid's title row).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnScreen {
    pub album: AlbumId,
    pub service: String,
    /// The service's name, as the Publish Services panel shows it.
    pub service_name: String,
    /// Photos to send or take off the service.
    pub pending: usize,
}

/// The published collection on screen, if the source is one: from memory and the kept counts, as the buttons that
/// show it ask on every frame.
pub fn on_screen(s: &Session) -> Option<OnScreen> {
    let crate::LibrarySource::Album(album) = s.source else { return None };
    let service = s.publish_albums.get(&album)?.clone();
    let service_name = s.catalog.publish_service_name(&service).unwrap_or(&service).to_owned();
    let pending = counted(s, &service, album).pending();
    Some(OnScreen { album, service, service_name, pending })
}

fn service_names(cfg: &PublishConfig) -> std::collections::BTreeMap<String, String> {
    cfg.services.iter().map(|x| (x.id.clone(), x.name.clone())).collect()
}

/// Tell the catalog the names of the library's publish services, from its `publish.json` (none when the library
/// isn't on disk or the file can't be read: Published Via then matches nothing).
pub(crate) fn refresh_service_names(s: &mut Session) {
    let cfg = s.library.as_ref().filter(|l| l.on_disk).and_then(|l| PublishConfig::load(&l.dir).ok());
    s.catalog.set_publish_services(cfg.as_ref().map(service_names).unwrap_or_default());
    s.publish_albums = cfg.as_ref().map(published_albums).unwrap_or_default();
    s.publish_stack_tops = cfg.as_ref().map(stack_tops_services).unwrap_or_default();
}

/// `service`: a service id, or its name.
fn service_id(cfg: &PublishConfig, p: &Value, c: &str) -> Result<String> {
    let want = str_param(p, "service").map(str::trim).ok_or_else(|| bad(c, "missing `service`"))?;
    cfg.services
        .iter()
        .find(|s| s.id == want)
        .or_else(|| cfg.services.iter().find(|s| s.name.eq_ignore_ascii_case(want)))
        .map(|s| s.id.clone())
        .ok_or_else(|| bad(c, format!("no publish service `{want}` (see publish.services)")))
}

/// `collection`: a published collection's album id.
fn collection(cfg: &PublishConfig, p: &Value, c: &str) -> Result<(ServiceConfig, CollectionConfig)> {
    let album = p.get("collection").and_then(Value::as_u64).map(AlbumId).ok_or_else(|| bad(c, "missing `collection` (an album id)"))?;
    let svc = cfg.service_of(album).ok_or_else(|| bad(c, format!("album {} is not a published collection", album.0)))?;
    let coll = svc.collection(album).cloned().ok_or_else(|| bad(c, "no such collection"))?;
    Ok((svc.clone(), coll))
}

/// Publish counts kept between asks: the Publish Services panel asks every two seconds, its status line every
/// frame, and the grid, Comments and a run ask too, while a count of a large library takes most of a second
/// (each photo's fingerprint hashes its whole develop settings, and a smart collection's rules go over every
/// photo). A collection's status is kept until the catalog changes, or, for a smart collection whose rules
/// use today's date, until the minute changes; a photo's fingerprint until an edit touches the photo.
#[derive(Default)]
pub(crate) struct PublishCounts(std::sync::Mutex<Counts>);

#[derive(Default)]
struct Counts {
    /// The library and catalog revision the kept counts are of.
    library: u64,
    revision: u64,
    fingerprints: std::collections::HashMap<PhotoId, String>,
    /// Per service id and collection: the status, the minute it holds for (`Some` for a smart collection whose
    /// rules use today's date) and whether it left out the photos under each stack's top.
    #[allow(clippy::type_complexity)]
    statuses: std::collections::HashMap<(String, AlbumId), (Option<String>, bool, std::sync::Arc<lcc_publish::Status>)>,
    /// Per service id and collection: the published photos as a set, for the status it was made from.
    published:
        std::collections::HashMap<(String, AlbumId), (std::sync::Arc<lcc_publish::Status>, std::sync::Arc<std::collections::HashSet<PhotoId>>)>,
    /// Kept across libraries: [`CountWork`].
    collections_counted: u64,
    fingerprints_worked: u64,
}

/// How many published collections a session counted afresh, and how many photo fingerprints it worked out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CountWork {
    pub collections: u64,
    pub fingerprints: u64,
}

impl Session {
    /// The work the publish counts took so far ([`PublishCounts`]): what tells a slow count from a kept one.
    pub fn publish_count_work(&self) -> CountWork {
        let g = self.publish_counts.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        CountWork { collections: g.collections_counted, fingerprints: g.fingerprints_worked }
    }
}

/// A published collection's status, kept between asks ([`PublishCounts`]).
pub(crate) fn counted(s: &Session, service: &str, album: AlbumId) -> std::sync::Arc<lcc_publish::Status> {
    let cat = &s.catalog;
    let mut g = s.publish_counts.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let c = &mut *g;
    let library = s.library_generation();
    if c.library != library {
        let (collections_counted, fingerprints_worked) = (c.collections_counted, c.fingerprints_worked);
        *c = Counts { library, revision: cat.revision, collections_counted, fingerprints_worked, ..Default::default() };
    } else if c.revision != cat.revision {
        // what an edit touched is fingerprinted again; every other photo keeps its fingerprint
        match cat.touched_since(c.revision) {
            Some(ids) => {
                for id in &ids {
                    c.fingerprints.remove(id);
                }
            }
            None => c.fingerprints.clear(),
        }
        c.statuses.clear();
        c.published.clear();
        c.revision = cat.revision;
    }
    // the clock smart rules count back from (`rules::now`), to the minute, as the grid's relative-date views
    let minute = crate::albums_depend_on_clock(cat, vec![album]).then(|| crate::clock_minute(&lcc_catalog::rules::now()).to_owned());
    let tops_only = s.publish_stack_tops.contains(service);
    let key = (service.to_owned(), album);
    if let Some((m, t, st)) = c.statuses.get(&key)
        && *m == minute
        && *t == tops_only
    {
        return st.clone();
    }
    let (fingerprints, worked) = (&mut c.fingerprints, &mut c.fingerprints_worked);
    let st = std::sync::Arc::new(lcc_publish::status_with(cat, service, album, tops_only, &mut |p| {
        fingerprints
            .entry(p.id)
            .or_insert_with(|| {
                *worked += 1;
                lcc_publish::fingerprint(p)
            })
            .clone()
    }));
    c.collections_counted += 1;
    c.statuses.insert(key, (minute, tops_only, st.clone()));
    st
}

/// Whether any of `ids` is published in the published collection `album` (the context menu asks every frame while
/// it is open): a set of the published photos kept with the collection's count.
pub fn any_published(s: &Session, album: AlbumId, ids: &[PhotoId]) -> bool {
    let Some(svc) = s.publish_albums.get(&album).cloned() else { return false };
    let st = counted(s, &svc, album);
    let mut g = s.publish_counts.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (svc, album);
    let set = match g.published.get(&key) {
        Some((of, set)) if std::sync::Arc::ptr_eq(of, &st) => set.clone(),
        _ => {
            let set = std::sync::Arc::new(st.published.iter().copied().collect::<std::collections::HashSet<_>>());
            g.published.insert(key, (st, set.clone()));
            set
        }
    };
    ids.iter().any(|i| set.contains(i))
}

fn service_json(s: &Session, svc: &ServiceConfig) -> Value {
    let cat = &s.catalog;
    let colls: Vec<Value> = svc
        .collections
        .iter()
        .map(|c| {
            let st = counted(s, &svc.id, c.album);
            json!({
                "album": c.album.0,
                "name": cat.album(c.album).map(|a| a.name.clone()).unwrap_or_else(|| c.folder.clone()),
                "folder": c.folder,
                "new": st.new.len(),
                "modified": st.modified.len(),
                "published": st.published.len(),
                "toRemove": st.to_remove.len(),
            })
        })
        .collect();
    let caps = match svc.kind.as_str() {
        lcc_publish::KIND_HARD_DRIVE => json!({"comments": false, "likes": false}),
        lcc_publish::KIND_IMMICH => json!({"comments": true, "likes": true}),
        lcc_publish::KIND_SFTP => json!({"comments": false, "likes": false}),
        #[cfg(not(target_arch = "wasm32"))]
        k if k.starts_with(super::plugins::KIND_PREFIX) => {
            json!({"comments": super::plugins::plugin_service_comments(k.trim_start_matches(super::plugins::KIND_PREFIX)), "likes": false})
        }
        _ => json!(null),
    };
    json!({
        "id": svc.id, "kind": svc.kind, "name": svc.name, "settings": svc.settings, "export": svc.export,
        "set": svc.set.map(|a| a.0), "collections": colls, "capabilities": caps, "stackTopsOnly": svc.stack_tops_only,
    })
}

fn services(s: &Session) -> Result<Value> {
    let (_, cfg) = load(s, "publish.services")?;
    Ok(json!({"services": cfg.services.iter().map(|x| service_json(s, x)).collect::<Vec<_>>(), "kinds": lcc_publish::KINDS}))
}

/// Check a service's settings and export params.
fn check(kind: &str, settings: &Value, export: &Value, c: &str) -> Result<()> {
    if !lcc_publish::KINDS.contains(&kind) && !plugin_kind(kind) {
        return Err(bad(c, format!("unknown kind `{kind}` (known: {})", lcc_publish::KINDS.join(", "))));
    }
    if kind == lcc_publish::KIND_HARD_DRIVE {
        let dir = settings.get("dir").and_then(Value::as_str).map(str::trim).filter(|d| !d.is_empty());
        let dir = dir.ok_or_else(|| bad(c, "a Hard Drive service needs `dir` (the folder it publishes to)"))?;
        if !std::path::Path::new(dir).is_absolute() {
            return Err(bad(c, format!("`{dir}` is not an absolute folder path")));
        }
    }
    if kind == lcc_publish::KIND_IMMICH {
        super::immich::publish::check_settings(settings).map_err(|e| bad(c, e))?;
    }
    if kind == lcc_publish::KIND_SFTP {
        sftp::check_settings(settings).map_err(|e| bad(c, e))?;
    }
    if plugin_kind(kind) {
        // the plug-in reads them (`account.settings`): any object, kept small
        if !(settings.is_object() || settings.is_null()) {
            return Err(bad(c, "a plug-in service's `settings` must be an object"));
        }
        if serde_json::to_vec(settings).map_or(true, |b| b.len() > MAX_PLUGIN_SETTINGS_BYTES) {
            return Err(bad(c, format!("a plug-in service's `settings` take at most {} KiB", MAX_PLUGIN_SETTINGS_BYTES / 1024)));
        }
    }
    if !export.is_object() {
        return Err(bad(c, "`export` must be an object of app.export params"));
    }
    if let Some(k) = crate::export::TARGET_PARAMS.iter().find(|k| export.get(**k).is_some()) {
        return Err(bad(c, format!("`export` can't hold `{k}`: the service decides where files go")));
    }
    ExportOptions::validate(c, export)
}

fn export_param(p: &Value) -> Value {
    p.get("export").cloned().unwrap_or_else(|| json!({"format": "jpeg", "quality": 90, "longEdge": 2048}))
}

pub(crate) fn create_service(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.createService";
    let (dir, mut cfg) = load(s, C)?;
    let kind = str_param(p, "kind").unwrap_or(lcc_publish::KIND_HARD_DRIVE).to_string();
    let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Hard Drive").to_string();
    if cfg.services.iter().any(|x| x.name.eq_ignore_ascii_case(&name)) {
        return Err(bad(C, format!("a publish service is already called `{name}`")));
    }
    if cfg.services.len() >= lcc_publish::config::MAX_SERVICES {
        return Err(bad(C, "too many publish services"));
    }
    let settings = match str_param(p, "dir") {
        Some(d) => json!({"dir": d.trim()}),
        None => p.get("settings").cloned().unwrap_or_else(|| json!({})),
    };
    let export = export_param(p);
    check(&kind, &settings, &export, C)?;
    // the collection set that shows the service's collections in the Collections panel
    let set = s.catalog.alloc_album_id();
    let mut album = Album::new(set, format!("{name} (Published)"));
    album.folder = true;
    s.commit("New Publish Service", Op::AddAlbum { album })?;
    let id = cfg.alloc_id();
    let stack_tops_only = super::bool_or(p, "stackTopsOnly", false);
    cfg.services.push(ServiceConfig { id: id.clone(), kind, name, settings, export, set: Some(set), collections: Vec::new(), stack_tops_only });
    save(s, &dir, &cfg, C)?;
    Ok(cfg.service(&id).map(|x| service_json(s, x)).unwrap_or(Value::Null))
}

fn update_service(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.updateService";
    let (dir, mut cfg) = load(s, C)?;
    let id = service_id(&cfg, p, C)?;
    let Some(svc) = cfg.service(&id).cloned() else { return Err(bad(C, "no such service")) };
    let mut next = svc.clone();
    if let Some(n) = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()) {
        next.name = n.to_string();
    }
    if let Some(st) = p.get("settings").filter(|v| v.is_object()) {
        next.settings = st.clone();
    }
    if let Some(d) = str_param(p, "dir") {
        next.settings["dir"] = json!(d.trim());
    }
    if let Some(e) = p.get("export") {
        next.export = e.clone();
    }
    if let Some(b) = p.get("stackTopsOnly").and_then(Value::as_bool) {
        next.stack_tops_only = b;
    }
    check(&next.kind, &next.settings, &next.export, C)?;
    if next.name != svc.name
        && let Some(set) = next.set.filter(|a| s.catalog.album(*a).is_some())
    {
        s.commit("Rename Publish Service", Op::RenameAlbum { id: set, name: format!("{} (Published)", next.name) })?;
    }
    // A collection's links are names relative to the destination (a file name, a remote path), so
    // they mean nothing at another one: the photos would read as published there when nothing is,
    // and a re-publish or removal would act on same-named files that are not this collection's.
    // Moving a service forgets its links (what was published stays where it is);
    // `keepLinks: true` keeps them, for a destination that is the same place under another name.
    let moved = destination(&svc.kind, &svc.settings) != destination(&next.kind, &next.settings);
    let cleared = moved && !super::bool_or(p, "keepLinks", false);
    if cleared {
        for c in &svc.collections {
            unlink_collection(s, &svc.id, c.album)?;
        }
        for c in next.collections.iter_mut() {
            c.sidecars.clear();
        }
    }
    if let Some(x) = cfg.service_mut(&id) {
        *x = next;
    }
    save(s, &dir, &cfg, C)?;
    let mut out = cfg.service(&id).map(|x| service_json(s, x)).unwrap_or(Value::Null);
    if let Some(o) = out.as_object_mut() {
        o.insert("linksCleared".into(), json!(cleared));
    }
    Ok(out)
}

/// The part of a service's settings that says where it publishes to: a Hard Drive's folder, an SFTP
/// service's server, an Immich service's account. Other settings (Immich's send mode, an SFTP
/// service's site options) change nothing about where the files are.
fn destination(kind: &str, settings: &Value) -> Value {
    let key = match kind {
        lcc_publish::KIND_HARD_DRIVE => "dir",
        lcc_publish::KIND_SFTP => "server",
        lcc_publish::KIND_IMMICH => "account",
        _ => return settings.clone(),
    };
    settings.get(key).cloned().unwrap_or(Value::Null)
}

pub(crate) fn delete_service(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.deleteService";
    let (dir, mut cfg) = load(s, C)?;
    let id = service_id(&cfg, p, C)?;
    let Some(svc) = cfg.service(&id).cloned() else { return Err(bad(C, "no such service")) };
    // the links go (published files stay where they are); the albums go as one undo step
    for c in &svc.collections {
        unlink_collection(s, &svc.id, c.album)?;
    }
    let mut ops: Vec<Op> = svc.collections.iter().filter(|c| s.catalog.album(c.album).is_some()).map(|c| Op::RemoveAlbum { id: c.album }).collect();
    if let Some(set) = svc.set.filter(|a| s.catalog.album(*a).is_some()) {
        // the collection sets inside it (a Lightroom import makes them), each emptied before it goes
        ops.extend(nested_sets(&s.catalog, set).into_iter().map(|id| Op::RemoveAlbum { id }));
        ops.push(Op::RemoveAlbum { id: set });
    }
    if !ops.is_empty() {
        s.commit("Delete Publish Service", Op::Batch { ops })?;
    }
    cfg.services.retain(|x| x.id != id);
    save(s, &dir, &cfg, C)?;
    services(s)
}

/// The collection sets inside `set` at any depth (bounded), the deepest first.
fn nested_sets(catalog: &lcc_catalog::Catalog, set: AlbumId) -> Vec<AlbumId> {
    let mut out: Vec<AlbumId> = Vec::new();
    let mut level = vec![set];
    for _ in 0..32 {
        let next: Vec<AlbumId> =
            catalog.albums().filter(|a| a.folder && a.parent.is_some_and(|p| level.contains(&p)) && !out.contains(&a.id)).map(|a| a.id).collect();
        if next.is_empty() {
            break;
        }
        out.extend(&next);
        level = next;
    }
    out.reverse();
    out
}

fn unlink_collection(s: &mut Session, service: &str, album: AlbumId) -> Result<()> {
    let ops: Vec<Op> = lcc_publish::state::links(&s.catalog, service, album)
        .map(|r| Op::SetRemote { photo: r.photo_id, service: r.service.clone(), account_id: r.account_id.clone(), record: None })
        .collect();
    if !ops.is_empty() {
        s.apply_system(Op::Batch { ops })?;
    }
    Ok(())
}

pub(crate) fn create_collection(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.createCollection";
    let (dir, mut cfg) = load(s, C)?;
    let id = service_id(&cfg, p, C)?;
    let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `name`"))?.to_string();
    let folder = lcc_publish::hard_drive::safe_name(&name).ok_or_else(|| bad(C, format!("`{name}` can't be a collection name")))?;
    let Some(svc) = cfg.service(&id) else { return Err(bad(C, "no such service")) };
    if svc.collections.iter().any(|c| c.folder.eq_ignore_ascii_case(&folder)) {
        return Err(bad(C, format!("`{}` already has a collection `{name}`", svc.name)));
    }
    if svc.collections.len() >= lcc_publish::config::MAX_COLLECTIONS {
        return Err(bad(C, "too many collections in this service"));
    }
    let set = svc.set.filter(|a| s.catalog.album(*a).is_some_and(|al| al.folder));
    // a collection set inside the service's set (Immich: its name prefixes the album name)
    let parent = match p.get("parent").and_then(Value::as_u64).map(AlbumId) {
        None => set,
        Some(sub) if s.catalog.album(sub).is_some_and(|al| al.folder) && within(&s.catalog, sub, set) => Some(sub),
        Some(_) => return Err(bad(C, "`parent` must be a collection set inside the service's set")),
    };
    let album = s.catalog.alloc_album_id();
    let mut al = Album::new(album, name);
    al.parent = parent;
    // a smart published collection publishes the photos its rules match (Lightroom: Create Smart Collection…)
    let smart = match p.get("rules").filter(|r| !r.is_null()) {
        Some(_) if super::bool_or(p, "addSelected", false) => {
            return Err(bad(C, "a smart collection's photos come from its rules, not `addSelected`"));
        }
        Some(r) => Some(super::library::merge_rules(&lcc_catalog::Filter::default(), r, C, &s.catalog, Some(album))?),
        None => None,
    };
    al.smart = smart.map(Box::new);
    let mut ops = vec![Op::AddAlbum { album: al }];
    let photos = if super::bool_or(p, "addSelected", false) { s.targets(&Value::Null)? } else { Vec::new() };
    if !photos.is_empty() {
        ops.push(Op::SetAlbumCover { id: album, cover: photos.first().copied() });
        ops.push(Op::SetAlbumPhotos { id: album, photos });
    }
    s.commit("New Published Collection", Op::Batch { ops })?;
    if let Some(x) = cfg.service_mut(&id) {
        x.collections.push(CollectionConfig { album, folder, sidecars: Default::default() });
    }
    save(s, &dir, &cfg, C)?;
    super::library::show_made(s, p, album, false)?;
    status_json(s, &cfg, album)
}

/// `id` is `set` or sits (at any depth) inside it.
fn within(catalog: &lcc_catalog::Catalog, id: AlbumId, set: Option<AlbumId>) -> bool {
    let Some(set) = set else { return false };
    let mut next = Some(id);
    for _ in 0..32 {
        match next {
            Some(x) if x == set => return true,
            Some(x) => next = catalog.album(x).and_then(|a| a.parent),
            None => return false,
        }
    }
    false
}

fn delete_collection(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.deleteCollection";
    let (dir, mut cfg) = load(s, C)?;
    let (svc, coll) = collection(&cfg, p, C)?;
    unlink_collection(s, &svc.id, coll.album)?;
    if s.catalog.album(coll.album).is_some() {
        s.commit("Delete Published Collection", Op::RemoveAlbum { id: coll.album })?;
    }
    if let Some(x) = cfg.service_mut(&svc.id) {
        x.collections.retain(|c| c.album != coll.album);
    }
    save(s, &dir, &cfg, C)?;
    services(s)
}

/// A published collection's photos by section, for the grid (LRC-LIB-PUBLISH: New Photos to
/// Publish, Modified Photos to Re-Publish, Published Photos, Deleted Photos to Remove): the section
/// of each photo (0, 1, 2, 3), or `None` when `album` isn't a published collection (or the library isn't on disk).
pub fn sections(s: &Session, album: AlbumId) -> Option<std::collections::HashMap<PhotoId, u8>> {
    let svc = s.publish_albums.get(&album)?;
    let st = counted(s, svc, album);
    let mut m = std::collections::HashMap::new();
    for (rank, list) in [(0u8, &st.new), (1, &st.modified), (2, &st.published), (3, &st.to_remove)] {
        m.extend(list.iter().map(|id| (*id, rank)));
    }
    Some(m)
}

fn status_json(s: &Session, cfg: &PublishConfig, album: AlbumId) -> Result<Value> {
    let svc = cfg.service_of(album).ok_or_else(|| bad("publish.status", "not a published collection"))?;
    let st = counted(s, &svc.id, album);
    let ids = |v: &[PhotoId]| v.iter().map(|i| i.0).collect::<Vec<_>>();
    Ok(json!({
        "service": svc.id, "collection": album.0,
        "name": s.catalog.album(album).map(|a| a.name.clone()),
        "new": ids(&st.new), "modified": ids(&st.modified), "published": ids(&st.published), "toRemove": ids(&st.to_remove),
        "pending": st.pending(),
    }))
}

fn mark_up_to_date(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.markUpToDate";
    let (_, cfg) = load(s, C)?;
    let (svc, coll) = collection(&cfg, p, C)?;
    let st = counted(s, &svc.id, coll.album);
    let want: Option<std::collections::HashSet<PhotoId>> =
        p.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(PhotoId).collect());
    let acct = lcc_publish::account_id(&svc.id, coll.album);
    let mut ops = Vec::new();
    for id in st.modified.iter().filter(|i| want.as_ref().is_none_or(|w| w.contains(i))) {
        let (Some(photo), Some(link)) = (s.catalog.photo(*id), s.catalog.remote_links().get(&(*id, lcc_publish::SERVICE.to_string(), acct.clone())))
        else {
            continue;
        };
        let mut r = link.clone();
        r.remote_checksum = Some(lcc_publish::fingerprint(photo));
        ops.push(Catalog::link_remote_op(r));
    }
    let n = ops.len();
    if n > 0 {
        s.apply_system(Op::Batch { ops })?;
    }
    let mut out = status_json(s, &cfg, coll.album)?;
    out["marked"] = json!(n);
    Ok(out)
}

/// Lightroom's Mark to Republish: the chosen photos that are published in the collection count as modified, so the
/// next publish sends them again (e.g. after the published file was deleted on the service). The collection defaults
/// to the published collection on screen, the photos to the selection; photos that are new or already modified are
/// left as they are.
fn mark_to_republish(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.markToRepublish";
    let (_, cfg) = load(s, C)?;
    let mut p = p.clone();
    if p.get("collection").is_none()
        && let crate::LibrarySource::Album(a) = s.source
        && let Some(o) = p.as_object_mut()
    {
        o.insert("collection".into(), json!(a.0));
    }
    let (svc, coll) = collection(&cfg, &p, C)?;
    let want: std::collections::HashSet<PhotoId> = s.targets(&p)?.into_iter().collect();
    if want.is_empty() {
        return Err(bad(C, "no photos: pass `ids` or select some"));
    }
    let st = counted(s, &svc.id, coll.album);
    let acct = lcc_publish::account_id(&svc.id, coll.album);
    let mut ops = Vec::new();
    for id in st.published.iter().filter(|i| want.contains(i)) {
        let Some(link) = s.catalog.remote_links().get(&(*id, lcc_publish::SERVICE.to_string(), acct.clone())) else {
            continue;
        };
        let mut r = link.clone();
        r.remote_checksum = None;
        ops.push(Catalog::link_remote_op(r));
    }
    let n = ops.len();
    if n > 0 {
        s.apply_system(Op::Batch { ops })?;
    }
    let mut out = status_json(s, &cfg, coll.album)?;
    out["marked"] = json!(n);
    Ok(out)
}

/// One photo to render and send.
pub struct Job {
    pub photo: PhotoId,
    prepared: PreparedExport,
    previous: Option<String>,
    fingerprint: String,
    /// The photo's remote id in another collection of the same service, up to date with the photo as it is now: the
    /// service may publish it as that, without a render ([`lcc_publish::PublishService::reuse`], issue #2501).
    sibling: Option<String>,
}

/// A publish run, set up from the session ([`plan`]); [`Plan::execute`] needs no session.
pub struct Plan {
    pub service: ServiceConfig,
    pub collection: CollectionConfig,
    pub jobs: Vec<Job>,
    /// Photos to take off the service: (photo, remote id).
    pub removals: Vec<(PhotoId, String)>,
    /// Photos that couldn't be prepared (missing original, …).
    pub failed: Vec<(PhotoId, String)>,
    /// Opens a service the session had to set up (Immich: its key and per-photo data).
    pub open: Option<super::immich::publish::Opener>,
    /// What the run has sent so far, for the app to record while it goes on ([`record_live`]).
    pub live: Live,
}

/// What a run has sent so far, shared by the run's worker and the app: the app records it while the run goes on
/// ([`record_live`]), so the collection's sections follow the run photo by photo, as in Lightroom Classic, and a run
/// cut short keeps the links of what it sent. [`record`] at the end leaves what was recorded here alone.
#[derive(Clone)]
pub struct Live(std::sync::Arc<std::sync::Mutex<LiveState>>);

struct LiveState {
    service: String,
    album: AlbumId,
    /// Sent and not recorded yet: (photo, remote id, fingerprint).
    published: Vec<(PhotoId, String, String)>,
    /// Of those, the ones whose old render's places moved to the new one: photo → that old render
    /// ([`lcc_publish::Published::replaced`]).
    replaced: std::collections::HashMap<PhotoId, String>,
    /// Taken off the service and not recorded yet.
    removed: Vec<PhotoId>,
    /// Recorded by [`record_live`]: [`record`] skips their links.
    recorded: std::collections::HashSet<PhotoId>,
}

impl Live {
    fn new(service: &str, album: AlbumId) -> Self {
        Live(std::sync::Arc::new(std::sync::Mutex::new(LiveState {
            service: service.to_owned(),
            album,
            published: Vec::new(),
            replaced: Default::default(),
            removed: Vec::new(),
            recorded: Default::default(),
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LiveState> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Photos sent and not recorded yet.
    pub fn waiting(&self) -> usize {
        let g = self.lock();
        g.published.len() + g.removed.len()
    }
}

/// The link [`record`] and [`record_live`] write for a published photo.
fn published_link(photo: PhotoId, acct: &str, remote_id: &str, fingerprint: &str, now: &str) -> Op {
    Catalog::link_remote_op(RemoteIdentity {
        photo_id: photo,
        service: lcc_publish::SERVICE.into(),
        account_id: acct.to_owned(),
        remote_id: remote_id.to_owned(),
        remote_checksum: Some(fingerprint.to_owned()),
        remote_updated_at: Some(now.to_owned()),
        last_synced_at: Some(now.to_owned()),
        sync_state: SyncState::Synced,
    })
}

/// Record what a running publish has sent since the last call: each photo's link, as [`record`] does at the end, so
/// the collection's sections follow the run. Returns how many photos were recorded; on an error they stay waiting and
/// [`record`] writes them at the end.
pub fn record_live(s: &mut Session, live: &Live) -> Result<usize> {
    let (service, acct, published, replaced, removed) = {
        let mut g = live.lock();
        (
            g.service.clone(),
            lcc_publish::account_id(&g.service, g.album),
            std::mem::take(&mut g.published),
            std::mem::take(&mut g.replaced),
            std::mem::take(&mut g.removed),
        )
    };
    if published.is_empty() && removed.is_empty() {
        return Ok(0);
    }
    let now = lcc_catalog::rules::now();
    let mut ops: Vec<Op> =
        published.iter().filter(|(p, _, _)| s.catalog.photo(*p).is_some()).map(|(p, r, fp)| published_link(*p, &acct, r, fp, &now)).collect();
    for (p, r, fp) in &published {
        if let Some(old) = replaced.get(p) {
            ops.extend(sibling_ops(&s.catalog, *p, &service, &acct, old, r, fp, &now));
        }
    }
    ops.extend(removed.iter().map(|p| Op::SetRemote { photo: *p, service: lcc_publish::SERVICE.into(), account_id: acct.clone(), record: None }));
    let n = published.len() + removed.len();
    if !ops.is_empty()
        && let Err(e) = s.apply_system(Op::Batch { ops })
    {
        let mut g = live.lock();
        g.published.extend(published);
        g.replaced.extend(replaced);
        g.removed.extend(removed);
        return Err(e);
    }
    let mut g = live.lock();
    g.recorded.extend(published.iter().map(|(p, _, _)| *p).chain(removed.iter().copied()));
    Ok(n)
}

/// The ops that point `photo`'s links in the other collections of `service` (not `acct`) that named the render `old`
/// at `remote_id`, up to date (`fp`): the service moved that render's places, those collections' albums included, to
/// the new one ([`lcc_publish::Published::replaced`], issue #2501).
#[allow(clippy::too_many_arguments)]
fn sibling_ops(cat: &Catalog, photo: PhotoId, service: &str, acct: &str, old: &str, remote_id: &str, fp: &str, now: &str) -> Vec<Op> {
    let prefix = format!("{service}/");
    cat.remote_of(photo)
        .filter(|r| r.service == lcc_publish::SERVICE && r.account_id != acct && r.account_id.starts_with(&prefix))
        .filter(|r| lcc_immich::publish::parse_remote(&r.remote_id).0 == Some(old))
        .map(|r| published_link(photo, &r.account_id, remote_id, fp, now))
        .collect()
}

/// What a run did, for [`apply`].
pub struct Outcome {
    pub service: String,
    pub album: AlbumId,
    /// (photo, remote id, fingerprint, files written beside it).
    pub published: Vec<(PhotoId, String, String, Vec<String>)>,
    /// Of those, the ones whose old render's places moved to the new one: photo → that old render.
    pub replaced: std::collections::HashMap<PhotoId, String>,
    pub removed: Vec<PhotoId>,
    pub failed: Vec<(PhotoId, String)>,
    pub cancelled: bool,
    /// Where the collection can be seen, as the service said at the run's end.
    pub url: Option<String>,
    /// Problems that didn't fail a photo: the service couldn't finish the run, or what a sent photo's render left out.
    pub warnings: Vec<String>,
    /// What [`record_live`] recorded during the run: [`record`] skips those links.
    pub live: Live,
}

/// The keys of stored export settings `p` that this version doesn't know ([`ExportOptions::known_keys`] would drop
/// them), a `watermark` key as `watermark.key`. A run that sends photos away refuses to go on with them ([`plan`]): a
/// key from a newer version could be a privacy choice, and dropping it would send what that choice keeps out.
fn unknown_stored_keys(p: &Value) -> Vec<String> {
    let known = ExportOptions::known_keys(p);
    let Some(stored) = p.as_object() else { return Vec::new() };
    let mut out: Vec<String> = stored.keys().filter(|k| known.get(k.as_str()).is_none()).cloned().collect();
    if let Some(w) = stored.get("watermark").and_then(Value::as_object) {
        let kept = known.get("watermark").and_then(Value::as_object);
        out.extend(w.keys().filter(|k| !kept.is_some_and(|kept| kept.contains_key(k.as_str()))).map(|k| format!("watermark.{k}")));
    }
    out
}

/// A service's stored export settings, read the one way: by the publish run ([`plan`]) and by the Publish Service dialog
/// (which opens them to be edited), so what the dialog shows and what a run sends are the same reading.
pub struct StoredExport {
    /// What a run sends under: the settings as `from_params` reads them, minus the bit depth a format doesn't have (a
    /// depth written before issue #1952, the one setting dropped), or why the run refuses: a key this version doesn't
    /// know (a newer version's, after a downgrade) could be a privacy choice, and dropping it would send what that choice
    /// keeps out, so nothing is sent under settings this version can't read.
    pub run: Result<ExportOptions>,
    /// What the dialog opens with: every setting this version knows, read leniently, so a refused service can still be
    /// opened and saved again (which writes only what this version knows: the way out of the refusal).
    pub shown: ExportOptions,
}

/// Read the stored export settings `stored` of the service called `service` ([`StoredExport`]).
pub fn read_stored_export(service: &str, stored: &Value) -> StoredExport {
    const C: &str = "publish.run";
    let shown = ExportOptions::from_json(&ExportOptions::known_keys_only(stored));
    let unknown = unknown_stored_keys(stored);
    let run = if unknown.is_empty() {
        let mut stored = stored.clone();
        ExportOptions::drop_unfit_depth(&mut stored, crate::export::ExportFormat::default());
        ExportOptions::from_params(&stored)
    } else {
        Err(bad(
            C,
            format!(
                "the export settings of the service \"{service}\" hold {} this version doesn't know (saved by a newer version?): {}; nothing was sent, as one of them could be a privacy choice. Update the app, or open the service and save its settings again",
                if unknown.len() == 1 { "a setting" } else { "settings" },
                unknown.join(", ")
            ),
        ))
    };
    StoredExport { run, shown }
}

/// Set up the publish of a collection: its new and modified photos rendered with the service's
/// export settings, and the photos to remove.
pub fn plan(s: &mut Session, album: AlbumId) -> Result<Plan> {
    const C: &str = "publish.run";
    let (_, cfg) = load(s, C)?;
    let (svc, coll) = collection(&cfg, &json!({"collection": album.0}), C)?;
    // stored settings, not the caller's typo: read as the Publish Service dialog reads them ([`read_stored_export`])
    let opts = read_stored_export(&svc.name, &svc.export).run?;
    let st = counted(s, &svc.id, album);
    let acct = lcc_publish::account_id(&svc.id, album);
    let link = |cat: &Catalog, id: PhotoId| cat.remote_links().get(&(id, lcc_publish::SERVICE.to_string(), acct.clone())).cloned();
    let mut jobs = Vec::new();
    let mut failed = Vec::new();
    // One look at the library's originals for the whole run: a guard per photo cost memory and time in proportion
    // to photos x library size (issue #1375).
    let guard = std::sync::Arc::new(s.original_guard());
    for (i, id) in st.new.iter().chain(&st.modified).enumerate() {
        let Some(fp) = s.catalog.photo(*id).map(|p| lcc_publish::fingerprint(p)) else { continue };
        let previous = link(&s.catalog, *id).map(|l| l.remote_id);
        // reusing what this collection already shows would change nothing: a photo marked to republish (its link kept,
        // its fingerprint cleared) that shares its asset with another collection is rendered and sent again, as Mark to
        // Republish asks (after an export setting changed, for example). Another collection's own asset is still reused,
        // as for a photo the Lightroom publish import brought in as modified.
        let sibling = sibling_link(&s.catalog, *id, &svc.id, &acct, &fp).filter(|sib| {
            let render = |r: &str| lcc_immich::publish::parse_remote(r).0.map(str::to_string);
            previous.as_deref().is_none_or(|p| render(p).is_none() || render(p) != render(sib))
        });
        match crate::export::prepare_guarded(s, *id, &opts, i + 1, guard.clone()) {
            Ok(prepared) => jobs.push(Job { photo: *id, prepared, previous, fingerprint: fp, sibling }),
            Err(e) => failed.push((*id, e)),
        }
    }
    let removals = st.to_remove.iter().filter_map(|id| link(&s.catalog, *id).map(|l| (*id, l.remote_id))).collect();
    let photos: Vec<PhotoId> = jobs.iter().map(|j: &Job| j.photo).collect();
    let open = match hard_drive_opener(s, &svc, &coll, &guard) {
        Some(o) => Some(o),
        None => match plugin_opener(s, &svc, &coll, &photos).map_or_else(|| sftp::opener(s, &svc, &coll).map_err(|e| bad(C, e)), |o| Ok(Some(o)))? {
            Some(o) => Some(o),
            None => super::immich::publish::opener(s, &svc, &coll, &photos).map_err(|e| bad(C, e))?,
        },
    };
    let live = Live::new(&svc.id, coll.album);
    Ok(Plan { service: svc, collection: coll, jobs, removals, failed, open, live })
}

/// `photo`'s link in another collection of service `service` (not `acct`, this collection's) that is up to date with
/// the photo as it is now (fingerprint `fp`): its remote id. The lowest collection first, so a run picks the same one.
fn sibling_link(cat: &Catalog, photo: PhotoId, service: &str, acct: &str, fp: &str) -> Option<String> {
    let prefix = format!("{service}/");
    cat.remote_of(photo)
        .filter(|r| r.service == lcc_publish::SERVICE && r.account_id != acct && r.account_id.starts_with(&prefix))
        .filter(|r| r.remote_checksum.as_deref() == Some(fp))
        .min_by(|a, b| a.account_id.cmp(&b.account_id))
        .map(|r| r.remote_id.clone())
}

/// Opens a Hard Drive collection with what only the session has: the library's originals (no
/// write or removal touches one) and the system trash (removed files go there). `None` for other kinds.
fn hard_drive_opener(
    s: &Session,
    svc: &ServiceConfig,
    coll: &CollectionConfig,
    guard: &std::sync::Arc<crate::originals::OriginalGuard>,
) -> Option<super::immich::publish::Opener> {
    if svc.kind != lcc_publish::KIND_HARD_DRIVE {
        return None;
    }
    let (svc, coll, guard, trash) = (svc.clone(), coll.clone(), guard.clone(), s.trash.clone());
    // the names this collection's photos are published under now
    let published: Vec<String> = lcc_publish::state::links(&s.catalog, &svc.id, coll.album).map(|r| r.remote_id.clone()).collect();
    Some(Box::new(move || {
        let mut hd = lcc_publish::hard_drive::HardDrive::open(&svc, &coll)?
            .with_published_names(published)
            .with_guard(std::sync::Arc::new(move |p: &std::path::Path| guard.check(p)));
        if let Some(trash) = trash {
            // (the Hard Drive service moves one file at a time)
            hd = hd.with_trash(std::sync::Arc::new(move |p: &std::path::Path| trash(&[p.to_path_buf()])));
        }
        Ok(Box::new(hd) as Box<dyn lcc_publish::PublishService>)
    }))
}

impl Plan {
    /// Take the privacy decisions of every photo to send again, from the session as it is as the run starts: a place
    /// marked private, a position cleared or a keyword withheld since [`plan`] stays out of the files, their names and
    /// their warnings ([`crate::export::refresh_privacy_all`]). Photos are rendered later on a worker, which has no
    /// session: what changes after the run has started is not seen by it.
    pub fn refresh_privacy(&mut self, s: &Session) {
        crate::export::refresh_privacy_all(self.jobs.iter_mut().map(|j| &mut j.prepared), s);
    }

    /// Photos to send plus photos to remove.
    pub fn len(&self) -> usize {
        self.jobs.len() + self.removals.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the run is about to do, as the service is told ([`lcc_publish::PublishService::begin`]).
    pub fn run_info(&self) -> lcc_publish::RunInfo {
        let update = self.jobs.iter().filter(|j| j.previous.is_some()).count();
        lcc_publish::RunInfo { new: self.jobs.len().saturating_sub(update), update, remove: self.removals.len() }
    }

    /// [`Plan::execute`] for a run with an activity row: the row shows `done` of `total`, and its being
    /// stopped (the ✕, `activity.cancel`, Quit Anyway) ends the run between photos, `finish` still following.
    pub fn execute_tracked(self, task: &crate::activity::TaskHandle) -> Outcome {
        self.send_tracked(task).finish()
    }

    /// [`Plan::send_photos`] with the row's progress and stop, as [`Plan::execute_tracked`].
    pub fn send_tracked(self, task: &crate::activity::TaskHandle) -> Sent {
        task.detail(&self.collection.folder);
        self.send_photos(&mut |done, total| {
            task.progress(done as u64, total as u64);
            !task.is_cancelled()
        })
    }

    /// Render and send (no session needed: run it on a worker thread). `progress(done, total)`
    /// returns false to stop. The opened service is told `begin` first (its failure fails every
    /// photo) and `finish` last, after a cancel too.
    pub fn execute(self, progress: &mut dyn FnMut(usize, usize) -> bool) -> Outcome {
        self.send_photos(progress).finish()
    }

    /// The first half of [`Plan::execute`]: open the service, `begin` it and send the photos. The app records
    /// what was sent ([`record`]) before the second half ([`Sent::finish`]), so a `finish` that is cut off
    /// (Quit Anyway's timer) loses no link.
    pub fn send_photos(self, progress: &mut dyn FnMut(usize, usize) -> bool) -> Sent {
        let total = self.len();
        let info = self.run_info();
        let mut out = Outcome {
            service: self.service.id.clone(),
            album: self.collection.album,
            published: Vec::new(),
            replaced: Default::default(),
            removed: Vec::new(),
            failed: self.failed,
            cancelled: false,
            url: None,
            warnings: Vec::new(),
            live: self.live.clone(),
        };
        let opened = match self.open {
            Some(open) => open(),
            None => open_any(&self.service, &self.collection),
        };
        let mut svc = match opened {
            Ok(x) => x,
            Err(e) => {
                out.failed.extend(self.jobs.iter().map(|j| (j.photo, e.to_string())));
                return Sent { out, svc: None };
            }
        };
        if let Err(e) = svc.begin(&info) {
            let why = e.to_string();
            out.failed.extend(self.jobs.iter().map(|j| (j.photo, why.clone())));
            // a removal that didn't happen stays to remove next time
            out.failed.extend(self.removals.iter().map(|(p, _)| (*p, why.clone())));
            return Sent { out, svc: None };
        }
        out.cancelled = !send(svc.as_mut(), self.removals, self.jobs, progress, &mut out, total, &self.live);
        Sent { out, svc: Some(svc) }
    }
}

/// A run whose photos are sent and whose service has not yet been told it is over. Call [`Sent::finish`]:
/// dropping it leaves a service that began without its `finish` (a plug-in never sees `publish.end`).
pub struct Sent {
    pub out: Outcome,
    /// `None` when the service never began: it hears no `finish`.
    svc: Option<Box<dyn lcc_publish::PublishService>>,
}

impl Sent {
    /// Tell the service the run is over (`finish`, after a cancel too) and take its answer into the outcome.
    pub fn finish(self) -> Outcome {
        let Sent { mut out, svc } = self;
        if let Some(mut svc) = svc {
            let summary = lcc_publish::RunSummary { results: run_results(&out), cancelled: out.cancelled };
            match svc.finish(&summary) {
                Ok(url) => out.url = url,
                // first: it is about the whole run, and a notice may show only the first warning
                Err(e) => out.warnings.insert(0, format!("the service couldn't finish the run: {e}")),
            }
        }
        out
    }
}

/// Remove and send a run's photos into `out`; false when `progress` stopped it.
fn send(
    svc: &mut dyn lcc_publish::PublishService,
    removals: Vec<(PhotoId, String)>,
    jobs: Vec<Job>,
    progress: &mut dyn FnMut(usize, usize) -> bool,
    out: &mut Outcome,
    total: usize,
    live: &Live,
) -> bool {
    let mut done = 0;
    for (photo, remote) in removals {
        if !progress(done, total) {
            return false;
        }
        match svc.remove(&remote) {
            Ok(()) => {
                out.removed.push(photo);
                live.lock().removed.push(photo);
            }
            Err(e) => out.failed.push((photo, e.to_string())),
        }
        done += 1;
    }
    // a photo another collection of the service has up to date is published as that, without a render (issue #2501)
    let mut to_render = Vec::with_capacity(jobs.len());
    for job in jobs {
        let Some(sibling) = job.sibling.as_deref() else {
            to_render.push(job);
            continue;
        };
        if !progress(done, total) {
            return false;
        }
        match svc.reuse(job.photo, job.previous.as_deref(), sibling) {
            Ok(Some(p)) => {
                sent(out, live, job.photo, p, job.fingerprint);
                done += 1;
            }
            Ok(None) => to_render.push(job),
            Err(e) => {
                out.failed.push((job.photo, e.to_string()));
                done += 1;
            }
        }
    }
    // renders run a few at a time (P6.1: one at a time left most cores idle between the decode's
    // serial parts); uploads stay in order on this thread, as the service needs `&mut`
    let width = render_width();
    let mut jobs = to_render.into_iter().peekable();
    while jobs.peek().is_some() {
        if !progress(done, total) {
            return false;
        }
        let (batch, prepared): (Vec<_>, Vec<_>) = jobs.by_ref().take(width).map(|j| ((j.photo, j.previous, j.fingerprint), j.prepared)).unzip();
        let rendered = render_batch(prepared);
        for ((photo, previous, fingerprint), r) in batch.into_iter().zip(rendered) {
            if !progress(done, total) {
                return false;
            }
            // what the render reported without failing (metadata left out, a filter skipped), kept once it is sent
            let mut said = Vec::new();
            let r = r.and_then(|x| {
                said = x.warnings.iter().map(|w| named_warning(&x.file_name, w)).collect();
                // (a video clip's movie, which its export keeps in a file)
                let bytes = x.contents()?;
                let up = Upload { photo, file_name: &x.file_name, bytes: &bytes, sidecars: &x.sidecars, previous: previous.as_deref() };
                svc.publish(&up).map_err(|e| e.to_string())
            });
            match r {
                Ok(p) => {
                    out.warnings.append(&mut said);
                    sent(out, live, photo, p, fingerprint);
                }
                Err(e) => out.failed.push((photo, e)),
            }
            done += 1;
        }
    }
    progress(done, total);
    true
}

/// Note photo `photo` as published `p`, in the run's outcome and for [`record_live`].
fn sent(out: &mut Outcome, live: &Live, photo: PhotoId, p: lcc_publish::Published, fingerprint: String) {
    {
        let mut g = live.lock();
        g.published.push((photo, p.remote_id.clone(), fingerprint.clone()));
        if let Some(old) = &p.replaced {
            g.replaced.insert(photo, old.clone());
        }
    }
    if let Some(old) = p.replaced {
        out.replaced.insert(photo, old);
    }
    out.published.push((photo, p.remote_id, fingerprint, p.sidecars));
}

/// The warning `w` of the render of the file `name`, naming the file once (some of the export's warnings already do).
pub(crate) fn named_warning(name: &str, w: &str) -> String {
    if w.strip_prefix(name).is_some_and(|rest| rest.starts_with(": ")) { w.to_string() } else { format!("{name}: {w}") }
}

/// Every photo of a run so far, for [`lcc_publish::PublishService::finish`]: failures, removals,
/// then publications.
fn run_results(out: &Outcome) -> Vec<lcc_publish::RunResult> {
    let failed = out.failed.iter().map(|(p, e)| lcc_publish::RunResult { photo: *p, remote_id: None, removed: false, error: Some(e.clone()) });
    let removed = out.removed.iter().map(|p| lcc_publish::RunResult { photo: *p, remote_id: None, removed: true, error: None });
    let published =
        out.published.iter().map(|(p, r, _, _)| lcc_publish::RunResult { photo: *p, remote_id: Some(r.clone()), removed: false, error: None });
    failed.chain(removed).chain(published).collect()
}

/// How many publish renders run at once: a quarter of the cores, 1..=4 (each 24 MP render holds
/// a few hundred MB, and a render is already multi-threaded inside).
pub(crate) fn render_width() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get() / 4).clamp(1, 4)
}

/// Render `batch` concurrently, results in input order; a render thread that dies is that photo's error.
fn render_batch(batch: Vec<crate::export::PreparedExport>) -> Vec<std::result::Result<crate::export::Exported, String>> {
    if batch.len() <= 1 || cfg!(target_arch = "wasm32") {
        return batch.into_iter().map(|p| p.run()).collect();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = batch.into_iter().map(|p| scope.spawn(move || p.run())).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("the render stopped unexpectedly".to_string()))).collect()
    })
}

/// Record a run's links (app bookkeeping, not an undo step).
pub fn apply(s: &mut Session, out: Outcome) -> Result<Value> {
    let warnings = record(s, &out)?;
    Ok(report(&out, warnings))
}

/// Save what a run sent and removed (the links, the sidecar records): [`apply`] without the report. Returns the
/// warnings of the records that couldn't be saved. The app calls it as soon as the photos are sent, before the
/// service's `finish`, and [`report`] once that has answered.
pub fn record(s: &mut Session, out: &Outcome) -> Result<Vec<String>> {
    let acct = lcc_publish::account_id(&out.service, out.album);
    let now = lcc_catalog::rules::now();
    let warnings = record_sidecars(s, out, &acct);
    // the links recorded during the run ([`record_live`]) are there already
    let recorded = std::mem::take(&mut out.live.lock().recorded);
    let mut ops = Vec::new();
    for (photo, remote_id, fp, _) in &out.published {
        if s.catalog.photo(*photo).is_none() || recorded.contains(photo) {
            continue;
        }
        ops.push(published_link(*photo, &acct, remote_id, fp, &now));
        if let Some(old) = out.replaced.get(photo) {
            ops.extend(sibling_ops(&s.catalog, *photo, &out.service, &acct, old, remote_id, fp, &now));
        }
    }
    // Immich: the uploaded originals become the photos' Immich links (sync needs no immich.link)
    if let Ok((_, cfg)) = load(s, "publish.run")
        && let Some(svc) = cfg.service(&out.service)
    {
        let sent: Vec<(PhotoId, String)> = out.published.iter().map(|(p, r, _, _)| (*p, r.clone())).collect();
        ops.extend(super::immich::publish::original_link_ops(s, svc, &sent));
    }
    for photo in out.removed.iter().filter(|p| !recorded.contains(p)) {
        ops.push(Op::SetRemote { photo: *photo, service: lcc_publish::SERVICE.into(), account_id: acct.clone(), record: None });
    }
    if !ops.is_empty() {
        s.apply_system(Op::Batch { ops })?;
    }
    Ok(warnings)
}

/// Failed photos logged at most, each with its reason; the rest are counted.
const LOGGED_FAILURES: usize = 20;

/// A run's failures and warnings in the app log: the result message is gone once dismissed, and the
/// server's answer is what says why a photo wasn't published.
fn log_failures(out: &Outcome, warnings: &[String]) {
    let album = out.album.0;
    for (photo, why) in out.failed.iter().take(LOGGED_FAILURES) {
        log::warn!("publish: collection {album}: photo {} not published: {why}", photo.0);
    }
    if out.failed.len() > LOGGED_FAILURES {
        log::warn!("publish: collection {album}: {} more photos not published", out.failed.len() - LOGGED_FAILURES);
    }
    for w in warnings {
        log::warn!("publish: collection {album}: {w}");
    }
    if !out.failed.is_empty() || !out.published.is_empty() || !out.removed.is_empty() {
        log::info!("publish: collection {album}: {} published, {} removed, {} failed", out.published.len(), out.removed.len(), out.failed.len());
    }
}

/// A run's result: what [`record`] saved, plus the run's own warnings (the service couldn't finish it).
pub fn report(out: &Outcome, mut warnings: Vec<String>) -> Value {
    warnings.extend(out.warnings.iter().cloned());
    log_failures(out, &warnings);
    let mut r = json!({
        "collection": out.album.0,
        "published": out.published.iter().map(|(p, r, _, _)| json!({"id": p.0, "remoteId": r})).collect::<Vec<_>>(),
        "removed": out.removed.iter().map(|p| p.0).collect::<Vec<_>>(),
        "failed": out.failed.iter().map(|(p, e)| json!({"id": p.0, "error": e})).collect::<Vec<_>>(),
        "cancelled": out.cancelled,
    });
    if let Some(url) = &out.url {
        r["url"] = json!(url);
    }
    crate::export_warnings::put_warnings(&mut r, &warnings);
    r
}

/// Keep the collection's record of the sidecars written with each published file (Hard Drive:
/// only recorded files are ever removed with a photo, #1635), from a run's outcome, before its
/// links change: a re-publish under a new name and a removal drop the old file's entry. Returns
/// warnings: a record that can't be saved only means a later removal leaves those sidecars behind.
fn record_sidecars(s: &Session, out: &Outcome, acct: &str) -> Vec<String> {
    const C: &str = "publish.run";
    let Ok((dir, mut cfg)) = load(s, C) else { return Vec::new() };
    let Some(coll) = cfg.services.iter_mut().find(|x| x.id == out.service).and_then(|x| x.collections.iter_mut().find(|c| c.album == out.album))
    else {
        return Vec::new();
    };
    let before = coll.sidecars.clone();
    let link = |id: PhotoId| s.catalog.remote_links().get(&(id, lcc_publish::SERVICE.to_string(), acct.to_string())).map(|l| l.remote_id.clone());
    for photo in &out.removed {
        if let Some(old) = link(*photo) {
            coll.sidecars.remove(&old);
        }
    }
    for (photo, remote_id, _, sidecars) in &out.published {
        if let Some(old) = link(*photo).filter(|old| old != remote_id) {
            coll.sidecars.remove(&old);
        }
        if sidecars.is_empty() {
            coll.sidecars.remove(remote_id);
        } else {
            coll.sidecars.insert(remote_id.clone(), sidecars.clone());
        }
    }
    if coll.sidecars == before {
        return Vec::new();
    }
    match cfg.save(&dir) {
        Ok(()) => Vec::new(),
        Err(e) => vec![format!(
            "couldn't record the files written beside the published photos ({e}); removing those photos later leaves those files in place"
        )],
    }
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.run";
    let (_, cfg) = load(s, C)?;
    let albums: Vec<AlbumId> = match (p.get("collection"), str_param(p, "service")) {
        (Some(_), _) => vec![collection(&cfg, p, C)?.1.album],
        (None, Some(_)) => {
            let id = service_id(&cfg, p, C)?;
            cfg.service(&id).map(|x| x.collections.iter().map(|c| c.album).collect()).unwrap_or_default()
        }
        (None, None) => return Err(bad(C, "give `collection` or `service`")),
    };
    let mut runs = Vec::new();
    for a in albums {
        let mut plan = plan(s, a)?;
        plan.refresh_privacy(s);
        // a row of its own, so the run can be stopped; a stopped run ends the ones after it too
        let row = s.activity.start("publish", "Publish", crate::activity::Cancel::Flag(Default::default()));
        let out = plan.execute_tracked(&row.handle());
        let stopped = out.cancelled;
        drop(row);
        runs.push(apply(s, out)?);
        if stopped {
            break;
        }
    }
    Ok(json!({"runs": runs}))
}

/// The most published photos one review asks the service about.
pub const MAX_REVIEW_PHOTOS: usize = 500;
/// A review stops after this many failures in a row (a bad key or an offline server would fail all).
const MAX_CONSECUTIVE_FAILURES: usize = 3;

/// Whether a service kind has comments without opening it (`None`: ask the opened service).
fn kind_comments(kind: &str) -> Option<bool> {
    match kind {
        lcc_publish::KIND_IMMICH => Some(true),
        lcc_publish::KIND_HARD_DRIVE | lcc_publish::KIND_SFTP => Some(false),
        _ => None,
    }
}

/// The comments on published photos, asked on a worker thread: [`comments_job`] (needs the
/// session) then [`CommentsJob::fetch`] (network, no session).
pub struct CommentsJob {
    service: ServiceConfig,
    collection: CollectionConfig,
    /// (photo, the service's id for it)
    targets: Vec<(PhotoId, String)>,
    open: Option<super::immich::publish::Opener>,
}

/// What [`CommentsJob::fetch`] found for one published photo.
#[derive(Clone, Debug)]
pub struct PhotoComments {
    pub photo: PhotoId,
    pub comments: Vec<lcc_publish::Comment>,
    /// Why the service couldn't answer for this photo.
    pub error: Option<String>,
}

/// The answer of a review.
#[derive(Clone, Debug)]
pub struct CommentsReview {
    /// The service has comments at all.
    pub supported: bool,
    pub photos: Vec<PhotoComments>,
    /// Published photos left out because of [`MAX_REVIEW_PHOTOS`].
    pub skipped: usize,
}

impl CommentsReview {
    pub fn to_json(&self) -> Value {
        json!({
            "supported": self.supported,
            "skipped": self.skipped,
            "photos": self.photos.iter().map(|p| json!({"photo": p.photo.0, "comments": p.comments, "error": p.error})).collect::<Vec<_>>(),
        })
    }
}

/// Prepare a review of `photo`'s comments, or of every published photo of the collection when
/// `photo` is `None`. Reads the account's key here, on the session thread.
pub fn comments_job(s: &mut Session, p: &Value, photo: Option<PhotoId>, c: &str) -> Result<CommentsJob> {
    let (_, cfg) = load(s, c)?;
    let (service, collection) = collection(&cfg, p, c)?;
    let acct = lcc_publish::account_id(&service.id, collection.album);
    let mut targets: Vec<(PhotoId, String)> = s
        .catalog
        .remote_links()
        .iter()
        .filter(|l| l.service == lcc_publish::SERVICE && l.account_id == acct && photo.is_none_or(|x| x == l.photo_id))
        .map(|l| (l.photo_id, l.remote_id.clone()))
        .collect();
    targets.sort_by_key(|(id, _)| *id);
    let open = if kind_comments(&service.kind) == Some(false) {
        None
    } else {
        match plugin_opener(s, &service, &collection, &[])
            .map_or_else(|| sftp::opener(s, &service, &collection).map_err(|e| bad(c, e)), |o| Ok(Some(o)))?
        {
            Some(o) => Some(o),
            None => super::immich::publish::opener(s, &service, &collection, &[]).map_err(|e| bad(c, e))?,
        }
    };
    Ok(CommentsJob { service, collection, targets, open })
}

impl CommentsJob {
    /// Whether any photo is published to ask about.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Ask the service (no session needed: run it on a worker thread). Photos the service can't
    /// answer for get an `error`; a service without comments answers `supported: false` without
    /// being contacted.
    pub fn fetch(self) -> std::result::Result<CommentsReview, lcc_publish::PublishError> {
        let mut review = CommentsReview { supported: kind_comments(&self.service.kind).unwrap_or(true), photos: Vec::new(), skipped: 0 };
        if !review.supported || self.targets.is_empty() {
            return Ok(review);
        }
        let mut svc = match self.open {
            Some(open) => open()?,
            None => open_any(&self.service, &self.collection)?,
        };
        if !svc.capabilities().comments {
            review.supported = false;
            return Ok(review);
        }
        review.skipped = self.targets.len().saturating_sub(MAX_REVIEW_PHOTOS);
        let mut failures = 0;
        for (photo, remote) in self.targets.into_iter().take(MAX_REVIEW_PHOTOS) {
            match svc.comments(&remote) {
                Ok(comments) => {
                    failures = 0;
                    review.photos.push(PhotoComments { photo, comments, error: None });
                }
                Err(e) => {
                    failures += 1;
                    review.photos.push(PhotoComments { photo, comments: Vec::new(), error: Some(e.to_string()) });
                    if failures >= MAX_CONSECUTIVE_FAILURES {
                        break;
                    }
                }
            }
        }
        Ok(review)
    }
}

fn comments(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.comments";
    let id = s.photo_or_active(p, C)?;
    let job = comments_job(s, p, Some(id), C)?;
    if job.is_empty() {
        return Ok(json!({"comments": [], "supported": true, "published": false}));
    }
    let review = job.fetch().map_err(|e| bad(C, e.to_string()))?;
    match review.photos.into_iter().next() {
        Some(PhotoComments { error: Some(e), .. }) => Err(bad(C, e)),
        Some(one) => Ok(json!({"comments": one.comments, "supported": review.supported, "published": true})),
        None => Ok(json!({"comments": [], "supported": review.supported, "published": true})),
    }
}

/// `publish.reviewComments`: the comments on every published photo of a collection.
fn review_comments(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "publish.reviewComments";
    let job = comments_job(s, p, None, C)?;
    Ok(job.fetch().map_err(|e| bad(C, e.to_string()))?.to_json())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "publish.services", "Publish Services", [], None,
            "{} → {services: [{id, kind, name, settings, export, stackTopsOnly, set, collections: [{album, name, folder, new, modified, published, toRemove}], capabilities}], kinds}",
            always, |s, _| services(s)),
        cmd!(
            "publish.createService",
            "Set Up Publish Service…",
            [],
            None,
            "{kind?: hardDrive (default), name?, dir: absolute folder (Hard Drive), export?: app.export params without targets (default JPEG, 2048 px), stackTopsOnly?: bool (publish only the top photo of each stack; default false)}: also makes the service's collection set → the service",
            always,
            create_service
        ),
        cmd!(
            "publish.updateService",
            "Edit Publish Service",
            [],
            None,
            "{service: id | name, name?, dir?, settings?: the kind's settings object (replaces them), export?, stackTopsOnly?: bool, keepLinks?: true} → the service, linksCleared. Changing where the service publishes to (the Hard Drive folder, the SFTP server, the Immich account) forgets its collections' links, because they are names relative to the old place: the photos read as new, and the old files stay where they are; keepLinks keeps them",
            always,
            update_service
        ),
        cmd!(
            "publish.deleteService",
            "Delete Publish Service",
            [],
            None,
            "{service: id | name}: removes its collections (published files stay) → publish.services",
            always,
            delete_service
        ),
        cmd!(
            "publish.createCollection",
            "Create Published Collection…",
            [],
            None,
            "{service: id | name, name, parent?: a collection set (folder album id) inside the service's set, addSelected?: bool, rules?: smart-collection rules as album.createSmart takes them (a smart published collection publishes what they match; not with addSelected), show?: bool (show the new collection, default false)}: a published collection (an album in the service's set) → publish.status",
            always,
            create_collection
        ),
        cmd!(
            "publish.deleteCollection",
            "Delete Published Collection",
            [],
            None,
            "{collection: albumId}: forgets what was published (files stay) → publish.services",
            always,
            delete_collection
        ),
        cmd!(query "publish.destinations", "Where a Photo Is Published", [], None,
        "{id?: photoId (default: the active photo)} → [{service, serviceName, kind, collection, collectionName, url?: the photo's page (Immich), file?: the published file (Hard Drive)}]",
        always, |s, p| {
            let id = s.photo_or_active(p, "publish.destinations")?;
            let list: Vec<Value> = destinations(s, id)
                .into_iter()
                .map(|d| {
                    json!({"service": d.service, "serviceName": d.service_name, "kind": d.kind, "collection": d.collection.0,
                        "collectionName": d.collection_name, "url": d.url, "file": d.file.map(|f| f.to_string_lossy().to_string())})
                })
                .collect();
            Ok(json!(list))
        }),
        cmd!(query "publish.status", "Publish Status", [], None,
        "{collection: albumId} → {service, collection, name, new, modified, published, toRemove (photo ids), pending}",
        always, |s, p| {
            let (_, cfg) = load(s, "publish.status")?;
            let (_, coll) = collection(&cfg, p, "publish.status")?;
            status_json(s, &cfg, coll.album)
        }),
        cmd!(
            "publish.run",
            "Publish",
            [],
            None,
            "{collection: albumId} or {service: id | name} (all its collections): renders new and modified photos with the service's export settings, sends them, removes photos taken out → {runs: [{collection, published: [{id, remoteId}], removed, failed: [{id, error}], cancelled}]}",
            always,
            run
        ),
        cmd!(
            "publish.markUpToDate",
            "Mark as Up-to-Date",
            [],
            None,
            "{collection: albumId, ids?: photo ids (default: all modified)}: modified photos count as published again → publish.status + {marked}",
            always,
            mark_up_to_date
        ),
        cmd!(
            "publish.markToRepublish",
            "Mark to Republish",
            [],
            None,
            "{collection?: albumId (default: the published collection on screen), ids?: photo ids (default: the selection)}: published photos count as modified, so the next publish sends them again; no photos (no `ids` and nothing selected) is an error → publish.status + {marked}",
            always,
            mark_to_republish
        ),
        cmd!(query "publish.comments", "Published Photo Comments", [], None,
            "{collection: albumId, id?: photo (default active)} → {comments: [{author, text, date}], supported, published}",
            always, comments),
        cmd!(query "publish.reviewComments", "Review Comments", [], None,
            "{collection: albumId} -> {supported, skipped, photos: [{photo, comments: [{author, text, date}], error}]}: the comments on every published photo (Immich albums: its activity; Hard Drive and SFTP have none)",
            always, review_comments),
    ]
}

// P4.3: plug-in publish services (`plugin:<id>` kinds, see `cmd::plugins`).
#[cfg(not(target_arch = "wasm32"))]
fn plugin_kind(kind: &str) -> bool {
    super::plugins::is_plugin_kind(kind)
}
#[cfg(target_arch = "wasm32")]
fn plugin_kind(_: &str) -> bool {
    false
}
fn open_any(
    svc: &lcc_publish::ServiceConfig,
    coll: &lcc_publish::CollectionConfig,
) -> std::result::Result<Box<dyn lcc_publish::PublishService>, lcc_publish::PublishError> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = super::plugins::open_plugin_service(svc, coll) {
        return r;
    }
    lcc_publish::open_service(svc, coll)
}

/// Opens a plug-in service with what only the session knows: the collection's name and the
/// photos' title, caption and keywords (`None` for built-in kinds).
#[cfg(not(target_arch = "wasm32"))]
fn plugin_opener(s: &Session, svc: &ServiceConfig, coll: &CollectionConfig, photos: &[PhotoId]) -> Option<super::immich::publish::Opener> {
    if !svc.kind.starts_with(super::plugins::KIND_PREFIX) {
        return None;
    }
    let name = s.catalog.album(coll.album).map(|a| a.name.clone()).unwrap_or_else(|| coll.folder.clone());
    let target = super::plugins::publish_target(svc, coll, &name);
    let meta = photos
        .iter()
        .filter_map(|id| {
            let p = s.catalog.photo(*id)?;
            Some((*id, super::plugins::PhotoMeta { title: p.meta.title.clone(), caption: p.meta.caption.clone(), keywords: p.meta.keywords.clone() }))
        })
        .collect();
    let svc = svc.clone();
    Some(Box::new(move || {
        super::plugins::open_plugin_service_with(&svc, target, meta)
            .unwrap_or_else(|| Err(lcc_publish::PublishError::Config(format!("`{}` is not a plug-in service", svc.kind))))
    }))
}
#[cfg(target_arch = "wasm32")]
fn plugin_opener(_: &Session, _: &ServiceConfig, _: &CollectionConfig, _: &[PhotoId]) -> Option<super::immich::publish::Opener> {
    None
}

/// The most bytes a plug-in service's settings take in `publish.json`.
const MAX_PLUGIN_SETTINGS_BYTES: usize = 64 * 1024;

#[path = "publish_sftp.rs"]
mod sftp;

#[cfg(test)]
#[path = "publish_tests.rs"]
mod tests;
