//! What keeps a large library syncing quickly: what a step costs follows what came, not how many photos there are.

use std::sync::Arc;
use std::sync::mpsc::channel;

use lcc_sync::proto::Batch;
use serde_json::json;

use super::testing::*;
use crate::Session;

/// What `Session::sync_open` and the tick do with a job `b` is sent.
fn answer(b: &mut Session, job: super::Job) {
    super::answer_job(b, &Arc::new(hub(None)), job);
}

fn walks(b: &Session) -> super::Walks {
    b.device_sync.lib.as_ref().unwrap().walks
}

fn scan(s: &mut Session) {
    let mut lib = s.device_sync.lib.take().unwrap();
    super::catalog::scan(s, &mut lib);
    s.device_sync.lib = Some(lib);
}

/// A round with nothing to say: `b` asks what it has for `a`, `a` confirms it, `b` takes `a`'s empty batch.
fn empty_round(b: &mut Session, a: &lcc_peer::Peer) {
    let (tx, rx) = channel();
    answer(b, super::Job::Prepare { peer: a.device_id.clone(), reply: tx });
    let (_, out) = rx.recv().unwrap();
    answer(b, super::Job::Confirm { peer: a.device_id.clone(), out });
    let (tx, rx) = channel();
    answer(b, super::Job::Apply { peer: a.clone(), batch: Box::new(Batch::default()), reply: tx });
    rx.recv().unwrap().unwrap();
}

/// Thumbnails that come leave the catalogue in line with the replica: the rounds between them walk nothing, and what is
/// still wanted stays right (`Job::Apply` checks it in tests).
#[test]
fn a_round_in_which_only_files_came_walks_nothing() {
    let dir = lcc_testkit::TempDir::new("lc-sync-pace-files");
    let (_a, ap, mut b, _bp, ..) = shared_n(&dir, "thumbnails", 30);
    empty_round(&mut b, &ap);
    let wants = wants_of(&mut b, &ap.device_id);
    assert_eq!(wants.len(), 30, "one turn asks for more than 24 thumbnails");
    let before = walks(&b);
    let bytes = proxy_bytes(64, 40, true);
    for some in wants.chunks(10) {
        for w in some {
            deliver(&mut b, w, &bytes);
        }
        empty_round(&mut b, &ap);
    }
    assert_eq!(walks(&b), before);
    assert!(b.device_sync.lib.as_ref().unwrap().wanting.is_empty());
    assert!(wants_of(&mut b, &ap.device_id).is_empty());
}

/// Photo details from another device put photos into the catalogue and its albums: the next tick looks at those, not at
/// every photo there is. What is taken out of the collection here afterwards is still noticed.
#[test]
fn photo_details_from_another_device_are_looked_at_without_a_walk_of_the_library() {
    let dir = lcc_testkit::TempDir::new("lc-sync-pace-details");
    let (mut a, ap, mut b, bp, ..) = shared_n(&dir, "thumbnails", 3);
    scan(&mut b);
    let trip = a.catalog.albums().find(|x| x.name == "Trip").unwrap().id;
    let paths: Vec<String> = (0..5)
        .map(|i| {
            let src = dir.join(format!("more{i}.png"));
            write_png(&src, 1000 + 41 * i);
            src.to_string_lossy().to_string()
        })
        .collect();
    let imported = a.execute("library.import", &json!({"paths": paths})).unwrap();
    a.execute("album.addPhotos", &json!({"id": trip.0, "ids": imported["imported"]})).unwrap();
    let before = walks(&b).index;
    hand_over(&mut a, &ap, &mut b, &bp);
    scan(&mut b);
    assert_eq!(b.catalog.photos().count(), 8, "the photos came");
    assert_eq!(walks(&b).index, before);
    let lib = b.device_sync.lib.as_ref().unwrap();
    assert_eq!((lib.keys.len(), lib.wanting.len()), (8, 8));
    let album = b.catalog.albums().find(|x| x.name == "Trip").unwrap().clone();
    assert_eq!(album.photos.len(), 8);
    b.execute("album.rename", &json!({"id": album.id.0, "name": "Holiday"})).unwrap();
    scan(&mut b);
    assert_eq!(walks(&b).index, before, "a change of an album alone walks nothing either");
}

/// Whether `s` has something about photo `key` to tell another device.
fn owed(s: &Session, key: &str) -> bool {
    s.device_sync.lib.as_ref().unwrap().replica.photo_ahead(key)
}

/// Whether the replica of `s` has photo `key` in the collection of album `album`.
fn member(s: &Session, album: u64, key: &str) -> bool {
    let r = &s.device_sync.lib.as_ref().unwrap().replica;
    let id = r.collection_of_album(album).unwrap();
    r.members_of(id).any(|k| k == key)
}

/// What is edited, deleted or changed in a collection on this device is picked up by the next scan, also when album
/// changes came with it and no walk of the library is made.
#[test]
fn a_change_made_here_is_still_noticed_by_the_next_scan() {
    let dir = lcc_testkit::TempDir::new("lc-sync-pace-noticed");
    let (mut a, ..) = shared_n(&dir, "thumbnails", 4);
    scan(&mut a);
    let trip = a.catalog.albums().find(|x| x.name == "Trip").unwrap().clone();
    let ids: Vec<u64> = trip.photos.iter().map(|p| p.0).collect();
    let keys: Vec<String> = ids.iter().map(|id| key_of(&a, *id).unwrap()).collect();
    assert!(!keys.iter().any(|k| owed(&a, k)));
    let before = walks(&a).index;

    // a rating and, before the next scan, a change of an album
    a.execute("photo.rate", &json!({"ids": [ids[0]], "rating": 3})).unwrap();
    a.execute("album.rename", &json!({"id": trip.id.0, "name": "Holiday"})).unwrap();
    scan(&mut a);
    assert!(owed(&a, &keys[0]));
    let r = &a.device_sync.lib.as_ref().unwrap().replica;
    assert_eq!(r.collection(r.collection_of_album(trip.id.0).unwrap()).unwrap().meta.v.name, "Holiday");

    a.execute("album.removePhotos", &json!({"id": trip.id.0, "ids": [ids[1]]})).unwrap();
    scan(&mut a);
    assert!(!member(&a, trip.id.0, &keys[1]) && member(&a, trip.id.0, &keys[2]));
    a.execute("album.addPhotos", &json!({"id": trip.id.0, "ids": [ids[1]]})).unwrap();
    scan(&mut a);
    assert!(member(&a, trip.id.0, &keys[1]));

    a.execute("photo.delete", &json!({"ids": [ids[2]]})).unwrap();
    scan(&mut a);
    assert!(owed(&a, &keys[2]), "moved to Deleted");
    assert_eq!(walks(&a).index, before, "none of this takes a walk");

    // gone for good: another import of the same bytes could take its key over, so this does
    a.execute("photo.deletePermanently", &json!({"ids": [ids[3]], "confirm": true})).unwrap();
    scan(&mut a);
    assert!(!member(&a, trip.id.0, &keys[3]));
    assert!(!a.device_sync.lib.as_ref().unwrap().keys.contains_key(&keys[3]));
}

/// An edit made here and not yet scanned when a batch of photo details puts photos into the albums is picked up by the
/// scan after both.
#[test]
fn an_edit_not_yet_scanned_survives_a_batch_that_changes_albums() {
    let dir = lcc_testkit::TempDir::new("lc-sync-pace-between");
    let (mut a, ap, mut b, bp, _ia, key, ib) = shared_n(&dir, "thumbnails", 3);
    scan(&mut b);
    let trip = a.catalog.albums().find(|x| x.name == "Trip").unwrap().id;
    let src = dir.join("later.png");
    write_png(&src, 2000);
    let imported = a.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    a.execute("album.addPhotos", &json!({"id": trip.0, "ids": imported["imported"]})).unwrap();
    let mut la = a.device_sync.lib.take().unwrap();
    super::catalog::scan(&a, &mut la);
    let (batch, _) = super::catalog::prepare(&a, &la, &bp.device_id);
    a.device_sync.lib = Some(la);
    b.execute("photo.rate", &json!({"ids": [ib.0], "rating": 5})).unwrap();
    assert!(!owed(&b, &key));
    let before = walks(&b).index;
    let (tx, rx) = channel();
    answer(&mut b, super::Job::Apply { peer: ap, batch: Box::new(batch), reply: tx });
    rx.recv().unwrap().unwrap();
    assert_eq!(b.catalog.photos().count(), 4);
    scan(&mut b);
    assert!(owed(&b, &key));
    assert_eq!(walks(&b).index, before);
}
