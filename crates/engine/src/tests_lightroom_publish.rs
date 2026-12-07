//! LRC-LIB-CATALOG-IMPORT: `library.importLightroomPublish` on a library that already holds a catalog's photos.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use lcc_catalog::{AlbumId, PhotoId};
use serde_json::{Value, json};

use crate::Session;
use crate::lightroom_fixture::{self as fixture, Field, Table, text};

/// The plug-in's key in the fixture's service settings: never copied anywhere.
const SECRET: &str = "never-copy-this-key";

/// A catalog of two photos (p1 rated 5, p2 unrated) published through the Immich plug-in, in a regular collection
/// ("Web": p1 published and current, p2 published, to re-publish and taken out of the collection since) and a smart
/// one ("Best": rating ≥ 4, p1), an empty collection in a collection set ("Trips" / "Later"), and one photo published
/// through Flickr.
fn catalog(dir: &std::path::Path) -> std::path::PathBuf {
    let originals = dir.join("originals");
    std::fs::create_dir_all(originals.join("Photos")).unwrap();
    std::fs::write(originals.join("Photos/test.ARW"), b"one").unwrap();
    std::fs::write(originals.join("Photos/test2.ARW"), b"two").unwrap();
    let mut tables = fixture::one_photo(&originals, "s = { Exposure2012 = 0.5 }");
    tables[2].rows.push(vec![Field::Integer(2), text("file-2"), text("test2"), text("ARW"), Field::Integer(1), text("test2.ARW")]);
    tables[3].rows[0][7] = Field::Integer(5);
    tables[3].rows.push(vec![
        Field::Integer(2),
        text("image-2"),
        text("RAW"),
        Field::Integer(10),
        Field::Integer(20),
        Field::Null,
        Field::Integer(0),
        Field::Null,
        Field::Integer(2),
        Field::Real(814_504_925.0),
    ]);
    let service = |id: i64, name: &str| {
        vec![Field::Integer(id), text("com.adobe.ag.export.service.connection"), Field::Null, text(name), Field::Null, Field::Null]
    };
    let collection = |id: i64, kind: &str, name: &str, parent: i64, album: Option<&str>| {
        vec![Field::Integer(id), text(kind), Field::Null, text(name), Field::Integer(parent), album.map_or(Field::Null, text)]
    };
    tables.push(Table {
        name: "AgLibraryPublishedCollection",
        columns: "id_local INTEGER PRIMARY KEY, creationId, genealogy, name, parent, remoteCollectionId",
        rows: vec![
            service(10, "Immich"),
            collection(11, "com.adobe.ag.library.collection.published", "Web", 10, Some("album-web-1")),
            collection(12, "com.adobe.ag.library.smart_collection.published", "Best", 10, None),
            collection(13, "com.adobe.ag.library.smart_collection.published", "Ones", 10, None),
            // a collection set with a collection in it (nothing published there yet)
            collection(14, "com.adobe.ag.library.group", "Trips", 10, None),
            collection(15, "com.adobe.ag.library.collection.published", "Later", 14, None),
            service(20, "Flickr"),
            collection(21, "com.adobe.ag.library.collection.published", "Holiday", 20, Some("72157")),
        ],
    });
    let content = |id: i64, coll: i64, module: &str, lua: String| vec![Field::Integer(id), Field::Integer(coll), Field::Text(lua), text(module)];
    tables.push(Table {
        name: "AgLibraryPublishedCollectionContent",
        columns: "id_local INTEGER PRIMARY KEY, collection, content, owningModule",
        rows: vec![
            content(
                1,
                10,
                "com.adobe.ag.export.service.connection",
                format!(
                    "s = {{\n\texportServiceProvider = \"lrc-immich-plugin.2\",\n\t[\"lrc-immich-plugin_apiKey\"] = \"{SECRET}\",\n\t[\"lrc-immich-plugin_url\"] = \"http://NAS:2284/\",\n}}\n"
                ),
            ),
            content(2, 20, "com.adobe.ag.export.service.connection", "s = { exportServiceProvider = \"com.adobe.lightroom.export.flickr\" }".into()),
            content(
                3,
                12,
                "ag.library.smart_collection",
                "s = { { criteria = \"rating\", operation = \">=\", value = 4, value2 = \"\" }, combine = \"intersect\" }".into(),
            ),
            // rules that find none of the photos published in the collection (here: changed since)
            content(
                4,
                13,
                "ag.library.smart_collection",
                "s = { { criteria = \"rating\", operation = \"==\", value = 1, value2 = \"\" }, combine = \"intersect\" }".into(),
            ),
        ],
    });
    let remote = |id: i64, coll: i64, photo: i64, remote: &str, needs: i64| {
        vec![
            Field::Integer(id),
            Field::Integer(coll),
            Field::Null,
            Field::Integer(photo),
            Field::Integer(needs),
            text(remote),
            Field::Text(format!("http://nas:2284/photos/{remote}")),
        ]
    };
    tables.push(Table {
        name: "AgRemotePhoto",
        columns: "id_local INTEGER PRIMARY KEY, collection, developSettingsDigest, photo, photoNeedsUpdating, remoteId, url",
        rows: vec![
            remote(1, 11, 1, "aaaa-1111", 0),
            remote(2, 11, 2, "bbbb-2222", 3),
            remote(3, 12, 1, "cccc-3333", 0),
            remote(4, 21, 1, "53111", 0),
            remote(5, 13, 1, "dddd-4444", 0),
        ],
    });
    tables.push(Table {
        name: "AgLibraryPublishedCollectionImage",
        columns: "id_local INTEGER PRIMARY KEY, collection, image",
        rows: vec![vec![Field::Integer(1), Field::Integer(11), Field::Integer(1)], vec![Field::Integer(2), Field::Integer(21), Field::Integer(1)]],
    });
    let path = dir.join("source.lrcat");
    fixture::write(&path, &tables);
    path
}

/// A library on disk holding the catalog's photos (imported from it), with an Immich account at the plug-in's server.
fn library(tag: &str) -> (lcc_testkit::TempDir, Session, std::path::PathBuf, PhotoId, PhotoId) {
    let root = lcc_testkit::TempDir::new(&format!("lcc-lrpub-{tag}"));
    let source = catalog(&root);
    let mut s = Session::new().with_fs();
    s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
    s.open_library(root.join("lib"), false).unwrap();
    s.execute("library.importLightroom", &json!({"path": source.to_string_lossy()})).unwrap();
    let id = |name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (p1, p2) = (id("test.ARW"), id("test2.ARW"));
    s.immich_accounts().unwrap().upsert(lcc_immich::Account {
        id: "http://nas:2284#u1".into(),
        url: "http://nas:2284".into(),
        user_id: "u1".into(),
        ..Default::default()
    });
    (root, s, source, p1, p2)
}

fn service<'a>(r: &'a Value, name: &str) -> &'a Value {
    r["services"].as_array().unwrap().iter().find(|x| x["name"] == name).unwrap_or_else(|| panic!("no service {name}: {r}"))
}

#[test]
fn a_dry_run_reports_and_changes_nothing() {
    let (_root, mut s, source, ..) = library("dry");
    let commits = s.commits();
    let r = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy(), "dryRun": true})).unwrap();
    assert!(!r.to_string().contains(SECRET), "the plug-in's key is never reported: {r}");
    let immich = service(&r, "Immich");
    assert_eq!(immich["kind"], "immich");
    assert_eq!(immich["account"], "http://nas:2284#u1", "the account at the plug-in's server is found (case and slash ignored): {r}");
    assert_eq!((immich["publishedPhotos"].as_u64(), immich["inLibrary"].as_u64(), immich["toRepublish"].as_u64()), (Some(4), Some(4), Some(1)));
    assert_eq!(immich["smartCollections"], 2);
    assert!(service(&r, "Flickr")["skipped"].is_string(), "a service the app can't publish to is reported, not imported: {r}");
    assert_eq!(s.commits(), commits, "a dry run changes nothing");
    assert!(s.execute("publish.services", &json!({})).unwrap()["services"].as_array().unwrap().is_empty());
}

#[test]
fn immich_services_come_across_with_their_collections_and_what_was_published() {
    let (root, mut s, source, p1, p2) = library("apply");
    let r = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy()})).unwrap();
    assert!(!r.to_string().contains(SECRET), "{r}");
    let made = &service(&r, "Immich")["service"];
    let svc = made["id"].as_str().unwrap().to_string();
    let coll = |name: &str| made["collections"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap()["collection"].as_u64().unwrap();
    let (web, best) = (coll("Web"), coll("Best"));

    // the service publishes renders to the matched account; Flickr isn't made
    let list = s.execute("publish.services", &json!({})).unwrap();
    let services = list["services"].as_array().unwrap();
    assert_eq!(services.len(), 1, "{list}");
    assert_eq!((services[0]["kind"].as_str(), services[0]["settings"]["account"].as_str()), (Some("immich"), Some("http://nas:2284#u1")));

    // Web: p1 published and current; p2 was published and has been taken out of the collection since
    let st = s.execute("publish.status", &json!({"collection": web})).unwrap();
    assert_eq!((st["published"].clone(), st["toRemove"].clone(), st["new"].clone()), (json!([p1.0]), json!([p2.0]), json!([])), "{st}");
    let link = |photo: PhotoId, album: u64| {
        s.catalog.remote_links().get(&(photo, lcc_publish::SERVICE.to_string(), lcc_publish::account_id(&svc, AlbumId(album)))).cloned()
    };
    assert_eq!(link(p1, web).unwrap().remote_id, "r:aaaa-1111", "the asset is recorded as the render");
    assert_eq!(link(p2, web).unwrap().remote_checksum, None, "a photo Lightroom would re-publish has no fingerprint: modified, not published");

    // Best stays smart: p1 matches its rule and is published; p2 doesn't match
    assert!(s.catalog.album(AlbumId(best)).unwrap().is_smart(), "a smart collection keeps its rules");
    let st = s.execute("publish.status", &json!({"collection": best})).unwrap();
    assert_eq!((st["published"].clone(), st["pending"].as_u64()), (json!([p1.0]), Some(0)), "{st}");

    // Ones: its rules find none of the photos published in it, so it holds them instead of taking them off
    let ones = coll("Ones");
    assert!(!s.catalog.album(AlbumId(ones)).unwrap().is_smart(), "rules that miss its published photos aren't kept");
    let st = s.execute("publish.status", &json!({"collection": ones})).unwrap();
    assert_eq!((st["published"].clone(), st["toRemove"].clone()), (json!([p1.0]), json!([])), "{st}");
    assert!(r["warnings"].to_string().contains("find 0 of the 1"), "the report says why: {r}");

    // the album id is remembered for the first publish run
    let state = root.join("lib/Immich/publish").join(format!("{svc}-{web}.album"));
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "album-web-1");
    // the plug-in's key is in no file of the library
    for f in walk(&root.join("lib")) {
        let bytes = std::fs::read(&f).unwrap_or_default();
        assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "{} holds the plug-in's key", f.display());
    }

    // the collection set comes across, with its collection inside
    let later = coll("Later");
    let trips = s.catalog.album(AlbumId(later)).unwrap().parent.unwrap();
    assert_eq!(s.catalog.album(trips).unwrap().name, "Trips");

    // nothing else about the photos changed, and a second run makes no second service
    assert_eq!(s.catalog.photo(p1).unwrap().rating, 5);
    let again = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy()})).unwrap();
    assert!(service(&again, "Immich")["skipped"].as_str().unwrap().contains("already called"), "{again}");

    // the service can be deleted, collection set and all
    s.execute("publish.deleteService", &json!({"service": svc})).unwrap();
    assert!(s.catalog.album(trips).is_none() && s.catalog.album(AlbumId(web)).is_none());
    assert!(!s.catalog.remote_links().iter().any(|r| r.service == lcc_publish::SERVICE), "its links went with it");
}

/// What a failed import leaves: nothing of the service it was making, so the next run makes it whole.
#[test]
fn a_service_that_fails_partway_is_taken_away_again() {
    let (root, mut s, source, ..) = library("rollback");
    let albums = s.catalog.albums().count();
    crate::lightroom_publish::FAIL_AFTER_LINKS.with(|f| f.set(true));
    let e = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy()})).unwrap_err().to_string();
    crate::lightroom_publish::FAIL_AFTER_LINKS.with(|f| f.set(false));
    assert!(e.contains("taken away again"), "the error says what became of it: {e}");
    assert!(s.execute("publish.services", &json!({})).unwrap()["services"].as_array().unwrap().is_empty());
    assert_eq!(s.catalog.albums().count(), albums, "no service set, collection set or collection is left");
    assert!(!s.catalog.remote_links().iter().any(|r| r.service == lcc_publish::SERVICE), "no publish link is left");
    assert!(walk(&root.join("lib/Immich")).iter().all(|f| f.extension().is_none_or(|x| x != "album")), "no album id is left");

    let r = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy()})).unwrap();
    assert!(service(&r, "Immich")["service"]["id"].is_string(), "the next run makes the service: {r}");
}

/// The command holds a Lightroom row while it runs (gone once it ends), refuses to start beside another Lightroom
/// catalog task, and a read that is stopped changes nothing.
#[test]
fn the_read_runs_under_a_row_that_stops_it() {
    let (_root, mut s, source, ..) = library("row");
    let commits = s.commits();
    let busy = s.activity.start("lightroom", "Importing Lightroom catalog", crate::activity::Cancel::Yes);
    let e = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("already running"), "{e}");
    drop(busy);

    let stop = std::sync::atomic::AtomicBool::new(true);
    let (total, done) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
    assert!(crate::lightroom_publish::prepare(&source, &stop, &total, &done).is_err(), "a stopped read reads nothing");
    let go = std::sync::atomic::AtomicBool::new(false);
    let prepared = crate::lightroom_publish::prepare(&source, &go, &total, &done).unwrap();
    assert_eq!(done.load(std::sync::atomic::Ordering::Relaxed), total.load(std::sync::atomic::Ordering::Relaxed), "every table counted");
    assert_eq!(s.commits(), commits);

    let r = crate::lightroom_publish::apply(&mut s, &json!({"dryRun": true}), prepared).unwrap();
    assert_eq!(service(&r, "Immich")["inLibrary"], 4, "what was read applies as the command would: {r}");
    s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy(), "dryRun": true})).unwrap();
    assert!(!s.activity.list().iter().any(|t| t.kind == "lightroom"), "the row is gone once the command ends");
}

#[test]
fn no_matching_account_or_a_damaged_catalog_is_an_error_not_a_panic() {
    let (root, mut s, source, ..) = library("errors");
    s.immich_accounts().unwrap().immich.clear();
    let r = s.execute("library.importLightroomPublish", &json!({"path": source.to_string_lossy()})).unwrap();
    assert!(service(&r, "Immich")["skipped"].as_str().unwrap().contains("no connected Immich account"), "{r}");
    assert!(s.execute("publish.services", &json!({})).unwrap()["services"].as_array().unwrap().is_empty());
    let bad = root.join("bad.lrcat");
    std::fs::write(&bad, b"not a catalog").unwrap();
    assert!(s.execute("library.importLightroomPublish", &json!({"path": bad.to_string_lossy()})).is_err());
    assert!(s.execute("library.importLightroomPublish", &json!({})).is_err());
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}
