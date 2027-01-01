use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::testing::*;
use crate::Session;

fn session(dir: &std::path::Path, name: &str, port: u16) -> Session {
    let mut s = Session::new().with_fs();
    s.device_sync.store_path = Some(dir.join(format!("{name}.json")));
    s.device_sync.port = Some(port);
    s.device_sync.exchange_every = Some(Duration::from_millis(200));
    s.open_library(dir.join(format!("{name}-lib")), false).unwrap();
    s
}

fn status(s: &mut Session) -> Value {
    s.execute("sync.status", &json!({})).unwrap()
}

fn device_id(s: &mut Session) -> String {
    status(s)["deviceId"].as_str().unwrap().to_string()
}

/// Ticks every session (as their apps would) until `done`.
fn tick_until(all: &mut [&mut Session], what: &str, done: impl Fn(&mut [&mut Session]) -> bool) {
    let t = Instant::now();
    while !done(all) {
        for s in all.iter_mut() {
            s.execute("sync.tick", &json!({})).unwrap();
        }
        assert!(t.elapsed() < Duration::from_secs(60), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn pair_up(a: &mut Session, b: &mut Session) {
    a.execute("sync.rename", &json!({"name": "Studio"})).unwrap();
    b.execute("sync.rename", &json!({"name": "Tablet"})).unwrap();
    a.execute("sync.find", &json!({"on": true})).unwrap();
    b.execute("sync.find", &json!({"on": true})).unwrap();
    let b_id = device_id(b);
    let wait = |s: &mut Session, what: &str, f: &dyn Fn(&Value) -> bool| {
        let t = Instant::now();
        loop {
            let v = status(s);
            if f(&v) {
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {what}: {v}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait(a, "a to find b", &|v| v["found"].as_array().is_some_and(|f| f.iter().any(|d| d["deviceId"] == b_id.as_str())));
    a.execute("sync.pair", &json!({"device": b_id})).unwrap();
    wait(a, "a's code", &|v| v["pairing"]["stage"] == "confirm");
    wait(b, "b's code", &|v| v["pairing"]["stage"] == "confirm");
    a.execute("sync.confirm", &json!({"accept": true})).unwrap();
    b.execute("sync.confirm", &json!({"accept": true})).unwrap();
    wait(a, "a paired", &|v| v["paired"].as_array().is_some_and(|p| p.len() == 1));
    wait(b, "b paired", &|v| v["paired"].as_array().is_some_and(|p| p.len() == 1));
    a.execute("sync.clearPairing", &json!({})).unwrap();
    b.execute("sync.clearPairing", &json!({})).unwrap();
}

/// A test's session never opens a socket another machine can reach (the system's firewall asks about
/// each rebuilt test binary that does): only `with_default_peers`, the app's, asks for the network.
#[test]
fn a_test_session_listens_on_127_0_0_1_only() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-loopback");
    let mut s = session(&dir, "a", 22_999);
    s.execute("sync.find", &json!({"on": true})).unwrap();
    let bound = s.device_sync.service.as_ref().expect("sync.find starts the service").listening_on();
    assert!(bound.iter().all(|a| a.ip().is_loopback()), "{bound:?}");
    assert_eq!(Session::new().with_default_peers().device_sync.reach, lcc_peer::Reach::Lan, "the app still finds devices on the network");
}

fn collection<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    v["catalogue"]["collections"].as_array()?.iter().find(|c| c["name"] == name)
}

/// Collections only, two catalogues: the owner allows a collection, the other device takes it in
/// full; the photo, its original and its edits arrive; an edit made there comes back; a photo
/// added there reaches the owner with its file; what the owner doesn't allow stays home.
#[test]
fn a_shared_collection_brings_photos_files_and_edits_both_ways() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-device-sync");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let (p1, p2, p3) = (dir.join("src/one.png"), dir.join("src/two.png"), dir.join("src/three.png"));
    write_png(&p1, 1);
    write_png(&p2, 2);
    write_png(&p3, 3);
    let port = 23000 + (std::process::id() % 8000) as u16;
    let (mut a, mut b) = (session(&dir, "a", port), session(&dir, "b", port));
    let ids = a.execute("library.import", &json!({"paths": [p1.to_string_lossy(), p2.to_string_lossy()]})).unwrap();
    let (one, two) = (ids["imported"][0].as_u64().unwrap(), ids["imported"][1].as_u64().unwrap());
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    let private = a.execute("album.create", &json!({"name": "Private"})).unwrap()["id"].as_u64().unwrap();
    // (album.addPhotos wants a selection)
    a.selection = crate::Selection::single(lcc_catalog::PhotoId(one));
    a.execute("album.addPhotos", &json!({"id": trip, "ids": [one]})).unwrap();
    a.execute("album.addPhotos", &json!({"id": private, "ids": [two]})).unwrap();
    assert_eq!(a.catalog.album(lcc_catalog::AlbumId(trip)).unwrap().photos.len(), 1);
    a.execute("photo.rate", &json!({"ids": [one], "rating": 4})).unwrap();
    pair_up(&mut a, &mut b);
    let (a_id, b_id) = (device_id(&mut a), device_id(&mut b));

    // A starts a collections-only sync and allows Trip in full; Private stays its own
    a.execute("sync.setup", &json!({"device": b_id, "mode": "collections"})).unwrap();
    a.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    assert!(a.execute("sync.take", &json!({"album": trip, "take": "previews"})).is_err(), "the owner allows, it doesn't take");
    tick_until(&mut [&mut a, &mut b], "the invitation", |all| status(all[1])["offers"].as_array().is_some_and(|o| !o.is_empty()));
    b.execute("sync.answer", &json!({"device": a_id, "accept": true})).unwrap();
    tick_until(&mut [&mut a, &mut b], "b to see Trip", |all| collection(&status(all[1]), "Trip").is_some());
    let v = status(&mut b);
    assert!(collection(&v, "Private").is_none(), "a collection that isn't allowed isn't listed: {v}");
    assert_eq!(b.catalog.photos().count(), 0, "nothing comes before it is taken");
    assert!(b.execute("sync.take", &json!({"collection": collection(&v, "Trip").unwrap()["id"], "take": "fullSync"})).is_ok());

    // the photo arrives with its rating, then its original, checked against its key
    tick_until(&mut [&mut a, &mut b], "the photo at b", |all| all[1].catalog.photos().count() == 1);
    let pb = b.catalog.photos().next().unwrap().clone();
    assert_eq!(pb.rating, 4);
    let lcc_catalog::Source::File { path } = &pb.source else { panic!("a file") };
    let path = std::path::PathBuf::from(path);
    tick_until(&mut [&mut a, &mut b], "the original at b", |_| path.is_file());
    assert_eq!(std::fs::read(&path).unwrap(), std::fs::read(&p1).unwrap());
    assert!(b.catalog.albums().any(|al| al.name == "Trip" && al.photos == vec![pb.id]));
    tick_until(&mut [&mut a, &mut b], "b's pill to settle", |all| all[1].sync_pill(pb.id).is_some_and(|p| p.text() == "EF"));
    assert_eq!(a.sync_pill(lcc_catalog::PhotoId(one)).map(|p| p.letters()), Some("EF".into()));
    assert_eq!(a.sync_pill(lcc_catalog::PhotoId(two)), None, "a photo in no shared collection has no pill");

    // an edit on B comes back to A, as a change of that field only
    let mut d = (*pb.develop).clone();
    d.light.exposure = 0.5;
    b.set_develop(pb.id, d, "test").unwrap();
    a.execute("photo.rate", &json!({"ids": [one], "rating": 2})).unwrap();
    tick_until(&mut [&mut a, &mut b], "edits both ways", |all| {
        let (pa, pb) = (all[0].catalog.photo(lcc_catalog::PhotoId(one)).unwrap(), all[1].catalog.photos().next().unwrap());
        pa.develop.light.exposure == 0.5 && pb.rating == 2 && pa.rating == 2 && pb.develop.light.exposure == 0.5
    });
    assert!(a.undo.is_empty() || a.undo.iter().all(|u| !u.label.contains("Sync")), "another device's edit is not an undo step");

    // a photo B adds to the collection reaches A, file and all
    let added = b.execute("library.import", &json!({"paths": [p3.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let trip_b = b.catalog.albums().find(|al| al.name == "Trip").unwrap().id.0;
    b.selection = crate::Selection::single(lcc_catalog::PhotoId(added));
    b.execute("album.addPhotos", &json!({"id": trip_b, "ids": [added]})).unwrap();
    tick_until(&mut [&mut a, &mut b], "b's photo at a", |all| all[0].catalog.photos().count() == 3);
    let pa = a.catalog.photos().find(|p| p.file_name == "three.png").unwrap().clone();
    let lcc_catalog::Source::File { path } = &pa.source else { panic!("a file") };
    let path = std::path::PathBuf::from(path);
    tick_until(&mut [&mut a, &mut b], "b's original at a", |_| path.is_file());
    assert!(a.catalog.album(lcc_catalog::AlbumId(trip)).unwrap().photos.contains(&pa.id));

    // the owner stops allowing it: B keeps what it has, and later edits stay on A
    a.execute("sync.allow", &json!({"album": trip, "allow": "none"})).unwrap();
    tick_until(&mut [&mut a, &mut b], "b to lose the collection", |all| !all[1].catalog.albums().any(|al| al.name == "Trip"));
    assert_eq!(b.catalog.photos().count(), 2, "stopping a sync never deletes photos");
    a.execute("photo.rate", &json!({"ids": [one], "rating": 5})).unwrap();
    for _ in 0..20 {
        a.execute("sync.tick", &json!({})).unwrap();
        b.execute("sync.tick", &json!({})).unwrap();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(b.catalog.photo(pb.id).unwrap().rating, 2);
    let _ = private;
    // bad parameters are errors, not panics
    for (cmd, p) in [
        ("sync.setup", json!({"device": "nobody", "mode": "collections"})),
        ("sync.setup", json!({"device": b_id, "mode": "everything"})),
        ("sync.allow", json!({"album": 999_999, "allow": "sync"})),
        ("sync.allow", json!({"album": trip, "allow": "all"})),
        ("sync.take", json!({"collection": "nope", "take": "previews"})),
        ("sync.answer", json!({"device": "nobody", "accept": true})),
        ("sync.rename", json!({"name": "Tablet"})),
    ] {
        assert!(a.execute(cmd, &p).is_err(), "{cmd} {p}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cancelling with no pairing under way (or no service at all) is harmless and answers the status.
#[test]
fn cancel_pairing_without_a_pairing_is_harmless() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-cancel");
    let mut a = session(&dir, "a", 31000 + (std::process::id() % 2000) as u16);
    let v = a.execute("sync.cancelPairing", &json!({})).unwrap();
    assert!(v["pairing"].is_null());
    a.execute("sync.find", &json!({"on": true})).unwrap();
    let v = a.execute("sync.cancelPairing", &json!({})).unwrap();
    assert!(v["pairing"].is_null());
}

/// A paired device's address is set, shown and saved; bad ones are refused. The listening port is picked and kept.
#[test]
fn an_address_is_set_checked_and_saved_and_the_port_is_kept() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-address");
    let mut a = session(&dir, "a", 33000 + (std::process::id() % 2000) as u16);
    let path = dir.join("a.json");
    let mut store = lcc_peer::Store::load_or_create(&path, "Desk").unwrap();
    let key = store.identity.public_key().unwrap();
    store.add_peer(lcc_peer::Peer { device_id: "bb".into(), name: "Tablet".into(), public_key: key, paired_at: 1, address: None });
    store.save(&path).unwrap();
    // before the service runs: straight into the file
    let v = a.execute("sync.setAddress", &json!({"device": "bb", "address": " tablet.example.ts.net:4711 "})).unwrap();
    assert_eq!(v["paired"][0]["address"], "tablet.example.ts.net:4711");
    a.execute("sync.find", &json!({"on": true})).unwrap();
    let v = status(&mut a);
    assert_eq!(v["paired"][0]["address"], "tablet.example.ts.net:4711");
    let port = v["port"].as_u64().unwrap();
    assert!(port > 0, "{v}");
    // the port was picked and saved; this device's addresses carry it
    assert_eq!(saved_port_and_address(&path).0.map(u64::from), Some(port));
    for addr in v["addresses"].as_array().unwrap() {
        assert!(addr.as_str().unwrap().ends_with(&format!(":{port}")), "{addr}");
    }
    assert!(a.execute("sync.setListenPort", &json!({"port": "4711"})).is_err(), "the setting is gone");
    // while it runs: through the service, and saved
    let v = a.execute("sync.setAddress", &json!({"device": "bb", "address": "[fd7a::1]:80"})).unwrap();
    assert_eq!(v["paired"][0]["address"], "[fd7a::1]:80");
    assert_eq!(saved_port_and_address(&path), (Some(port as u16), Some("[fd7a::1]:80".into())));
    // empty clears it
    let v = a.execute("sync.setAddress", &json!({"device": "bb", "address": ""})).unwrap();
    assert!(v["paired"][0]["address"].is_null());
    assert_eq!(saved_port_and_address(&path), (Some(port as u16), None));
    // a missing `address` is an error, not "clear": the saved address stays
    let v = a.execute("sync.setAddress", &json!({"device": "bb", "address": "tablet.example.ts.net:4711"})).unwrap();
    assert_eq!(v["paired"][0]["address"], "tablet.example.ts.net:4711");
    assert!(a.execute("sync.setAddress", &json!({"device": "bb"})).is_err());
    assert!(a.execute("sync.setAddress", &json!({"device": "bb", "address": null})).is_err());
    assert_eq!(saved_port_and_address(&path), (Some(port as u16), Some("tablet.example.ts.net:4711".into())));
    assert_eq!(status(&mut a)["paired"][0]["address"], "tablet.example.ts.net:4711");
    let v = a.execute("sync.setAddress", &json!({"device": "bb", "address": ""})).unwrap();
    assert!(v["paired"][0]["address"].is_null());
    // bad input is an error and changes nothing
    for p in [
        json!({"device": "bb", "address": "tablet"}),
        json!({"device": "bb", "address": "tablet:0"}),
        json!({"device": "bb", "address": "tablet:70000"}),
        json!({"device": "nobody", "address": "tablet:80"}),
        json!({"address": "tablet:80"}),
    ] {
        assert!(a.execute("sync.setAddress", &p).is_err(), "{p}");
    }
    assert_eq!(saved_port_and_address(&path), (Some(port as u16), None));
}

/// Two devices that never find each other (another multicast port each, as on two networks) pair by the address one of
/// them types; a bad address is an error and starts nothing, and one where no device pairs says why by name.
#[test]
fn a_device_on_another_network_is_paired_by_its_address() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-pair-address");
    let port = 35000 + (std::process::id() % 1000) as u16 * 2;
    let (mut a, mut b) = (session(&dir, "a", port), session(&dir, "b", port + 1));
    for s in [&mut a, &mut b] {
        s.execute("sync.find", &json!({"on": true})).unwrap();
    }
    for p in [
        json!({}),
        json!({"address": null}),
        json!({"address": 4711}),
        json!({"address": ""}),
        json!({"address": "tablet"}),
        json!({"address": "tablet:0"}),
    ] {
        assert!(a.execute("sync.pairAddress", &p).is_err(), "{p}");
        assert!(status(&mut a)["pairing"].is_null(), "{p}: no pairing starts");
    }
    let until = |s: &mut Session, stage: &str| {
        let t = Instant::now();
        loop {
            let v = status(s);
            if v["pairing"]["stage"] == stage {
                return v;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {stage}: {v}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let (a_port, b_port) = (status(&mut a)["port"].as_u64().unwrap(), status(&mut b)["port"].as_u64().unwrap());
    a.execute("sync.pairAddress", &json!({"address": format!("127.0.0.1:{a_port}")})).unwrap();
    let v = until(&mut a, "failed");
    assert_eq!(v["pairing"]["problem"], "itself", "{v}");
    let address = format!("127.0.0.1:{b_port}");
    let v = a.execute("sync.pairAddress", &json!({"address": format!(" {address} ")})).unwrap();
    assert_eq!(v["pairing"]["incoming"], false, "{v}");
    let (va, vb) = (until(&mut a, "confirm"), until(&mut b, "confirm"));
    assert!(va["pairing"]["code"].is_string() && va["pairing"]["code"] == vb["pairing"]["code"], "{va} {vb}");
    assert_eq!(va["found"], json!([]), "found on no network");
    for s in [&mut a, &mut b] {
        s.execute("sync.confirm", &json!({"accept": true})).unwrap();
    }
    let (va, vb) = (until(&mut a, "paired"), until(&mut b, "paired"));
    assert_eq!(va["paired"][0]["address"], address.as_str());
    assert_eq!(vb["paired"][0]["address"], format!("127.0.0.1:{a_port}"));
}

// ── in-process exchanges (no network): the catalogue side of sync ─────────────────────────────

/// Runs the SHA-1 back-fill until nothing is left to hash.
fn hash_all(s: &mut Session) {
    let t = Instant::now();
    loop {
        s.execute("remote.pump", &json!({"sync": false})).unwrap();
        if !s.remote.sha1_busy && super::super::remote::sha1_pending(s, 1).is_empty() {
            return;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "hashing timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The same original on two devices, one of which hasn't hashed it (or synced before photos were
/// keyed by SHA-1): it ends as one photo with one key on both, the edits of both kept, and a
/// replica that still knew it by its content hash moves to the new key.
#[test]
fn one_original_has_one_key_whichever_device_hashed_it() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-identity");
    let src = dir.join("one.png");
    write_png(&src, 5);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let ia = a.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let ib = b.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let sha1 = a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().sha1.clone().expect("import hashes the original");
    // B hasn't hashed its copy
    b.apply_system(lcc_catalog::Op::SetSha1 { id: lcc_catalog::PhotoId(ib), sha1: None }).unwrap();
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    a.selection = crate::Selection::single(lcc_catalog::PhotoId(ia));
    a.execute("album.addPhotos", &json!({"id": trip, "ids": [ia]})).unwrap();
    for s in [&mut a, &mut b] {
        let mut l = s.device_sync.lib.take().unwrap();
        super::catalog::index(s, &mut l);
        s.device_sync.lib = Some(l);
    }
    assert_eq!(key_of(&a, ia), Some(format!("sha1:{sha1}")));
    let old_key = key_of(&b, ib).unwrap();
    assert!(!old_key.starts_with("sha1:"), "an unhashed photo is known by its content hash");
    offline_group(&mut a, &ap, &mut b, &bp);
    a.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    let cid = a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    swap(&mut a, &ap, &mut b, &bp);
    b.execute("sync.take", &json!({"collection": cid, "take": "fullSync"})).unwrap();
    // B edits under the old key before it learns the SHA-1
    b.execute("photo.rate", &json!({"ids": [ib], "rating": 3})).unwrap();
    a.execute("photo.rate", &json!({"ids": [ia], "rating": 1})).unwrap();
    let mut d = (*a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().develop).clone();
    d.light.exposure = 0.7;
    a.set_develop(lcc_catalog::PhotoId(ia), d, "test").unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    for s in [&a, &b] {
        assert_eq!(s.catalog.photos().count(), 1, "one photo, not a second one for the other key");
    }
    assert_eq!(b.catalog.photo(lcc_catalog::PhotoId(ib)).unwrap().sha1, None, "another device's SHA-1 is only a hint");
    // B hashes the photo itself (first in line), and then moves to the key
    hash_all(&mut b);
    swap(&mut a, &ap, &mut b, &bp);
    let pb = b.catalog.photo(lcc_catalog::PhotoId(ib)).unwrap();
    assert_eq!(pb.sha1.as_deref(), Some(sha1.as_str()), "B's own hash of the same bytes");
    assert_eq!(key_of(&b, ib), key_of(&a, ia));
    assert_eq!(pb.develop.light.exposure, 0.7);
    let (ra, rb) = (a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().rating, pb.rating);
    assert_eq!(ra, rb, "both end with the later rating");
    assert!(b.catalog.albums().any(|al| al.name == "Trip" && al.photos == vec![lcc_catalog::PhotoId(ib)]));
    let rb = &b.device_sync.lib.as_ref().unwrap().replica;
    assert!(!rb.photos.contains_key(&old_key), "nothing is left under the old key");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A link-only Immich photo (made here as `immich.import` with `mode: link` makes it) of `src`'s
/// bytes, on account `account`, the checksum given as Immich gives it (base64).
fn link_only(s: &mut Session, src: &std::path::Path, account: &str) -> lcc_catalog::PhotoId {
    let preview = src.with_file_name(format!("preview-{}.png", s.catalog.photos().count()));
    write_png(&preview, 99);
    let id = s.execute("library.import", &json!({"paths": [preview.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let id = lcc_catalog::PhotoId(id);
    let ph = s.catalog.photo(id).unwrap().clone();
    let sha1 = lcc_hash::sha1_file(src).unwrap();
    let ops = vec![
        lcc_catalog::Op::SetSha1 { id, sha1: None },
        lcc_catalog::Op::SetContent {
            id,
            width: ph.width,
            height: ph.height,
            file_size: ph.file_size,
            content_hash: ph.content_hash.clone(),
            preview_only: Some(crate::remote::LINK_ONLY.into()),
            preview_checked: lcc_catalog::APP_VERSION.to_string(),
        },
        lcc_catalog::Catalog::link_remote_op(lcc_catalog::RemoteIdentity {
            photo_id: id,
            service: "immich".into(),
            account_id: account.into(),
            remote_id: "asset-1".into(),
            remote_checksum: Some(sha1.to_base64()),
            remote_updated_at: None,
            last_synced_at: None,
            sync_state: lcc_catalog::SyncState::Synced,
        }),
    ];
    s.apply_system(lcc_catalog::Op::Batch { ops }).unwrap();
    let mut l = s.device_sync.lib.take().unwrap();
    super::catalog::index(s, &mut l);
    s.device_sync.lib = Some(l);
    id
}

/// The phone's camera roll uploaded straight to Immich by the Immich app, a desktop that has only
/// Immich's link-only photo of it, and the phone itself with the file: device sync sees one
/// photo, keyed alike on both, and never asks the phone for an original Immich serves.
#[test]
fn a_link_only_immich_photo_and_the_file_are_one_photo() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-linkonly");
    let src = dir.join("roll.png");
    write_png(&src, 7);
    let (mut phone, pp) = offline(&dir, "phone");
    let (mut desk, dp) = offline(&dir, "desk");
    let ip =
        lcc_catalog::PhotoId(phone.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap());
    let idk = link_only(&mut desk, &src, "http://immich#u1");
    assert_eq!(key_of(&phone, ip.0), key_of(&desk, idk.0), "the same key from the file and from Immich's checksum");
    assert!(key_of(&desk, idk.0).is_some_and(|k| k.starts_with("sha1:")));
    // the link-only photo's record carries none of the preview's identity
    let info = super::record::info(desk.catalog.photo(idk).unwrap());
    assert!(info["content_hash"].is_null() && info["sha1"].is_null() && info["preview_only"].is_null());

    let roll = phone.execute("album.create", &json!({"name": "Roll"})).unwrap()["id"].as_u64().unwrap();
    phone.selection = crate::Selection::single(ip);
    phone.execute("album.addPhotos", &json!({"id": roll, "ids": [ip.0]})).unwrap();
    phone.execute("photo.rate", &json!({"ids": [ip.0], "rating": 5})).unwrap();
    offline_group(&mut phone, &pp, &mut desk, &dp);
    phone.execute("sync.allow", &json!({"album": roll, "allow": "sync"})).unwrap();
    let cid = phone.device_sync.lib.as_ref().unwrap().replica.collection_of_album(roll).unwrap().to_string();
    swap(&mut phone, &pp, &mut desk, &dp);
    desk.execute("sync.take", &json!({"collection": cid, "take": "fullQuality"})).unwrap();
    swap(&mut phone, &pp, &mut desk, &dp);
    assert_eq!(desk.catalog.photos().count(), 1, "no second photo for the phone's copy");
    assert_eq!(desk.catalog.photo(idk).unwrap().rating, 5);
    assert!(desk.catalog.albums().any(|a| a.name == "Roll" && a.photos == vec![idk]));
    // the desktop's edit goes back to the phone's photo
    desk.execute("photo.rate", &json!({"ids": [idk.0], "rating": 2})).unwrap();
    swap(&mut phone, &pp, &mut desk, &dp);
    assert_eq!(phone.catalog.photo(ip).unwrap().rating, 2);
    assert_eq!(phone.catalog.photos().count(), 1);
    // its original comes from Immich, not from the phone
    let mut l = desk.device_sync.lib.take().unwrap();
    let wants = super::catalog::wants(&desk, &mut l, &pp.device_id);
    desk.device_sync.lib = Some(l);
    assert!(wants.iter().all(|w| w.depth != lcc_sync::pill::Depth::Full), "{:?}", wants.iter().map(|w| &w.key).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keys from another device are hostile: a bad SHA-1 key, a content hash naming nothing, an
/// oversized or empty one change nothing here and never panic.
#[test]
fn hostile_photo_keys_change_nothing() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-hostile-keys");
    let src = dir.join("x.png");
    write_png(&src, 3);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    b.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    offline_group(&mut a, &ap, &mut b, &bp);
    let long = "k".repeat(10_000);
    for (key, info) in [
        ("sha1:zz", json!({"content_hash": "nothing"})),
        ("sha1:", json!({})),
        (long.as_str(), json!({"content_hash": long})),
        ("", json!(null)),
        ("sha1:a9993e364706816aba3e25717850c26c9cd0d89d", json!({"content_hash": "sha1:a9993e364706816aba3e25717850c26c9cd0d89d"})),
        ("sha1:a9993e364706816aba3e25717850c26c9cd0d89d", json!({"content_hash": 5})),
    ] {
        let batch = lcc_sync::proto::Batch {
            items: vec![
                lcc_sync::replica::Item::Photo { key: key.into(), info, fields: Default::default(), here: Default::default() },
                lcc_sync::replica::Item::Member {
                    coll: "c".into(),
                    key: key.into(),
                    on: lcc_sync::clock::Lww::new(true, lcc_sync::clock::Stamp::ZERO),
                },
            ],
            upto: 1,
            more: false,
            ..Default::default()
        };
        let mut l = b.device_sync.lib.take().unwrap();
        let _ = super::catalog::apply(&mut b, &mut l, &ap, &batch);
        b.device_sync.lib = Some(l);
    }
    assert_eq!(b.catalog.photos().count(), 1);
    assert!(b.catalog.photos().all(|p| p.sha1.as_deref().is_some_and(|h| h.len() == 40)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another device claims a wrong SHA-1 for a photo here that isn't hashed: the photo is hashed
/// here, keeps what it computed, and the claim changes nothing in the catalogue.
#[test]
fn a_wrong_claimed_sha1_changes_nothing() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-wrong-sha1");
    let src = dir.join("x.png");
    write_png(&src, 11);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let ib = lcc_catalog::PhotoId(b.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap());
    let real = b.catalog.photo(ib).unwrap().sha1.clone().unwrap();
    b.apply_system(lcc_catalog::Op::SetSha1 { id: ib, sha1: None }).unwrap();
    offline_group(&mut a, &ap, &mut b, &bp);
    let h = b.catalog.photo(ib).unwrap().content_hash.clone().unwrap();
    let wrong = "sha1:a9993e364706816aba3e25717850c26c9cd0d89d".to_string();
    let batch = lcc_sync::proto::Batch {
        items: vec![lcc_sync::replica::Item::Photo {
            key: wrong.clone(),
            info: json!({"content_hash": h}),
            fields: Default::default(),
            here: Default::default(),
        }],
        upto: 1,
        more: false,
        ..Default::default()
    };
    let mut l = b.device_sync.lib.take().unwrap();
    super::catalog::apply(&mut b, &mut l, &ap, &batch).unwrap();
    b.device_sync.lib = Some(l);
    assert_eq!(b.catalog.photo(ib).unwrap().sha1, None, "the claim isn't written");
    assert!(b.remote.sha1_first.contains(&ib), "but the photo is hashed next");
    hash_all(&mut b);
    let mut l = b.device_sync.lib.take().unwrap();
    super::catalog::scan(&b, &mut l);
    b.device_sync.lib = Some(l);
    assert_eq!(b.catalog.photo(ib).unwrap().sha1.as_deref(), Some(real.as_str()));
    assert_eq!(key_of(&b, ib.0), Some(format!("sha1:{real}")));
    let l = b.device_sync.lib.as_ref().unwrap();
    assert!(!l.keys.contains_key(&wrong) && l.hints.is_empty(), "the claimed key names nothing here");
    assert_eq!(b.catalog.photos().count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Importing a file an Immich link-only photo already stands for leaves one photo: the link-only
/// one takes the file, keeps its link and edits, and joins the import's collection.
#[test]
fn importing_the_original_of_a_link_only_photo_keeps_one_photo() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-linkonly-import");
    let src = dir.join("roll.png");
    write_png(&src, 21);
    let (mut s, _) = offline(&dir, "d");
    let keep = link_only(&mut s, &src, "http://immich#u1");
    s.execute("photo.rate", &json!({"ids": [keep.0], "rating": 4})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "albumName": "Import"})).unwrap();
    assert_eq!(s.catalog.photos().count(), 1, "{r}");
    assert_eq!(r["imported"], json!([keep.0]));
    let p = s.catalog.photo(keep).unwrap();
    assert_eq!(p.preview_only, None);
    assert_eq!(p.rating, 4);
    assert!(matches!(&p.source, lcc_catalog::Source::File { path } if std::path::Path::new(path) == src.as_path()));
    assert_eq!(p.sha1.as_deref(), Some(lcc_hash::sha1_file(&src).unwrap().to_hex().as_str()));
    assert!(s.catalog.remote_of(keep).any(|r| r.remote_id == "asset-1"));
    assert!(s.catalog.albums().any(|a| a.name == "Import" && a.photos == vec![keep]));
    let _ = std::fs::remove_dir_all(&dir);
}

// ── Immich albums as collections ──────────────────────────────────────────────────────────────

/// Pumps both sessions' remote work (Immich workers) and the exchanges between them until `done`.
fn pump_both(a: &mut Session, ap: &lcc_peer::Peer, b: &mut Session, bp: &lcc_peer::Peer, what: &str, done: impl Fn(&Session, &Session) -> bool) {
    let t = Instant::now();
    while !done(a, b) {
        for s in [&mut *a, &mut *b] {
            s.execute("remote.pump", &json!({"sync": false})).unwrap();
        }
        swap(a, ap, b, bp);
        assert!(t.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn immich_collection<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    v["catalogue"]["collections"].as_array()?.iter().find(|c| c["name"] == name && c["immich"] == true)
}

fn album_photos(s: &Session, name: &str) -> Vec<lcc_catalog::PhotoId> {
    s.catalog.albums().find(|a| a.name == name && !a.folder).map(|a| a.photos.clone()).unwrap_or_default()
}

/// Two devices with the same Immich account: its album is one collection under "Immich" on both;
/// each takes what it chose (link-only previews, originals, nothing); the photo has one key and
/// its edits travel; a photo added on either device is uploaded once.
#[test]
fn immich_albums_are_collections_each_device_takes_as_it_chose() {
    use crate::tests_immich::sync_tests::{Server, serve_state};
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-immich-colls");
    let x = crate::tests_immich::png(50);
    let mut server = Server::default();
    server.real_uploads = true;
    server.check_checksums = true;
    server.assets.push(crate::tests_immich::asset("as-1", "beach.png", &x, json!({"visibility": "timeline"})));
    server.bytes.insert("as-1".into(), x.clone());
    server.albums.push(("al-1".into(), "Holiday".into(), vec!["as-1".into()]));
    let state = std::sync::Arc::new(std::sync::Mutex::new(server));
    let url = serve_state(state.clone(), Default::default(), Default::default());
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    for s in [&mut a, &mut b] {
        assert_eq!(s.execute("immich.connect", &json!({"url": url, "apiKey": crate::tests_immich::KEY})).unwrap()["ok"], true);
    }
    offline_group(&mut a, &ap, &mut b, &bp);
    for s in [&mut a, &mut b] {
        s.execute("immich.collections", &json!({"on": true})).unwrap();
        // (both connected on their own; shared, so the albums' records travel between them)
        s.execute("immich.share", &json!({"on": true})).unwrap();
        s.execute("sync.immichRefresh", &json!({})).unwrap();
    }
    pump_both(&mut a, &ap, &mut b, &bp, "the album as a collection", |a, b| {
        let names = |s: &Session| {
            s.device_sync.lib.as_ref().is_some_and(|l| l.replica.collections.values().any(|e| e.c.is_immich() && e.c.meta.v.name == "Holiday"))
        };
        names(a) && names(b)
    });
    // (the album's record can reach a from b before a's own listing of its photos is in: members
    // aren't told between devices, each lists them from the server)
    let t = Instant::now();
    let v = loop {
        let v = status(&mut a);
        if immich_collection(&v, "Holiday").is_some_and(|c| c["photos"] == 1) || t.elapsed() > Duration::from_secs(30) {
            break v;
        }
        a.execute("remote.pump", &json!({"sync": false})).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    };
    let c = immich_collection(&v, "Holiday").unwrap().clone();
    assert_eq!(c["photos"], 1, "{c}");
    assert_eq!(a.catalog.photos().count(), 0, "nothing comes before it is taken");
    a.execute("sync.take", &json!({"collection": c["id"], "take": "previews"})).unwrap();
    b.execute("sync.take", &json!({"collection": c["id"], "take": "fullQuality"})).unwrap();
    assert!(a.execute("sync.take", &json!({"collection": c["id"], "take": "fullSync"})).is_err(), "Immich albums go up to full quality");
    for s in [&mut a, &mut b] {
        s.execute("sync.immichRefresh", &json!({})).unwrap();
    }
    pump_both(&mut a, &ap, &mut b, &bp, "the photo on both", |a, b| album_photos(a, "Holiday").len() == 1 && album_photos(b, "Holiday").len() == 1);
    let pa = a.catalog.photo(album_photos(&a, "Holiday")[0]).unwrap().clone();
    let pb = b.catalog.photo(album_photos(&b, "Holiday")[0]).unwrap().clone();
    assert_eq!(pa.preview_only.as_deref(), Some(crate::remote::LINK_ONLY), "previews: a link-only photo");
    assert_eq!(pb.preview_only, None, "full quality: the original");
    assert_eq!(key_of(&a, pa.id.0), key_of(&b, pb.id.0));
    for s in [&a, &b] {
        let folder = s.catalog.albums().find(|al| al.folder && al.name == "Immich").expect("an Immich set");
        assert!(s.catalog.albums().any(|al| al.name == "Holiday" && al.parent == Some(folder.id)));
        assert_eq!(s.catalog.photos().count(), 1);
    }
    // the record travels between the devices
    a.execute("photo.rate", &json!({"ids": [pa.id.0], "rating": 4})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!(b.catalog.photo(pb.id).unwrap().rating, 4);

    // the same new photo added on both devices: uploaded once, then in the album
    let y = dir.join("new.png");
    std::fs::write(&y, crate::tests_immich::png(51)).unwrap();
    for s in [&mut a, &mut b] {
        let id = s.execute("library.import", &json!({"paths": [y.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
        let al = s.catalog.albums().find(|al| al.name == "Holiday" && !al.folder).unwrap().id.0;
        s.selection = crate::Selection::single(lcc_catalog::PhotoId(id));
        s.execute("album.addPhotos", &json!({"id": al, "ids": [id]})).unwrap();
        let t = Instant::now();
        let pid = lcc_catalog::PhotoId(id);
        while !s.catalog.remote_of(pid).any(|r| r.service == "immich") || s.remote.coll.pushing {
            let mut l = s.device_sync.lib.take().unwrap();
            super::catalog::scan(s, &mut l);
            s.device_sync.lib = Some(l);
            s.execute("remote.pump", &json!({"sync": false})).unwrap();
            assert!(t.elapsed() < Duration::from_secs(20), "timed out uploading");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let st = state.lock().unwrap();
    assert_eq!(st.uploads, 1, "the second device found it by checksum");
    assert_eq!(st.albums[0].2.len(), 2);
    drop(st);
    for s in [&a, &b] {
        let p = s.catalog.photos().find(|p| p.file_name == "new.png").unwrap();
        assert!(s.catalog.remote_of(p.id).any(|r| r.service == "immich"), "linked to the one asset");
    }
    // taking nothing removes the collection from the catalogue; its photos stay
    a.execute("sync.take", &json!({"collection": c["id"], "take": "none"})).unwrap();
    assert!(album_photos(&a, "Holiday").is_empty() && !a.catalog.albums().any(|al| al.name == "Holiday"));
    assert_eq!(a.catalog.photos().count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A private Immich connection's collections stay on its device; shared, its key reaches the
/// other device's key store (only there) and that device lists and takes the albums itself.
#[test]
fn a_shared_immich_connection_reaches_the_other_device_and_a_private_one_does_not() {
    use crate::tests_immich::sync_tests::{Server, serve_state};
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-immich-share");
    let x = crate::tests_immich::png(60);
    let mut server = Server::default();
    server.assets.push(crate::tests_immich::asset("as-1", "dog.png", &x, json!({"visibility": "timeline"})));
    server.bytes.insert("as-1".into(), x);
    server.albums.push(("al-1".into(), "Pets".into(), vec!["as-1".into()]));
    let url = serve_state(std::sync::Arc::new(std::sync::Mutex::new(server)), Default::default(), Default::default());
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    assert_eq!(a.execute("immich.connect", &json!({"url": url, "apiKey": crate::tests_immich::KEY})).unwrap()["ok"], true);
    offline_group(&mut a, &ap, &mut b, &bp);
    a.execute("immich.collections", &json!({"on": true})).unwrap();
    a.execute("sync.immichRefresh", &json!({})).unwrap();
    let has = |s: &Session| s.device_sync.lib.as_ref().is_some_and(|l| l.replica.collections.values().any(|e| e.c.meta.v.name == "Pets"));
    pump_both(&mut a, &ap, &mut b, &bp, "a's collections", |a, _| has(a));
    for _ in 0..5 {
        pump_both(&mut a, &ap, &mut b, &bp, "", |_, _| true);
        a.execute("remote.pump", &json!({"sync": false})).unwrap();
        swap(&mut a, &ap, &mut b, &bp);
    }
    assert!(!has(&b), "a private connection's collections aren't told");
    assert!(b.immich_accounts().unwrap().immich.is_empty(), "nor its key");

    a.execute("immich.share", &json!({"on": true})).unwrap();
    pump_both(&mut a, &ap, &mut b, &bp, "the shared connection at b", |_, b| has(b));
    let acc = b.immich_accounts().unwrap().immich[0].clone();
    assert!(acc.shared && acc.collections && acc.user_id == "user-1");
    let key = b.secret_store().unwrap().get(&lcc_immich::accounts::secret_key(&acc.id)).unwrap().unwrap();
    assert_eq!(key.expose(), crate::tests_immich::KEY, "the key is in b's key store");
    let replica = serde_json::to_string(&b.device_sync.lib.as_ref().unwrap().replica).unwrap();
    assert!(!replica.contains(crate::tests_immich::KEY), "never in the replica");
    for cmd in ["sync.status", "immich.status"] {
        assert!(!b.execute(cmd, &json!({})).unwrap().to_string().contains(crate::tests_immich::KEY), "never in {cmd}");
    }
    // b takes the album and brings the photo in from Immich with its own (shared) key
    let cid = b.device_sync.lib.as_ref().unwrap().replica.collections.iter().find(|(_, e)| e.c.meta.v.name == "Pets").unwrap().0.clone();
    b.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    b.execute("sync.immichRefresh", &json!({})).unwrap();
    pump_both(&mut a, &ap, &mut b, &bp, "the photo at b", |_, b| album_photos(b, "Pets").len() == 1);
    // hostile shared connections are dropped
    let bad =
        lcc_sync::proto::SharedAccount { url: "x".repeat(5000), user_id: String::new(), user_name: String::new(), key: "\u{0}".into(), pinned: None };
    assert!(!bad.sane());
    assert!(
        !format!("{bad:?}").contains('\u{0}')
            && format!("{:?}", lcc_sync::proto::SharedAccount { key: "secret-k".into(), ..bad }).contains("<hidden>")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The camera roll is a collection `Camera Roll - {Device Name}` owned by the device: the folder
/// is imported in place, new photos in it join, and the collection follows a rename.
#[test]
fn the_camera_roll_is_a_collection_that_follows_the_device_name() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-roll");
    let roll = dir.join("DCIM").join("Camera");
    std::fs::create_dir_all(&roll).unwrap();
    write_png(&roll.join("IMG_1.png"), 31);
    write_png(&roll.join("IMG_2.png"), 32);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    assert!(a.execute("sync.cameraRoll", &json!({"on": true, "folder": roll.to_string_lossy()})).is_err(), "only while syncing");
    offline_group(&mut a, &ap, &mut b, &bp);
    assert!(a.execute("sync.cameraRoll", &json!({"on": true})).is_err(), "a folder is needed on a desktop");
    assert!(a.execute("sync.cameraRoll", &json!({"on": true, "folder": dir.join("nope").to_string_lossy()})).is_err());
    assert!(a.execute("sync.cameraRoll", &json!({"on": true, "folder": "bad\u{0}name"})).is_err());
    let v = a.execute("sync.cameraRoll", &json!({"on": true, "folder": roll.to_string_lossy()})).unwrap();
    let name = super::roll::roll_name("a");
    assert_eq!(album_photos(&a, &name).len(), 2, "{v}");
    let cid = v["collection"].as_str().unwrap().to_string();
    let c = a.device_sync.lib.as_ref().unwrap().replica.collection(&cid).unwrap().clone();
    assert_eq!(c.kind, lcc_sync::CollectionKind::CameraRoll);
    // shared like any other collection: the other device takes it
    a.execute("sync.allow", &json!({"collection": cid, "allow": "preview"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    assert!(b.device_sync.lib.as_ref().unwrap().replica.collection(&cid).is_some_and(|c| c.meta.v.name == name));
    // a photo taken later joins
    write_png(&roll.join("IMG_3.png"), 33);
    assert_eq!(a.execute("sync.cameraRollScan", &json!({})).unwrap()["photos"], 3);
    assert_eq!(album_photos(&a, &name).len(), 3);
    assert_eq!(a.catalog.photos().count(), 3, "nothing imported twice");
    // the device is renamed: the collection follows, on the other device too
    super::roll::renamed(&mut a, "Pixel");
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!(album_photos(&a, "Camera Roll - Pixel").len(), 3);
    assert!(b.device_sync.lib.as_ref().unwrap().replica.collection(&cid).is_some_and(|c| c.meta.v.name == "Camera Roll - Pixel"));
    // the platform's listing names the folder where none was given (Android)
    let r = a.execute("sync.cameraRollSeen", &json!({"paths": [5, "", "\u{0}"]})).unwrap();
    assert_eq!(r["folder"], roll.to_string_lossy().as_ref(), "a folder given stays");
    assert_eq!(a.execute("sync.cameraRoll", &json!({"on": false})).unwrap()["on"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A change from a device whose clock runs days ahead: the photo's fields stamped in the far future
/// are held back (kept, not lost, tried again on later exchanges), its other fields are taken at
/// once, and the user is told once which device's clock is wrong.
#[test]
fn far_future_fields_are_held_back_and_the_user_told_once() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-future");
    let src = dir.join("x.png");
    write_png(&src, 5);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let ib = b.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    offline_group(&mut a, &ap, &mut b, &bp);
    let key = key_of(&b, ib).unwrap();
    let _ = b.take_notices();
    let now = super::now_ms();
    let at = |t: u64| lcc_sync::clock::Stamp { t, c: 0, d: 7 };
    let day = now + 24 * 3600 * 1000;
    let fields = [
        ("rating".to_string(), lcc_sync::clock::Lww::new(json!(4), at(now))),
        ("flag".to_string(), lcc_sync::clock::Lww::new(serde_json::to_value(lcc_catalog::Flag::Pick).unwrap(), at(day))),
    ]
    .into_iter()
    .collect();
    let batch = lcc_sync::proto::Batch {
        items: vec![lcc_sync::replica::Item::Photo { key: key.clone(), info: json!(null), fields, here: Default::default() }],
        upto: 1,
        more: false,
        ..Default::default()
    };
    let mut l = b.device_sync.lib.take().unwrap();
    super::catalog::apply(&mut b, &mut l, &ap, &batch).unwrap();
    b.device_sync.lib = Some(l);
    let p = b.catalog.photo(lcc_catalog::PhotoId(ib)).unwrap();
    assert_eq!(p.rating, 4, "the field that is on time is taken");
    assert_eq!(p.flag, lcc_catalog::Flag::None, "the future one waits");
    let l = b.device_sync.lib.as_ref().unwrap();
    assert!(l.replica.clock.last().t < day, "this device's clock didn't jump");
    let held = l.replica.held.get(&ap.device_id).cloned().unwrap_or_default();
    assert_eq!(held.len(), 1, "{held:?}");
    let n = b.take_notices();
    assert!(
        n.iter().any(|n| matches!(n, crate::notice::Notice::SyncHeldFuture { device, minutes } if *device == ap.name && *minutes >= 23 * 60)),
        "{n:?}"
    );
    // the next exchange tries it again: still held, not lost, and not told again
    let empty = lcc_sync::proto::Batch { upto: 2, ..Default::default() };
    let mut l = b.device_sync.lib.take().unwrap();
    super::catalog::apply(&mut b, &mut l, &ap, &empty).unwrap();
    b.device_sync.lib = Some(l);
    assert_eq!(b.device_sync.lib.as_ref().unwrap().replica.held.get(&ap.device_id).map(Vec::len), Some(1));
    assert!(b.take_notices().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Read Originals and Reload record the SHA-1 their probe computes (adaptive-I/O spec, PR 0): a
/// never-read photo, which had no key, appears under its `sha1:` key; a Reloaded photo moves from its
/// content-hash key to it (not as an undo step, so no undo moves it back). When a SHA-1 is cleared
/// again (an undone Relink or Vignetting Calibration), the photo is known by its content hash again
/// and what the replica holds for it moves back with it, not left under a key no photo here has.
#[test]
fn read_originals_and_reload_key_photos_by_the_sha1_they_compute() {
    use lcc_catalog::{Op, PhotoId};
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-reload-sha1");
    let (unread, changed) = (dir.join("unread.png"), dir.join("changed.png"));
    write_png(&unread, 1);
    write_png(&changed, 2);
    let (mut a, ap) = offline(&dir, "a");
    let r = a.execute("library.import", &json!({"paths": [unread.to_string_lossy(), changed.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let [iu, ic] = ids[..] else { panic!("{r}") };
    let sha1_of = |s: &Session, id: u64| s.catalog.photo(PhotoId(id)).unwrap().sha1.clone();
    let (want_u, want_c) = (sha1_of(&a, iu).unwrap(), sha1_of(&a, ic).unwrap());
    // one never read (a Lightroom catalog import's record), one not yet hashed
    let p = a.catalog.photo(PhotoId(iu)).unwrap().clone();
    let cleared = Op::SetContent {
        id: p.id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: None,
        preview_only: None,
        preview_checked: String::new(),
    };
    for op in [cleared, Op::SetSha1 { id: PhotoId(iu), sha1: None }, Op::SetSha1 { id: PhotoId(ic), sha1: None }] {
        a.apply_system(op).unwrap();
    }
    let la = a.device_sync.lib.as_mut().unwrap();
    la.replica.start_group("g", lcc_sync::Mode::Catalogue, Some(ap.device_id.clone()), &ap.name, super::now_ms()).unwrap();
    let scan = |s: &mut Session| {
        let mut l = s.device_sync.lib.take().unwrap();
        super::catalog::index(s, &mut l);
        super::catalog::register_all(s, &mut l);
        s.device_sync.lib = Some(l);
    };
    let rescan = |s: &mut Session| {
        let mut l = s.device_sync.lib.take().unwrap();
        super::catalog::scan(s, &mut l);
        s.device_sync.lib = Some(l);
    };
    let indexed = |s: &Session, id: u64| s.device_sync.lib.as_ref().unwrap().ids.get(&PhotoId(id)).cloned();
    scan(&mut a);
    rescan(&mut a);
    assert_eq!(indexed(&a, iu), None, "a never-read photo has no key");
    let content_key = indexed(&a, ic).expect("an unhashed photo is known by its content hash");
    assert!(!content_key.starts_with("sha1:"), "{content_key}");
    // what the replica holds for it (its record, as a shared collection's photo has one)
    let replica = &mut a.device_sync.lib.as_mut().unwrap().replica;
    replica.local_photo(&content_key, &[("rating", 2, false)], lcc_sync::Depth::Full, super::now_ms());

    a.execute("library.readOriginals", &json!({})).unwrap();
    assert_eq!(sha1_of(&a, iu).as_deref(), Some(want_u.as_str()), "read-originals keeps the probe's SHA-1");
    rescan(&mut a);
    assert_eq!(indexed(&a, iu), Some(format!("sha1:{want_u}")));

    let undo = a.undo.len();
    let r = a.execute("photo.reload", &json!({"ids": [ic]})).unwrap();
    assert_eq!(r["reloaded"], json!([]), "only the SHA-1 is new: the photo is not reported reloaded: {r}");
    assert_eq!(a.undo.len(), undo, "a SHA-1 alone is no undo step");
    assert_eq!(sha1_of(&a, ic).as_deref(), Some(want_c.as_str()));
    rescan(&mut a);
    assert_eq!(indexed(&a, ic), Some(format!("sha1:{want_c}")), "moved from its content key");
    let lib = a.device_sync.lib.as_ref().unwrap();
    assert!(!lib.replica.photos.contains_key(&content_key), "nothing is left under the old key");
    assert!(lib.replica.photos.contains_key(&format!("sha1:{want_c}")), "its record moved to the new key");
    assert_eq!(lib.alias.get(&content_key), Some(&format!("sha1:{want_c}")), "other devices' content key still finds it");

    // the SHA-1 cleared, as undoing a Relink or a Vignetting Calibration that recorded it does
    a.apply_system(Op::SetSha1 { id: PhotoId(ic), sha1: None }).unwrap();
    rescan(&mut a);
    assert_eq!(indexed(&a, ic), Some(content_key.clone()), "the photo is known by its content hash again");
    let lib = a.device_sync.lib.as_ref().unwrap();
    assert!(lib.replica.photos.contains_key(&content_key), "what the replica holds for it moved back");
    assert!(!lib.replica.photos.contains_key(&format!("sha1:{want_c}")), "nothing is left under the SHA-1 key");
    assert_eq!(super::catalog::local_key(lib, &format!("sha1:{want_c}")), content_key, "another device's SHA-1 key still finds it");
}

/// The leading device (lower id, e.g. a phone) joins a keeper whose collection is several batches long, all queued to
/// send again after the take: one exchange moves every batch. (The leader once never acked a batch whose `upto` hadn't
/// moved, so the keeper resent the first batch and each exchange moved one.)
#[test]
fn one_exchange_moves_a_queue_of_resent_items_longer_than_a_batch() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-resend-queue");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let count = lcc_sync::proto::MAX_ITEMS + 50;
    let paths: Vec<String> = (0..count)
        .map(|i| {
            let p = dir.join(format!("src/p{i}.png"));
            write_png(&p, i);
            p.to_string_lossy().into_owned()
        })
        .collect();
    let port = 23000 + (std::process::id() % 8000) as u16;
    let (mut x, mut y) = (session(&dir, "x", port), session(&dir, "y", port));
    pair_up(&mut x, &mut y);
    // (the lower id starts the exchanges and leads their rounds)
    let (mut keeper, mut phone) = if device_id(&mut x) < device_id(&mut y) { (y, x) } else { (x, y) };
    let ids: Vec<u64> = keeper.execute("library.import", &json!({"paths": paths})).unwrap()["imported"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_u64)
        .collect();
    assert_eq!(ids.len(), count);
    let trip = keeper.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    keeper.selection = crate::Selection::single(lcc_catalog::PhotoId(ids[0]));
    keeper.execute("album.addPhotos", &json!({"id": trip, "ids": ids})).unwrap();
    let (keeper_id, phone_id) = (device_id(&mut keeper), device_id(&mut phone));
    keeper.execute("sync.setup", &json!({"device": phone_id, "mode": "collections"})).unwrap();
    keeper.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    tick_until(&mut [&mut keeper, &mut phone], "the invitation", |all| status(all[1])["offers"].as_array().is_some_and(|o| !o.is_empty()));
    phone.execute("sync.answer", &json!({"device": keeper_id, "accept": true})).unwrap();
    tick_until(&mut [&mut keeper, &mut phone], "the phone to see Trip", |all| collection(&status(all[1]), "Trip").is_some());
    let cid = collection(&status(&mut phone), "Trip").unwrap()["id"].clone();
    phone.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();

    // the most records the phone took in one exchange, as the status shows it once the exchange ends
    let most = std::cell::Cell::new(0u64);
    tick_until(&mut [&mut keeper, &mut phone], "every photo at the phone", |all| {
        let link = status(all[1])["links"][&keeper_id].clone();
        most.set(most.get().max(link["received"].as_u64().unwrap_or(0)));
        all[1].catalog.photos().count() == count && link["running"] == false
    });
    assert!(most.get() > lcc_sync::proto::MAX_ITEMS as u64, "one exchange took only {} records: more than a batch's worth is queued", most.get());
}

/// One whole exchange between two sessions over a connection, led by `a`, each session answering its own thread as
/// `sync.tick` does. Returns what each side's status says of it.
fn exchange(a: &mut Session, ap: &lcc_peer::Peer, b: &mut Session, bp: &lcc_peer::Peer) -> (super::Link, super::Link) {
    let hubs = two_hubs();
    exchange_on(&hubs, a, ap, b, bp, |_, job| Some(job))
}

type Hubs = [std::sync::Arc<super::Hub>; 2];

fn two_hubs() -> Hubs {
    [std::sync::Arc::new(hub(None)), std::sync::Arc::new(hub(None))]
}

/// [`exchange`] on hubs that are kept from one to the next. `meet` sees each job before the session of its side (0: `a`,
/// 1: `b`) answers it; one it keeps is never answered, as by an app that is busy.
fn exchange_on(
    hubs: &Hubs,
    a: &mut Session,
    ap: &lcc_peer::Peer,
    b: &mut Session,
    bp: &lcc_peer::Peer,
    mut meet: impl FnMut(usize, super::Job) -> Option<super::Job>,
) -> (super::Link, super::Link) {
    use super::wire::{answer, tests as wire};
    let (ca, cb) = wire::channels();
    let [ha, hb] = hubs;
    // (as `sync.tick` does before it starts the thread that leads)
    super::lock(&ha.links).entry(bp.device_id.clone()).or_default().running = true;
    let (h, p) = (ha.clone(), bp.clone());
    let leading = std::thread::spawn(move || wire::lead_over(&h, &p, ca));
    let (h, p) = (hb.clone(), ap.clone());
    let following = std::thread::spawn(move || answer(&h, p, cb));
    let t = Instant::now();
    loop {
        // (looked at first: what a thread asked last is still answered)
        let done = leading.is_finished() && following.is_finished();
        for (side, (s, h)) in [(&mut *a, ha), (&mut *b, hb)].into_iter().enumerate() {
            let jobs = std::mem::take(&mut *super::lock(&h.jobs));
            for job in jobs {
                if let Some(job) = meet(side, job) {
                    super::answer_job(s, h, job);
                }
            }
        }
        if done {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "the exchange doesn't end");
        std::thread::sleep(Duration::from_millis(2));
    }
    leading.join().unwrap();
    following.join().unwrap();
    (link(ha, bp), link(hb, ap))
}

fn link(h: &super::Hub, peer: &lcc_peer::Peer) -> super::Link {
    super::lock(&h.links).get(&peer.device_id).cloned().unwrap()
}

/// `b`'s app stops answering once both have said hello, before it takes any records.
fn stops_answering(side: usize, job: super::Job) -> Option<super::Job> {
    (side == 0 || !matches!(job, super::Job::Apply { .. })).then_some(job)
}

/// A change at `s` that the next exchange has to send.
fn rate(s: &mut Session, id: u64, rating: u8) {
    s.execute("photo.rate", &json!({"ids": [id], "rating": rating})).unwrap();
    let mut l = s.device_sync.lib.take().unwrap();
    assert!(super::catalog::scan(s, &mut l));
    super::touched(&mut l);
    s.device_sync.lib = Some(l);
}

/// An app that doesn't answer (it is in the background, say) cuts the exchange off on both sides: no error, and as soon
/// as the next one is past the hellos, nothing says so any more.
#[test]
fn an_interruption_is_not_an_error_and_is_over_once_the_next_exchange_is_under_way() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-interrupted");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    let (la, lb) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, stops_answering);
    for l in [&la, &lb] {
        assert_eq!((l.interrupted, l.error.as_deref(), l.running), (true, None, false), "{l:?}");
    }
    let shown = serde_json::to_value(&la).unwrap();
    assert_eq!(shown["interrupted"], true);
    assert!(shown.get("stalls").is_none());

    // (looked at when each side's session is first asked something after the hellos)
    let mut seen = [None, None];
    let (la, lb) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |side, job| {
        let past = matches!((side, &job), (0, super::Job::Prepare { .. }) | (1, super::Job::Apply { .. }));
        if past && seen[side].is_none() {
            seen[side] = Some(link(&hubs[side], if side == 0 { &bp } else { &ap }));
        }
        Some(job)
    });
    for l in seen.into_iter().map(Option::unwrap) {
        assert_eq!((l.interrupted, l.error.as_deref(), l.running), (false, None, true), "{l:?}");
    }
    assert!(!la.interrupted && !lb.interrupted);
}

/// `b`'s app doesn't even say hello.
fn no_hello(side: usize, job: super::Job) -> Option<super::Job> {
    (side == 0 || !matches!(job, super::Job::Hello { .. })).then_some(job)
}

/// A phone in a pocket: cut off, then not listening at all. Paused at first, then simply away with its last sync; never
/// an error on either side, and however long it was away, being cut off once more is no error either.
#[test]
fn a_device_that_stops_listening_is_paused_and_then_away_without_an_error() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-pocket");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    let synced = la.last;
    assert!(synced > 0 && la.error.is_none(), "{la:?}");
    for first in [true, false] {
        // (the first time round it is cut off mid-exchange first; the second it just isn't there after a sync)
        if first {
            let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, stops_answering);
            assert!(la.interrupted && la.error.is_none(), "{la:?}");
        } else {
            exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
        }
        for n in 1..=12 {
            let (la, lb) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, no_hello);
            assert_eq!((la.interrupted, la.error.as_deref()), (n < 10, None), "{n}: {la:?}");
            assert!(lb.error.is_none(), "{n}: {lb:?}");
            assert!(la.last >= synced, "{n}: {la:?}");
        }
        let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, stops_answering);
        assert!(la.interrupted && la.error.is_none(), "{la:?}");
    }
}

/// Still shown as online when the tries are used up, a device is there and can't be reached: the reason is the error.
#[test]
fn a_device_that_is_online_and_cannot_be_reached_says_why() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-unreached");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    let online = std::collections::HashSet::from([bp.device_id.clone()]);
    let shown = |on: &std::collections::HashSet<String>| super::shown_links(&super::lock(&hubs[0].links), on)[bp.device_id.as_str()].clone();
    for n in 1..=10 {
        super::wire::tests::not_reached(&hubs[0], &bp.device_id, "connection refused");
        assert_eq!(shown(&online)["error"].is_string(), n == 10, "{n}: {}", shown(&online));
    }
    assert_eq!(shown(&online)["error"], "connection refused");
    assert_eq!(shown(&online)["unheard"], 10, "the page tells paused from reconnecting by it");
    assert!(shown(&Default::default())["error"].is_null(), "offline, it is only away");
    // (connected, and nothing said: the other app is in the background)
    exchange_on(&hubs, &mut a, &ap, &mut b, &bp, no_hello);
    assert!(shown(&online)["error"].is_null(), "{}", shown(&online));
    exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    assert!(shown(&online)["error"].is_null(), "{}", shown(&online));
}

/// Tries nobody answered neither add to the interruptions nor start their count again.
#[test]
fn an_unanswered_try_does_not_start_the_count_of_interruptions_again() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-stalls-unheard");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    for unanswered in [false, true] {
        let meet = if unanswered { no_hello } else { stops_answering };
        let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, meet);
        assert!(la.interrupted && la.error.is_none(), "{la:?}");
    }
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, stops_answering);
    assert!(la.interrupted && la.error.is_none(), "{la:?}");
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, stops_answering);
    assert!(!la.interrupted && la.error.is_some(), "the third with nothing moved: {la:?}");
}

/// A note of a file that didn't come doesn't make an error of the app going to the background after it.
#[test]
fn a_file_that_did_not_come_does_not_stand_in_the_way_of_paused() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-note");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    hubs[0].came_not(&bp.device_id, "k", "a.nef".into(), super::Fault::Damaged);
    let note = |l: &super::Link| l.error.as_deref().is_some_and(|e| e.contains("a.nef"));
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    assert!(note(&la), "{la:?}");
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, no_hello);
    assert!(la.interrupted && la.error.is_none(), "{la:?}");
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    assert!(!la.interrupted && note(&la), "{la:?}");
}

/// Stop Syncing forgets how the exchanges went, and a hello that finds nothing to exchange is no sync.
#[test]
fn a_device_no_longer_in_the_sync_has_no_last_sync() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-gone");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    assert!(la.last > 0, "{la:?}");
    b.execute("sync.leave", &json!({})).unwrap();
    for _ in 0..2 {
        let (la, lb) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
        assert!(la.error.is_none() && lb.error.is_none(), "{la:?} {lb:?}");
    }
    let (la, lb) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    assert_eq!((la.last, lb.last), (0, 0), "{la:?} {lb:?}");
}

/// Interrupted again and again with nothing to show for it, something is wrong: that is an error. An exchange that moved
/// anything starts the count again.
#[test]
fn interruptions_that_get_nowhere_become_an_error() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-stalls");
    let (mut a, ap, mut b, bp, ia, ..) = shared_at(&dir, "thumbnails");
    let hubs = two_hubs();
    for n in 1..=2 {
        let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, stops_answering);
        assert!(la.interrupted && la.error.is_none(), "{n}: {la:?}");
    }
    // the records go across before `a` stops answering: that one got somewhere
    rate(&mut a, ia, 3);
    let (la, lb) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |side, job| (side == 1 || !matches!(job, super::Job::Wants { .. })).then_some(job));
    assert!(la.interrupted && lb.interrupted && la.sent > 0 && lb.received > 0, "{la:?} {lb:?}");
    for n in 1..=2 {
        let (la, _) =
            exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |side, job| (side == 1 || !matches!(job, super::Job::Prepare { .. })).then_some(job));
        assert!(la.interrupted && la.error.is_none(), "{n}: {la:?}");
    }
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |side, job| (side == 1 || !matches!(job, super::Job::Prepare { .. })).then_some(job));
    assert!(!la.interrupted && la.error.as_deref().is_some_and(|e| e.contains("busy")), "{la:?}");
    let (la, _) = exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |_, job| Some(job));
    assert!(!la.interrupted && la.error.is_none(), "{la:?}");
}

/// Versions that can't sync need a person, and so does a device never heard from: both are errors.
#[test]
fn a_refusal_or_no_hello_is_still_an_error() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-refused");
    let (mut a, ap, mut b, bp, ..) = shared_at(&dir, "thumbnails");
    let (la, _) = exchange_on(&two_hubs(), &mut a, &ap, &mut b, &bp, |side, job| match job {
        super::Job::Hello { reply, .. } if side == 1 => {
            let _ = reply.send(lcc_sync::proto::Hello {
                proto: lcc_sync::proto::VERSION,
                app: "0.0.1".into(),
                name: "b".into(),
                now_ms: super::now_ms(),
                group: Some("g".into()),
                catalogue: String::new(),
                invite: None,
            });
            None
        }
        job => Some(job),
    });
    assert!(!la.interrupted && la.error.as_deref().is_some_and(|e| e.contains("0.0.1")), "{la:?}");
    // a first connection with nothing before it, to an app too busy to say hello: said on the side that tried, not on
    // the busy one
    let (la, lb) = exchange_on(&two_hubs(), &mut a, &ap, &mut b, &bp, no_hello);
    assert!(!la.interrupted && la.error.is_some(), "{la:?}");
    assert!(!lb.interrupted && lb.error.is_none(), "{lb:?}");
}

/// The counts go up while the exchange runs, on the side that leads and the side that answers, and the status says how
/// many of the photos taken have their details.
#[test]
fn the_counts_rise_while_an_exchange_runs() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-live");
    let (mut a, ap, mut b, bp, ..) = shared_n(&dir, "thumbnails", 2);
    let trip = a.catalog.albums().find(|al| al.name == "Trip").unwrap().id.0;
    a.execute("sync.allow", &json!({"album": trip, "allow": "serve"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    b.execute("sync.take", &json!({"album": b.catalog.albums().find(|al| al.name == "Trip").unwrap().id.0, "take": "fullQuality"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    let ids: Vec<u64> = a.catalog.photos().map(|p| p.id.0).collect();
    for id in ids {
        rate(&mut a, id, 4);
    }
    let hubs = two_hubs();
    let (mut sent, mut received, mut files) = (0, 0, 0);
    exchange_on(&hubs, &mut a, &ap, &mut b, &bp, |side, job| {
        let l = link(&hubs[side], if side == 0 { &bp } else { &ap });
        if l.running {
            (sent, received, files) =
                if side == 0 { (sent.max(l.sent), received, files) } else { (sent, received.max(l.received), files.max(l.files)) };
        }
        Some(job)
    });
    assert!(sent > 0 && received > 0, "records: {sent} sent, {received} received while running");
    assert_eq!(files, 2, "both originals counted before the exchange ended");
    let v = status(&mut b);
    assert_eq!(v["catalogue"]["details"], json!({"have": 2, "want": 2}), "{v}");
    assert_eq!(collection(&v, "Trip").unwrap()["details"], json!({"have": 2, "want": 2}), "{v}");
}

/// A rating written into a JPEG changes the file, not the photo: another device that lists it already takes the
/// original as it is now, under the key it always had, and knows it for what it is; the photo after it comes too, and
/// the next exchange has nothing to fetch.
#[test]
fn a_jpeg_with_metadata_written_into_it_still_reaches_another_device() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-written-jpeg");
    let (jpg, png) = (dir.join("a.jpg"), dir.join("b.png"));
    let img = lcc_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let bytes = lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap();
    std::fs::write(&jpg, &bytes).unwrap();
    write_png(&png, 2);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let ids: Vec<u64> = a.execute("library.import", &json!({"paths": [jpg.to_string_lossy(), png.to_string_lossy()]})).unwrap()["imported"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_u64)
        .collect();
    let ia = a.catalog.photos().find(|p| p.file_name == "a.jpg").unwrap().id;
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    a.selection = crate::Selection::single(ia);
    a.execute("album.addPhotos", &json!({"id": trip, "ids": ids})).unwrap();
    offline_group(&mut a, &ap, &mut b, &bp);
    a.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    let cid = a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    swap(&mut a, &ap, &mut b, &bp);
    b.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    let key = key_of(&a, ia.0).unwrap();
    let ib = *b.device_sync.lib.as_ref().unwrap().keys.get(&key).expect("b lists the photo");
    assert_eq!(b.catalog.photo(ib).unwrap().content_hash, a.catalog.photo(ia).unwrap().content_hash);

    // the file changes, the photo's key doesn't
    a.execute("photo.rate", &json!({"ids": [ia.0], "rating": 4})).unwrap();
    let r = a.execute("photo.writeMetadataToImageFiles", &json!({"ids": [ia.0], "confirm": true})).unwrap();
    assert_eq!(r["written"], 1, "{r}");
    let written = std::fs::read(&jpg).unwrap();
    assert_ne!(written, bytes);
    assert_eq!(key_of(&a, ia.0), Some(key.clone()));

    b.execute("sync.take", &json!({"collection": cid, "take": "fullSync"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    let (la, lb) = exchange(&mut a, &ap, &mut b, &bp);
    assert_eq!((la.error, lb.error, lb.files), (None, None, 2));
    assert!(b.device_sync.lib.as_ref().unwrap().wanting.is_empty(), "nothing is left to ask for");
    let pb = b.catalog.photo(ib).unwrap().clone();
    let file = |p: &lcc_catalog::Photo| match &p.source {
        lcc_catalog::Source::File { path } => std::fs::read(path).unwrap(),
        lcc_catalog::Source::Demo { .. } => panic!("a file"),
    };
    assert_eq!(file(&pb), written);
    assert_eq!(file(b.catalog.photos().find(|p| p.file_name == "b.png").unwrap()), std::fs::read(&png).unwrap());
    // one photo on both, described as the file is that each of them has
    assert_eq!((key_of(&b, ib.0), b.catalog.photos().count()), (Some(key), 2));
    let hash = lcc_preview::hash_bytes(&written).to_string();
    assert_eq!((pb.content_hash.as_deref(), pb.file_size), (Some(hash.as_str()), written.len() as u64));
    assert_eq!(a.catalog.photo(ia).unwrap().content_hash.as_deref(), Some(hash.as_str()));
    assert_eq!((pb.rating, &pb.embedded), (4, &None));
    // (a device that lists the photo by the content hash it had is still understood, also after a restart)
    let mut l = b.device_sync.lib.take().unwrap();
    super::catalog::index(&b, &mut l);
    assert_eq!(super::catalog::local_key(&l, &lcc_preview::hash_bytes(&bytes).to_string()), pb.sha1.as_ref().map(|h| format!("sha1:{h}")).unwrap());
    b.device_sync.lib = Some(l);

    let (la, lb) = exchange(&mut a, &ap, &mut b, &bp);
    assert_eq!((la.error, la.files, lb.error, lb.files), (None, 0, None, 0), "nothing is fetched twice");
    assert_eq!((a.catalog.photos().count(), b.catalog.photos().count()), (2, 2));
}

/// The original that came isn't the file the record told of: the photo and its virtual copy are described by the file
/// that is here, a duplicate's mark is kept, the key stays, and it is no undo step. A photo whose original was never
/// read is left to be read.
#[test]
fn an_original_with_other_bytes_is_described_as_it_is_and_keeps_its_key() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-other-bytes");
    let src = dir.join("x.png");
    write_png(&src, 3);
    let (mut s, _) = offline(&dir, "a");
    let id = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    s.selection = crate::Selection::single(lcc_catalog::PhotoId(id));
    s.execute("photo.virtualCopy", &json!({})).unwrap();
    assert_eq!(s.catalog.photos().count(), 2);
    let (key, undo) = (key_of(&s, id), s.undo.len());
    let id = lcc_catalog::PhotoId(id);
    let sha1 = s.catalog.photo(id).unwrap().sha1.clone();
    let (w, h) = s.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let file = super::Arrived { content: "00112233445566778899aabbccddeeff".into(), size: 5, pixels: Some((7, 5)) };
    super::catalog::original_arrived(&mut s, id, &file);
    for p in s.catalog.photos() {
        assert_eq!((p.content_hash.as_ref(), p.file_size), (Some(&file.content), 5), "{}", p.id.0);
        assert_eq!((p.width, p.height), (7, 5), "{}", p.id.0);
    }
    // a size that isn't known, or is only the recorded one turned, changes nothing
    for (n, pixels) in [None, Some((h, w))].into_iter().enumerate() {
        let p = s.catalog.photo(id).unwrap().clone();
        let op = lcc_catalog::Op::SetContent {
            id,
            width: w,
            height: h,
            file_size: 1,
            content_hash: p.content_hash.clone(),
            preview_only: None,
            preview_checked: String::new(),
        };
        s.apply_system(op).unwrap();
        let other = super::Arrived { content: format!("{n:032x}"), pixels, ..file.clone() };
        super::catalog::original_arrived(&mut s, id, &other);
        let p = s.catalog.photo(id).unwrap();
        assert_eq!((p.content_hash.as_ref(), p.width, p.height), (Some(&other.content), w, h), "{pixels:?}");
    }
    assert_eq!((key_of(&s, id.0), s.undo.len()), (key, undo));
    assert_eq!(s.catalog.photo(id).unwrap().sha1, sha1);
    for (was, is) in [(Some("aabb:dup7"), Some("00112233445566778899aabbccddeeff:dup7")), (None, None)] {
        let p = s.catalog.photo(id).unwrap().clone();
        let op = lcc_catalog::Op::SetContent {
            id,
            width: p.width,
            height: p.height,
            file_size: 1,
            content_hash: was.map(str::to_string),
            preview_only: None,
            preview_checked: String::new(),
        };
        s.apply_system(op).unwrap();
        super::catalog::original_arrived(&mut s, id, &file);
        assert_eq!(s.catalog.photo(id).unwrap().content_hash.as_deref(), is);
    }
}

fn jpeg_of(w: usize, h: usize) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(w, h, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap()
}

/// Two devices that list the one JPEG `a.jpg` (of `bytes`), whose file is at the first: (its session and pairing, the
/// other's, the photo's id at each, the shared collection). The first has hashed the original only if `hashed`.
#[allow(clippy::type_complexity)]
fn one_jpeg_on_two(
    dir: &std::path::Path,
    bytes: &[u8],
    hashed: bool,
) -> (Session, lcc_peer::Peer, Session, lcc_peer::Peer, lcc_catalog::PhotoId, lcc_catalog::PhotoId, String) {
    let jpg = dir.join("a.jpg");
    std::fs::write(&jpg, bytes).unwrap();
    let (mut a, ap) = offline(dir, "a");
    let (mut b, bp) = offline(dir, "b");
    let ia = a.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let ia = lcc_catalog::PhotoId(ia);
    if !hashed {
        a.apply_system(lcc_catalog::Op::SetSha1 { id: ia, sha1: None }).unwrap();
    }
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    a.selection = crate::Selection::single(ia);
    a.execute("album.addPhotos", &json!({"id": trip, "ids": [ia.0]})).unwrap();
    let mut l = a.device_sync.lib.take().unwrap();
    super::catalog::index(&a, &mut l);
    a.device_sync.lib = Some(l);
    offline_group(&mut a, &ap, &mut b, &bp);
    a.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    let cid = a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    swap(&mut a, &ap, &mut b, &bp);
    b.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    let key = key_of(&a, ia.0).unwrap();
    let ib = *b.device_sync.lib.as_ref().unwrap().keys.get(&key).expect("b lists the photo");
    (a, ap, b, bp, ia, ib, cid)
}

/// A photo another device listed before its original was hashed is known there by its content hash, which changes when
/// metadata is written into the file. It is told what the photo was called before, also when both apps were started
/// again meanwhile, and takes the name that stays: one photo on both, and its original comes.
#[test]
fn a_photo_known_by_its_content_hash_stays_one_photo_when_its_original_is_rewritten() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-written-unhashed");
    let bytes = jpeg_of(32, 24);
    let (mut a, ap, mut b, bp, ia, ib, cid) = one_jpeg_on_two(&dir, &bytes, false);
    let old = key_of(&b, ib.0).unwrap();
    assert_eq!((old.clone(), key_of(&a, ia.0)), (lcc_preview::hash_bytes(&bytes).to_string(), Some(old.clone())));

    // the first device hashes the original and writes into it before the other one hears of either
    let sha1 = lcc_hash::sha1_bytes(&bytes).to_hex();
    a.apply_system(lcc_catalog::Op::SetSha1 { id: ia, sha1: Some(sha1.clone()) }).unwrap();
    a.execute("photo.rate", &json!({"ids": [ia.0], "rating": 4})).unwrap();
    let r = a.execute("photo.writeMetadataToImageFiles", &json!({"ids": [ia.0], "confirm": true})).unwrap();
    assert_eq!(r["written"], 1, "{r}");
    let written = std::fs::read(dir.join("a.jpg")).unwrap();
    let mut l = a.device_sync.lib.take().unwrap();
    super::catalog::scan(&a, &mut l);
    a.device_sync.lib = Some(l);
    for s in [&mut a, &mut b] {
        let mut l = s.device_sync.lib.take().unwrap();
        super::catalog::index(s, &mut l);
        s.device_sync.lib = Some(l);
    }
    let key = format!("sha1:{sha1}");
    assert_eq!(super::catalog::local_key(a.device_sync.lib.as_ref().unwrap(), &old), key, "still known by the old name");
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!((key_of(&a, ia.0), key_of(&b, ib.0)), (Some(key.clone()), Some(key.clone())));
    assert_eq!((a.catalog.photos().count(), b.catalog.photos().count()), (1, 1), "nobody lists it twice");
    assert_eq!(b.catalog.photo(ib).unwrap().rating, 4);
    assert!(!b.device_sync.lib.as_ref().unwrap().replica.photos.contains_key(&old), "nothing is left under the old name");

    b.execute("sync.take", &json!({"collection": cid, "take": "fullSync"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    let (la, lb) = exchange(&mut a, &ap, &mut b, &bp);
    assert_eq!((la.error, lb.error, lb.files), (None, None, 1));
    let pb = b.catalog.photo(ib).unwrap().clone();
    let lcc_catalog::Source::File { path } = &pb.source else { panic!("a file") };
    assert_eq!(std::fs::read(path).unwrap(), written);
    assert_eq!((pb.sha1.as_deref(), pb.content_hash.clone()), (Some(sha1.as_str()), Some(lcc_preview::hash_bytes(&written).to_string())));
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!((key_of(&b, ib.0), a.catalog.photos().count(), b.catalog.photos().count()), (Some(key), 1, 1));
}

/// Metadata is written into an original that was not hashed yet: the photo takes the SHA-1 the file had before, so it is
/// one photo on the device that listed it by its content hash, and the back-fill gives it no other name.
#[test]
fn a_photo_written_before_it_was_hashed_keeps_the_name_of_its_original() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-written-first");
    let bytes = jpeg_of(32, 24);
    let (mut a, ap, mut b, bp, ia, ib, _) = one_jpeg_on_two(&dir, &bytes, false);
    a.execute("photo.rate", &json!({"ids": [ia.0], "rating": 4})).unwrap();
    let r = a.execute("photo.writeMetadataToImageFiles", &json!({"ids": [ia.0], "confirm": true})).unwrap();
    assert_eq!(r["written"], 1, "{r}");
    assert_ne!(std::fs::read(dir.join("a.jpg")).unwrap(), bytes);
    let key = Some(format!("sha1:{}", lcc_hash::sha1_bytes(&bytes).to_hex()));
    assert_eq!(key_of(&a, ia.0), key);
    for _ in 0..2 {
        swap(&mut a, &ap, &mut b, &bp);
        assert_eq!((key_of(&a, ia.0), key_of(&b, ib.0)), (key.clone(), key.clone()));
        assert_eq!((a.catalog.photos().count(), b.catalog.photos().count()), (1, 1));
        hash_all(&mut a);
    }
}

/// Three devices: one knows the photo by its content hash only, and hears of the hashed and rewritten original not from
/// the device that has it but from one that got the photo from there. It is told the old name all the same.
#[test]
fn a_device_told_of_a_rewritten_original_passes_its_old_name_on() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-written-three");
    let bytes = jpeg_of(32, 24);
    let (mut a, ap, mut b, bp, ia, ib, cid) = one_jpeg_on_two(&dir, &bytes, false);
    let old = key_of(&b, ib.0).unwrap();
    // a third device joins, and the second one hears of it
    let (mut c, cp) = offline(&dir, "c");
    let la = a.device_sync.lib.as_mut().unwrap();
    la.replica.invited.insert(cp.device_id.clone());
    let group = la.replica.group.clone().unwrap();
    let mut l = c.device_sync.lib.take().unwrap();
    l.replica.join_group(&group, &cp.name, super::now_ms()).unwrap();
    super::catalog::register_all(&c, &mut l);
    c.device_sync.lib = Some(l);
    swap(&mut a, &ap, &mut c, &cp);
    swap(&mut a, &ap, &mut b, &bp);
    assert!(b.device_sync.lib.as_ref().unwrap().replica.in_group_with(&cp.device_id));
    assert_eq!(c.catalog.photos().count(), 0, "it takes nothing yet");

    let sha1 = lcc_hash::sha1_bytes(&bytes).to_hex();
    a.apply_system(lcc_catalog::Op::SetSha1 { id: ia, sha1: Some(sha1.clone()) }).unwrap();
    a.execute("photo.rate", &json!({"ids": [ia.0], "rating": 4})).unwrap();
    let r = a.execute("photo.writeMetadataToImageFiles", &json!({"ids": [ia.0], "confirm": true})).unwrap();
    assert_eq!(r["written"], 1, "{r}");
    c.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    swap(&mut a, &ap, &mut c, &cp);
    let key = format!("sha1:{sha1}");
    assert_eq!(c.catalog.photos().count(), 1);
    assert_eq!(super::catalog::local_key(c.device_sync.lib.as_ref().unwrap(), &old), key, "the third device understands the old name");

    swap(&mut c, &cp, &mut b, &bp);
    assert_eq!((key_of(&b, ib.0), b.catalog.photos().count(), c.catalog.photos().count()), (Some(key.clone()), 1, 1));
    assert_eq!(b.catalog.photo(ib).unwrap().rating, 4);
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!((key_of(&a, ia.0), a.catalog.photos().count(), b.catalog.photos().count()), (Some(key), 1, 1));
}

/// The old name another device tells of a photo that is known here already is kept once, and only if it can be one.
#[test]
fn an_old_name_told_later_is_kept() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-old-name");
    let bytes = jpeg_of(32, 24);
    let (_a, ap, mut b, _bp, _ia, ib, _cid) = one_jpeg_on_two(&dir, &bytes, true);
    let key = key_of(&b, ib.0).unwrap();
    let hash = lcc_preview::hash_bytes(&bytes).to_string();
    let content = hash.as_str();
    for (told, kept) in [
        (json!(null), content),
        (json!(5), content),
        (json!(""), content),
        (json!("k".repeat(200)), content),
        (json!("sha1:a9993e364706816aba3e25717850c26c9cd0d89d"), content),
        (json!("aa11"), "aa11"),
        (json!("bb22"), "aa11"),
    ] {
        let info = json!({"was": told});
        let batch = lcc_sync::proto::Batch {
            items: vec![lcc_sync::replica::Item::Photo { key: key.clone(), info, fields: Default::default(), here: Default::default() }],
            upto: 1,
            more: false,
            ..Default::default()
        };
        let mut l = b.device_sync.lib.take().unwrap();
        super::catalog::apply(&mut b, &mut l, &ap, &batch).unwrap();
        assert_eq!(l.replica.photos.get(&key).and_then(|e| e.was.as_deref()), Some(kept), "{told}");
        assert_eq!(super::catalog::local_key(&l, kept), key, "{told}");
        b.device_sync.lib = Some(l);
    }
    assert_eq!(b.catalog.photos().count(), 1);
}

/// A JPEG another program saved in another size, reloaded on the device that has it: one that listed it before gets the
/// file and records the size it has now.
#[test]
fn an_original_of_another_size_is_recorded_with_its_size() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-cropped");
    let (mut a, ap, mut b, bp, ia, ib, cid) = one_jpeg_on_two(&dir, &jpeg_of(32, 24), true);
    let size = |s: &Session, id: lcc_catalog::PhotoId| s.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    assert_eq!(size(&b, ib), (32, 24));
    let cropped = jpeg_of(20, 10);
    std::fs::write(dir.join("a.jpg"), &cropped).unwrap();
    a.execute("photo.reload", &json!({"ids": [ia.0]})).unwrap();
    assert_eq!(size(&a, ia), (20, 10));
    b.execute("sync.take", &json!({"collection": cid, "take": "fullSync"})).unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!(size(&b, ib), (32, 24), "the record does not travel again");
    let (la, lb) = exchange(&mut a, &ap, &mut b, &bp);
    assert_eq!((la.error, lb.error, lb.files), (None, None, 1));
    let p = b.catalog.photo(ib).unwrap();
    assert_eq!((size(&b, ib), p.file_size), ((20, 10), cropped.len() as u64));
    assert_eq!(p.content_hash, a.catalog.photo(ia).unwrap().content_hash);
}

/// What a photo's file last said of its metadata is about the file on this device: it isn't sent with the photo, and
/// isn't taken over from a device that sends it.
#[test]
fn the_embedded_metadata_baseline_stays_on_its_device() {
    let source = lcc_catalog::Source::File { path: "/x/a.jpg".into() };
    let mut p = lcc_catalog::Photo::new(lcc_catalog::PhotoId(1), source, "a.jpg", "JPEG", 10, 10, "2026-12-30T00:00:00Z");
    p.embedded = Some(lcc_catalog::EmbeddedStamp { catalog: vec![1; 10], file: vec![2; 10], ..Default::default() });
    let info = super::record::info(&p);
    assert!(info["file_name"] == "a.jpg" && info["embedded"].is_null(), "{info}");
    let whole = serde_json::to_value(&p).unwrap();
    assert!(whole["embedded"].is_object(), "{whole}");
    let key = "sha1:a9993e364706816aba3e25717850c26c9cd0d89d";
    let q = super::record::photo_from(&whole, key, lcc_catalog::PhotoId(2), "/y/a.jpg", "2026-12-30T00:00:00Z").unwrap();
    assert_eq!((q.file_name.as_str(), q.embedded), ("a.jpg", None));
}

/// What an original was before metadata was written into it goes with the photo (its previews are named by it), unless
/// what another device says of it is no content hash.
#[test]
fn what_an_original_was_before_a_write_is_told_to_other_devices() {
    let source = lcc_catalog::Source::File { path: "/x/a.jpg".into() };
    let mut p = lcc_catalog::Photo::new(lcc_catalog::PhotoId(1), source, "a.jpg", "JPEG", 10, 10, "2026-12-30T00:00:00Z");
    p.content_hash = Some("written".into());
    let key = "sha1:a9993e364706816aba3e25717850c26c9cd0d89d";
    for (from, named) in [("first".to_string(), "first"), ("x".repeat(500), "written"), ("fi\nrst".into(), "written")] {
        p.rewritten = Some(Box::new(lcc_catalog::Rewritten { from, to: "written".into() }));
        let q = super::record::photo_from(&super::record::info(&p), key, lcc_catalog::PhotoId(2), "/y/a.jpg", "2026-12-30T00:00:00Z").unwrap();
        assert_eq!(q.first_content_hash().as_deref(), Some(named));
    }
}

/// A photo from another device is named by its file name when free, else with part of its key: also when a photo
/// adopted earlier in the same batch, or an existing file, took the name.
#[test]
fn synced_names_avoid_files_taken_by_earlier_photos_of_the_batch_and_by_files_there() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-synced-names");
    let (s, _) = offline(&dir, "a");
    let lib = s.device_sync.lib.as_ref().unwrap();
    let mut listed = None;
    let first = super::catalog::synced_path(&s, lib, &mut listed, "IMG.jpg", "sha1:aaaa-bbbb");
    assert_eq!(first, lib.dir.join("Synced").join("IMG.jpg"));
    // (adopting it lists its path, as `adopt` does once the photo is in the catalogue)
    listed.get_or_insert_with(Default::default).insert(first.clone());
    let second = super::catalog::synced_path(&s, lib, &mut listed, "IMG.jpg", "sha1:aaaa-bbbb");
    assert_eq!(second, lib.dir.join("Synced").join("IMG-sha1aaaa.jpg"));
    // a file already there
    std::fs::create_dir_all(lib.dir.join("Synced")).unwrap();
    std::fs::write(lib.dir.join("Synced").join("other"), b"x").unwrap();
    let third = super::catalog::synced_path(&s, lib, &mut listed, "other", "key1");
    assert_eq!(third, lib.dir.join("Synced").join("other-key1"));
    // a name another system allows is no reason for the file never to come
    let odd = super::catalog::synced_path(&s, lib, &mut listed, "what?.jpg", "key2");
    assert_eq!(odd, lib.dir.join("Synced").join(if cfg!(windows) { "what-.jpg" } else { "what?.jpg" }));
}

fn hub(waker: Option<super::Waker>) -> super::Hub {
    super::Hub::new("me".into(), crate::activity::Activity::default(), waker)
}

/// A job queued from an exchange thread calls the app's waker and marks jobs pending until the tick takes them; with
/// no waker (headless) it only marks.
#[test]
fn a_queued_job_wakes_the_app_and_stays_pending_until_the_tick() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc::channel};
    let woken = Arc::new(AtomicUsize::new(0));
    let w = woken.clone();
    let h = Arc::new(hub(Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }))));
    assert!(!h.pending.load(Ordering::SeqCst));
    let h2 = h.clone();
    std::thread::spawn(move || {
        let (tx, _rx) = channel();
        h2.ask(super::Job::Hello { peer: "p".into(), reply: tx });
    })
    .join()
    .unwrap();
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert!(h.pending.load(Ordering::SeqCst));
    assert_eq!(super::lock(&h.jobs).len(), 1);

    // no waker: the old behaviour (the job waits for the tick), and nothing panics
    let quiet = hub(None);
    let (tx, _rx) = channel();
    quiet.ask(super::Job::Hello { peer: "p".into(), reply: tx });
    assert!(quiet.pending.load(Ordering::SeqCst));
    assert_eq!(super::lock(&quiet.jobs).len(), 1);
}

/// The waker registered on the state reaches a hub started later; `jobs_pending` follows the hub; `sync.tick` (no
/// service) leaves a hubless state not pending.
#[test]
fn the_state_hands_its_waker_to_the_hub_and_reports_pending_jobs() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc::channel};
    let woken = Arc::new(AtomicUsize::new(0));
    let w = woken.clone();
    let mut st = super::State::default();
    assert!(!st.jobs_pending());
    st.set_waker(Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    let h = Arc::new(super::Hub::new("me".into(), crate::activity::Activity::default(), st.waker.clone()));
    st.hub = Some(h.clone());
    assert!(!st.jobs_pending());
    let (tx, _rx) = channel();
    h.ask(super::Job::Hello { peer: "p".into(), reply: tx });
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert!(st.jobs_pending());
    // replaced on a running hub
    st.set_waker(None);
    let (tx, _rx) = channel();
    h.ask(super::Job::Hello { peer: "p".into(), reply: tx });
    assert_eq!(woken.load(Ordering::SeqCst), 1, "a removed waker is not called");
}

/// A thumbnail or smart preview at `path`, as `catalog::locate` answers.
fn proxy_at(path: &std::path::Path) -> super::Here {
    super::Here { path: path.to_path_buf(), content: None }
}

/// `a` owns a collection holding one photo and allows previews; `b` takes it at `take`. Returns
/// the photo's id at `a`, its key, and the photo's id at `b` once `b` lists it.
fn shared_at(dir: &std::path::Path, take: &str) -> (Session, lcc_peer::Peer, Session, lcc_peer::Peer, u64, String, lcc_catalog::PhotoId) {
    shared_n(dir, take, 1)
}

/// A device that takes Thumbnails asks for each photo's thumbnail into its Thumbnails folder; the
/// device with the original serves the one it has (and nothing deeper than what was taken); once it
/// arrives the photo holds only a thumbnail, shown as `T` and counted at the thumbnail level.
#[test]
fn a_device_that_takes_thumbnails_asks_for_them_and_holds_them() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-thumbs");
    let (mut a, _ap, mut b, bp, ia, key, ib) = shared_at(&dir, "thumbnails");
    let a_id = a.device_sync.lib.as_ref().unwrap().replica.device.clone();
    assert!(!b.sync_thumbnail_only(ib), "nothing is here yet");
    let wants = {
        let mut l = b.device_sync.lib.take().unwrap();
        let w = super::catalog::wants(&b, &mut l, &a_id);
        b.device_sync.lib = Some(l);
        w
    };
    assert_eq!(wants.len(), 1);
    let pb = b.catalog.photo(ib).unwrap().clone();
    assert_eq!(wants[0].depth, lcc_sync::Depth::Thumb);
    assert_eq!(wants[0].dest, crate::smart::sharded_file_path(&crate::smart::thumb_dir(&b.device_sync.lib.as_ref().unwrap().dir), &pb));
    // the keeper has it built (as its builder does)
    let pa = a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().clone();
    let thumb = crate::smart::sharded_file_path(a.media.thumb_dir.as_ref().unwrap(), &pa);
    std::fs::create_dir_all(thumb.parent().unwrap()).unwrap();
    std::fs::write(&thumb, crate::smart::encode_as(&lcc_scenes::demo_library()[0].render(64, 40), None, &crate::smart::THUMB).unwrap()).unwrap();
    let found = {
        let mut l = a.device_sync.lib.take().unwrap();
        let f =
            super::catalog::locate(&mut a, &mut l, &bp.device_id, &[(key.clone(), lcc_sync::Depth::Thumb), (key.clone(), lcc_sync::Depth::Preview)]);
        a.device_sync.lib = Some(l);
        f
    };
    assert_eq!(found[0], Ok(proxy_at(&thumb)));
    // (a preview is for a photo the device opened: asked for, it is made now and sent; see the opening test)
    assert_eq!(found[1], Err(true), "a device that takes thumbnails may be sent a preview, not the original");
    // it arrives at B
    std::fs::create_dir_all(wants[0].dest.parent().unwrap()).unwrap();
    std::fs::copy(&thumb, &wants[0].dest).unwrap();
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(&mut b, &h, super::Job::Got { key: key.clone(), depth: lcc_sync::Depth::Thumb, original: None });
    assert!(b.sync_thumbnail_only(ib));
    assert!(b.device_sync.lib.as_ref().unwrap().wanting.is_empty(), "a thumbnail is all it takes");
    assert_eq!(b.sync_pill(ib).map(|p| p.letters()), Some("RT".into()));
    let v = status(&mut b);
    assert_eq!(v["catalogue"]["progress"], json!([{"depth": "thumb", "have": 1, "want": 1}]), "{v}");
    // and it renders from the thumbnail
    let src = b.media.source_ref(&pb, crate::media::SourceLevel::Preview).load_source().unwrap();
    assert!(src.from_proxy());
}

/// The device with the originals builds ahead what other devices take: a thumbnail for a device
/// that takes thumbnails, a smart preview for one that takes previews, so serving finds them ready;
/// planning again queues nothing. One asked for before it is built goes first and is answered
/// "later".
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_keeper_builds_what_other_devices_take_before_they_ask() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-prebuild");
    let (mut a, _ap, _b, bp, ia, key, _ib) = shared_at(&dir, "thumbnails");
    let pa = a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().clone();
    let thumb = crate::smart::sharded_file_path(a.media.thumb_dir.as_ref().unwrap(), &pa);
    let smart = crate::smart::sharded_file_path(a.media.smart_dir.as_ref().unwrap(), &pa);
    let mut l = a.device_sync.lib.take().unwrap();
    assert_eq!(super::build::plan(&mut a, &mut l), (1, false), "the one photo B takes");
    let b = l.builder.clone().unwrap();
    assert!(b.wait_idle(Duration::from_secs(60)));
    assert!(crate::smart::is_current(&thumb, false), "its thumbnail is built");
    assert!(!smart.exists(), "no smart preview: nobody takes previews");
    assert_eq!(super::build::plan(&mut a, &mut l), (0, false), "built: planning again queues nothing");
    let found = super::catalog::locate(&mut a, &mut l, &bp.device_id, &[(key.clone(), lcc_sync::Depth::Thumb)]);
    assert_eq!(found, vec![Ok(proxy_at(&thumb))]);
    // B moves up to previews: asked before the plan gets to it, it is built first
    l.replica.collections.values_mut().for_each(|e| {
        e.c.takes.insert(
            bp.device_id.clone(),
            lcc_sync::clock::Lww::new(lcc_sync::Take::Previews, lcc_sync::clock::Stamp { t: u64::MAX / 2, c: 0, d: 0 }),
        );
    });
    let found = super::catalog::locate(&mut a, &mut l, &bp.device_id, &[(key.clone(), lcc_sync::Depth::Preview)]);
    assert_eq!(found, vec![Err(true)], "being made: ask again");
    assert!(b.wait_idle(Duration::from_secs(60)));
    let found = super::catalog::locate(&mut a, &mut l, &bp.device_id, &[(key.clone(), lcc_sync::Depth::Preview)]);
    assert_eq!(found, vec![Ok(proxy_at(&smart))]);
    assert!(crate::smart::is_current(&smart, false));
    a.device_sync.lib = Some(l);
}

/// Opening a thumbnail-only photo wants its smart preview ahead of the bulk thumbnails, whatever the
/// collection takes (the take is not touched); the keeper sends it though the device takes only
/// thumbnails; when it arrives the photo is preview-held, no longer wanted, counted as before, and
/// renders, with its edits, from the preview instead of the thumbnail (the decoded thumbnail source is
/// dropped and the render's key changes, so the open editor renders afresh).
#[test]
fn opening_a_thumbnail_only_photo_fetches_its_preview_first_and_upgrades_it() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-open");
    let (mut a, _ap, mut b, bp, ia, key, _ib) = shared_n(&dir, "thumbnails", 3);
    let a_id = a.device_sync.lib.as_ref().unwrap().replica.device.clone();
    let id_of = |b: &Session, k: &str| *b.device_sync.lib.as_ref().unwrap().keys.get(k).unwrap();
    let mut others: Vec<String> = b.device_sync.lib.as_ref().unwrap().keys.keys().filter(|k| **k != key).cloned().collect();
    others.sort();
    assert_eq!(others.len(), 2);
    // `key` and the first of the others have their thumbnail; the last is still to come
    let wants = wants_of(&mut b, &a_id);
    assert_eq!(wants.len(), 3);
    for w in wants.iter().filter(|w| w.key != others[1]) {
        deliver(&mut b, w, &proxy_bytes(64, 40, true));
    }
    let (opened, bulk) = (id_of(&b, &key), id_of(&b, &others[0]));
    assert!(b.sync_thumbnail_only(opened) && b.sync_thumbnail_only(bulk));
    assert_eq!(b.sync_preview_state(opened), Some(super::PreviewFetch::Thumbnail), "not asked for yet");
    let takes = |b: &Session| {
        let l = b.device_sync.lib.as_ref().unwrap();
        l.replica.collections.values().map(|e| (e.c.takes.clone(), e.seq)).collect::<Vec<_>>()
    };
    let before = takes(&b);

    // opened: wanted at a preview, ahead of the third photo's thumbnail; the latest first, once each
    b.sync_open(bulk);
    b.sync_open(opened);
    b.sync_open(opened);
    let l = b.device_sync.lib.as_ref().unwrap();
    assert_eq!(l.opened, vec![key.clone(), others[0].clone()]);
    assert_eq!(l.depth_wanted(&key), lcc_sync::Depth::Preview);
    assert_eq!(l.replica.depth_wanted(&key), lcc_sync::Depth::Thumb, "the collection still takes thumbnails");
    assert_eq!(takes(&b), before, "the override is not the collection's take");
    let order: Vec<(String, lcc_sync::Depth)> = wants_of(&mut b, &a_id).into_iter().map(|w| (w.key, w.depth)).collect();
    assert_eq!(
        order,
        vec![(key.clone(), lcc_sync::Depth::Preview), (others[0].clone(), lcc_sync::Depth::Preview), (others[1].clone(), lcc_sync::Depth::Thumb)],
        "opened photos' previews first (latest first), then the bulk"
    );
    assert_eq!(b.sync_preview_state(opened), Some(super::PreviewFetch::Offline), "no device is reachable");
    b.device_sync.lib.as_mut().unwrap().online = vec![a_id.clone()];
    assert_eq!(b.sync_preview_state(opened), Some(super::PreviewFetch::Fetching));
    assert!(b.device_sync.lib.as_ref().unwrap().open_pending(&a_id));

    // the keeper has it (a smart preview twice the thumbnail's size) and sends it, and never the original
    let pa = a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().clone();
    let smart = crate::smart::sharded_file_path(a.media.smart_dir.as_ref().unwrap(), &pa);
    std::fs::create_dir_all(smart.parent().unwrap()).unwrap();
    std::fs::write(&smart, proxy_bytes(128, 80, false)).unwrap();
    let found = {
        let mut l = a.device_sync.lib.take().unwrap();
        let f =
            super::catalog::locate(&mut a, &mut l, &bp.device_id, &[(key.clone(), lcc_sync::Depth::Preview), (key.clone(), lcc_sync::Depth::Full)]);
        a.device_sync.lib = Some(l);
        f
    };
    assert_eq!(found, vec![Ok(proxy_at(&smart)), Err(false)]);

    // the open photo renders from its thumbnail (its decoded source is held), with an edit made on it
    let pb = b.catalog.photo(opened).unwrap().clone();
    let thumb_src = b.media.source_ref(&pb, crate::media::SourceLevel::Preview).load_source().unwrap();
    assert!(thumb_src.from_proxy());
    assert_eq!(thumb_src.image.width, 64, "the thumbnail");
    b.media.insert_source(opened, crate::media::SourceLevel::Preview, thumb_src);
    assert!(b.media.has_source(opened, crate::media::SourceLevel::Preview));
    let mut d = (*pb.develop).clone();
    d.light.exposure = 0.5;
    b.set_develop(opened, d, "test").unwrap();
    let render_key = |b: &mut Session| b.render_job(opened, 800, 600, false, true).unwrap().key;
    let key_before = render_key(&mut b);
    // (the badge is read, and cached, while only the thumbnail is here)
    assert_eq!(b.sync_pill(opened).map(|p| p.letters()), Some("RT".into()));

    // the preview arrives
    let w = wants_of(&mut b, &a_id).into_iter().find(|w| w.key == key).expect("the opened photo is asked for");
    assert_eq!(w.depth, lcc_sync::Depth::Preview);
    assert_eq!(w.dest, crate::smart::sharded_file_path(b.media.smart_dir.as_ref().unwrap(), &pb));
    deliver(&mut b, &w, &std::fs::read(&smart).unwrap());
    let l = b.device_sync.lib.as_ref().unwrap();
    assert!(!l.opened.contains(&key) && !l.wanting.contains(&key), "held: no longer waited for");
    // the badge shows what is held, not what the collection takes, and the cached one is refreshed
    let pill = b.sync_pill(opened).unwrap();
    assert_eq!((pill.letters(), pill.depth, pill.status), ("RP".into(), lcc_sync::Depth::Preview, lcc_sync::Status::Synced));
    assert_eq!(b.sync_pill(bulk).map(|p| p.letters()), Some("RT".into()), "a photo still holding its thumbnail says so");
    assert!(!b.sync_thumbnail_only(opened));
    assert_eq!(b.sync_holds(opened), Some(lcc_sync::Depth::Preview), "kept while the previews fetched on open fit their budget");
    assert!(b.device_sync.lib.as_ref().unwrap().kept.entries.contains_key(&key), "kept as one fetched on open (the collection takes thumbnails)");
    assert_eq!(b.sync_preview_state(opened), None);
    assert!(!b.media.has_source(opened, crate::media::SourceLevel::Preview), "the thumbnail's decoded source is dropped");
    assert_ne!(render_key(&mut b), key_before, "the open editor renders afresh");
    let src = b.media.source_ref(&pb, crate::media::SourceLevel::Preview).load_source().unwrap();
    assert!(src.from_proxy());
    assert_eq!(src.image.width, 128, "from the smart preview now");
    assert_eq!(b.catalog.photo(opened).unwrap().develop.light.exposure, 0.5, "the edit is as it was");
    assert_eq!(takes(&b), before);
    // the counts are the collection's: two of its three thumbnails held (the preview is no level it takes)
    let v = status(&mut b);
    assert_eq!(v["catalogue"]["progress"], json!([{"depth": "thumb", "have": 2, "want": 3}]), "{v}");
    // not asked for again, and the bulk goes on
    let rest: Vec<(String, lcc_sync::Depth)> = wants_of(&mut b, &a_id).into_iter().map(|w| (w.key, w.depth)).collect();
    assert_eq!(rest, vec![(others[0].clone(), lcc_sync::Depth::Preview), (others[1].clone(), lcc_sync::Depth::Thumb)]);

    // offline: a device that doesn't have it is not asked again until the person opens the photo again
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(&mut b, &h, super::Job::Missing { peer: a_id.clone(), key: others[0].clone(), lacks: None });
    assert!(wants_of(&mut b, &a_id).iter().all(|w| w.key != others[0]));
    assert_eq!(b.sync_preview_state(bulk), Some(super::PreviewFetch::Offline), "the only device lacks it");
    assert!(!b.device_sync.lib.as_ref().unwrap().open_pending(&a_id));
    b.device_sync.lib.as_mut().unwrap().opened.clear();
    b.sync_open(bulk);
    assert!(b.device_sync.lib.as_ref().unwrap().open_pending(&a_id), "opened again: asked again");
    assert_eq!(b.sync_preview_state(bulk), Some(super::PreviewFetch::Fetching));
}

/// With no device reachable nothing blocks: the photo is edited on its thumbnail, the edit goes to the owner
/// as any edit does, and the request stays until the preview is held; the list is bounded, latest first.
#[test]
fn an_unanswered_preview_request_stays_pending_while_edits_go_on_and_sync_back() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-open-offline");
    let (mut a, ap, mut b, bp, ia, key, ib) = shared_at(&dir, "thumbnails");
    let a_id = a.device_sync.lib.as_ref().unwrap().replica.device.clone();
    let w = wants_of(&mut b, &a_id).remove(0);
    deliver(&mut b, &w, &proxy_bytes(64, 40, true));
    b.sync_open(ib);
    assert_eq!(b.sync_preview_state(ib), Some(super::PreviewFetch::Offline), "no peer is reachable");
    assert!(b.device_sync.lib.as_ref().unwrap().wanting.contains(&key));
    // an edit on the thumbnail is saved and reaches the owner
    let mut d = (*b.catalog.photo(ib).unwrap().develop).clone();
    d.light.exposure = 0.7;
    b.set_develop(ib, d, "test").unwrap();
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!(a.catalog.photo(lcc_catalog::PhotoId(ia)).unwrap().develop.light.exposure, 0.7);
    // still pending afterwards, and a reachable device brings the exchange forward
    let l = b.device_sync.lib.as_ref().unwrap();
    assert_eq!(l.opened, vec![key.clone()]);
    assert!(l.wanting.contains(&key));
    assert!(b.sync_thumbnail_only(ib));
    // bounded: only the latest few are kept
    let mut l = b.device_sync.lib.take().unwrap();
    for i in 0..40 {
        l.push_opened(&format!("k{i}"));
    }
    assert_eq!(l.opened.len(), super::OPENED_KEEP);
    assert_eq!(l.opened[0], "k39");
    assert!(!l.opened.contains(&key), "the oldest went");
}

/// The ids and keys of `b`'s photos, by key.
fn photos_of(b: &Session) -> Vec<(String, lcc_catalog::PhotoId)> {
    let mut v: Vec<(String, lcc_catalog::PhotoId)> = b.device_sync.lib.as_ref().unwrap().keys.iter().map(|(k, id)| (k.clone(), *id)).collect();
    v.sort();
    v
}

/// Whether `b` waits for the preview of `key` (opened, and wanted).
fn waits_for(b: &Session, key: &str) -> bool {
    let l = b.device_sync.lib.as_ref().unwrap();
    l.opened.iter().any(|k| k == key) && l.wanting.contains(key)
}

/// A thumbnail-only photo's preview is asked for once the photo has been on screen for the delay without a
/// break, or at once when it is zoomed in; one swiped past sooner is never wanted, and coming back starts the
/// wait again. A delay of 0 asks at once, as opening did before. Asking tells a fetch under way to plan again
/// (so the photo on screen doesn't wait behind the files already planned), and planning clears that.
#[test]
fn a_preview_is_asked_for_once_the_photo_lingers_or_is_zoomed() {
    use std::sync::atomic::Ordering;
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-linger");
    let (a, _ap, mut b, _bp, _ia, _key, _ib) = shared_n(&dir, "thumbnails", 4);
    let a_id = a.device_sync.lib.as_ref().unwrap().replica.device.clone();
    for w in wants_of(&mut b, &a_id) {
        deliver(&mut b, &w, &proxy_bytes(64, 40, true));
    }
    let h = std::sync::Arc::new(hub(None));
    b.device_sync.hub = Some(h.clone());
    let p = photos_of(&b);
    let after = Duration::from_secs(2);

    // on screen for less than the delay: not wanted; the app is told when to look again
    assert_eq!(b.sync_view(p[0].1, false, after, 10.0), Some(after));
    assert_eq!(b.sync_view(p[0].1, false, after, 11.5), Some(Duration::from_millis(500)));
    assert!(!waits_for(&b, &p[0].0));
    // swiped on before the delay: neither is wanted, and coming back starts the wait again
    assert_eq!(b.sync_view(p[1].1, false, after, 11.75), Some(after));
    assert_eq!(b.sync_view(p[0].1, false, after, 12.0), Some(after));
    assert!(!waits_for(&b, &p[0].0) && !waits_for(&b, &p[1].0));
    assert!(!h.replan.load(Ordering::SeqCst));

    // on screen for the delay: wanted, first, and a fetch under way plans again
    assert_eq!(b.sync_view(p[0].1, false, after, 14.0), None);
    assert!(waits_for(&b, &p[0].0));
    assert!(h.replan.load(Ordering::SeqCst));
    let (tx, rx) = std::sync::mpsc::channel();
    super::answer_job(&mut b, &h, super::Job::Wants { peer: a_id.clone(), reply: tx });
    let planned = rx.recv().unwrap();
    assert_eq!((planned[0].key.as_str(), planned[0].depth), (p[0].0.as_str(), lcc_sync::Depth::Preview), "the photo on screen first");
    assert!(!h.replan.load(Ordering::SeqCst), "planned: nothing to plan again");
    assert_eq!(b.sync_view(p[0].1, false, after, 30.0), None, "asked for already: nothing to wait for");

    // zoomed in: at once
    assert_eq!(b.sync_view(p[2].1, true, after, 30.25), None);
    assert!(waits_for(&b, &p[2].0));
    assert_eq!(b.device_sync.lib.as_ref().unwrap().opened[0], p[2].0);
    // a delay of 0: at once, as opening did before
    assert_eq!(b.sync_view(p[3].1, false, Duration::ZERO, 30.5), None);
    assert!(waits_for(&b, &p[3].0));
    assert!(!waits_for(&b, &p[1].0), "the photo swiped past is never wanted");
    let first: Vec<String> = wants_of(&mut b, &a_id).into_iter().take(3).map(|w| w.key).collect();
    assert_eq!(first, vec![p[3].0.clone(), p[2].0.clone(), p[0].0.clone()], "the latest opened first");
}

/// Previews fetched on open are kept under their budget, the least recently viewed going first: the file
/// goes and the photo holds its thumbnail again, and it is not asked for again until it is lingered on
/// again. The photo on screen stays, as does one whose edit a device hasn't confirmed and one the
/// collection's take asks for. The list survives a restart, and previews held before it existed count from
/// then, as viewed at that start.
#[test]
fn previews_fetched_on_open_are_evicted_least_recently_viewed_first() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-evict");
    let (a, _ap, mut b, _bp, _ia, _key, _ib) = shared_n(&dir, "thumbnails", 4);
    let a_id = a.device_sync.lib.as_ref().unwrap().replica.device.clone();
    for w in wants_of(&mut b, &a_id) {
        deliver(&mut b, &w, &proxy_bytes(64, 40, true));
    }
    let p = photos_of(&b);
    let preview = proxy_bytes(128, 80, false);
    let fetch = |b: &mut Session, key: &str| {
        let w = wants_of(b, &a_id).into_iter().find(|w| w.key == key && w.depth == lcc_sync::Depth::Preview).expect("asked for");
        deliver(b, &w, &preview);
    };
    for (k, id) in &p {
        b.sync_open(*id);
        fetch(&mut b, k);
    }
    let holds = |b: &Session, i: usize| b.sync_holds(p[i].1).unwrap();
    let file = |b: &Session, i: usize| crate::smart::sharded_file_path(b.media.smart_dir.as_ref().unwrap(), b.catalog.photo(p[i].1).unwrap());
    assert!((0..4).all(|i| holds(&b, i) == lcc_sync::Depth::Preview && file(&b, i).is_file()));
    assert_eq!(b.device_sync.lib.as_ref().unwrap().kept.entries.len(), 4, "each fetched on open: the collection takes thumbnails");

    // 400 MB each, viewed in the order 0, 2, 1, 3: a 900 MB budget keeps the two viewed last
    {
        let l = b.device_sync.lib.as_mut().unwrap();
        for (i, viewed) in [(0, 100), (1, 300), (2, 200), (3, 400)] {
            *l.kept.entries.get_mut(&p[i].0).unwrap() = super::kept::Entry { viewed, bytes: 400 << 20 };
        }
    }
    b.device_sync.viewing = None;
    b.set_sync_preview_keep_mb(900);
    for i in [0, 2] {
        assert_eq!(holds(&b, i), lcc_sync::Depth::Thumb, "photo {i} holds its thumbnail again");
        assert!(!file(&b, i).exists(), "photo {i}'s preview is deleted");
        assert!(b.sync_thumbnail_only(p[i].1));
    }
    for i in [1, 3] {
        assert_eq!(holds(&b, i), lcc_sync::Depth::Preview);
        assert!(file(&b, i).is_file());
    }
    assert_eq!(b.sync_previews_kept().map(|(used, budget, _)| (used, budget)), Some((800 << 20, 900 << 20)));
    // not asked for again on its own
    assert!(wants_of(&mut b, &a_id).is_empty(), "nothing is wanted beyond what the collection takes");
    assert_eq!(b.sync_preview_state(p[0].1), Some(super::PreviewFetch::Thumbnail));

    // lingered on again: asked for, and kept again
    let after = Duration::from_secs(2);
    assert!(b.sync_view(p[0].1, false, after, 60.0).is_some());
    assert!(!waits_for(&b, &p[0].0));
    assert_eq!(b.sync_view(p[0].1, false, after, 62.0), None);
    assert!(waits_for(&b, &p[0].0));
    fetch(&mut b, &p[0].0);
    assert_eq!(holds(&b, 0), lcc_sync::Depth::Preview);
    assert!(b.device_sync.lib.as_ref().unwrap().kept.entries.contains_key(&p[0].0));

    // an edit a device hasn't confirmed keeps its photo's preview, and the photo on screen stays, whatever the budget
    let mut d = (*b.catalog.photo(p[1].1).unwrap().develop).clone();
    d.light.exposure = 0.3;
    b.set_develop(p[1].1, d, "test").unwrap();
    let mut l = b.device_sync.lib.take().unwrap();
    super::catalog::scan(&b, &mut l);
    assert!(l.replica.photo_ahead(&p[1].0));
    b.device_sync.lib = Some(l);
    b.sync_view(p[3].1, false, after, 70.0);
    b.set_sync_preview_keep_mb(1);
    assert_eq!(holds(&b, 3), lcc_sync::Depth::Preview, "on screen");
    b.device_sync.viewing = None;
    b.set_sync_preview_keep_mb(2);
    assert_eq!(holds(&b, 1), lcc_sync::Depth::Preview, "its edit is still to send");
    assert_eq!(holds(&b, 0), lcc_sync::Depth::Thumb);
    assert_eq!(holds(&b, 3), lcc_sync::Depth::Thumb, "no longer on screen");

    // a preview the collection takes is never removed
    let v = status(&mut b);
    let cid = collection(&v, "Trip").unwrap()["id"].clone();
    b.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    b.set_sync_preview_keep_mb(3);
    assert_eq!(holds(&b, 1), lcc_sync::Depth::Preview);
    assert_eq!(b.sync_previews_kept().map(|(used, ..)| used), Some(0), "none is held only because it was opened");

    // back to thumbnails; at the next start the list is read back, and a preview it lacks counts as viewed then
    b.execute("sync.take", &json!({"collection": cid, "take": "thumbnails"})).unwrap();
    b.device_sync.keep_mb = 0;
    super::flush(&mut b);
    let lib_dir = b.device_sync.lib.as_ref().unwrap().dir.clone();
    let saved = super::kept::Kept::load(&lib_dir).entries;
    assert_eq!(saved, b.device_sync.lib.as_ref().unwrap().kept.entries, "written as held");
    std::fs::remove_file(lib_dir.join("sync").join("previews.json")).unwrap();
    let t0 = super::now_ms();
    b.device_sync.lib = None;
    super::ensure_lib(&mut b);
    let l = b.device_sync.lib.as_ref().unwrap();
    assert_eq!(l.kept.entries.keys().collect::<Vec<_>>(), vec![&p[1].0], "the preview held that no collection takes");
    let e = l.kept.entries[&p[1].0];
    assert!(e.viewed >= t0 && e.bytes == preview.len() as u64, "{e:?}");
}

/// What the replica in memory learned while the catalog tore is not in the library that is opened again, so it goes with
/// the catalog: kept, its next look would take what the reopened library lacks for edits made here, and send them.
#[test]
fn a_torn_catalogs_replica_is_neither_saved_nor_kept() {
    use lcc_catalog::fault::{self, Fault};
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-torn");
    let (mut a, ap) = super::testing::offline(&dir, "a");
    let (mut b, bp) = super::testing::offline(&dir, "b");
    super::testing::offline_group(&mut a, &ap, &mut b, &bp);
    let lib_dir = a.catalog_dir().unwrap().to_path_buf();
    let tear = |s: &mut Session| {
        fault::arm(Fault::PanicInApply);
        let op = lcc_catalog::Op::RemoveAlbum { id: lcc_catalog::AlbumId(1) };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.catalog.apply(op)));
        fault::disarm();
        assert!(r.is_err() && s.is_torn());
        let lib = s.device_sync.lib.as_mut().unwrap();
        lib.replica.invited.insert("told-while-torn".into());
        lib.dirty = true;
    };
    let known = |s: &Session| s.device_sync.lib.as_ref().unwrap().replica.invited.contains("told-while-torn");
    a.device_sync.lib.as_mut().unwrap().dirty = true;
    super::flush(&mut a);
    let saved = || std::fs::read(super::replica_path(&lib_dir)).unwrap();
    let before = saved();

    tear(&mut a);
    super::flush(&mut a);
    assert_eq!(saved(), before, "not saved while the catalog is torn");
    assert!(a.reopen_torn_library().is_some());
    super::ensure_lib(&mut a);
    assert!(!known(&a), "the reopened library's replica is the one on disk");
    super::flush(&mut a);

    a.dismiss_torn_notice();
    tear(&mut a);
    a.close_library().unwrap();
    a.open_library(dir.join("other-lib"), false).unwrap();
    super::ensure_lib(&mut a);
    assert_eq!(saved(), before, "nor when another library is opened after it");
}

// ── devices that reach each other only by address ────────────────────────────────────────────

/// Two devices that don't hear each other (each has its own discovery port), paired by address. `small`, the one
/// with the lower id, owns the collection Trip of one photo, which `large` takes.
struct ByAddress {
    small: Session,
    large: Session,
    small_id: String,
    large_id: String,
    /// `small`'s session name and discovery port, to start it again.
    small_at: (&'static str, u16),
    /// The photo at `small`, and at `large`.
    photo: lcc_catalog::PhotoId,
    there: lcc_catalog::PhotoId,
    collection: String,
}

fn by_address(dir: &std::path::Path, slot: u16, take: &str) -> ByAddress {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let src = dir.join("src/one.png");
    write_png(&src, 1);
    let port = 38000 + (std::process::id() % 1000) as u16 * 8 + slot * 2;
    let (mut small, mut large) = (session(dir, "a", port), session(dir, "b", port + 1));
    for s in [&mut small, &mut large] {
        s.execute("sync.find", &json!({"on": true})).unwrap();
    }
    let (mut small_id, mut large_id) = (device_id(&mut small), device_id(&mut large));
    let mut small_at = ("a", port);
    if small_id > large_id {
        std::mem::swap(&mut small, &mut large);
        std::mem::swap(&mut small_id, &mut large_id);
        small_at = ("b", port + 1);
    }
    small.execute("sync.rename", &json!({"name": "Studio"})).unwrap();
    large.execute("sync.rename", &json!({"name": "Tablet"})).unwrap();
    let small_port = status(&mut small)["port"].as_u64().unwrap();
    large.execute("sync.pairAddress", &json!({"address": format!("127.0.0.1:{small_port}")})).unwrap();
    tick_until(&mut [&mut small, &mut large], "the codes", |all| all.iter_mut().all(|s| status(s)["pairing"]["stage"] == "confirm"));
    for s in [&mut small, &mut large] {
        s.execute("sync.confirm", &json!({"accept": true})).unwrap();
    }
    tick_until(&mut [&mut small, &mut large], "both paired", |all| {
        all.iter_mut().all(|s| status(s)["paired"].as_array().is_some_and(|p| p.len() == 1))
    });
    for s in [&mut small, &mut large] {
        s.execute("sync.clearPairing", &json!({})).unwrap();
    }

    let photo = small.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let photo = lcc_catalog::PhotoId(photo);
    let trip = small.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    small.selection = crate::Selection::single(photo);
    small.execute("album.addPhotos", &json!({"id": trip, "ids": [photo.0]})).unwrap();
    small.execute("sync.setup", &json!({"device": large_id, "mode": "collections"})).unwrap();
    small.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    tick_until(&mut [&mut small, &mut large], "the invitation", |all| status(all[1])["offers"].as_array().is_some_and(|o| !o.is_empty()));
    large.execute("sync.answer", &json!({"device": small_id, "accept": true})).unwrap();
    tick_until(&mut [&mut small, &mut large], "Trip", |all| collection(&status(all[1]), "Trip").is_some());
    let collection = collection(&status(&mut large), "Trip").unwrap()["id"].as_str().unwrap().to_string();
    large.execute("sync.take", &json!({"collection": collection, "take": take})).unwrap();
    tick_until(&mut [&mut small, &mut large], "the photo and its file", |all| {
        let there = all[1].catalog.photos().next().map(|p| p.id);
        there.is_some_and(|id| all[1].sync_holds(id) >= Some(lcc_sync::pill::Depth::Preview))
    });
    let there = large.catalog.photos().next().unwrap().id;
    ByAddress { small, large, small_id, large_id, small_at, photo, there, collection }
}

/// Both are idle, and more than a minute has passed since the last change on either (what was still owed by the
/// clock is owed no more).
fn a_minute_later(a: &mut Session, b: &mut Session) {
    tick_until(&mut [&mut *a, &mut *b], "both idle", |all| {
        all.iter_mut().all(|s| status(s)["links"].as_object().is_some_and(|l| l.values().all(|d| d["running"] == false)))
    });
    for s in [a, b] {
        s.device_sync.lib.as_mut().unwrap().changed_at = None;
    }
}

impl ByAddress {
    /// `small` loses its way to `large`: only `large` can start an exchange now.
    fn only_large_reaches(&mut self) {
        self.small.execute("sync.setAddress", &json!({"device": self.large_id, "address": ""})).unwrap();
        a_minute_later(&mut self.small, &mut self.large);
    }
}

/// The device with the lower id can't reach the other: its changes still arrive, the other looks in.
#[test]
fn a_change_on_a_device_that_cannot_reach_the_other_arrives() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-one-way-change");
    let mut p = by_address(&dir, 0, "previews");
    p.only_large_reaches();
    p.small.execute("photo.rate", &json!({"ids": [p.photo.0], "rating": 5})).unwrap();
    let there = p.there;
    tick_until(&mut [&mut p.small, &mut p.large], "the rating", |all| all[1].catalog.photo(there).unwrap().rating == 5);
}

/// An exchange was cut off with a file still wanted, long ago: the device that alone can reach the other carries
/// on by itself.
#[test]
fn a_cut_off_exchange_carries_on_when_only_the_higher_id_can_reach_the_other() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-one-way-cut");
    let mut p = by_address(&dir, 1, "previews");
    p.only_large_reaches();
    let original = match &p.large.catalog.photo(p.there).unwrap().source {
        lcc_catalog::Source::File { path } => std::path::PathBuf::from(path),
        other => panic!("a file: {other:?}"),
    };
    assert!(!original.is_file());
    p.large.execute("sync.take", &json!({"collection": p.collection, "take": "fullQuality"})).unwrap();
    // as after an exchange that was tried and broke off, more than a minute ago
    let hub = p.large.device_sync.hub.clone().unwrap();
    super::lock(&hub.tried).insert(p.small_id.clone(), Instant::now());
    p.large.device_sync.lib.as_mut().unwrap().changed_at = None;
    tick_until(&mut [&mut p.small, &mut p.large], "the original", |_| original.is_file());
}

/// Both reach each other by address and start at once: both changes arrive and neither shows an error.
#[test]
fn two_devices_reaching_each_other_by_address_start_at_once_without_an_error() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-both-ways");
    let mut p = by_address(&dir, 2, "previews");
    a_minute_later(&mut p.small, &mut p.large);
    let (photo, there) = (p.photo, p.there);
    p.small.execute("photo.rate", &json!({"ids": [photo.0], "rating": 5})).unwrap();
    let mut d = (*p.large.catalog.photo(there).unwrap().develop).clone();
    d.light.exposure = 0.5;
    p.large.set_develop(there, d, "test").unwrap();
    for s in [&mut p.small, &mut p.large] {
        super::sync_now(s);
    }
    tick_until(&mut [&mut p.small, &mut p.large], "both changes", |all| {
        all[1].catalog.photo(there).unwrap().rating == 5 && all[0].catalog.photo(photo).unwrap().develop.light.exposure == 0.5
    });
    a_minute_later(&mut p.small, &mut p.large);
    for s in [&mut p.small, &mut p.large] {
        let v = status(s);
        assert!(v["links"].as_object().unwrap().values().all(|l| l["error"].is_null()), "{v}");
    }
}

/// Back after a gap in the ticks, a saved address is tried and the exchange made at once, not when next due.
#[test]
fn after_a_gap_in_the_ticks_the_address_is_tried_and_the_exchange_made_at_once() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-gap");
    let mut p = by_address(&dir, 3, "previews");
    p.only_large_reaches();
    // nothing is due for hours by the clock
    p.large.device_sync.exchange_every = Some(Duration::from_secs(3600));
    let hub = p.large.device_sync.hub.clone().unwrap();
    super::lock(&hub.tried).insert(p.small_id.clone(), Instant::now());

    // the other device goes away, and a check finds that out
    let (name, port) = p.small_at;
    // (as the app does when it is closed)
    super::flush(&mut p.small);
    drop(p.small);
    p.large.device_sync.service.as_ref().unwrap().check_addresses_now();
    tick_until(&mut [&mut p.large], "it to be offline", |all| status(all[0])["paired"][0]["online"] == false);
    // it comes back, with a change
    let mut small = session(&dir, name, port);
    small.execute("sync.start", &json!({})).unwrap();
    small.execute("sync.tick", &json!({})).unwrap();
    small.execute("photo.rate", &json!({"ids": [p.photo.0], "rating": 5})).unwrap();

    p.large.device_sync.ticked = Some((Instant::now(), std::time::SystemTime::now() - Duration::from_secs(30)));
    let (t, there) = (Instant::now(), p.there);
    tick_until(&mut [&mut small, &mut p.large], "the rating", |all| all[1].catalog.photo(there).unwrap().rating == 5);
    // (the next check by the clock is a minute after the last)
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
}

/// What is chosen for everything from a device is applied to the collections it has, and to one it allows later.
#[test]
fn a_collection_allowed_later_is_taken_as_everything_from_its_device_is() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-everything");
    let port = 35000 + (std::process::id() % 2000) as u16;
    let (mut a, mut b) = (session(&dir, "a", port), session(&dir, "b", port));
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    pair_up(&mut a, &mut b);
    let (a_id, b_id) = (device_id(&mut a), device_id(&mut b));
    a.execute("sync.setup", &json!({"device": b_id, "mode": "collections"})).unwrap();
    a.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    tick_until(&mut [&mut a, &mut b], "the invitation", |all| status(all[1])["offers"].as_array().is_some_and(|o| !o.is_empty()));
    b.execute("sync.answer", &json!({"device": a_id, "accept": true})).unwrap();
    tick_until(&mut [&mut a, &mut b], "b to see Trip", |all| collection(&status(all[1]), "Trip").is_some());
    let v = b.execute("sync.take", &json!({"from": a_id, "take": "previews"})).unwrap();
    assert_eq!(v["catalogue"]["everything"][a_id.as_str()], "previews", "{v}");
    assert_eq!(collection(&v, "Trip").unwrap()["take"], "previews", "{v}");
    assert_eq!((&v["catalogue"]["everythingChosen"], &collection(&v, "Trip").unwrap()["byHand"]), (&json!([a_id]), &json!(false)), "{v}");
    let cid = collection(&v, "Trip").unwrap()["id"].clone();
    let v = b.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    assert_eq!(collection(&v, "Trip").unwrap()["byHand"], true, "{v}");
    let v = b.execute("sync.take", &json!({"collection": cid, "same": true})).unwrap();
    assert_eq!(collection(&v, "Trip").unwrap()["byHand"], false, "{v}");
    let later = a.execute("album.create", &json!({"name": "Later"})).unwrap()["id"].as_u64().unwrap();
    a.execute("sync.allow", &json!({"album": later, "allow": "serve"})).unwrap();
    tick_until(&mut [&mut a, &mut b], "b to take Later", |all| collection(&status(all[1]), "Later").is_some_and(|c| c["take"] == "previews"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ── files the other device can't supply ──────────────────────────────────────────────────────

/// An exchange in which `a` answers for each file `b` asks for as `answer` says (`None`: as it really is; `Some(later)`:
/// not here).
fn exchange_lacking(
    hubs: &Hubs,
    a: &mut Session,
    ap: &lcc_peer::Peer,
    b: &mut Session,
    bp: &lcc_peer::Peer,
    answer: impl Fn(&str) -> Option<bool>,
) -> Vec<String> {
    let mut asked = Vec::new();
    exchange_on(hubs, a, ap, b, bp, |side, job| match job {
        super::Job::Locate { wants, reply, peer } if side == 0 => {
            asked.extend(wants.iter().map(|w| w.0.clone()));
            let answers: Vec<_> = wants.iter().map(|w| answer(&w.0)).collect();
            if answers.iter().any(Option::is_none) {
                return Some(super::Job::Locate { wants, reply, peer });
            }
            reply.send(answers.into_iter().map(|a| Err(a == Some(true))).collect()).unwrap();
            None
        }
        job => Some(job),
    });
    asked
}

/// The thumbnails' progress at `b`, and what `ap` is said to lack.
fn thumbs_and_lacks(b: &mut Session, ap: &lcc_peer::Peer) -> (u64, u64, u64, u64) {
    let c = status(b)["catalogue"].clone();
    let t = &c["progress"][0];
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    (n(&t["have"]), n(&t["want"]), n(&t["gone"]), n(&c["lacks"][ap.device_id.as_str()]["thumb"]))
}

/// A thumbnail the other device says it can't supply is counted as such; one it hasn't answered for isn't; and one
/// it has after all is asked for again and counted as here.
#[test]
fn what_a_device_cannot_supply_is_counted_until_it_can() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-lacking");
    let (mut a, ap, mut b, bp, ..) = shared_n(&dir, "thumbnails", 2);
    let hubs = two_hubs();
    let mut keys: Vec<String> = b.device_sync.lib.as_ref().unwrap().keys.keys().cloned().collect();
    keys.sort();
    let (first, second) = (keys[0].clone(), keys[1].clone());

    // only the second is asked for, and can't be had: the first is still to come
    b.device_sync.lib.as_mut().unwrap().missing.insert((ap.device_id.clone(), first.clone()), Instant::now());
    let asked = exchange_lacking(&hubs, &mut a, &ap, &mut b, &bp, |_| Some(false));
    assert_eq!(asked, std::slice::from_ref(&second));
    assert_eq!(thumbs_and_lacks(&mut b, &ap), (0, 2, 1, 1));

    // the first can't be had either: only those are left
    b.device_sync.lib.as_mut().unwrap().missing.retain(|(_, k), _| *k != first);
    let asked = exchange_lacking(&hubs, &mut a, &ap, &mut b, &bp, |_| Some(false));
    assert_eq!(asked, std::slice::from_ref(&first));
    assert_eq!(thumbs_and_lacks(&mut b, &ap), (0, 2, 2, 2));

    // later the first is asked for again, the count holding meanwhile; it is made first, then sent
    b.device_sync.lib.as_mut().unwrap().missing.retain(|(_, k), _| *k != first);
    assert_eq!(thumbs_and_lacks(&mut b, &ap), (0, 2, 2, 2));
    let id = a.device_sync.lib.as_ref().unwrap().keys[&first];
    let photo = a.catalog.photo(id).unwrap().clone();
    let thumb = crate::smart::sharded_file_path(a.media.thumb_dir.as_ref().unwrap(), &photo);
    std::fs::create_dir_all(thumb.parent().unwrap()).unwrap();
    std::fs::write(&thumb, proxy_bytes(64, 40, true)).unwrap();
    let answered = std::cell::Cell::new(0);
    let asked = exchange_lacking(&hubs, &mut a, &ap, &mut b, &bp, |_| {
        answered.set(answered.get() + 1);
        (answered.get() == 1).then_some(true)
    });
    assert_eq!(asked, [first.clone(), first]);
    assert_eq!(thumbs_and_lacks(&mut b, &ap), (1, 2, 1, 1));
}

/// While the replica of a large library is read (`super::opening`) the tick takes nothing in and starts nothing; when
/// the reading breaks off it is done again.
#[test]
fn a_tick_waits_for_the_replica_that_is_being_read() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-opening-tick");
    let mut s = session(&dir, "a", 36100 + (std::process::id() % 1000) as u16);
    s.execute("sync.find", &json!({"on": true})).unwrap();
    s.execute("sync.tick", &json!({})).unwrap();
    super::flush(&mut s);
    s.device_sync.lib = None;
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _ = wait.recv();
        panic!("the reading breaks off")
    });
    let seq = s.library.as_ref().unwrap().opened_seq;
    s.device_sync.opening = Some(super::Opening { dir: super::library_dir(&s).unwrap(), seq, thread });
    s.device_sync.hub.as_ref().unwrap().ask(super::Job::Missing { peer: "p".into(), key: "k".into(), lacks: None });
    let v = s.execute("sync.tick", &json!({})).unwrap();
    assert_eq!((&v["jobs"], &v["started"]), (&json!(0), &json!(0)), "{v}");
    assert!(s.device_sync.opening.is_some() && s.device_sync.lib.is_none(), "still being read");
    go.send(()).unwrap();
    let t = Instant::now();
    while s.device_sync.lib.is_none() {
        assert!(t.elapsed() < Duration::from_secs(20), "read again");
        s.execute("sync.tick", &json!({})).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(s.device_sync.opening.is_none());
    assert!(s.device_sync.lib.as_ref().unwrap().missing.contains_key(&("p".to_string(), "k".to_string())), "and what was asked meanwhile is done");
}
