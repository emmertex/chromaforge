//! The replica of a large library is read off the UI thread as it opens (`super::opening`): the library is used meanwhile.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lcc_catalog::PhotoId;
use lcc_sync::Depth;
use serde_json::json;

use super::testing::*;
use crate::Session;

/// The replica is written and let go, as when the app is closed, and its reading begins as when it opens.
fn reopen(s: &mut Session) {
    super::flush(s);
    s.device_sync.lib = None;
    s.device_sync.open_apart = Some(1);
    super::opening(s);
    assert!(s.device_sync.opening.is_some() && s.device_sync.lib.is_none(), "being read");
}

/// What the tick does once the reading is done.
fn opened(s: &mut Session) {
    while super::opening(s) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    super::ensure_lib(s);
    assert!(s.device_sync.opening.is_none() && s.device_sync.lib.is_some(), "read");
}

fn rate(s: &mut Session, id: u64, rating: u8) {
    s.execute("photo.rate", &json!({"ids": [id], "rating": rating})).unwrap();
}

#[test]
fn a_photo_rated_while_the_replica_is_read_reaches_the_other_device() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-opening-rated");
    let (mut a, ap, mut b, bp, _ia, _key, ib) = shared_n(&dir, "thumbnails", 3);
    swap(&mut a, &ap, &mut b, &bp);
    let key = b.device_sync.lib.as_ref().unwrap().ids[&ib].clone();
    let ia = a.device_sync.lib.as_ref().unwrap().keys[&key];
    reopen(&mut b);
    rate(&mut b, ib.0, 4);
    opened(&mut b);
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!(a.catalog.photo(ia).unwrap().rating, 4);
    // and nothing else was taken for a change
    swap(&mut a, &ap, &mut b, &bp);
    let owes = |s: &Session, to: &lcc_peer::Peer| s.device_sync.lib.as_ref().unwrap().replica.has_outgoing(&to.device_id);
    assert!(!owes(&a, &bp) && !owes(&b, &ap), "nothing more to send");
}

#[test]
fn a_photo_changed_while_the_app_was_closed_is_found_by_the_reading() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-opening-closed");
    let (mut a, ap, mut b, bp, _ia, _key, ib) = shared_n(&dir, "thumbnails", 3);
    swap(&mut a, &ap, &mut b, &bp);
    let ia = a.device_sync.lib.as_ref().unwrap().keys[&b.device_sync.lib.as_ref().unwrap().ids[&ib]];
    super::flush(&mut b);
    b.device_sync.lib = None;
    rate(&mut b, ib.0, 2);
    reopen(&mut b);
    opened(&mut b);
    let lib = b.device_sync.lib.as_ref().unwrap();
    assert_eq!(lib.revision, Some(b.catalog.revision), "already compared: the tick has nothing left to walk");
    assert!(lib.changed_at.is_some(), "and an exchange is due");
    swap(&mut a, &ap, &mut b, &bp);
    assert_eq!(a.catalog.photo(ia).unwrap().rating, 2);
}

#[test]
fn nothing_is_said_to_be_missing_while_the_replica_is_read() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-opening-missing");
    let (mut a, ap, mut b, bp, _ia, _key, ib) = shared_n(&dir, "thumbnails", 3);
    swap(&mut a, &ap, &mut b, &bp);
    assert!(b.original_elsewhere(ib));
    reopen(&mut b);
    assert!(b.original_elsewhere(ib) && b.sync_picture_coming(ib));
    let status = b.execute("sync.status", &json!({})).unwrap();
    assert_eq!(status["catalogue"]["opening"], true, "{status}");
    opened(&mut b);
    assert!(b.original_elsewhere(ib));
    let status = b.execute("sync.status", &json!({})).unwrap();
    assert!(status["catalogue"].get("opening").is_none() && !status["catalogue"]["group"].is_null(), "{status}");
    // a photo of the device's own is no photo of sync's, being read or not
    let own = a.device_sync.lib.as_ref().unwrap().ids.keys().next().copied().unwrap();
    reopen(&mut a);
    assert!(!a.original_elsewhere(own) && !a.sync_picture_coming(own));
}

#[test]
fn a_command_meanwhile_waits_for_the_replica() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-opening-command");
    let (mut a, ap, mut b, bp, _ia, _key, ib) = shared_n(&dir, "thumbnails", 3);
    swap(&mut a, &ap, &mut b, &bp);
    let cid = b.device_sync.lib.as_ref().unwrap().replica.collections.keys().next().unwrap().clone();
    reopen(&mut b);
    b.execute("sync.take", &json!({"collection": cid, "take": "previews"})).unwrap();
    assert!(b.device_sync.opening.is_none());
    let lib = b.device_sync.lib.as_ref().unwrap();
    assert!(lib.depth_wanted(&lib.ids[&ib]) == Depth::Preview);
}

#[test]
fn what_is_read_for_a_catalogue_that_is_replaced_is_let_go() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-opening-replaced");
    let (mut a, ap, mut b, bp, _ia, _key, ib) = shared_n(&dir, "thumbnails", 3);
    swap(&mut a, &ap, &mut b, &bp);
    reopen(&mut b);
    super::drop_replica(&mut b);
    assert!(b.device_sync.opening.is_none());
    // (a reading for another change number is not this library's)
    reopen(&mut b);
    b.library.as_mut().unwrap().opened_seq += 1;
    super::ensure_lib(&mut b);
    assert!(b.device_sync.opening.is_none() && b.device_sync.lib.as_ref().unwrap().ids.contains_key(&PhotoId(ib.0)));
}

#[test]
fn a_photo_removed_while_the_replica_is_read_leaves_the_collection() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-opening-removed");
    let (mut a, ap, mut b, bp, ia, key, _ib) = shared_n(&dir, "thumbnails", 3);
    swap(&mut a, &ap, &mut b, &bp);
    reopen(&mut a);
    a.execute("photo.removeFromCatalog", &json!({"ids": [ia]})).unwrap();
    opened(&mut a);
    swap(&mut a, &ap, &mut b, &bp);
    assert!(!a.device_sync.lib.as_ref().unwrap().replica.photos.contains_key(&key), "forgotten here");
    let listed = b.device_sync.lib.as_ref().unwrap().replica.collections_of(&key).count();
    assert_eq!(listed, 0, "and in no collection there");
}
