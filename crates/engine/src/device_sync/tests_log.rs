//! A batch another device was told this one has is on disk however the app is killed, and nothing done here is undone
//! (`super::store`). A kill is a copy of the library folder as it then is, opened afresh.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lcc_catalog::fault::{self, Action};
use serde_json::{Value, json};

use super::testing::*;
use crate::Session;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else if e.file_type().unwrap().is_file() {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

struct Pair {
    dir: lcc_testkit::TempDir,
    a: Session,
    ap: lcc_peer::Peer,
    b: Session,
    bp: lcc_peer::Peer,
    trip: u64,
    copies: usize,
}

/// `a` keeps a catalogue; `b` takes its collection Trip in full. Both have everything on disk.
fn pair(name: &str) -> Pair {
    let dir = lcc_testkit::TempDir::new(name);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    offline_group(&mut a, &ap, &mut b, &bp);
    let mut p = Pair { dir, a, ap, b, bp, trip, copies: 0 };
    share(&mut p, trip);
    p
}

/// `a` lets `b` have `album` in full, which `b` takes.
fn share(p: &mut Pair, album: u64) {
    p.a.execute("sync.allow", &json!({"album": album, "allow": "sync"})).unwrap();
    let cid = p.a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(album).unwrap().to_string();
    sync(p);
    p.b.execute("sync.take", &json!({"collection": cid, "take": "fullQuality"})).unwrap();
    sync(p);
}

fn sync(p: &mut Pair) {
    swap(&mut p.a, &p.ap, &mut p.b, &p.bp);
}

/// `a` imports `n` photos into `album`: their ids there.
fn add_photos(p: &mut Pair, album: u64, n: usize) -> Vec<u64> {
    add_photos_from(p, album, 0, n)
}

/// [`add_photos`], numbered from `first` (a number is a picture of its own).
fn add_photos_from(p: &mut Pair, album: u64, first: usize, n: usize) -> Vec<u64> {
    let paths: Vec<String> = (first..first + n)
        .map(|i| {
            let src = p.dir.join(format!("photo{album}-{i}.png"));
            write_png(&src, 11 + 37 * i + 1000 * album as usize);
            src.to_string_lossy().to_string()
        })
        .collect();
    let imported = p.a.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = imported["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    p.a.selection = crate::Selection::single(lcc_catalog::PhotoId(ids[0]));
    p.a.execute("album.addPhotos", &json!({"id": album, "ids": ids})).unwrap();
    ids
}

fn next_batch(p: &mut Pair) -> (lcc_sync::proto::Batch, lcc_sync::replica::Outgoing) {
    let mut la = p.a.device_sync.lib.take().unwrap();
    super::catalog::scan(&p.a, &mut la);
    let (batch, out) = super::catalog::prepare(&p.a, &la, &p.bp.device_id);
    p.a.device_sync.lib = Some(la);
    (serde_json::from_slice(&serde_json::to_vec(&batch).unwrap()).unwrap(), out)
}

/// `b` answers `batch` as its `sync.tick` does.
fn apply_job(b: &mut Session, from: &lcc_peer::Peer, batch: lcc_sync::proto::Batch) -> Result<(), Option<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(b, &h, super::Job::Apply { peer: from.clone(), batch: Box::new(batch), reply: tx });
    rx.recv().unwrap()
}

/// `b` takes `a`'s next batch and `a` is told so.
fn receive(p: &mut Pair) {
    let (batch, out) = next_batch(p);
    assert!(!batch.items.is_empty());
    assert!(!batch.more);
    apply_job(&mut p.b, &p.ap.clone(), batch).unwrap();
    p.a.device_sync.lib.as_mut().unwrap().replica.confirmed(&p.bp.device_id, &out);
}

/// `b` takes `a`'s next batch and is killed before `a` hears of it.
fn taken_unconfirmed(p: &mut Pair) {
    let (batch, _) = next_batch(p);
    assert!(!batch.items.is_empty());
    let from = p.ap.clone();
    apply_job(&mut p.b, &from, batch).unwrap();
}

/// The library folder of `b` as a kill now would leave it.
fn killed(p: &mut Pair) -> PathBuf {
    // (what a command handed to the catalogue's log is on its way; the replica is what is under test)
    p.b.flush_catalog().unwrap();
    p.copies += 1;
    let to = p.dir.join(format!("b-killed{}", p.copies));
    copy_dir(p.b.catalog_dir().unwrap(), &to);
    to
}

/// The device `b` started again on the library folder `lib`.
fn start(dir: &Path, lib: &Path) -> Session {
    let mut s = Session::new().with_fs();
    s.set_secret_store(std::sync::Arc::new(crate::remote::MemorySecrets::default()));
    s.device_sync.store_path = Some(dir.join("b.json"));
    s.open_library(lib, false).unwrap();
    super::ensure_lib(&mut s);
    s
}

fn restart(p: &mut Pair, lib: &Path) {
    let b = start(&p.dir, lib);
    p.b = b;
}

const LOG: &str = "sync/replica.log";

/// Makes `b` run `change`, and returns the folder a kill leaves between the line it wrote and the catalogue: the
/// catalogue as before, the log as after.
fn killed_before_catalogue(p: &mut Pair, change: impl FnOnce(&mut Pair)) -> PathBuf {
    let before = killed(p);
    change(p);
    std::fs::copy(p.b.catalog_dir().unwrap().join(LOG), before.join(LOG)).unwrap();
    before
}

/// What a device holds, as a person would say it: each collection's photos, and each photo's rating and flag.
fn holds(s: &Session) -> Value {
    let lib = s.device_sync.lib.as_ref().unwrap();
    let key = |id: &lcc_catalog::PhotoId| lib.ids.get(id).cloned().unwrap_or_default();
    let mut albums: Vec<(String, Vec<String>)> = s
        .catalog
        .albums()
        .filter(|a| !a.quick)
        .map(|a| {
            let mut keys: Vec<String> = a.photos.iter().map(key).collect();
            keys.sort();
            (a.name.clone(), keys)
        })
        .collect();
    albums.sort();
    let photos: BTreeMap<String, (u8, Value)> =
        s.catalog.photos().filter(|p| !p.deleted).map(|p| (key(&p.id), (p.rating, serde_json::to_value(p.flag).unwrap()))).collect();
    let shared = lib.replica.collections.values().filter(|e| !e.c.gone()).count();
    json!({"albums": albums, "photos": photos, "shared": shared})
}

/// Takes the mark "another device has heard it" off the stamps from before a photo was shared: a device sets it itself
/// once a batch of its own is confirmed, and nothing is sent for it.
fn without_heard(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if o.get("t").and_then(Value::as_u64).is_some_and(|t| t <= 2) {
                o.remove("c");
            }
            o.values_mut().for_each(without_heard);
        }
        Value::Array(a) => a.iter_mut().for_each(without_heard),
        _ => {}
    }
}

/// The stamps of everything `s` knows: they move when another device sends it a change.
fn stamps(s: &Session) -> Value {
    let r = &s.device_sync.lib.as_ref().unwrap().replica;
    let photos: BTreeMap<&String, Value> = r.photos.iter().map(|(k, e)| (k, serde_json::to_value(&e.fields).unwrap())).collect();
    let members: BTreeMap<&String, BTreeMap<&String, Value>> =
        r.members.iter().map(|(c, m)| (c, m.iter().map(|(k, e)| (k, serde_json::to_value(&e.on).unwrap())).collect())).collect();
    let takes: BTreeMap<&String, Value> = r.collections.iter().map(|(id, e)| (id, serde_json::to_value(&e.c).unwrap())).collect();
    let mut all = json!({"photos": photos, "members": members, "collections": takes});
    without_heard(&mut all);
    all
}

/// What `sync.tick` does when nothing is arriving: looks, and saves.
fn tick(s: &mut Session) {
    let mut l = s.device_sync.lib.take().unwrap();
    if super::catalog::scan(s, &mut l) {
        l.dirty = true;
    }
    super::store::periodic(s, &mut l);
    s.device_sync.lib = Some(l);
}

/// Both sync, and both hold what `a` holds; unless the sender changed something meanwhile, nothing came back to it.
fn settles(p: &mut Pair, sender_changed: bool) {
    let sender = (holds(&p.a), stamps(&p.a));
    sync(p);
    assert_eq!(holds(&p.b), holds(&p.a), "the receiver holds what the sender has");
    if !sender_changed {
        assert_eq!(holds(&p.a), sender.0, "the sender's holdings are as they were");
        assert_eq!(stamps(&p.a), sender.1, "nothing was sent back");
    }
}

fn rate(s: &mut Session, id: u64, rating: u8) {
    s.execute("photo.rate", &json!({"ids": [id], "rating": rating})).unwrap();
}

fn id_at_b(p: &Pair, id_at_a: u64) -> u64 {
    let key = key_of(&p.a, id_at_a).unwrap();
    p.b.device_sync.lib.as_ref().unwrap().keys[&key].0
}

#[test]
fn a_confirmed_batch_outlives_a_kill_at_once() {
    let mut p = pair("lcc-engine-sync-log-kill");
    let trip = p.trip;
    let ids = add_photos(&mut p, trip, 3);
    p.a.execute("album.create", &json!({"name": "Beach"})).unwrap();
    receive(&mut p);
    let lib = killed(&mut p);
    restart(&mut p, &lib);
    let b = p.b.device_sync.lib.as_ref().unwrap();
    for id in ids {
        let key = key_of(&p.a, id).unwrap();
        assert!(b.keys.contains_key(&key) && b.wanting.contains(&key), "listed, its file wanted");
    }
    assert_eq!(holds(&p.b), holds(&p.a));
    let (again, _) = next_batch(&mut p);
    assert!(again.items.is_empty(), "nothing is asked for again");
    settles(&mut p, false);
}

#[test]
fn a_kill_at_any_point_before_the_confirm_ends_as_if_it_had_not_happened() {
    for point in ["before the line", "between line and catalogue", "before the confirm"] {
        let mut p = pair("lcc-engine-sync-log-points");
        let trip = p.trip;
        let ids = add_photos(&mut p, trip, 2);
        rate(&mut p.a, ids[0], 4);
        p.a.execute("album.create", &json!({"name": "Beach"})).unwrap();
        let (batch, _) = next_batch(&mut p);
        let from = p.ap.clone();
        let lib = match point {
            "before the line" => killed(&mut p),
            "between line and catalogue" => killed_before_catalogue(&mut p, |p| apply_job(&mut p.b, &from, batch).unwrap()),
            _ => {
                apply_job(&mut p.b, &from, batch).unwrap();
                killed(&mut p)
            }
        };
        restart(&mut p, &lib);
        if point == "between line and catalogue" {
            assert_eq!(p.b.catalog.photos().count(), 0, "{point}: the line ahead of the catalogue was not used");
        }
        settles(&mut p, false);
        assert_eq!(p.b.catalog.photos().count(), 2, "{point}: no doubles");
    }
}

#[test]
fn a_batch_is_one_record_in_the_catalogue_log() {
    let mut p = pair("lcc-engine-sync-log-record");
    let trip = p.trip;
    add_photos(&mut p, trip, 3);
    let records = |s: &Session| s.library.as_ref().unwrap().journal().log_records();
    let before = records(&p.b);
    receive(&mut p);
    assert_eq!(records(&p.b), before + 1);
}

/// `b` knows a photo of Trip; `a` rates it.
fn rating_on_a_known_photo(again: bool) {
    let mut p = pair(&format!("lcc-engine-sync-log-rating-{again}"));
    let trip = p.trip;
    let id = add_photos(&mut p, trip, 1)[0];
    sync(&mut p);
    rate(&mut p.a, id, 3);
    let lib = killed_before_catalogue(&mut p, taken_unconfirmed);
    if again {
        rate(&mut p.a, id, 5);
    }
    restart(&mut p, &lib);
    settles(&mut p, again);
    let ib = id_at_b(&p, id);
    assert_eq!(p.b.catalog.photo(lcc_catalog::PhotoId(ib)).unwrap().rating, if again { 5 } else { 3 });
}

#[test]
fn a_rating_on_a_known_photo_is_not_sent_back() {
    rating_on_a_known_photo(false);
}

#[test]
fn a_rating_on_a_known_photo_changed_again_meanwhile_wins() {
    rating_on_a_known_photo(true);
}

/// `b` knows a photo of Trip and the empty Beach; `a` adds the photo to Beach.
fn existing_photo_added_to_a_collection(again: bool) {
    let mut p = pair(&format!("lcc-engine-sync-log-member-{again}"));
    let trip = p.trip;
    let id = add_photos(&mut p, trip, 1)[0];
    let beach = p.a.execute("album.create", &json!({"name": "Beach"})).unwrap()["id"].as_u64().unwrap();
    share(&mut p, beach);
    p.a.execute("album.addPhotos", &json!({"id": beach, "ids": [id]})).unwrap();
    let lib = killed_before_catalogue(&mut p, taken_unconfirmed);
    if again {
        p.a.execute("album.removePhotos", &json!({"id": beach, "ids": [id]})).unwrap();
    }
    restart(&mut p, &lib);
    settles(&mut p, again);
    let held = holds(&p.b);
    let in_beach = held["albums"].as_array().unwrap().iter().find(|a| a[0] == "Beach").unwrap()[1].as_array().unwrap().len();
    assert_eq!(in_beach, usize::from(!again));
}

#[test]
fn an_existing_photo_added_to_a_collection_is_not_sent_back() {
    existing_photo_added_to_a_collection(false);
}

#[test]
fn an_existing_photo_added_to_a_collection_and_taken_out_again_stays_out() {
    existing_photo_added_to_a_collection(true);
}

/// `a` removes a collection `b` takes.
fn collection_removed_by_the_sender(again: bool) {
    let mut p = pair(&format!("lcc-engine-sync-log-removed-{again}"));
    let beach = p.a.execute("album.create", &json!({"name": "Beach"})).unwrap()["id"].as_u64().unwrap();
    share(&mut p, beach);
    let cid = p.a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(beach).unwrap().to_string();
    p.a.execute("album.delete", &json!({"id": beach})).unwrap();
    let lib = killed_before_catalogue(&mut p, taken_unconfirmed);
    if again {
        p.a.execute("edit.undo", &json!({})).unwrap();
    }
    restart(&mut p, &lib);
    settles(&mut p, again);
    let take = |s: &Session| {
        let r = &s.device_sync.lib.as_ref().unwrap().replica;
        r.collection(&cid).unwrap().takes.get(&p.bp.device_id).map(|t| t.v)
    };
    assert_eq!(take(&p.b), Some(lcc_sync::Take::FullQuality), "the take is as the person set it");
    let names: Vec<String> = p.b.catalog.albums().filter(|a| !a.quick).map(|a| a.name.clone()).collect();
    assert_eq!(names.iter().filter(|n| *n == "Beach").count(), usize::from(again), "{names:?}");
}

#[test]
fn a_collection_removed_by_the_sender_leaves_the_take_alone() {
    collection_removed_by_the_sender(false);
}

#[test]
fn a_collection_removed_by_the_sender_and_brought_back_is_there_once() {
    collection_removed_by_the_sender(true);
}

/// The batch brings `b` a collection it didn't have.
fn collection_created_by_the_batch(again: bool) {
    let mut p = pair(&format!("lcc-engine-sync-log-created-{again}"));
    let beach = p.a.execute("album.create", &json!({"name": "Beach"})).unwrap()["id"].as_u64().unwrap();
    let lib = killed_before_catalogue(&mut p, taken_unconfirmed);
    if again {
        p.a.execute("album.rename", &json!({"id": beach, "name": "Coast"})).unwrap();
    }
    restart(&mut p, &lib);
    settles(&mut p, again);
    let mut names: Vec<String> = p.b.catalog.albums().filter(|a| !a.quick).map(|a| a.name.clone()).collect();
    names.sort();
    assert_eq!(names, if again { ["Coast", "Trip"] } else { ["Beach", "Trip"] });
}

#[test]
fn a_collection_created_by_the_batch_is_not_doubled() {
    collection_created_by_the_batch(false);
}

#[test]
fn a_collection_created_by_the_batch_and_renamed_meanwhile_is_there_once() {
    collection_created_by_the_batch(true);
}

#[test]
fn a_take_chosen_here_is_taken_whole_or_not_at_all() {
    let mut p = pair("lcc-engine-sync-log-take");
    let trip = p.trip;
    add_photos(&mut p, trip, 2);
    let cid = p.a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    p.b.execute("sync.take", &json!({"collection": cid, "take": "none"})).unwrap();
    sync(&mut p);
    let before = killed(&mut p);
    p.b.execute("sync.take", &json!({"collection": cid, "take": "fullQuality"})).unwrap();
    let after = killed(&mut p);
    std::fs::copy(after.join(LOG), before.join(LOG)).unwrap();
    for (lib, what) in [(before, "killed before the catalogue"), (after, "killed after")] {
        let mut b = start(&p.dir, &lib);
        let taken = b.device_sync.lib.as_ref().unwrap().replica.collection(&cid).unwrap().takes.get(&p.bp.device_id).map(|t| t.v);
        swap(&mut p.a, &p.ap, &mut b, &p.bp);
        assert_eq!(b.catalog.albums().filter(|a| !a.quick).count(), 1, "no collection doubled: {what}");
        let want = if taken == Some(lcc_sync::Take::FullQuality) { 2 } else { 0 };
        assert!(what != "killed after" || want == 2, "the take was saved");
        assert_eq!(b.catalog.photos().count(), want, "{what}: {taken:?}");
    }
}

/// What `b` holds after it deleted a collection, deleted a photo for good, took one out of a collection and changed a
/// rating and changed it back, right after a batch, and then synced; `kill`: it was killed before that sync.
fn done_here_then_synced(kill: bool) -> Value {
    let mut p = pair(&format!("lcc-engine-sync-log-local-{kill}"));
    let trip = p.trip;
    let ids = add_photos(&mut p, trip, 3);
    let beach = p.a.execute("album.create", &json!({"name": "Beach"})).unwrap()["id"].as_u64().unwrap();
    share(&mut p, beach);
    rate(&mut p.a, ids[2], 2);
    receive(&mut p);
    tick(&mut p.b);
    let (gone, out, edited) = (id_at_b(&p, ids[0]), id_at_b(&p, ids[1]), id_at_b(&p, ids[2]));
    let b_trip = p.b.catalog.albums().find(|a| a.name == "Trip").unwrap().id.0;
    let b_beach = p.b.catalog.albums().find(|a| a.name == "Beach").unwrap().id.0;
    p.b.execute("album.delete", &json!({"id": b_beach})).unwrap();
    p.b.selection = crate::Selection::single(lcc_catalog::PhotoId(gone));
    p.b.execute("photo.deletePermanently", &json!({"ids": [gone]})).unwrap();
    p.b.execute("album.removePhotos", &json!({"id": b_trip, "ids": [out]})).unwrap();
    rate(&mut p.b, edited, 4);
    rate(&mut p.b, edited, 2);
    tick(&mut p.b);
    if kill {
        let lib = killed(&mut p);
        restart(&mut p, &lib);
    }
    sync(&mut p);
    let mut held = holds(&p.b);
    assert_eq!(held["photos"].as_object().unwrap().len(), 2, "the photo deleted for good stays deleted");
    held.as_object_mut().unwrap().remove("shared");
    held
}

#[test]
fn what_was_done_here_after_a_batch_ends_the_same_with_a_kill() {
    assert_eq!(done_here_then_synced(true), done_here_then_synced(false));
}

/// A catalogue can end up with photos the replica doesn't know (a batch so large that its record is split, cut short).
/// They wait for the sender to name them again, and take its values.
#[test]
fn a_photo_under_synced_that_the_replica_does_not_know_is_joined_by_the_resend() {
    let mut p = pair("lcc-engine-sync-log-stray");
    let trip = p.trip;
    let ids = add_photos(&mut p, trip, 2);
    rate(&mut p.a, ids[0], 4);
    let before = killed(&mut p);
    let (batch, _) = next_batch(&mut p);
    apply_job(&mut p.b, &p.ap.clone(), batch).unwrap();
    let after = killed(&mut p);
    let _ = std::fs::remove_file(after.join(LOG));
    if let Ok(log) = std::fs::read(before.join(LOG)) {
        std::fs::write(after.join(LOG), log).unwrap();
    }
    restart(&mut p, &after);
    let mut lib = p.b.device_sync.lib.take().unwrap();
    super::catalog::scan(&p.b, &mut lib);
    assert_eq!(lib.replica.photos.len(), 0, "not taken for photos of this device's own");
    p.b.device_sync.lib = Some(lib);
    settles(&mut p, false);
    assert_eq!(p.b.catalog.photos().count(), 2);
}

/// The level for everything from a device, and which collection was set by hand, are in the log's lines: a kill after the
/// regular save, the replica never written whole, loses neither.
#[test]
fn the_level_for_everything_and_what_was_set_by_hand_outlive_a_kill() {
    let mut p = pair("lcc-engine-sync-log-everything");
    let beach = p.a.execute("album.create", &json!({"name": "Beach"})).unwrap()["id"].as_u64().unwrap();
    share(&mut p, beach);
    let of_a = |s: &Session, album: u64| s.device_sync.lib.as_ref().unwrap().replica.collection_of_album(album).unwrap().to_string();
    let (trip, beach, from) = (of_a(&p.a, p.trip), of_a(&p.a, beach), p.ap.device_id.clone());
    // (the replica is whole on disk: what follows is in the log alone)
    super::flush(&mut p.b);
    let whole = std::fs::read(p.b.catalog_dir().unwrap().join("sync/replica.json")).unwrap();
    p.b.execute("sync.take", &json!({"from": from, "take": "previews"})).unwrap();
    p.b.execute("sync.take", &json!({"collection": beach, "take": "fullQuality"})).unwrap();
    p.b.execute("sync.take", &json!({"collection": trip, "same": true})).unwrap();
    tick(&mut p.b);
    let chosen = |s: &Session| {
        let r = &s.device_sync.lib.as_ref().unwrap().replica;
        let take = |id: &str| r.collection(id).unwrap().take_of(&r.device);
        (r.everything.clone(), r.by_hand.clone(), take(&trip), take(&beach))
    };
    let before = chosen(&p.b);
    assert_eq!((before.0.len(), before.1.iter().collect::<Vec<_>>()), (1, vec![&beach]));
    let lib = killed(&mut p);
    assert_eq!(std::fs::read(lib.join("sync/replica.json")).unwrap(), whole, "only a line was written");
    restart(&mut p, &lib);
    assert_eq!(chosen(&p.b), before);
    // and the one set by hand still doesn't follow
    p.b.execute("sync.take", &json!({"from": p.ap.device_id, "take": "thumbnails"})).unwrap();
    assert_eq!(chosen(&p.b).3, before.3);
    assert_ne!(chosen(&p.b).2, before.2);
}

/// A line the catalogue never got is cut off as the library opens, also when sync doesn't run: the numbers it was for go
/// to other changes.
#[test]
fn a_stale_line_does_not_count_once_the_catalogue_has_moved_on_without_sync() {
    let mut p = pair("lcc-engine-sync-log-stale");
    let trip = p.trip;
    add_photos(&mut p, trip, 2);
    let lib = killed_before_catalogue(&mut p, taken_unconfirmed);
    let stale = std::fs::metadata(lib.join(LOG)).unwrap().len();
    let mut alone = Session::new().with_fs();
    alone.open_library(&lib, false).unwrap();
    for i in 0..8 {
        alone.execute("album.create", &json!({"name": format!("Mine {i}")})).unwrap();
    }
    alone.close_library().unwrap();
    drop(alone);
    assert!(std::fs::metadata(lib.join(LOG)).map_or(0, |m| m.len()) < stale, "cut");
    restart(&mut p, &lib);
    let b = p.b.device_sync.lib.as_ref().unwrap();
    assert!(b.replica.photos.is_empty(), "no claim to photos the catalogue lacks");
    sync(&mut p);
    let mut keys: Vec<u8> = p.b.catalog.photos().map(|x| x.rating).collect();
    keys.sort();
    assert_eq!((p.b.catalog.photos().count(), keys), (2, vec![0, 0]));
}

/// Everything a batch may change at `b`, to tell that nothing did.
fn state(s: &Session) -> (Value, Value, usize) {
    (holds(s), stamps(s), s.catalog.photos().count())
}

#[test]
fn a_batch_whose_line_cannot_be_written_is_taken_back_whole() {
    for (point, action) in [("sync.log", Action::Full), ("sync.log.sync", Action::Full), ("sync.log", Action::Fail)] {
        let mut p = pair("lcc-engine-sync-log-takeback");
        let trip = p.trip;
        let ids = add_photos(&mut p, trip, 2);
        sync(&mut p);
        rate(&mut p.a, ids[0], 4);
        add_photos(&mut p, trip, 3);
        p.a.execute("album.create", &json!({"name": "Beach"})).unwrap();
        tick(&mut p.b);
        let before = state(&p.b);
        let (batch, _) = next_batch(&mut p);
        let from = p.ap.clone();
        fault::arm_point(point, 0, action);
        let why = apply_job(&mut p.b, &from, batch).unwrap_err().unwrap();
        fault::disarm_points();
        assert_eq!(why.contains("the drive is full"), action == Action::Full, "{why}");
        assert!(p.b.pending_log.is_empty(), "{point}: nothing of it is left to be written");
        assert_eq!(state(&p.b), before, "{point}");
        // what the end of `sync.tick` and the next look make of it
        p.b.persist().unwrap();
        tick(&mut p.b);
        assert_eq!(state(&p.b), before, "{point}: nothing is taken for done here");
        let lib = killed(&mut p);
        restart(&mut p, &lib);
        assert_eq!(state(&p.b), before, "{point}: nor after a kill");
        receive(&mut p);
        settles(&mut p, false);
    }
}

#[test]
fn an_empty_batch_is_fine_when_nothing_can_be_written() {
    let mut p = pair("lcc-engine-sync-log-empty");
    let from = p.ap.clone();
    tick(&mut p.b);
    // something of this device's own waits to be saved, and nothing can be
    p.b.device_sync.lib.as_mut().unwrap().dirty = true;
    for _ in 0..3 {
        fault::arm_point("sync.log", 0, Action::Full);
    }
    for _ in 0..2 {
        let (batch, _) = next_batch(&mut p);
        assert!(batch.items.is_empty());
        assert_eq!(apply_job(&mut p.b, &from, batch), Ok(()));
    }
    fault::disarm_points();
}

#[test]
fn a_log_that_cannot_be_read_is_left_alone_and_read_again_later() {
    let mut p = pair("lcc-engine-sync-log-unread");
    let trip = p.trip;
    add_photos(&mut p, trip, 2);
    receive(&mut p);
    let held = holds(&p.b);
    let lib = killed(&mut p);
    let (log, aside) = (lib.join(LOG), lib.join("kept"));
    let json = std::fs::read(super::replica_path(&lib)).unwrap();
    std::fs::rename(&log, &aside).unwrap();
    // (a folder in its place: it can't be read)
    std::fs::create_dir_all(&log).unwrap();
    let mut b = start(&p.dir, &lib);
    assert!(b.device_sync.lib.is_none() && b.device_sync.unread.is_some());
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::sync::Arc::new(hub(None));
    super::answer_job(&mut b, &h, super::Job::Hello { peer: p.ap.device_id.clone(), reply: tx });
    assert!(rx.recv().is_err(), "not answered: \"no group\" would have the other device take this one off");
    super::flush(&mut b);
    assert_eq!(std::fs::read(super::replica_path(&lib)).unwrap(), json, "nothing written");
    assert!(log.is_dir(), "nothing removed");
    std::fs::remove_dir(&log).unwrap();
    std::fs::rename(&aside, &log).unwrap();
    let unread = b.device_sync.unread.as_mut().unwrap();
    unread.at = unread.at.checked_sub(super::SAVE_EVERY).unwrap();
    super::ensure_lib(&mut b);
    assert!(b.device_sync.unread.is_none());
    assert_eq!(holds(&b), held);
}

#[test]
fn a_damaged_log_keeps_the_lines_before_the_damage_until_the_whole_file_is_written() {
    let mut p = pair("lcc-engine-sync-log-damaged");
    let trip = p.trip;
    add_photos(&mut p, trip, 2);
    receive(&mut p);
    let held = holds(&p.b);
    let lib = killed(&mut p);
    let log = std::fs::read(lib.join(LOG)).unwrap();
    // a line that isn't one, with more behind it
    let damaged = [&log[..], b"not a line\nnor this\n"].concat();
    std::fs::write(lib.join(LOG), &damaged).unwrap();
    let b = start(&p.dir, &lib);
    assert_eq!(holds(&b), held);
    assert_eq!(std::fs::read(lib.join("sync/replica.log.damaged")).unwrap(), damaged);
    // killed at once
    let again = p.dir.join("b-again");
    copy_dir(&lib, &again);
    let mut c = start(&p.dir, &again);
    assert_eq!(holds(&c), held);
    // the next save is of the whole file: nothing goes behind the damage
    c.device_sync.lib.as_mut().unwrap().dirty = true;
    let mut l = c.device_sync.lib.take().unwrap();
    super::store::periodic(&mut c, &mut l);
    c.device_sync.lib = Some(l);
    assert!(!again.join(LOG).exists());
    c.close_library().unwrap();
    drop(c);
    assert_eq!(holds(&start(&p.dir, &again)), held);
}

/// Waits out the pause before an unread replica is tried again, and tries.
fn read_again(s: &mut Session) {
    let unread = s.device_sync.unread.as_mut().unwrap();
    unread.at = unread.at.checked_sub(super::SAVE_EVERY).unwrap();
    super::ensure_lib(s);
}

#[test]
fn a_replica_json_that_cannot_be_read_is_not_set_aside_nor_started_over() {
    let mut p = pair("lcc-engine-sync-log-json");
    let trip = p.trip;
    add_photos(&mut p, trip, 2);
    receive(&mut p);
    let held = holds(&p.b);
    let lib = killed(&mut p);
    let (json, aside) = (super::replica_path(&lib), lib.join("kept"));
    std::fs::rename(&json, &aside).unwrap();
    std::fs::create_dir_all(&json).unwrap();
    let mut b = start(&p.dir, &lib);
    assert!(b.device_sync.lib.is_none());
    let status = super::status(&mut b).unwrap();
    assert!(status["catalogue"]["error"].as_str().is_some_and(|e| e.contains("replica.json")), "{}", status["catalogue"]);
    // the retry, with it still unreadable
    read_again(&mut b);
    assert!(b.device_sync.lib.is_none() && json.is_dir(), "left as it is");
    assert!(!json.with_extension("json.damaged").exists());
    std::fs::remove_dir(&json).unwrap();
    std::fs::rename(&aside, &json).unwrap();
    read_again(&mut b);
    assert_eq!(holds(&b), held);
    assert!(super::status(&mut b).unwrap()["catalogue"]["error"].is_null());
}

#[test]
fn a_replica_json_that_cannot_be_read_as_a_batch_is_taken_back_is_left_alone() {
    let mut p = pair("lcc-engine-sync-log-json-takeback");
    let trip = p.trip;
    add_photos(&mut p, trip, 1);
    receive(&mut p);
    tick(&mut p.b);
    let before = state(&p.b);
    add_photos_from(&mut p, trip, 1, 2);
    let dir = p.b.catalog_dir().unwrap().to_path_buf();
    let json = std::fs::read(super::replica_path(&dir)).unwrap();
    let (batch, _) = next_batch(&mut p);
    let from = p.ap.clone();
    fault::arm_point("sync.log", 0, Action::Full);
    fault::arm_point("sync.read", 0, Action::Fail);
    assert!(apply_job(&mut p.b, &from, batch).is_err());
    fault::disarm_points();
    assert!(p.b.device_sync.lib.is_none() && p.b.device_sync.unread.is_some());
    assert_eq!(std::fs::read(super::replica_path(&dir)).unwrap(), json);
    assert!(!super::replica_path(&dir).with_extension("json.damaged").exists());
    read_again(&mut p.b);
    assert_eq!(state(&p.b), before);
    receive(&mut p);
    settles(&mut p, false);
}

/// A sync of many batches, the receiver killed at one point or another again and again.
#[test]
fn a_sync_of_many_batches_killed_again_and_again_ends_whole() {
    let mut p = pair("lcc-engine-sync-log-many");
    let trip = p.trip;
    // every confirmed photo, with its rating
    let mut confirmed: Vec<(String, u8)> = Vec::new();
    let there = |s: &Session, confirmed: &[(String, u8)], when: &str| {
        let lib = s.device_sync.lib.as_ref().unwrap();
        let in_trip: std::collections::HashSet<_> = s.catalog.albums().find(|a| a.name == "Trip").unwrap().photos.iter().copied().collect();
        for (key, rating) in confirmed {
            let id = lib.keys.get(key).unwrap_or_else(|| panic!("{when}: a confirmed photo is gone"));
            assert!(in_trip.contains(id), "{when}");
            assert_eq!(s.catalog.photo(*id).unwrap().rating, *rating, "{when}");
            assert!(lib.replica.photos.contains_key(key), "{when}");
        }
    };
    for round in 0..30 {
        let ids = add_photos_from(&mut p, trip, round * 20, 20);
        rate(&mut p.a, ids[0], 1 + (round % 5) as u8);
        let point = ["no kill", "before the line", "after the line", "after the catalogue", "after the confirm"][round % 5];
        let from = p.ap.clone();
        let lib = match point {
            "before the line" => Some(killed(&mut p)),
            "after the line" => {
                // (as taking the batch would first: after a kill the whole file may be due)
                let mut l = p.b.device_sync.lib.take().unwrap();
                super::store::ready(&mut p.b, &mut l).unwrap();
                p.b.device_sync.lib = Some(l);
                Some(killed_before_catalogue(&mut p, taken_unconfirmed))
            }
            "after the catalogue" => {
                let (batch, _) = next_batch(&mut p);
                apply_job(&mut p.b, &from, batch).unwrap();
                Some(killed(&mut p))
            }
            _ => None,
        };
        if let Some(lib) = lib {
            restart(&mut p, &lib);
            there(&p.b, &confirmed, point);
        }
        receive(&mut p);
        confirmed.extend(ids.iter().map(|id| {
            let photo = p.a.catalog.photo(lcc_catalog::PhotoId(*id)).unwrap();
            (key_of(&p.a, *id).unwrap(), photo.rating)
        }));
        if point == "after the confirm" {
            let lib = killed(&mut p);
            restart(&mut p, &lib);
        }
        there(&p.b, &confirmed, point);
    }
    settles(&mut p, false);
    for s in [&p.a, &p.b] {
        assert_eq!(s.catalog.photos().count(), 600);
        assert_eq!(s.catalog.albums().filter(|a| !a.quick).count(), 1);
        there(s, &confirmed, "at the end");
    }
}

#[test]
fn a_log_made_by_a_regular_save_has_its_folder_entry_synced_before_a_confirm() {
    let mut p = pair("lcc-engine-sync-log-folder");
    let trip = p.trip;
    super::flush(&mut p.b);
    p.b.device_sync.lib.as_mut().unwrap().dirty = true;
    let mut l = p.b.device_sync.lib.take().unwrap();
    super::store::periodic(&mut p.b, &mut l);
    p.b.device_sync.lib = Some(l);
    assert!(p.b.catalog_dir().unwrap().join(LOG).is_file());
    add_photos(&mut p, trip, 1);
    fault::start_listing();
    receive(&mut p);
    assert!(fault::take_passed().contains(&"sync.folder"));
}

#[test]
fn a_take_that_changes_the_catalogue_is_one_record_in_its_log() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-sync-log-takeone");
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    // (a group that shares collections: what is taken decides what is in the catalogue)
    let la = a.device_sync.lib.as_mut().unwrap();
    la.replica.start_group("g", lcc_sync::Mode::Collections, None, &ap.name, super::now_ms()).unwrap();
    la.replica.invited.insert(bp.device_id.clone());
    let g = la.replica.group.clone().unwrap();
    b.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &bp.name, super::now_ms()).unwrap();
    let mut p = Pair { dir, a, ap, b, bp, trip, copies: 0 };
    swap(&mut p.a, &p.ap, &mut p.b, &p.bp);
    add_photos(&mut p, trip, 2);
    share(&mut p, trip);
    assert_eq!(p.b.catalog.photos().count(), 2);
    let cid = p.a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    p.b.execute("sync.take", &json!({"collection": cid, "take": "none"})).unwrap();
    let records = |s: &Session| s.library.as_ref().unwrap().journal().log_records();
    let before = records(&p.b);
    p.b.execute("sync.take", &json!({"collection": cid, "take": "fullQuality"})).unwrap();
    assert_eq!(p.b.catalog.albums().find(|a| a.name == "Trip").map(|a| a.photos.len()), Some(2), "the album and its photos");
    assert_eq!(records(&p.b), before + 1);
}

#[test]
fn a_batch_of_over_4_mb_cut_after_its_first_record_is_not_taken_for_whole() {
    let mut p = pair("lcc-engine-sync-log-large-batch");
    let trip = p.trip;
    let ids = add_photos(&mut p, trip, 7);
    sync(&mut p);
    // (changes to photos `b` has: a change each, which the catalogue's log cuts into records; new photos go as one)
    for id in &ids {
        super::record::apply(&mut p.a, lcc_catalog::PhotoId(*id), "meta", &json!({"caption": "x".repeat(900 << 10)})).unwrap();
        rate(&mut p.a, *id, 4);
    }
    tick(&mut p.b);
    let before = killed(&mut p);
    let (batch, _) = next_batch(&mut p);
    let from = p.ap.clone();
    apply_job(&mut p.b, &from, batch).unwrap();
    let after = killed(&mut p);
    let old = std::fs::read(before.join("catalog.log")).unwrap_or_default();
    let new = std::fs::read(after.join("catalog.log")).unwrap();
    assert!(new.starts_with(&old));
    let added: Vec<&[u8]> = new[old.len()..].split_inclusive(|b| *b == b'\n').collect();
    assert!(
        added.len() > 1,
        "written as several records: {:?}",
        added.iter().map(|l| (l.len(), String::from_utf8_lossy(&l[..l.len().min(120)]).to_string())).collect::<Vec<_>>()
    );
    std::fs::write(before.join("catalog.log"), [&old[..], added[0]].concat()).unwrap();
    std::fs::copy(after.join(LOG), before.join(LOG)).unwrap();
    restart(&mut p, &before);
    let changed = p.b.catalog.photos().filter(|x| x.rating == 4).count();
    assert!(changed > 0 && changed < 7, "cut in the middle: {changed}");
    // (what did arrive looks like a change made here, so it goes back: with the sender's own values)
    settles(&mut p, true);
    for s in [&p.a, &p.b] {
        let held: Vec<(u8, usize)> = s.catalog.photos().map(|x| (x.rating, x.meta.caption.len())).collect();
        assert_eq!(held, vec![(4, 900 << 10); 7]);
    }
}

#[test]
fn a_batch_is_refused_while_the_catalogue_is_backed_up_and_changes_nothing() {
    let mut p = pair("lcc-engine-sync-log-backup");
    let trip = p.trip;
    add_photos(&mut p, trip, 1);
    let root = p.dir.join("backups");
    p.b.hold_backup_start(true);
    p.b.start_backup(Some(&root), lcc_catalog::manifest::Reason::Manual).unwrap();
    assert!(p.b.backup_running());
    let (batch, _) = next_batch(&mut p);
    assert!(apply_job(&mut p.b, &p.ap.clone(), batch).is_err());
    assert_eq!(p.b.catalog.photos().count(), 0);
    assert!(p.b.device_sync.lib.as_ref().unwrap().replica.photos.is_empty());
    assert!(!p.b.device_sync.lib.as_ref().unwrap().saved.failed, "no error to show, and files are still asked for");
    p.b.cancel_backup();
    p.b.hold_backup_start(false);
    while p.b.backup_running() {
        std::thread::sleep(std::time::Duration::from_millis(10));
        p.b.poll_backup();
    }
    receive(&mut p);
}

#[test]
fn closing_leaves_the_whole_replica_and_an_older_file_loads() {
    let mut p = pair("lcc-engine-sync-log-close");
    let trip = p.trip;
    add_photos(&mut p, trip, 2);
    receive(&mut p);
    let dir = p.b.catalog_dir().unwrap().to_path_buf();
    assert!(dir.join(LOG).is_file());
    let held = serde_json::to_value(&p.b.device_sync.lib.as_ref().unwrap().replica).unwrap();
    // another library opened: the one left is written whole
    let left = killed(&mut p);
    p.b.open_library(p.dir.join("other-lib"), false).unwrap();
    super::ensure_lib(&mut p.b);
    assert!(!dir.join(LOG).exists());
    let json: Value = serde_json::from_slice(&std::fs::read(super::replica_path(&dir)).unwrap()).unwrap();
    assert_eq!(json["photos"], held["photos"], "which an older version reads");
    // closed
    let mut b = start(&p.dir, &left);
    b.close_library().unwrap();
    assert!(!left.join(LOG).exists());
    // a replica.json from before these fields
    let mut old = json;
    old.as_object_mut().unwrap().remove("epoch");
    old.as_object_mut().unwrap().remove("cat");
    std::fs::write(super::replica_path(&dir), serde_json::to_vec(&old).unwrap()).unwrap();
    let mut b = start(&p.dir, &dir);
    assert_eq!(b.device_sync.lib.as_ref().unwrap().replica.photos.len(), 2);
    super::flush(&mut b);
    b.device_sync.lib.as_mut().unwrap().dirty = true;
    super::flush(&mut b);
    let now: Value = serde_json::from_slice(&std::fs::read(super::replica_path(&dir)).unwrap()).unwrap();
    assert!(now["epoch"].as_u64().unwrap() > 0);
}

#[test]
fn a_batch_in_a_large_library_writes_its_own_size() {
    let mut p = pair("lcc-engine-sync-log-large");
    let trip = p.trip;
    let cid = p.a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    let lib = p.b.device_sync.lib.as_mut().unwrap();
    for i in 0..50_000 {
        let key = format!("sha1:{i:040x}");
        lib.replica.local_photo(&key, &[("rating", 0, true)], lcc_sync::Depth::Full, 1);
        lib.replica.set_member(&cid, &key, true, 2);
    }
    lib.dirty = true;
    let t = std::time::Instant::now();
    super::flush(&mut p.b);
    let whole = t.elapsed();
    let dir = p.b.catalog_dir().unwrap().to_path_buf();
    let json = std::fs::read(super::replica_path(&dir)).unwrap();
    add_photos(&mut p, trip, 20);
    let (batch, _) = next_batch(&mut p);
    let t = std::time::Instant::now();
    apply_job(&mut p.b, &p.ap.clone(), batch).unwrap();
    let took = t.elapsed();
    let line = std::fs::metadata(dir.join(LOG)).unwrap().len();
    println!("50000 photos: replica.json {} bytes in {whole:?}; a batch of 20 photos: line {line} bytes, answered in {took:?}", json.len());
    assert!(line < 100_000, "{line}");
    assert_eq!(std::fs::read(super::replica_path(&dir)).unwrap(), json, "the whole replica was not written again");
}
