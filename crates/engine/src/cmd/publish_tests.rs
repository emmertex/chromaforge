//! Publish services and studio capture through the commands, on a library on disk.

use std::path::Path;

use serde_json::{Value, json};

use crate::Session;

/// The test's folder in Temp, removed when the test ends.
fn temp_dir(tag: &str) -> lcc_testkit::TempDir {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    lcc_testkit::TempDir::new(&format!("lcc-pub-{tag}-{n}"))
}

/// A shot written by studio capture software some time ago: the watched-folder rule waits for a
/// file to be left alone for `lcc_watch::QUIET`, and these tests scan twice in a row.
fn aged(path: &Path) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
}

fn png(path: &Path, seed: u8) {
    let (w, h) = (40usize, 30usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A library in a fresh folder. The folder comes first: bound first, it is dropped after the session. Its trash is
/// the folder's `trash/` (never the system trash), see [`trashed`].
fn library(tag: &str) -> (lcc_testkit::TempDir, Session) {
    let root = temp_dir(tag);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    let bin = root.join("trash");
    s.trash = Some(std::sync::Arc::new(move |paths: &[std::path::PathBuf]| {
        std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
        for p in paths {
            let name = p.file_name().ok_or("no file name")?;
            std::fs::rename(p, bin.join(name)).map_err(|e| e.to_string())?;
        }
        Ok(())
    }));
    (root, s)
}

/// The names of the files moved to the test library's trash.
fn trashed(root: &Path) -> Vec<String> {
    files(&root.join("trash"))
}

fn import(s: &mut Session, root: &Path, n: u8) -> Vec<u64> {
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let paths: Vec<String> = (0..n)
        .map(|i| {
            let p = src.join(format!("p{i}.png"));
            png(&p, i * 20);
            p.to_string_lossy().to_string()
        })
        .collect();
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
    v.sort();
    v
}

#[test]
fn hard_drive_publish_cycle() {
    let (root, mut s) = library("cycle");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    let svc = s
        .execute(
            "publish.createService",
            &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
        )
        .unwrap();
    let sid = svc["id"].as_str().unwrap().to_string();
    let set = svc["set"].as_u64().unwrap();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap();
    let coll = st["collection"].as_u64().unwrap();
    assert_eq!(st["new"].as_array().unwrap().len(), 2);
    // the collection is an album inside the service's set
    assert_eq!(s.catalog.album(lcc_catalog::AlbumId(coll)).unwrap().parent, Some(lcc_catalog::AlbumId(set)));

    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(files(&out.join("Web")), vec!["p0.jpg", "p1.jpg"]);
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!((st["published"].as_array().unwrap().len(), st["pending"].as_u64()), (2, Some(0)));

    // an edit makes a photo modified; Mark as Up-to-Date clears it
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!(st["modified"], json!([ids[0]]));
    let st = s.execute("publish.markUpToDate", &json!({"collection": coll})).unwrap();
    assert_eq!((st["marked"].as_u64(), st["modified"].as_array().unwrap().len()), (Some(1), 0));
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();

    // add one, take one out: republish writes the new and modified, deletes the removed
    s.execute("album.addPhotos", &json!({"id": coll, "ids": [ids[2]]})).unwrap();
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [ids[1]]})).unwrap();
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!((st["new"].clone(), st["modified"].clone(), st["toRemove"].clone()), (json!([ids[2]]), json!([ids[0]]), json!([ids[1]])));
    let r = s.execute("publish.run", &json!({"service": sid})).unwrap();
    assert_eq!(r["runs"][0]["removed"], json!([ids[1]]));
    assert_eq!(files(&out.join("Web")), vec!["p0.jpg", "p2.jpg"]);
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0);
    // remote ids are in the catalog's remote links
    assert_eq!(s.catalog.remote_links().iter().filter(|r| r.service == lcc_publish::SERVICE).count(), 2);

    // the configuration is in the library folder and survives a reopen
    let list = s.execute("publish.services", &json!({})).unwrap();
    assert_eq!(list["services"][0]["collections"][0]["published"], 2);
    s.close_library().unwrap();
    drop(s);
    let mut s2 = Session::new().with_fs();
    s2.open_library(root.join("lib"), false).unwrap();
    assert_eq!(s2.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0);

    // deleting the collection forgets the links, keeps the files
    s2.execute("publish.deleteCollection", &json!({"collection": coll})).unwrap();
    assert_eq!(s2.catalog.remote_links().iter().filter(|r| r.service == lcc_publish::SERVICE).count(), 0);
    assert!(s2.catalog.album(lcc_catalog::AlbumId(coll)).is_none());
    assert_eq!(files(&out.join("Web")).len(), 2);
    s2.execute("publish.deleteService", &json!({"service": sid})).unwrap();
    assert!(s2.catalog.album(lcc_catalog::AlbumId(set)).is_none());
}

/// Moving a service to another folder forgets its links: they are names relative to the old folder.
/// Photos then read as not published there, the old files are left alone, and a re-publish writes
/// into the new folder. Changing something that is not the destination keeps the links.
#[test]
fn moving_a_service_forgets_its_links_and_leaves_the_old_files() {
    let (root, mut s) = library("move");
    let ids = import(&mut s, &root, 2);
    let (old, new) = (root.join("old"), root.join("new"));
    let svc = s
        .execute(
            "publish.createService",
            &json!({"name": "Disk", "dir": old.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
        )
        .unwrap();
    let sid = svc["id"].as_str().unwrap().to_string();
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap();
    let coll = st["collection"].as_u64().unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(files(&old.join("Web")), vec!["p0.jpg"]);
    // a same-named file the user already has in the new folder
    std::fs::create_dir_all(new.join("Web")).unwrap();
    std::fs::write(new.join("Web").join("p0.jpg"), b"the user's own file").unwrap();
    // renaming the service is not a move: the links stay
    let r = s.execute("publish.updateService", &json!({"service": sid, "name": "Disk 2"})).unwrap();
    assert_eq!(r["linksCleared"], false, "{r}");
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0);
    // moving it is
    let r = s.execute("publish.updateService", &json!({"service": sid, "dir": new.to_string_lossy()})).unwrap();
    assert_eq!(r["linksCleared"], true, "{r}");
    assert_eq!(s.catalog.remote_links().iter().filter(|r| r.service == lcc_publish::SERVICE).count(), 0, "no link to a place that is gone");
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!(st["new"], json!([ids[0]]), "the photo is not published at the new place: {st}");
    assert_eq!(files(&old.join("Web")), vec!["p0.jpg"], "the old files stay");
    assert_eq!(std::fs::read(new.join("Web").join("p0.jpg")).unwrap(), b"the user's own file", "and the user's own file is untouched");
    // keepLinks keeps them
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    let r = s.execute("publish.updateService", &json!({"service": sid, "dir": old.to_string_lossy(), "keepLinks": true})).unwrap();
    assert_eq!(r["linksCleared"], false);
    assert_eq!(s.catalog.remote_links().iter().filter(|r| r.service == lcc_publish::SERVICE).count(), 1);
}

/// A smart published collection (Lightroom: Create Smart Collection… in a publish service) publishes the photos its
/// rules match: a photo that starts matching is new, one that stops matching is taken off the service.
#[test]
fn smart_published_collection_publishes_what_its_rules_match() {
    let (root, mut s) = library("smart");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    for id in [ids[0], ids[1]] {
        s.execute("library.select", &json!({"ids": [id]})).unwrap();
        s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    }
    let rules = json!({"rating": 3, "ratingOp": "atLeast"});
    let bad = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Both", "rules": rules, "addSelected": true}));
    assert!(bad.is_err(), "rules and addSelected together are refused");
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Best", "rules": rules})).unwrap();
    let coll = st["collection"].as_u64().unwrap();
    assert!(s.catalog.album(lcc_catalog::AlbumId(coll)).unwrap().is_smart(), "the collection is a smart album");
    let mut new: Vec<u64> = st["new"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    new.sort_unstable();
    assert_eq!(new, vec![ids[0], ids[1]], "the photos the rules match are new: {st}");

    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(files(&out.join("Best")), vec!["p0.jpg", "p1.jpg"]);
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0, "published photos stay published");

    // p2 starts matching, p1 stops: one to send, one to take off
    s.execute("library.select", &json!({"ids": [ids[2]]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!((st["new"].clone(), st["toRemove"].clone()), (json!([ids[2]]), json!([ids[1]])), "{st}");
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(files(&out.join("Best")), vec!["p0.jpg", "p2.jpg"]);
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0);
}

/// #1635: removing a photo from a Hard Drive collection deleted, for good, every `{stem}.xmp` beside the published
/// file, here the user's own sidecar of a catalogued original that lives in the collection's folder. Only the files
/// the collection wrote go, and to the trash.
#[test]
fn hard_drive_unpublish_keeps_an_originals_sidecar() {
    let (root, mut s) = library("hd-original-sidecar");
    let out = root.join("published");
    let web = out.join("Web");
    std::fs::create_dir_all(&web).unwrap();
    // the user's original and its sidecar live in the folder the collection publishes to
    png(&web.join("p0.png"), 77);
    let sidecar = web.join("p0.xmp");
    let theirs = lcc_meta::write_xmp(&lcc_meta::Metadata { title: Some("UserSidecar".into()), ..Default::default() }, None);
    std::fs::write(&sidecar, &theirs).unwrap();
    let id = s.execute("library.import", &json!({"paths": [web.join("p0.png").to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": [id]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert!(web.join("p0.jpg").exists(), "precondition: p0.jpg published into the originals' folder: {r}");
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [id]})).unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["removed"], json!([id]), "{r}");
    assert!(std::fs::read(&sidecar).ok() == Some(theirs.into_bytes()), "the original's sidecar is kept: {r}");
    assert!(web.join("p0.png").exists(), "the original is kept");
    assert_eq!(files(&web), vec!["p0.png", "p0.xmp"]);
    assert_eq!(trashed(&root), vec!["p0.jpg"], "only the published file, and to the trash");
}

/// #1635: the sidecars a Hard Drive collection writes (an Original export's `.xmp`) are recorded in `publish.json`
/// and go with their photo; a sidecar with no record (from before the record) stays. Nothing is written over an
/// original, or as a new sidecar of one.
#[test]
fn hard_drive_removes_only_recorded_sidecars_and_never_writes_an_originals_files() {
    let (root, mut s) = library("hd-recorded");
    let ids = import(&mut s, &root, 2);
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "original", "naming": "{name}"}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    let web = out.join("Web");
    assert_eq!(files(&web), vec!["p0.png", "p0.xmp", "p1.png", "p1.xmp"], "{r}");
    let lib = root.join("lib");
    let recorded = |lib: &Path| lcc_publish::PublishConfig::load(lib).unwrap().services[0].collections[0].sidecars.clone();
    assert_eq!(recorded(&lib).get("p0.png"), Some(&vec!["p0.xmp".to_string()]));

    // a recorded sidecar goes with its photo
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [ids[0]]})).unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["removed"], json!([ids[0]]), "{r}");
    assert_eq!(trashed(&root), vec!["p0.png", "p0.xmp"]);
    assert!(!recorded(&lib).contains_key("p0.png"), "the record goes with the file");

    // one published before sidecars were recorded: its `.xmp` may not be the collection's, so it stays
    let mut cfg = lcc_publish::PublishConfig::load(&lib).unwrap();
    cfg.services[0].collections[0].sidecars.clear();
    cfg.save(&lib).unwrap();
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [ids[1]]})).unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["removed"], json!([ids[1]]), "{r}");
    assert_eq!(files(&web), vec!["p1.xmp"]);
    assert_eq!(trashed(&root), vec!["p0.png", "p0.xmp", "p1.png"]);

    // a collection whose folder holds a catalogued original: publishing it as Original would rewrite the original
    // and create its sidecar; the photo fails instead and both stay as they were
    let own = out.join("Own");
    std::fs::create_dir_all(&own).unwrap();
    png(&own.join("q.png"), 99);
    let before = std::fs::read(own.join("q.png")).unwrap();
    let q = s.execute("library.import", &json!({"paths": [own.join("q.png").to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    s.execute("library.select", &json!({"ids": [q]})).unwrap();
    let c2 = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Own", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": c2})).unwrap();
    let failed = r["runs"][0]["failed"].as_array().cloned().unwrap_or_default();
    assert_eq!(failed.len(), 1, "{r}");
    assert!(failed[0]["error"].as_str().unwrap_or_default().contains("original"), "{r}");
    assert_eq!(std::fs::read(own.join("q.png")).unwrap(), before);
    assert_eq!(files(&own), vec!["q.png"], "no sidecar created for the original");
}

/// Issue #1375: a publish looks at the library's originals once, not once per photo (each look walks the whole
/// library, and every job kept its own copy until the run ended).
#[test]
fn a_publish_run_shares_one_view_of_the_originals() {
    let (root, mut s) = library("guard");
    let ids = import(&mut s, &root, 4);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap();
    let coll = lcc_catalog::AlbumId(st["collection"].as_u64().unwrap());

    let plan = super::plan(&mut s, coll).unwrap();
    assert_eq!(plan.jobs.len(), ids.len(), "every photo should be prepared");
    let first = &plan.jobs[0].prepared;
    assert!(plan.jobs.iter().all(|j| j.prepared.shares_guard(first)), "the jobs of one run should share one originals index");
    drop(plan);

    // and the run still sends every photo
    let r = s.execute("publish.run", &json!({"collection": coll.0})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), ids.len(), "{r}");
    assert_eq!(files(&out.join("Web")), vec!["p0.jpg", "p1.jpg", "p2.jpg", "p3.jpg"]);
}

/// IMM-PUBLISH: collection sets inside the service's set prefix the Immich album name, which
/// follows the collection's current name.
#[test]
fn immich_album_names_follow_renames_and_sets() {
    let (root, mut s) = library("immich-sets");
    let svc = s.execute("publish.createService", &json!({"kind": "immich", "name": "Immich", "settings": {"account": "x"}})).unwrap();
    let set = svc["set"].as_u64().unwrap();
    let trips = s.execute("album.create", &json!({"name": "Trips", "folder": true, "parent": set})).unwrap();
    let trips = trips["id"].as_u64().unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Immich", "name": "Paris", "parent": trips})).unwrap();
    let coll = st["collection"].as_u64().unwrap();
    let name = |s: &Session| {
        let cfg = lcc_publish::PublishConfig::load(&root.join("lib")).unwrap();
        let svc = cfg.services[0].clone();
        crate::cmd::immich::publish::album_name(&s.catalog, &svc, svc.collection(lcc_catalog::AlbumId(coll)).unwrap())
    };
    assert_eq!(name(&s), "Trips / Paris");
    s.execute("album.rename", &json!({"id": coll, "name": "Paris 2026"})).unwrap();
    assert_eq!(name(&s), "Trips / Paris 2026");
    s.execute("album.move", &json!({"id": coll, "parent": set})).unwrap();
    assert_eq!(name(&s), "Paris 2026");
    // a parent outside the service's set is refused
    let other = s.execute("album.create", &json!({"name": "Elsewhere", "folder": true})).unwrap();
    let p = json!({"service": "Immich", "name": "X", "parent": other["id"]});
    assert!(s.execute("publish.createCollection", &p).is_err());
}

/// An import that fails as a whole (a preset deleted meanwhile) doesn't lose the shots of its batch: they are
/// offered again, and arrive once the import can run.
#[test]
fn studio_capture_offers_shots_of_a_failed_import_again() {
    let (root, mut s) = library("studio-retry");
    let watch = root.join("camera");
    std::fs::create_dir_all(&watch).unwrap();
    let preset = s.presets.first().cloned().expect("a built-in preset");
    s.execute("tether.start", &json!({"folder": watch.to_string_lossy(), "session": "Shoot", "preset": preset.id})).unwrap();
    png(&watch.join("IMG_1.png"), 2);
    aged(&watch.join("IMG_1.png"));
    s.presets.retain(|p| p.id != preset.id);
    s.execute("tether.scan", &json!({})).unwrap();
    let r = s.execute("tether.scan", &json!({})).unwrap();
    assert!(r["error"].as_str().is_some_and(|e| e.contains("preset")), "the import failed: {r}");
    assert_eq!(r["imported"], json!([]));
    // the preset is back: the shot settles again and arrives
    s.presets.push(preset);
    s.execute("tether.scan", &json!({})).unwrap();
    let r = s.execute("tether.scan", &json!({})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(s.catalog.len(), 1);
}

#[test]
fn studio_capture_imports_new_shots() {
    let (root, mut s) = library("studio");
    let watch = root.join("camera");
    std::fs::create_dir_all(&watch).unwrap();
    png(&watch.join("before.png"), 1);
    let r = s
        .execute(
            "tether.start",
            &json!({"folder": watch.to_string_lossy(), "session": "Shoot", "copy": true, "naming": "{session}-{seq:3}", "keywords": "studio, test"}),
        )
        .unwrap();
    assert_eq!((r["name"].as_str(), r["collection"].as_str(), r["active"].as_bool()), (Some("Shoot"), Some("Shoot"), Some(true)));
    // a shot arrives: imported on the scan after its size held still
    png(&watch.join("IMG_1.png"), 2);
    aged(&watch.join("IMG_1.png"));
    let r = s.execute("tether.scan", &json!({})).unwrap();
    assert_eq!(r["imported"], json!([]));
    let r = s.execute("tether.scan", &json!({})).unwrap();
    let ids = r["imported"].as_array().unwrap().clone();
    assert_eq!(ids.len(), 1, "{r}");
    let id = lcc_catalog::PhotoId(ids[0].as_u64().unwrap());
    // the file that was there before the session is not imported
    assert_eq!(s.catalog.len(), 1);
    // newest shot selected, renamed, copied into Originals/<session>, keyworded, in the collection
    assert_eq!(s.selection.active, Some(id));
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.file_name, "Shoot-001.png");
    match &p.source {
        lcc_catalog::Source::File { path } => assert!(path.contains("Originals") && path.contains("Shoot"), "{path}"),
        other => panic!("{other:?}"),
    }
    assert!(p.meta.keywords.iter().any(|k| k == "studio"));
    assert!(s.catalog.albums().any(|a| a.name == "Shoot" && a.photos.contains(&id)));
    // the next shot continues the numbering
    png(&watch.join("IMG_2.png"), 3);
    aged(&watch.join("IMG_2.png"));
    s.execute("tether.scan", &json!({})).unwrap();
    let r = s.execute("tether.scan", &json!({})).unwrap();
    let id2 = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    assert_eq!(s.catalog.photo(id2).unwrap().file_name, "Shoot-002.png");
    assert_eq!(s.execute("tether.status", &json!({})).unwrap()["shots"], 2);
    // stop: scans do nothing
    s.execute("tether.stop", &json!({})).unwrap();
    png(&watch.join("IMG_3.png"), 4);
    for _ in 0..2 {
        assert_eq!(s.execute("tether.scan", &json!({})).unwrap()["active"], false);
    }
    // the folder going away is reported, not a failure
    s.execute("tether.start", &json!({})).unwrap();
    std::fs::remove_dir_all(&watch).unwrap();
    assert!(s.execute("tether.scan", &json!({})).unwrap()["error"].is_string());
    assert!(s.execute("tether.start", &json!({"folder": "/no/such/folder"})).is_err());
    assert!(s.execute("tether.settings", &json!({"preset": "no-such-preset"})).is_err());
    s.execute("tether.stop", &json!({"end": true})).unwrap();
    assert_eq!(s.execute("tether.status", &json!({})).unwrap(), Value::Null);
}

#[test]
fn a_published_collection_lists_sections_has_no_comments_and_bad_params_are_errors() {
    let (root, mut s) = library("sections");
    // bad parameters are errors (a relative folder, an export that names its own path)
    for p in [
        json!({"dir": "relative/path"}),
        json!({}),
        json!({"kind": "flickr", "dir": "/tmp"}),
        json!({"dir": root.to_string_lossy(), "export": {"path": "/etc/x"}}),
        json!({"dir": root.to_string_lossy(), "export": {"format": "nope"}}),
    ] {
        assert!(s.execute("publish.createService", &p).is_err(), "{p}");
    }
    assert!(s.execute("publish.run", &json!({"collection": 12345})).is_err());
    assert!(s.execute("publish.run", &json!({})).is_err());
    let ids = import(&mut s, &root, 4);
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20}})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1], ids[2]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    // ids[1] modified, ids[3] new; ids[0] and ids[2] stay published
    s.execute("photo.rate", &json!({"ids": [ids[1]], "rating": 3})).unwrap();
    s.execute("album.addPhotos", &json!({"id": coll, "ids": [ids[3]]})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": coll})).unwrap();
    let shown: Vec<u64> = s.visible_cloned().iter().map(|p| p.0).collect();
    assert_eq!(shown[..2], [ids[3], ids[1]], "{shown:?}");
    let mut rest = shown[2..].to_vec();
    rest.sort();
    assert_eq!(rest, vec![ids[0], ids[2]]);
    let sections = crate::cmd::publish::sections(&s, lcc_catalog::AlbumId(coll)).unwrap();
    assert_eq!(sections.get(&lcc_catalog::PhotoId(ids[3])), Some(&0));
    // a published photo taken out of the collection is listed last, to remove
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [ids[0]]})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": coll})).unwrap();
    let shown: Vec<u64> = s.visible_cloned().iter().map(|p| p.0).collect();
    assert_eq!(shown.last(), Some(&ids[0]), "{shown:?}");
    let sections = crate::cmd::publish::sections(&s, lcc_catalog::AlbumId(coll)).unwrap();
    assert_eq!(sections.get(&lcc_catalog::PhotoId(ids[0])), Some(&3));
    // a plain album isn't sectioned
    let plain = s.execute("album.create", &json!({"name": "Plain"})).unwrap();
    let plain = plain["id"].as_u64().or_else(|| plain.as_u64()).unwrap();
    assert!(crate::cmd::publish::sections(&s, lcc_catalog::AlbumId(plain)).is_none());
    // a service without comments says so, without being contacted; an Immich one reports the capability
    let r = s.execute("publish.reviewComments", &json!({"collection": coll})).unwrap();
    assert_eq!((r["supported"].clone(), r["photos"].clone()), (json!(false), json!([])), "{r}");
    let one = s.execute("publish.comments", &json!({"collection": coll, "id": ids[1]})).unwrap();
    assert_eq!((one["supported"].clone(), one["comments"].clone()), (json!(false), json!([])), "{one}");
    assert!(s.execute("publish.reviewComments", &json!({})).is_err(), "a collection is required");
    assert!(s.execute("publish.reviewComments", &json!({"collection": 987654})).is_err());
    s.execute("publish.createService", &json!({"kind": "immich", "name": "Immich", "settings": {"account": "x"}})).unwrap();
    let list = s.execute("publish.services", &json!({})).unwrap();
    let immich = list["services"].as_array().unwrap().iter().find(|x| x["kind"] == "immich").unwrap();
    assert_eq!(immich["capabilities"]["comments"], true);
    // a damaged publish.json is reported, not replaced
    std::fs::write(root.join("lib").join(lcc_publish::FILE), b"{").unwrap();
    let e = s.execute("publish.services", &json!({})).unwrap_err().to_string();
    assert!(e.contains("damaged"), "{e}");
    // an in-memory library has no publish services
    let mut m = Session::new();
    assert!(m.execute("publish.services", &json!({})).is_err());
}

/// A sample plug-in publish service (hand-written WebAssembly): it writes every request it gets
/// to its log and answers each with a remote id and one comment.
#[cfg(not(target_arch = "wasm32"))]
fn sample_publish_plugin() -> Vec<u8> {
    let manifest = r#"{"id":"test.flickrish","name":"Sample Photo Site","version":"1.0.0","requires":["publishServices"],"publish":{"id":"site","name":"Sample Site","comments":true}}"#;
    let reply = r#"{"ok":{"remoteId":"remote-1","comments":[{"author":"Ann","text":"Lovely light","date":"2026-11-25T10:00:00Z"}]}}"#;
    logging_plugin(manifest, reply)
}

/// A plug-in that logs each request and answers every one with `reply`.
fn logging_plugin(manifest: &str, reply: &str) -> Vec<u8> {
    let esc = |s: &str| s.replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "log" (func $log (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param $p i32) (param $n i32) (result i64)
    (call $log (local.get $p) (local.get $n))
    (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))))"#,
        m = esc(manifest),
        r = esc(reply),
        ml = manifest.len(),
        rl = reply.len()
    );
    wat::parse_str(&src).unwrap()
}

/// Publishing through a plug-in service: the plug-in gets the user's service and settings, the
/// collection's name and each photo's title, caption and keywords; its remote comments come back.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn plugin_publish_service_gets_account_collection_and_metadata_and_answers_comments() {
    let _turn = crate::cmd::plugins::tests::turn();
    s_install(&sample_publish_plugin());
    let (root, mut s) = library("plugin");
    let ids = import(&mut s, &root, 2);
    s.execute("photo.setMeta", &json!({"ids": [ids[0]], "title": "Harbour at dusk", "caption": "Boats", "keywords": ["sea", "boat"]})).unwrap();
    let svc = s
        .execute(
            "publish.createService",
            &json!({"kind": "plugin:test.flickrish", "name": "My Site", "settings": {"user": "ann"}, "export": {"format": "jpeg", "longEdge": 20}}),
        )
        .unwrap();
    let listed = s.execute("publish.services", &json!({})).unwrap();
    let mine = listed["services"].as_array().unwrap().iter().find(|x| x["id"] == svc["id"]).cloned().unwrap();
    assert_eq!(mine["capabilities"]["comments"], true, "{mine}");
    // a plug-in service's settings are an object of bounded size
    for bad in [json!("x"), json!({"big": "x".repeat(70 * 1024)})] {
        let p = json!({"kind": "plugin:test.flickrish", "name": "Bad", "settings": bad});
        assert!(s.execute("publish.createService", &p).is_err());
    }
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "My Site", "name": "Harbours", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 1, "{r}");

    let log = s.execute("plugin.log", &json!({"id": "test.flickrish"})).unwrap();
    let upload = log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).find(|l| l.contains("publish.upload")).unwrap().to_string();
    for want in ["\"user\":\"ann\"", "\"name\":\"My Site\"", "\"name\":\"Harbours\"", "Harbour at dusk", "\"caption\":\"Boats\"", "\"sea\""] {
        assert!(upload.contains(want), "{want} missing from {upload}");
    }
    let c = s.execute("publish.comments", &json!({"collection": coll, "id": ids[0]})).unwrap();
    assert_eq!((c["supported"].as_bool(), c["published"].as_bool()), (Some(true), Some(true)), "{c}");
    assert_eq!(c["comments"][0]["author"], "Ann", "{c}");
    assert_eq!(c["comments"][0]["text"], "Lovely light");
    let log = s.execute("plugin.log", &json!({"id": "test.flickrish"})).unwrap();
    assert!(
        log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).any(|l| l.contains("publish.comments") && l.contains("remote-1")),
        "{log}"
    );

    // taking the photo out removes it through the plug-in, with the same remote id
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [ids[0]]})).unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["removed"].as_array().map(Vec::len), Some(1), "{r}");
    let log = s.execute("plugin.log", &json!({"id": "test.flickrish"})).unwrap();
    assert!(
        log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).any(|l| l.contains("publish.delete") && l.contains("remote-1")),
        "{log}"
    );
}

/// #1775: a plug-in service with `batch: true` hears `publish.begin` with the run's counts, its
/// context goes with each upload and with `publish.end` (results and `cancelled`), and the URL
/// it answers comes back with the run.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn plugin_batch_service_hears_the_run_and_its_context_travels() {
    let _turn = crate::cmd::plugins::tests::turn();
    let manifest = r#"{"id":"test.batchy","name":"Batch Site","version":"1.0.0","requires":["publishBatch"],"publish":{"id":"site","name":"Batch Site","batch":true}}"#;
    // one answer serves all: begin takes `context`, upload `remoteId`, end `url`
    s_install(&logging_plugin(manifest, r#"{"ok":{"remoteId":"remote-1","context":{"run":"r-77"},"url":"https://site.test/web"}}"#));
    let (root, mut s) = library("plugin-batch");
    let ids = import(&mut s, &root, 1);
    s.execute("publish.createService", &json!({"kind": "plugin:test.batchy", "name": "Batch", "export": {"format": "jpeg", "longEdge": 20}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Batch", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["url"], "https://site.test/web", "{r}");
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 1, "{r}");

    let log = s.execute("plugin.log", &json!({"id": "test.batchy"})).unwrap();
    let lines: Vec<&str> = log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).collect();
    let at = |hook: &str| lines.iter().position(|l| l.contains(&format!("\"hook\":\"{hook}\""))).unwrap_or_else(|| panic!("no {hook} in {lines:?}"));
    let (begin, upload, end) = (at("publish.begin"), at("publish.upload"), at("publish.end"));
    assert!(begin < upload && upload < end, "{lines:?}");
    assert!(lines[begin].contains("\"counts\":{") && lines[begin].contains("\"new\":1") && !lines[begin].contains("r-77"), "{}", lines[begin]);
    assert!(lines[upload].contains("\"context\":{\"run\":\"r-77\"}"), "{}", lines[upload]);
    assert!(
        lines[end].contains("r-77") && lines[end].contains("\"cancelled\":false") && lines[end].contains("\"remoteId\":\"remote-1\""),
        "{}",
        lines[end]
    );
}

/// A run stopped partway (its row's ✕, Quit Anyway) still reaches a plug-in's `publish.end`, which says
/// `cancelled` and lists only the photos reached.
#[test]
fn a_stopped_run_still_sends_the_plugin_publish_end_with_cancelled_and_the_reached_photos() {
    let _turn = crate::cmd::plugins::tests::turn();
    let manifest = r#"{"id":"test.stopper","name":"Stop Site","version":"1.0.0","requires":["publishBatch"],"publish":{"id":"site","name":"Stop Site","batch":true}}"#;
    s_install(&logging_plugin(manifest, r#"{"ok":{"remoteId":"remote-1","context":{"run":"r-9"}}}"#));
    let (root, mut s) = library("plugin-stop");
    let ids = import(&mut s, &root, 3);
    s.execute("publish.createService", &json!({"kind": "plugin:test.stopper", "name": "Stop", "export": {"format": "jpeg", "longEdge": 20}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Stop", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let plan = super::plan(&mut s, lcc_catalog::AlbumId(coll)).unwrap();
    // stopped once the first photo is sent
    let out = plan.execute(&mut |done, _| done < 1);
    assert!(out.cancelled);
    let r = super::apply(&mut s, out).unwrap();
    assert_eq!(r["cancelled"], true, "{r}");
    assert_eq!(r["published"].as_array().unwrap().len(), 1, "{r}");

    let log = s.execute("plugin.log", &json!({"id": "test.stopper"})).unwrap();
    let lines: Vec<&str> = log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).collect();
    assert_eq!(lines.iter().filter(|l| l.contains("\"hook\":\"publish.upload\"")).count(), 1, "{lines:?}");
    let end = lines.iter().find(|l| l.contains("\"hook\":\"publish.end\"")).unwrap_or_else(|| panic!("no publish.end in {lines:?}"));
    assert!(end.contains("\"cancelled\":true") && end.contains("\"remoteId\":\"remote-1\"") && end.contains("r-9"), "{end}");
    assert_eq!(end.matches("\"photo\"").count(), 1, "only the photo reached is listed: {end}");
}

/// A plug-in publish service whose `publish.upload` copies the render it is lent into `dest`
/// with `fs.copy` (the `"path"` of its request, copied as it stands into the call), the way the
/// publish-folder example does. `dest` is in its `gallery` folder setting.
#[cfg(not(target_arch = "wasm32"))]
fn copying_plugin(dest: &Path) -> Vec<u8> {
    let manifest = r#"{"id":"test.copier","name":"Copier","version":"1.0.0","requires":["settings","fsFiles","folderSettings","publishBatch"],"settings":[{"key":"gallery","label":"Gallery","type":"folder","write":true}],"publish":{"id":"site","name":"Copier","batch":true}}"#;
    let reply = r#"{"ok":{"remoteId":"sent.jpg"}}"#;
    let pattern = r#""path":""#;
    let prefix = r#"{"method":"fs.copy","params":{"from":""#;
    let dest = serde_json::to_string(&dest.to_string_lossy()).unwrap();
    let suffix = format!(r#","to":{dest},"overwrite":true}}}}"#);
    let suffix = format!("\"{suffix}");
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{pat}") (data (i32.const 12288) "{suf}")
  (data (i32.const 16384) "{r}") (data (i32.const 20480) "{pre}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func $at (param $i i32) (result i32) (local $k i32)
    (loop $l
      (if (i32.ge_u (local.get $k) (i32.const {pl})) (then (return (i32.const 1))))
      (if (i32.ne (i32.load8_u (i32.add (local.get $i) (local.get $k))) (i32.load8_u (i32.add (i32.const 4096) (local.get $k))))
        (then (return (i32.const 0))))
      (local.set $k (i32.add (local.get $k) (i32.const 1)))
      (br $l))
    (i32.const 0))
  (func (export "lcc_handle") (param $p i32) (param $n i32) (result i64) (local $i i32) (local $end i32) (local $o i32) (local $c i32) (local $k i32)
    (local.set $end (i32.sub (i32.add (local.get $p) (local.get $n)) (i32.const {pl})))
    (local.set $i (local.get $p))
    (block $done
      (loop $scan
        (br_if $done (i32.gt_s (local.get $i) (local.get $end)))
        (if (call $at (local.get $i)) (then
          (local.set $i (i32.add (local.get $i) (i32.const {pl})))
          (local.set $end (i32.add (local.get $p) (local.get $n)))
          (local.set $o (i32.const {after}))
          (block $str (loop $copy
            (br_if $str (i32.ge_u (local.get $i) (local.get $end)))
            (local.set $c (i32.load8_u (local.get $i)))
            (br_if $str (i32.eq (local.get $c) (i32.const 34)))
            (i32.store8 (local.get $o) (local.get $c))
            (local.set $o (i32.add (local.get $o) (i32.const 1)))
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (if (i32.eq (local.get $c) (i32.const 92)) (then
              (i32.store8 (local.get $o) (i32.load8_u (local.get $i)))
              (local.set $o (i32.add (local.get $o) (i32.const 1)))
              (local.set $i (i32.add (local.get $i) (i32.const 1)))))
            (br $copy)))
          (local.set $k (i32.const 0))
          (block $s (loop $sl
            (br_if $s (i32.ge_u (local.get $k) (i32.const {sl})))
            (i32.store8 (i32.add (local.get $o) (local.get $k)) (i32.load8_u (i32.add (i32.const 12288) (local.get $k))))
            (local.set $k (i32.add (local.get $k) (i32.const 1)))
            (br $sl)))
          (drop (call $call (i32.const 20480) (i32.sub (i32.add (local.get $o) (i32.const {sl})) (i32.const 20480))))
          (br $done)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $scan)))
    (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 16384))))"#,
        m = esc(manifest),
        pat = esc(pattern),
        suf = esc(&suffix),
        r = esc(reply),
        pre = esc(prefix),
        ml = manifest.len(),
        pl = pattern.len(),
        sl = suffix.len(),
        rl = reply.len(),
        after = 20480 + prefix.len(),
    );
    wat::parse_str(&src).unwrap()
}

/// #1775 review: the app's publish calls run against a host that copies (`fs.copy`), so a plug-in
/// can copy the render it is lent into its gallery, as the publish-folder example does.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn plugin_publish_upload_can_copy_the_render_it_is_lent() {
    let _turn = crate::cmd::plugins::tests::turn();
    let (root, mut s) = library("plugin-copy");
    let gallery = root.join("gallery");
    std::fs::create_dir_all(&gallery).unwrap();
    let dest = gallery.join("sent.jpg");
    s_install(&copying_plugin(&dest));
    {
        let mut g = crate::cmd::plugins::manager();
        let m = g.get_or_insert_with(lcc_plugins::Manager::in_memory);
        m.set_chosen_by_user("test.copier", "gallery", Some(&gallery.to_string_lossy())).unwrap();
    }
    let ids = import(&mut s, &root, 1);
    s.execute("publish.createService", &json!({"kind": "plugin:test.copier", "name": "Copier", "export": {"format": "jpeg", "longEdge": 20}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Copier", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().map(Vec::len), Some(1), "{r}");
    let copied = std::fs::read(&dest).unwrap_or_default();
    assert!(copied.starts_with(&[0xFF, 0xD8]), "the lent JPEG render was copied into the gallery ({} bytes); {r}", copied.len());
}

#[cfg(not(target_arch = "wasm32"))]
fn s_install(bytes: &[u8]) {
    let mut g = crate::cmd::plugins::manager();
    g.get_or_insert_with(lcc_plugins::Manager::in_memory).install_bytes(bytes, None, false).unwrap();
}

/// A service that records what a run told it; `begin` and `finish` fail when asked to.
struct RunRecorder {
    log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    fail_begin: bool,
    fail_finish: bool,
    /// Set once the first photo is sent: the run's row being stopped mid-run.
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl lcc_publish::PublishService for RunRecorder {
    fn kind(&self) -> &'static str {
        "test"
    }
    fn publish(&mut self, up: &lcc_publish::Upload<'_>) -> Result<lcc_publish::Published, lcc_publish::PublishError> {
        self.log.lock().unwrap().push(format!("publish {}", up.photo.0));
        if let Some(stop) = &self.stop {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(lcc_publish::Published::new(format!("r{}", up.photo.0)))
    }
    fn remove(&mut self, remote_id: &str) -> Result<(), lcc_publish::PublishError> {
        self.log.lock().unwrap().push(format!("remove {remote_id}"));
        Ok(())
    }
    fn begin(&mut self, run: &lcc_publish::RunInfo) -> Result<(), lcc_publish::PublishError> {
        self.log.lock().unwrap().push(format!("begin {} {} {}", run.new, run.update, run.remove));
        if self.fail_begin { Err(lcc_publish::PublishError::Service("the server is offline".into())) } else { Ok(()) }
    }
    fn finish(&mut self, summary: &lcc_publish::RunSummary) -> Result<Option<String>, lcc_publish::PublishError> {
        let sent = summary.results.iter().filter(|r| r.remote_id.is_some()).count();
        let removed = summary.results.iter().filter(|r| r.removed).count();
        self.log.lock().unwrap().push(format!("finish sent={sent} removed={removed} cancelled={}", summary.cancelled));
        if self.fail_finish {
            Err(lcc_publish::PublishError::Service("index not written".into()))
        } else {
            Ok(Some("https://gallery.test/web".into()))
        }
    }
}

/// A Hard Drive collection of `n` photos, its plan's service swapped for a [`RunRecorder`].
fn recorded_plan(
    tag: &str,
    n: u8,
    fail_begin: bool,
    fail_finish: bool,
) -> (lcc_testkit::TempDir, Session, super::Plan, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let (root, mut s) = library(tag);
    let ids = import(&mut s, &root, n);
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "original", "naming": "{name}"}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap();
    let coll = lcc_catalog::AlbumId(st["collection"].as_u64().unwrap());
    let mut plan = super::plan(&mut s, coll).unwrap();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let l = log.clone();
    plan.open =
        Some(Box::new(move || Ok(Box::new(RunRecorder { log: l, fail_begin, fail_finish, stop: None }) as Box<dyn lcc_publish::PublishService>)));
    (root, s, plan, log)
}

/// #1775: a run tells its service once before the first photo (with its counts) and once after
/// the last (with every photo's result); the URL it answers comes back with the run.
#[test]
fn a_run_tells_its_service_when_it_begins_and_ends() {
    let (_root, mut s, plan, log) = recorded_plan("run-hooks", 2, false, false);
    assert_eq!(plan.run_info(), lcc_publish::RunInfo { new: 2, update: 0, remove: 0 });
    let out = plan.execute(&mut |_, _| true);
    let log = log.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_str), Some("begin 2 0 0"), "{log:?}");
    assert_eq!(log.last().map(String::as_str), Some("finish sent=2 removed=0 cancelled=false"), "{log:?}");
    assert_eq!(log.iter().filter(|l| l.starts_with("publish ")).count(), 2);
    let r = super::apply(&mut s, out).unwrap();
    assert_eq!(r["url"], "https://gallery.test/web", "{r}");
    assert_eq!(r["published"].as_array().unwrap().len(), 2);
    assert!(r.get("warnings").is_none(), "{r}");
}

/// A cancelled run still ends: the service hears `finish` with what was done and `cancelled`.
#[test]
fn a_cancelled_run_still_finishes() {
    let (_root, mut s, plan, log) = recorded_plan("run-cancel", 3, false, false);
    // stop once the first photo is sent
    let out = plan.execute(&mut |done, _| done < 1);
    assert!(out.cancelled);
    let log = log.lock().unwrap().clone();
    assert_eq!(log.iter().filter(|l| l.starts_with("publish ")).count(), 1, "{log:?}");
    assert_eq!(log.last().map(String::as_str), Some("finish sent=1 removed=0 cancelled=true"), "{log:?}");
    let r = super::apply(&mut s, out).unwrap();
    assert_eq!(r["cancelled"], true);
    assert_eq!(r["published"].as_array().unwrap().len(), 1, "{r}");
}

/// A run with an activity row stops when the row is stopped, still tells its service, and keeps what it sent.
#[test]
fn stopping_a_runs_row_ends_it_between_photos_and_finishes() {
    let (_root, mut s, mut plan, log) = recorded_plan("run-row-stop", 3, false, false);
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let row = s.activity.start("publish", "Web", crate::activity::Cancel::Flag(flag.clone()));
    let handle = row.handle();
    // the service stops the row as it sends the first photo, so exactly one is reached
    let (l, f) = (log.clone(), flag.clone());
    plan.open = Some(Box::new(move || {
        Ok(Box::new(RunRecorder { log: l, fail_begin: false, fail_finish: false, stop: Some(f) }) as Box<dyn lcc_publish::PublishService>)
    }));
    let out = plan.execute_tracked(&handle);
    assert!(out.cancelled);
    let log = log.lock().unwrap().clone();
    assert!(log.last().unwrap().ends_with("cancelled=true"), "{log:?}");
    assert_eq!(log.iter().filter(|l| l.starts_with("publish ")).count(), 1, "{log:?}");
    let r = super::apply(&mut s, out).unwrap();
    assert_eq!(r["cancelled"], true);
    assert_eq!(r["published"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(s.execute("publish.status", &json!({"collection": r["collection"]})).unwrap()["pending"], 2, "the rest is sent next run");
    assert!(handle.is_cancelled(), "the row was the one stopped");
}

/// A run's row names the collection and counts up to every photo of the run, whether it is the panel's or the
/// `publish.run` command's; `publish.run` leaves no row behind.
#[test]
fn a_runs_row_counts_its_photos_and_publish_run_leaves_none() {
    let (_root, s, plan, _log) = recorded_plan("run-row-counts", 3, false, false);
    let row = s.activity.start("publish", "Publish", crate::activity::Cancel::Flag(Default::default()));
    let out = plan.execute_tracked(&row.handle());
    assert!(!out.cancelled);
    let t = s.activity.list().into_iter().find(|t| t.id == row.id()).unwrap();
    assert_eq!((t.done, t.total), (3, 3), "{t:?}");
    assert_eq!(t.detail, "Web", "the row says which collection");
    drop(row);

    let (_root, mut s) = library("run-row-gone");
    let ids = import(&mut s, &_root, 2);
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": _root.join("p").to_string_lossy(), "export": {"format": "original", "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 2, "{r}");
    assert!(s.activity.list().is_empty(), "the command's row ended with the run");
}

/// What a run sent can be recorded before its service is told the run is over, so a `finish` that is cut off
/// (Quit Anyway's timer) loses no link.
#[test]
fn a_run_can_be_recorded_before_its_service_finishes() {
    let (_root, mut s, plan, log) = recorded_plan("run-record-first", 2, false, false);
    let sent = plan.send_photos(&mut |_, _| true);
    assert!(!log.lock().unwrap().iter().any(|l| l.starts_with("finish")), "not told yet");
    let warnings = super::record(&mut s, &sent.out).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let coll = sent.out.album.0;
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0, "recorded while finish is still to come");
    let out = sent.finish();
    assert_eq!(log.lock().unwrap().last().map(String::as_str), Some("finish sent=2 removed=0 cancelled=false"));
    let r = super::report(&out, warnings);
    assert_eq!(r["url"], "https://gallery.test/web", "{r}");
    assert_eq!(r["published"].as_array().unwrap().len(), 2, "{r}");

    // a service that never began is told nothing, as in `execute`
    let (_root, mut s, plan, log) = recorded_plan("run-record-nobegin", 2, true, false);
    let sent = plan.send_photos(&mut |_, _| true);
    super::record(&mut s, &sent.out).unwrap();
    let out = sent.finish();
    assert_eq!(log.lock().unwrap().clone(), ["begin 2 0 0"]);
    assert_eq!(out.failed.len(), 2);
}

/// A service that can't begin fails every photo of the run, and isn't asked to finish one that
/// never began; one that can't finish keeps what it published, with a warning.
#[test]
fn begin_failures_fail_every_photo_and_finish_failures_warn() {
    let (_root, mut s, plan, log) = recorded_plan("run-begin-fails", 2, true, false);
    let out = plan.execute(&mut |_, _| true);
    assert_eq!(log.lock().unwrap().clone(), ["begin 2 0 0"], "nothing sent, no finish");
    let r = super::apply(&mut s, out).unwrap();
    assert!(r["published"].as_array().unwrap().is_empty());
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "{r}");
    assert!(failed.iter().all(|f| f["error"].as_str().unwrap().contains("offline")), "{r}");

    let (_root, mut s, plan, log) = recorded_plan("run-finish-fails", 2, false, true);
    let out = plan.execute(&mut |_, _| true);
    assert!(log.lock().unwrap().last().unwrap().starts_with("finish"));
    let r = super::apply(&mut s, out).unwrap();
    assert_eq!(r["published"].as_array().unwrap().len(), 2, "{r}");
    assert!(r.get("url").is_none());
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("index not written")), "{r}");
    assert_eq!(s.execute("publish.status", &json!({"collection": r["collection"]})).unwrap()["pending"], 0, "the photos stay published");
}

/// What a sent photo's render left out without failing (here Lens Blur with no depth model) is in the run's warnings,
/// named for the file; the service's own failure to finish comes first.
#[test]
fn a_publish_run_reports_what_a_render_left_out() {
    let (root, mut s) = library("render-warnings");
    let ids = import(&mut s, &root, 2);
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "naming": "{name}"}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    s.execute("lensBlur.set", &json!({"amount": 60})).unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web"})).unwrap();
    let coll = st["collection"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": coll, "ids": ids})).unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    let run = &r["runs"][0];
    assert_eq!(run["published"].as_array().unwrap().len(), 2, "{r}");
    let want = format!("p0.jpg: {}", lcc_pipeline::lens_blur::NO_MODEL_WARNING);
    assert_eq!(run["warnings"], json!([want]), "{r}");
    // a warning that names the file already names it once
    assert_eq!(super::named_warning("a.jpg", "a.jpg: left out"), "a.jpg: left out");
    assert_eq!(super::named_warning("a.jpg", "a.jpg left out"), "a.jpg: a.jpg left out");

    let (_root, mut s, plan, _log) = recorded_plan("warning-order", 1, false, true);
    let mut sent = plan.send_photos(&mut |_, _| true);
    sent.out.warnings.push("p0.jpg: a photo's".into());
    let r = super::apply(&mut s, sent.finish()).unwrap();
    assert!(r["warnings"][0].as_str().unwrap().contains("index not written"), "{r}");
    assert_eq!(r["warnings"][1], "p0.jpg: a photo's", "{r}");
}

/// A publish takes its photos' privacy choices again as its run starts: a place marked private between the plan and
/// the run is out of the file names and the metadata (FX-243).
#[test]
fn a_planned_publish_takes_the_privacy_choices_it_starts_with() {
    let (root, mut s) = library("plan-privacy");
    let ids = import(&mut s, &root, 1);
    s.execute("photo.setMeta", &json!({"ids": ids, "gps": [48.8566, 2.3522], "city": "Paris"})).unwrap();
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "naming": "trip_{city}"}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap();
    let mut plan = super::plan(&mut s, lcc_catalog::AlbumId(st["collection"].as_u64().unwrap())).unwrap();
    let job = |plan: &super::Plan| plan.jobs[0].prepared.name_and_notes().0;
    assert_eq!(job(&plan), "trip_Paris.jpg");
    assert!(plan.jobs[0].prepared.render_metadata().is_some_and(|m| m.gps.is_some() && m.city.as_deref() == Some("Paris")));
    s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
    plan.refresh_privacy(&s);
    assert_eq!(job(&plan), "trip_.jpg");
    assert!(plan.jobs[0].prepared.render_metadata().is_some_and(|m| m.gps.is_none() && m.city.is_none()), "the position and place names are out");
}

/// A service's stored export settings may hold a depth its format lacks (written before #1952): the run drops that
/// one and goes on. A key this version doesn't know (a newer version's privacy choice, after a downgrade) stops the run,
/// naming it: photos are never sent without a setting that could not be read.
#[test]
fn a_publish_run_drops_an_old_depth_but_refuses_a_key_it_does_not_know() {
    let (root, mut s) = library("stored-settings");
    let ids = import(&mut s, &root, 1);
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "naming": "{name}"}}))
        .unwrap();
    let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web"})).unwrap();
    let coll = st["collection"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": coll, "ids": ids})).unwrap();
    let file = root.join("lib").join("publish.json");
    let stored = |s: &mut Session, edit: &dyn Fn(&mut Value)| {
        let mut cfg: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        edit(&mut cfg["services"][0]["export"]);
        std::fs::write(&file, serde_json::to_vec(&cfg).unwrap()).unwrap();
        s.execute("publish.run", &json!({"collection": coll}))
    };
    // a key from a newer version: refused, by name, with nothing sent
    let e = stored(&mut s, &|x| x["removeLocationInfoV2"] = json!(true)).expect_err("refused").to_string();
    assert!(e.contains("removeLocationInfoV2") && e.contains("doesn't know"), "{e}");
    assert!(!out.exists() || std::fs::read_dir(&out).unwrap().next().is_none(), "nothing was sent");
    let e = stored(&mut s, &|x| x["watermark"] = json!({"text": "c", "fromANewerVersion": 1})).expect_err("refused").to_string();
    assert!(e.contains("fromANewerVersion"), "{e}");
    // a depth the format doesn't have is the one thing a run drops
    let r = stored(&mut s, &|x| {
        x.as_object_mut().unwrap().retain(|k, _| matches!(k.as_str(), "format" | "naming"));
        x["bitDepth"] = json!(16);
    })
    .unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 1, "{r}");
    // what a caller types is still checked
    let e = s.execute("publish.createService", &json!({"name": "Two", "dir": out.to_string_lossy(), "export": {"fromANewerVersion": true}}));
    assert!(e.is_err(), "{e:?}");
}

/// The one reading of a service's stored export settings, which the run and the Publish Service dialog both take
/// ([`super::read_stored_export`]): what the run sends under, and what the dialog shows.
#[test]
fn stored_export_settings_are_read_one_way_for_the_run_and_the_dialog() {
    use super::read_stored_export;
    // known settings: both the same options
    let read = read_stored_export("Disk", &json!({"format": "jpeg", "quality": 77, "longEdge": 1200}));
    let run = read.run.expect("a run sends under them");
    assert_eq!((run.quality, run.resize.map(|r| r.value)), (77, Some(1200.0)));
    assert_eq!(read.shown, run, "the dialog shows what the run sends");
    // a key this version doesn't know, at the top and in the watermark: the run refuses, naming the service and the key, and
    // the dialog still has the settings it knows
    for (stored, key) in [
        (json!({"format": "png", "removeLocationInfoV2": true}), "removeLocationInfoV2"),
        (json!({"format": "png", "watermark": {"text": "c", "fromANewerVersion": 1}}), "watermark.fromANewerVersion"),
    ] {
        let read = read_stored_export("Disk", &stored);
        let why = read.run.expect_err("refused").to_string();
        assert!(why.contains(key) && why.contains("\"Disk\"") && why.contains("nothing was sent"), "{why}");
        assert_eq!(read.shown.format, crate::export::ExportFormat::Png, "{stored}");
    }
    // the depth a format lacks is dropped by both, and a value `from_params` rejects is the run's refusal only
    let read = read_stored_export("Disk", &json!({"format": "jpeg", "bitDepth": 16}));
    assert_eq!((read.run.expect("sent").bit_depth, read.shown.bit_depth), (None, None));
    let read = read_stored_export("Disk", &json!({"format": "jpeg", "quality": "high"}));
    assert!(read.run.is_err(), "a stored value of the wrong kind is refused by the run");
    // nothing stored: the defaults, for both
    let read = read_stored_export("Disk", &json!({}));
    assert_eq!(read.run.expect("sent"), read.shown);
}

/// The photos a smart collection holds, sorted.
fn held(s: &Session, smart: u64) -> Vec<u64> {
    let mut v: Vec<u64> = s.catalog.photos().filter(|p| s.catalog.album_contains(lcc_catalog::AlbumId(smart), p)).map(|p| p.id.0).collect();
    v.sort();
    v
}

fn smart(s: &mut Session, name: &str, field: &str, op: &str, value: &str) -> u64 {
    let rules = json!({"ruleSet": {"match": "all", "rules": [{"field": field, "op": op, "value": value}]}});
    s.execute("album.createSmart", &json!({"name": name, "rules": rules})).unwrap()["id"].as_u64().unwrap()
}

/// The Published Via and Publish Collection criteria follow the publish links, two services apart; a
/// renamed service matches under its new name, and a photo taken out of its collection or a service that is
/// deleted stops matching.
#[test]
fn smart_collections_match_publish_services_and_collections() {
    let (root, mut s) = library("smart");
    let ids = import(&mut s, &root, 3);
    let export = json!({"format": "jpeg", "longEdge": 20, "naming": "{name}"});
    for (name, dir) in [("Disk A", "a"), ("Disk B", "b")] {
        let dir = root.join(dir);
        s.execute("publish.createService", &json!({"name": name, "dir": dir.to_string_lossy(), "export": export})).unwrap();
    }
    let collection = |s: &mut Session, service: &str, name: &str, photos: &[u64]| {
        s.execute("library.select", &json!({"ids": photos})).unwrap();
        let c = s.execute("publish.createCollection", &json!({"service": service, "name": name, "addSelected": true})).unwrap();
        c["collection"].as_u64().unwrap()
    };
    let web = collection(&mut s, "Disk A", "Web", &[ids[0], ids[1]]);
    collection(&mut s, "Disk B", "Print", &[ids[1]]);

    let via_a = smart(&mut s, "via A", "publishedVia", "is", "Disk A");
    let via_b = smart(&mut s, "via B", "publishedVia", "contains", "disk b");
    let in_web = smart(&mut s, "in Web", "publishCollection", "is", "Web");
    let in_print = smart(&mut s, "in Print", "publishCollection", "contains", "print");
    let not_a = smart(&mut s, "not via A", "publishedVia", "isNot", "Disk A");
    let nowhere = smart(&mut s, "unknown", "publishedVia", "is", "Nowhere");
    // nothing is published yet: the links appear with the first run
    assert_eq!(held(&s, via_a), Vec::<u64>::new());
    for service in ["Disk A", "Disk B"] {
        s.execute("publish.run", &json!({"service": service})).unwrap();
    }
    assert_eq!(held(&s, via_a), vec![ids[0], ids[1]]);
    assert_eq!(held(&s, via_b), vec![ids[1]]);
    assert_eq!(held(&s, in_web), vec![ids[0], ids[1]]);
    assert_eq!(held(&s, in_print), vec![ids[1]]);
    assert_eq!(held(&s, not_a), vec![ids[2]], "a photo in two services isn't 'not via' one of them");
    assert_eq!(held(&s, nowhere), Vec::<u64>::new(), "an unknown name matches nothing");

    // a rename follows: the new name matches, the old one no longer does
    s.execute("publish.updateService", &json!({"service": "Disk A", "name": "Archive"})).unwrap();
    assert_eq!(held(&s, via_a), Vec::<u64>::new());
    let via_archive = smart(&mut s, "via Archive", "publishedVia", "is", "Archive");
    assert_eq!(held(&s, via_archive), vec![ids[0], ids[1]]);

    // the link decides, not the collection: taken out, a photo matches until the run removes its link
    s.execute("album.removePhotos", &json!({"id": web, "ids": [ids[1]]})).unwrap();
    assert_eq!(held(&s, in_web), vec![ids[0], ids[1]]);
    s.execute("publish.run", &json!({"collection": web})).unwrap();
    assert_eq!(held(&s, in_web), vec![ids[0]]);
    assert_eq!(held(&s, via_archive), vec![ids[0]]);
    assert_eq!(held(&s, via_b), vec![ids[1]], "the other service's link is kept");

    // a renamed collection matches under its new name
    s.execute("album.rename", &json!({"id": web, "name": "Gallery"})).unwrap();
    assert_eq!(held(&s, in_web), Vec::<u64>::new());
    let in_gallery = smart(&mut s, "in Gallery", "publishCollection", "is", "Gallery");
    assert_eq!(held(&s, in_gallery), vec![ids[0]]);

    // a deleted service takes its links, and names, with it
    s.execute("publish.deleteService", &json!({"service": "Disk B"})).unwrap();
    assert_eq!(held(&s, via_b), Vec::<u64>::new());
    assert_eq!(held(&s, in_print), Vec::<u64>::new());

    // names survive a reopen (they are read from publish.json, not remembered)
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    assert_eq!(held(&s, via_archive), vec![ids[0]]);
}

/// What `publish.status` lists, as photo ids, beside a count made afresh from the catalog.
fn kept_and_fresh(s: &mut Session, service: &str, coll: u64) -> (Vec<Vec<u64>>, Vec<Vec<u64>>) {
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    let kept = ["new", "modified", "published", "toRemove"]
        .iter()
        .map(|k| st[*k].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect())
        .collect();
    let f = lcc_publish::status(&s.catalog, service, lcc_catalog::AlbumId(coll));
    let ids = |v: &[lcc_catalog::PhotoId]| v.iter().map(|i| i.0).collect::<Vec<u64>>();
    (kept, vec![ids(&f.new), ids(&f.modified), ids(&f.published), ids(&f.to_remove)])
}

/// The Publish Services panel asks for every collection's counts every two seconds and its status line every frame:
/// asking again with nothing changed counts nothing, an edit fingerprints again only the photos it touched, and
/// what is kept always equals a count made afresh.
#[test]
fn publish_counts_are_kept_until_the_catalog_changes() {
    let (root, mut s) = library("counts");
    let ids = import(&mut s, &root, 4);
    let out = root.join("published");
    let svc = s
        .execute(
            "publish.createService",
            &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1], ids[2]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();

    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    assert_eq!(kept, fresh);
    let before = s.publish_count_work();
    for _ in 0..3 {
        s.execute("publish.status", &json!({"collection": coll})).unwrap();
        s.execute("publish.services", &json!({})).unwrap();
    }
    lcc_catalog::rules::set_now(Some("2031-01-01T00:00:00".to_string()));
    s.execute("publish.services", &json!({})).unwrap();
    lcc_catalog::rules::set_now(None);
    assert_eq!(s.publish_count_work(), before, "nothing changed (a regular collection doesn't follow the clock): nothing is counted");

    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    assert_eq!(kept, fresh);
    assert_eq!(kept[1], vec![ids[0]], "the rated photo is modified");
    let after = s.publish_count_work();
    assert_eq!(after.collections, before.collections + 1, "the edit counts the collection again");
    assert_eq!(after.fingerprints, before.fingerprints + 1, "only the photo the edit touched is fingerprinted again");

    // edits that change membership, links and history: what is kept still equals a fresh count
    s.execute("album.addPhotos", &json!({"id": coll, "ids": [ids[3]]})).unwrap();
    assert_eq!(kept_and_fresh(&mut s, &svc, coll).0, kept_and_fresh(&mut s, &svc, coll).1);
    s.execute("publish.markUpToDate", &json!({"collection": coll})).unwrap();
    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    assert_eq!(kept, fresh);
    assert!(kept[1].is_empty(), "marked up to date: {kept:?}");
    s.execute("album.removePhotos", &json!({"id": coll, "ids": [ids[1]]})).unwrap();
    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    assert_eq!(kept, fresh);
    assert_eq!(kept[3], vec![ids[1]], "taken out of the collection: to remove");
    s.execute("edit.undo", &json!({})).unwrap();
    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    assert_eq!(kept, fresh);
    assert!(kept[3].is_empty(), "undone: {kept:?}");

    // another library: nothing kept from this one is used
    let other = temp_dir("counts-other");
    s.open_library(other.join("lib"), false).unwrap();
    assert!(s.execute("publish.status", &json!({"collection": coll})).is_err(), "the other library has no such collection");
}

/// A smart collection whose rules use today's date ("captured in the last day") changes without an edit: its count
/// is made again when the minute changes.
#[test]
fn a_smart_collection_on_todays_date_is_counted_again_when_the_minute_changes() {
    let (root, mut s) = library("counts-clock");
    let ids = import(&mut s, &root, 2);
    // the clock smart rules count back from (this test's thread only)
    lcc_catalog::rules::set_now(Some("2026-10-24T12:00:00".to_string()));
    s.execute("photo.setCaptureTime", &json!({"ids": [ids[0]], "time": "2026-10-23T12:00:30"})).unwrap();
    s.execute("photo.setCaptureTime", &json!({"ids": [ids[1]], "time": "2020-01-01T00:00:00"})).unwrap();
    let out = root.join("published");
    let svc = s
        .execute(
            "publish.createService",
            &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let rules = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}});
    let coll =
        s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Recent", "rules": rules})).unwrap()["collection"].as_u64().unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    assert_eq!(kept, fresh);
    assert_eq!(kept[2], vec![ids[0]], "the photo from the last day is published: {kept:?}");

    let revision = s.catalog.revision;
    lcc_catalog::rules::set_now(Some("2026-10-24T12:01:00".to_string()));
    let (kept, fresh) = kept_and_fresh(&mut s, &svc, coll);
    lcc_catalog::rules::set_now(None);
    assert_eq!(s.catalog.revision, revision, "no edit");
    assert_eq!(kept, fresh);
    assert_eq!(kept[3], vec![ids[0]], "a minute later the photo is older than a day: to remove: {kept:?}");
}

/// Mark to Republish: a published photo counts as modified again and the next run sends it; new photos and photos
/// outside the collection are left alone, and the collection defaults to the one on screen.
#[test]
fn mark_to_republish_sends_a_published_photo_again() {
    let (root, mut s) = library("republish");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    std::fs::remove_file(out.join("Web").join("p0.jpg")).unwrap(); // gone on the service
    s.execute("album.addPhotos", &json!({"id": coll, "ids": [ids[2]]})).unwrap(); // a new photo

    // explicit collection and ids: only the published one counts; the new photo and an outsider are skipped
    let st = s.execute("publish.markToRepublish", &json!({"collection": coll, "ids": [ids[0], ids[2], 999_999]})).unwrap();
    assert_eq!(st["marked"], 1, "{st}");
    assert_eq!((st["modified"].clone(), st["new"].clone(), st["published"].clone()), (json!([ids[0]]), json!([ids[2]]), json!([ids[1]])));
    // marking it again changes nothing: it is already modified
    assert_eq!(s.execute("publish.markToRepublish", &json!({"collection": coll, "ids": [ids[0]]})).unwrap()["marked"], 0);

    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(files(&out.join("Web")), vec!["p0.jpg", "p1.jpg", "p2.jpg"]);
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0);

    // without parameters: the collection on screen and the selection
    s.execute("library.source", &json!({"kind": "album", "id": coll})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    let st = s.execute("publish.markToRepublish", &json!({})).unwrap();
    assert_eq!((st["marked"].clone(), st["modified"].clone()), (json!(1), json!([ids[1]])));

    // not a published collection: an error, not a panic
    assert!(s.execute("publish.markToRepublish", &json!({"collection": 999_999, "ids": [ids[0]]})).is_err());
}

/// The menus ask on every frame whether the album on screen is a published collection and whether the photos under
/// the menu are published: a lookup kept in memory, right after creating and deleting collections and after the
/// library is opened again, and no count when nothing changed.
#[test]
fn published_collection_lookups_follow_the_publish_settings() {
    let (root, mut s) = library("lookup");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let plain = s.execute("album.create", &json!({"name": "Plain"})).unwrap()["id"].as_u64().unwrap();
    let (coll_id, plain_id) = (lcc_catalog::AlbumId(coll), lcc_catalog::AlbumId(plain));
    assert!(super::is_published_collection(&s, coll_id));
    assert!(!super::is_published_collection(&s, plain_id), "a plain collection isn't published");

    let p = |i: u64| lcc_catalog::PhotoId(i);
    assert!(!super::any_published(&s, coll_id, &[p(ids[0]), p(ids[1])]), "new photos aren't published yet");
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert!(super::any_published(&s, coll_id, &[p(ids[0])]));
    assert!(!super::any_published(&s, coll_id, &[p(ids[2])]), "a photo outside the collection");
    assert!(!super::any_published(&s, plain_id, &[p(ids[0])]));
    let before = s.publish_count_work();
    for _ in 0..5 {
        assert!(super::is_published_collection(&s, coll_id));
        assert!(super::any_published(&s, coll_id, &[p(ids[0]), p(ids[1])]));
    }
    assert_eq!(s.publish_count_work(), before, "asking again with nothing changed counts nothing");

    // opened again: read from publish.json
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    assert!(super::is_published_collection(&s, coll_id));
    assert!(super::any_published(&s, coll_id, &[p(ids[1])]));

    s.execute("publish.deleteCollection", &json!({"collection": coll})).unwrap();
    assert!(!super::is_published_collection(&s, coll_id), "deleted");
    assert!(!super::any_published(&s, coll_id, &[p(ids[0])]));
}

/// Called with `ids`, Mark to Republish works with nothing selected (an agent or the CLI); with no `ids` and nothing
/// selected there is nothing to mark, and it says so.
#[test]
fn mark_to_republish_takes_ids_without_a_selection() {
    let (root, mut s) = library("republish-ids");
    let ids = import(&mut s, &root, 2);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    s.execute("library.select", &json!({"ids": []})).unwrap();
    let st = s.execute("publish.markToRepublish", &json!({"collection": coll, "ids": [ids[1]]})).unwrap();
    assert_eq!(st["marked"], 1, "{st}");
    let err = s.execute("publish.markToRepublish", &json!({"collection": coll})).unwrap_err().to_string();
    assert!(err.contains("no photos"), "{err}");
}

/// A run's sent photos can be recorded while it goes on (the app does it about once a second, so the grid's sections
/// follow photo by photo): they count as published at once, and the run's end records only the rest.
#[test]
fn photos_sent_are_recorded_while_the_run_goes_on() {
    let (root, mut s) = library("live");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let plan = super::plan(&mut s, lcc_catalog::AlbumId(coll)).unwrap();
    let live = plan.live.clone();
    let mut waiting = Vec::new();
    let sent = plan.send_photos(&mut |_, _| {
        waiting.push(live.waiting());
        true
    });
    assert_eq!(waiting.first(), Some(&0));
    assert_eq!(waiting.last(), Some(&3), "each photo is handed over as it is sent: {waiting:?}");
    assert_eq!(super::record_live(&mut s, &live).unwrap(), 3);
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!(st["published"].as_array().map(Vec::len), Some(3), "published before the run's end: {st}");
    assert_eq!(super::record_live(&mut s, &live).unwrap(), 0, "nothing twice");

    let revision = s.catalog.revision;
    let outcome = sent.finish();
    super::record(&mut s, &outcome).unwrap();
    assert_eq!(s.catalog.revision, revision, "the run's end has no link left to write");
    assert_eq!(files(&out.join("Web")).len(), 3);
}

/// A run cut short keeps the links of the photos it sent, recorded while it went on; the others stay new.
#[test]
fn a_run_cut_short_keeps_what_it_recorded() {
    let (root, mut s) = library("live-cut");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let plan = super::plan(&mut s, lcc_catalog::AlbumId(coll)).unwrap();
    let live = plan.live.clone();
    let sent = plan.send_photos(&mut |done, _| done < 1);
    assert!(sent.out.cancelled);
    assert_eq!(super::record_live(&mut s, &live).unwrap(), 1);
    super::record(&mut s, &sent.finish()).unwrap();
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!((st["published"].as_array().map(Vec::len), st["new"].as_array().map(Vec::len)), (Some(1), Some(2)), "{st}");
}

/// Where a photo is published: each publish link with what shows it, a Hard Drive service's published file and an
/// Immich service's page for the rendered copy (the grid's published badge and the Metadata panel open these).
#[test]
fn a_photos_destinations_name_the_published_file_and_the_immich_page() {
    let (root, mut s) = library("destinations");
    let ids = import(&mut s, &root, 2);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    for name in ["Web", "Best"] {
        s.execute("publish.createCollection", &json!({"service": "Disk", "name": name, "addSelected": true})).unwrap();
    }
    s.execute("publish.run", &json!({"service": "Disk"})).unwrap();

    // an Immich service whose collection holds the photo's rendered copy
    let account = "https://photos.example#u1";
    s.immich_accounts().unwrap().upsert(lcc_immich::accounts::Account {
        id: account.into(),
        url: "https://photos.example".into(),
        ..Default::default()
    });
    s.execute("publish.createService", &json!({"kind": "immich", "name": "Family", "settings": {"account": account}})).unwrap();
    let album = s.execute("publish.createCollection", &json!({"service": "Family", "name": "Album", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let link = lcc_catalog::RemoteIdentity {
        photo_id: lcc_catalog::PhotoId(ids[0]),
        service: lcc_publish::SERVICE.into(),
        account_id: lcc_publish::account_id("svc-2", lcc_catalog::AlbumId(album)),
        remote_id: "r:asset-1+o:asset-0".into(),
        remote_checksum: None,
        remote_updated_at: None,
        last_synced_at: None,
        sync_state: lcc_catalog::SyncState::Synced,
    };
    s.commit("link", lcc_catalog::Catalog::link_remote_op(link)).unwrap();

    let d = s.execute("publish.destinations", &json!({"id": ids[0]})).unwrap();
    let names: Vec<&str> = d.as_array().unwrap().iter().map(|x| x["collectionName"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Best", "Web", "Album"], "the panel's order: each service's collections by name: {d}");
    assert_eq!(d[0]["file"], json!(out.join("Best").join("p0.jpg").to_string_lossy()));
    assert!(std::path::Path::new(d[1]["file"].as_str().unwrap()).is_file(), "{d}");
    assert_eq!(
        (d[2]["url"].clone(), d[2]["file"].clone()),
        (json!("https://photos.example/photos/asset-1"), json!(null)),
        "the rendered copy's page"
    );
    // a photo published nowhere
    assert_eq!(s.execute("publish.destinations", &json!({"id": ids[1]})).unwrap(), json!([]));
}

/// A service set to publish only the top photo of each stack sends the stack's top and leaves the photos under
/// it (a merge's sources) off the service: one already sent is removed on the next run. The setting is kept in
/// `publish.json`, and the counts follow it when it changes.
#[test]
fn a_service_can_publish_only_the_top_photo_of_each_stack() {
    let (root, mut s) = library("stack-tops");
    let ids = import(&mut s, &root, 3);
    let out = root.join("published");
    s.execute(
        "publish.createService",
        &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
    )
    .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(files(&out.join("Web")), vec!["p0.jpg", "p1.jpg", "p2.jpg"]);

    // p0 on top of p1: with the setting on, p1 is to remove and goes on the next run
    s.execute("stack.group", &json!({"ids": [ids[0], ids[1]], "top": ids[0]})).unwrap();
    let svc = s.execute("publish.updateService", &json!({"service": "Disk", "stackTopsOnly": true})).unwrap();
    assert_eq!(svc["stackTopsOnly"], true);
    let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
    assert_eq!((st["toRemove"].clone(), st["published"].as_array().unwrap().len()), (json!([ids[1]]), 2), "{st}");
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["removed"], json!([ids[1]]));
    assert_eq!(files(&out.join("Web")), vec!["p0.jpg", "p2.jpg"]);

    // kept across a reopen
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    assert_eq!(s.execute("publish.services", &json!({})).unwrap()["services"][0]["stackTopsOnly"], true);
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["pending"], 0);

    // off again: the photo under the top is new
    s.execute("publish.updateService", &json!({"service": "Disk", "stackTopsOnly": false})).unwrap();
    assert_eq!(s.execute("publish.status", &json!({"collection": coll})).unwrap()["new"], json!([ids[1]]));
}

/// Changing a publish service's metadata choice marks no photo as modified (only a photo's own changes do), and a custom
/// selection is the same: a service changed to another selection, to "None" and back to a selection republishes
/// nothing by itself, and keeps the selection it was given.
#[test]
fn changing_a_services_metadata_selection_marks_no_photo_modified() {
    let (root, mut s) = library("custom-metadata");
    let ids = import(&mut s, &root, 1);
    let out = root.join("published");
    let export = |metadata: Value| {
        let mut e = json!({"format": "jpeg", "longEdge": 20});
        e.as_object_mut().unwrap().extend(metadata.as_object().unwrap().clone());
        e
    };
    let first = export(json!({"metadata": "custom", "metadataFields": ["copyright", "gps"]}));
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": first})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"].clone();
    s.execute("publish.run", &json!({"collection": coll})).unwrap();
    for metadata in [
        json!({"metadata": "custom", "metadataFields": ["copyright"]}),
        json!({"metadata": "none"}),
        json!({"metadata": "custom", "metadataFields": ["gps"]}),
    ] {
        s.execute("publish.updateService", &json!({"service": "Disk", "export": export(metadata.clone())})).unwrap();
        let st = s.execute("publish.status", &json!({"collection": coll})).unwrap();
        assert_eq!((st["modified"].clone(), st["pending"].clone()), (json!([]), json!(0)), "{metadata}");
    }
    let list = s.execute("publish.services", &json!({})).unwrap();
    assert_eq!(list["services"][0]["export"]["metadataFields"], json!(["gps"]));
}

/// A service that publishes one asset per photo across its collections (issue #2501), as the Immich one does: it
/// reuses what another collection published, and a re-publish says which old render's places moved.
struct OneAsset {
    log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// What `publish` answers, and the render whose places it says moved.
    answer: (String, Option<String>),
}

impl lcc_publish::PublishService for OneAsset {
    fn kind(&self) -> &'static str {
        "test"
    }
    fn publish(&mut self, up: &lcc_publish::Upload<'_>) -> Result<lcc_publish::Published, lcc_publish::PublishError> {
        self.log.lock().unwrap().push(format!("publish {} after {:?}", up.photo.0, up.previous));
        let mut p = lcc_publish::Published::new(self.answer.0.clone());
        p.replaced = self.answer.1.clone();
        Ok(p)
    }
    fn reuse(
        &mut self,
        photo: lcc_catalog::PhotoId,
        previous: Option<&str>,
        sibling: &str,
    ) -> Result<Option<lcc_publish::Published>, lcc_publish::PublishError> {
        self.log.lock().unwrap().push(format!("reuse {} {sibling} after {previous:?}", photo.0));
        Ok(Some(lcc_publish::Published::new(sibling.to_string())))
    }
    fn remove(&mut self, _: &str) -> Result<(), lcc_publish::PublishError> {
        Ok(())
    }
}

/// Run collection `coll` with a [`OneAsset`] service answering `answer`; the service's log.
fn run_one_asset(s: &mut Session, coll: lcc_catalog::AlbumId, answer: (&str, Option<&str>)) -> Vec<String> {
    let mut plan = super::plan(s, coll).unwrap();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (l, answer) = (log.clone(), (answer.0.to_string(), answer.1.map(str::to_string)));
    plan.open = Some(Box::new(move || Ok(Box::new(OneAsset { log: l, answer }) as Box<dyn lcc_publish::PublishService>)));
    let out = plan.execute(&mut |_, _| true);
    super::apply(s, out).unwrap();
    log.lock().unwrap().clone()
}

/// Issue #2501: a photo another collection of the service has published, up to date, is published as that (no
/// render); after an edit, a re-publish in one collection that moved the old render's places updates the other
/// collection's link too, so it is up to date as well.
#[test]
fn a_service_keeps_one_asset_per_photo_across_its_collections() {
    let (root, mut s) = library("one-asset");
    let ids = import(&mut s, &root, 1);
    let out = root.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "original", "naming": "{name}"}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let coll = |s: &mut Session, name: &str| {
        let st = s.execute("publish.createCollection", &json!({"service": "Disk", "name": name, "addSelected": true})).unwrap();
        lcc_catalog::AlbumId(st["collection"].as_u64().unwrap())
    };
    let (a, b) = (coll(&mut s, "A"), coll(&mut s, "B"));
    let log = run_one_asset(&mut s, a, ("r:as-1+u:r", None));
    assert_eq!(log, vec![format!("publish {} after None", ids[0])], "nothing to reuse yet");
    let log = run_one_asset(&mut s, b, ("never", None));
    assert_eq!(log, vec![format!("reuse {} r:as-1+u:r after None", ids[0])], "B reuses A's asset, no render");
    let status = |s: &mut Session, c: lcc_catalog::AlbumId| s.execute("publish.status", &json!({"collection": c.0})).unwrap();
    assert_eq!(status(&mut s, b)["published"], json!([ids[0]]));

    // an edit: A re-publishes, the service moves the old render's places (B's album) to the new one
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let log = run_one_asset(&mut s, a, ("r:as-2+u:r", Some("as-1")));
    assert_eq!(log, vec![format!("publish {} after Some(\"r:as-1+u:r\")", ids[0])], "B's copy is not up to date: rendered");
    let st = status(&mut s, b);
    assert_eq!((st["published"].clone(), st["pending"].as_u64()), (json!([ids[0]]), Some(0)), "B follows: {st}");
    let link_b = s.catalog.remote_of(lcc_catalog::PhotoId(ids[0])).find(|r| r.account_id.ends_with(&format!("/{}", b.0))).unwrap();
    assert_eq!(link_b.remote_id, "r:as-2+u:r");

    // Mark to Republish asks for a new render, even though B has the photo up to date
    s.execute("publish.markToRepublish", &json!({"collection": a.0, "ids": ids})).unwrap();
    let log = run_one_asset(&mut s, a, ("r:as-4+u:r", Some("as-2")));
    assert_eq!(log, vec![format!("publish {} after Some(\"r:as-2+u:r\")", ids[0])], "rendered, not reused");
    assert_eq!(status(&mut s, b)["published"], json!([ids[0]]), "and B follows the new render");

    // a link without a fingerprint to another asset than B's (as the Lightroom publish import leaves a photo Lightroom
    // would re-publish) still reuses B's: one asset, not a new render beside it
    let acct_a = s.catalog.remote_of(lcc_catalog::PhotoId(ids[0])).find(|r| r.account_id.ends_with(&format!("/{}", a.0))).unwrap().account_id.clone();
    s.apply_system(lcc_catalog::Catalog::link_remote_op(lcc_catalog::RemoteIdentity {
        photo_id: lcc_catalog::PhotoId(ids[0]),
        service: lcc_publish::SERVICE.into(),
        account_id: acct_a,
        remote_id: "r:lr-9".into(),
        remote_checksum: None,
        remote_updated_at: None,
        last_synced_at: None,
        sync_state: lcc_catalog::SyncState::Synced,
    }))
    .unwrap();
    let log = run_one_asset(&mut s, a, ("never", None));
    assert_eq!(log, vec![format!("reuse {} r:as-4+u:r after Some(\"r:lr-9\")", ids[0])], "B's asset reused");

    // a service that moved nothing leaves B as it was (modified, after another edit)
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    run_one_asset(&mut s, a, ("r:as-3+u:r", None));
    assert_eq!(status(&mut s, b)["modified"], json!([ids[0]]));
}
