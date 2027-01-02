//! Importing the original of a photo that is here only as a synced thumbnail gives that photo its file
//! (`docs/sync.md` ▸ Importing the original).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use lcc_catalog::{PhotoId, Source};
use lcc_sync::pill::Depth;
use serde_json::{Value, json};

use super::testing::*;
use crate::Session;

struct Held {
    b: Session,
    bp: lcc_peer::Peer,
    a: Session,
    ap: lcc_peer::Peer,
    /// the photo at B, and its key
    ib: PhotoId,
    key: String,
    /// the original, somewhere B hasn't seen
    card: PathBuf,
    dir: lcc_testkit::TempDir,
}

/// B lists A's photo and holds its thumbnail; it has a rating, an edit and an album of B's own.
fn held(name: &str) -> Held {
    let dir = lcc_testkit::TempDir::new(&format!("lcc-engine-original-{name}"));
    let (a, ap, mut b, bp, _ia, key, ib) = shared_n(&dir, "thumbnails", 1);
    for w in wants_of(&mut b, &ap.device_id) {
        deliver(&mut b, &w, &proxy_bytes(64, 40, true));
    }
    assert!(b.sync_thumbnail_only(ib));
    b.execute("photo.rate", &json!({"ids": [ib.0], "rating": 3})).unwrap();
    b.selection = crate::Selection::single(ib);
    b.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let mine = b.execute("album.create", &json!({"name": "Mine"})).unwrap()["id"].as_u64().unwrap();
    b.execute("album.addPhotos", &json!({"id": mine, "ids": [ib.0]})).unwrap();
    let card = dir.join("card").join("from-the-camera.png");
    std::fs::create_dir_all(card.parent().unwrap()).unwrap();
    std::fs::copy(dir.join("photo0.png"), &card).unwrap();
    Held { b, bp, a, ap, ib, key, card, dir }
}

fn import(s: &mut Session, params: Value) -> Value {
    s.execute("library.import", &params).unwrap()
}

fn count(r: &Value, k: &str) -> usize {
    r[k].as_array().map_or(0, Vec::len)
}

fn file(s: &Session, id: PhotoId) -> PathBuf {
    match &s.catalog.photo(id).unwrap().source {
        Source::File { path } => PathBuf::from(path),
        Source::Demo { .. } => panic!("a file"),
    }
}

/// The photo has its original at B now, with what was done to it there.
fn has_original(h: &mut Held, what: &str) {
    assert_eq!(h.b.catalog.photos().count(), 1, "{what}: no second photo");
    let p = h.b.catalog.photo(h.ib).unwrap();
    assert_eq!(p.rating, 3, "{what}");
    assert_eq!(lcc_develop::controls::get(&p.develop, "light.exposure").unwrap(), 0.5, "{what}");
    assert!(!p.deleted, "{what}");
    assert!(h.b.catalog.albums().any(|a| a.name == "Mine" && a.photos.contains(&h.ib)), "{what}");
    assert!(file(&h.b, h.ib).is_file(), "{what}: the file");
    // sync knows at its next tick: the original isn't asked for, and can be given to the other device
    swap(&mut h.a, &h.ap, &mut h.b, &h.bp);
    assert!(!h.b.sync_thumbnail_only(h.ib), "{what}");
    let have = h.b.device_sync.lib.as_ref().unwrap().replica.photos[&h.key].have;
    assert_eq!(have, Depth::Full, "{what}");
    assert!(wants_of(&mut h.b, &h.ap.device_id).is_empty(), "{what}: nothing asked for");
}

#[test]
fn an_import_gives_a_waiting_photo_its_original() {
    for mode in ["add", "copy", "move"] {
        let mut h = held(mode);
        let to = h.dir.join("to");
        let mut params = json!({"paths": [h.card.to_string_lossy()], "mode": mode});
        if mode != "add" {
            params["destination"] = json!(to.to_string_lossy());
        }
        let r = import(&mut h.b, params);
        assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (1, 0, 0), "{mode}: {r}");
        assert_eq!(r["originals"][0], h.ib.0, "{mode}");
        let at = file(&h.b, h.ib);
        match mode {
            "add" => assert_eq!(at, h.card, "{mode}"),
            _ => assert!(at.starts_with(&to), "{mode}: {at:?}"),
        }
        assert_eq!(h.card.exists(), mode != "move", "{mode}: the source");
        has_original(&mut h, mode);
        // importing it again is a duplicate, as ever
        let again = h.dir.join("again.png");
        std::fs::copy(h.dir.join("photo0.png"), &again).unwrap();
        let r = import(&mut h.b, json!({"paths": [again.to_string_lossy()]}));
        assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (0, 0, 1), "{mode}: {r}");
    }
}

#[test]
fn the_review_offers_the_original_as_a_file_to_import() {
    let mut h = held("review");
    let found = crate::import::scan(&mut h.b, &[h.card.to_string_lossy().to_string()]);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].duplicate.clone(), found[0].existing), (None, None));
}

/// The review that opens at once looks for duplicates in the background: the original is none there either, until the
/// photo has it.
#[test]
fn the_background_check_of_the_review_does_not_call_the_original_a_duplicate() {
    use crate::import::{ScanInput, ScanProgress, check};
    let duplicates = |h: &mut Held| {
        let paths = vec![h.card.to_string_lossy().to_string()];
        let (input, paths) = ScanInput::new(&mut h.b, &paths);
        let (out, plan) = check::list_with(input, &paths, &ScanProgress::default(), true);
        assert_eq!(out.candidates.iter().filter(|c| c.duplicate.is_some()).count(), 0);
        let checker = check::Checker::start(plan);
        let t = std::time::Instant::now();
        while !checker.progress().finished {
            assert!(t.elapsed() < std::time::Duration::from_secs(30), "the check ends");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        checker
            .take()
            .into_iter()
            .filter_map(|f| if let check::Found::Duplicate { existing, .. } = f { Some(existing) } else { None })
            .collect::<Vec<_>>()
    };
    let mut h = held("check");
    assert_eq!(duplicates(&mut h), []);
    let other = h.dir.join("card").join("second.png");
    std::fs::copy(&h.card, &other).unwrap();
    import(&mut h.b, json!({"paths": [other.to_string_lossy()]}));
    assert_eq!(duplicates(&mut h), [Some(h.ib.0)], "it has its original now");
    // in Recently Deleted it is listed, as it was: the review asks what to do with those
    let mut h = held("check-deleted");
    h.b.execute("photo.delete", &json!({"ids": [h.ib.0]})).unwrap();
    assert_eq!(duplicates(&mut h), [Some(h.ib.0)]);
}

/// Importing a copy of photo `ib` leaves it as it is: the copy is a duplicate, or a photo of its own where duplicates are
/// imported.
fn takes_no_file(h: &mut Held, what: &str) {
    let before = file(&h.b, h.ib);
    let paths = vec![h.card.to_string_lossy().to_string()];
    let found = crate::import::scan(&mut h.b, &paths);
    assert_eq!(found[0].existing, Some(h.ib.0), "{what}: the review");
    let r = import(&mut h.b, json!({"paths": paths}));
    assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (0, 0, 1), "{what}: {r}");
    let r = import(&mut h.b, json!({"paths": paths, "importDuplicates": true}));
    assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (0, 1, 0), "{what}: {r}");
    assert_eq!(file(&h.b, h.ib), before, "{what}");
    assert_eq!(h.b.catalog.photos().count(), 2, "{what}");
}

/// An original that came and was lost since is a file gone missing, as any other: the person locates it.
#[test]
fn a_photo_whose_original_came_and_was_lost_takes_no_file() {
    let mut h = held("came-and-lost");
    super::testing::deliver_original(&mut h.b, &h.key.clone(), h.ib);
    super::testing::lose_original(&mut h.b, h.ib);
    takes_no_file(&mut h, "lost");
}

#[test]
fn a_photo_of_a_group_this_device_left_takes_no_file() {
    let mut h = held("left");
    h.b.execute("sync.leave", &json!({})).unwrap();
    assert!(h.b.catalog.photo(h.ib).is_some(), "it stays listed");
    takes_no_file(&mut h, "left");
}

/// Just after a start, while sync's record of the photos is still being read, or hasn't been begun with.
#[test]
fn an_import_just_after_a_start_finds_the_waiting_photo() {
    for begun in [true, false] {
        let mut h = held(&format!("start-{begun}"));
        super::flush(&mut h.b);
        h.b.device_sync.lib = None;
        if begun {
            h.b.device_sync.open_apart = Some(1);
            super::opening(&mut h.b);
            assert!(h.b.device_sync.opening.is_some());
            let found = crate::import::scan(&mut h.b, &[h.card.to_string_lossy().to_string()]);
            assert_eq!(found[0].existing, None, "the review");
            assert!(h.b.device_sync.opening.is_some(), "the review doesn't wait for it");
        }
        let r = import(&mut h.b, json!({"paths": [h.card.to_string_lossy()]}));
        assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (1, 0, 0), "begun: {begun}: {r}");
        has_original(&mut h, "start");
    }
}

/// Asked for as a duplicate, the original is a photo of its own, and the one that waits goes on waiting.
#[test]
fn a_duplicate_asked_for_is_a_photo_of_its_own() {
    let mut h = held("asked");
    let before = file(&h.b, h.ib);
    let r = import(&mut h.b, json!({"paths": [h.card.to_string_lossy()], "importDuplicates": true}));
    assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (0, 1, 0), "{r}");
    assert_eq!((h.b.catalog.photos().count(), file(&h.b, h.ib)), (2, before));
    assert!(h.b.original_elsewhere(h.ib));
}

/// Where the file can't be looked at, it may well be there.
#[cfg(unix)]
#[test]
fn a_photo_whose_file_cannot_be_looked_at_takes_no_file() {
    use std::os::unix::fs::PermissionsExt;
    let mut h = held("no-permission");
    let at = file(&h.b, h.ib);
    let folder = at.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&folder).unwrap();
    let allow = |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    allow(0o000);
    if at.try_exists().is_err() {
        takes_no_file(&mut h, "no permission");
    } else {
        lcc_testkit::skip!(System, "run by root, who may look everywhere");
    }
    allow(0o755);
}

#[test]
fn two_copies_of_it_give_one_original_and_one_duplicate() {
    let mut h = held("two");
    let other = h.dir.join("card").join("same-again.png");
    std::fs::copy(&h.card, &other).unwrap();
    let r = import(&mut h.b, json!({"paths": [h.card.to_string_lossy(), other.to_string_lossy()]}));
    assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (1, 0, 1), "{r}");
    assert_eq!(r["duplicates"][0]["existing"], h.ib.0, "{r}");
    has_original(&mut h, "two");
}

#[test]
fn a_named_album_takes_the_photo() {
    let mut h = held("album");
    let r = import(&mut h.b, json!({"paths": [h.card.to_string_lossy()], "albumName": "Card"}));
    assert_eq!(count(&r, "originals"), 1, "{r}");
    assert!(h.b.catalog.albums().any(|a| a.name == "Card" && a.photos == [h.ib]), "{r}");
    has_original(&mut h, "album");
}

#[test]
fn a_file_browsed_first_is_still_the_original() {
    let mut h = held("browsed");
    let folder = h.card.parent().unwrap().to_string_lossy().to_string();
    import(&mut h.b, json!({"paths": [folder], "local": true}));
    let r = import(&mut h.b, json!({"paths": [h.card.to_string_lossy()]}));
    assert_eq!(count(&r, "originals"), 1, "{r}");
    has_original(&mut h, "browsed");
}

#[test]
fn one_in_recently_deleted_comes_back_with_its_original() {
    let mut h = held("deleted");
    h.b.execute("photo.delete", &json!({"ids": [h.ib.0]})).unwrap();
    let skipped = import(&mut h.b, json!({"paths": [h.card.to_string_lossy()], "onDeleted": "skip"}));
    assert_eq!((count(&skipped, "originals"), count(&skipped, "imported"), count(&skipped, "duplicates")), (0, 0, 1), "{skipped}");
    let r = import(&mut h.b, json!({"paths": [h.card.to_string_lossy()]}));
    assert_eq!((count(&r, "originals"), count(&r, "restored"), count(&r, "imported")), (1, 1, 0), "{r}");
    has_original(&mut h, "deleted");
}

#[test]
fn undoing_the_import_leaves_the_photo_waiting_again() {
    let mut h = held("undo");
    let before = file(&h.b, h.ib);
    import(&mut h.b, json!({"paths": [h.card.to_string_lossy()]}));
    has_original(&mut h, "undo");
    h.b.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(file(&h.b, h.ib), before);
    swap(&mut h.a, &h.ap, &mut h.b, &h.bp);
    assert!(h.b.device_sync.lib.as_ref().unwrap().replica.photos[&h.key].have == Depth::Thumb, "its thumbnail is held, as before");
    assert!(h.b.original_elsewhere(h.ib));
    h.b.execute("edit.redo", &json!({})).unwrap();
    has_original(&mut h, "redo");
}

/// An original that sync brought and that is gone since is lost: it is no photo waiting for its original.
#[test]
fn an_original_sync_brought_that_is_gone_is_missing_after_every_look() {
    let mut h = held("lost");
    super::testing::deliver_original(&mut h.b, &h.key.clone(), h.ib);
    super::testing::lose_original(&mut h.b, h.ib);
    // (a look at the photo alone, and one at every photo as after a start)
    h.b.execute("photo.rate", &json!({"ids": [h.ib.0], "rating": 5})).unwrap();
    swap(&mut h.a, &h.ap, &mut h.b, &h.bp);
    assert!(!h.b.original_elsewhere(h.ib), "touched");
    h.b.device_sync.lib.as_mut().unwrap().revision = None;
    swap(&mut h.a, &h.ap, &mut h.b, &h.bp);
    assert!(!h.b.original_elsewhere(h.ib), "after a start");
    assert_eq!(h.b.device_sync.lib.as_ref().unwrap().replica.photos[&h.key].have, Depth::Full);
}

#[test]
fn a_file_out_of_reach_elsewhere_is_still_held() {
    let dir = lcc_testkit::TempDir::new("lcc-engine-original-unplugged");
    let (mut a, _) = offline(&dir, "a");
    let drive = dir.join("drive");
    std::fs::create_dir_all(&drive).unwrap();
    write_png(&drive.join("one.png"), 5);
    let copy = dir.join("copy.png");
    std::fs::copy(drive.join("one.png"), &copy).unwrap();
    import(&mut a, json!({"paths": [drive.join("one.png").to_string_lossy()]}));
    // (the drive is unplugged)
    std::fs::rename(&drive, dir.join("elsewhere")).unwrap();
    let r = import(&mut a, json!({"paths": [copy.to_string_lossy()]}));
    assert_eq!((count(&r, "originals"), count(&r, "imported"), count(&r, "duplicates")), (0, 0, 1), "{r}");
    assert!(!Path::new(&file(&a, PhotoId(a.catalog.photos().next().unwrap().id.0))).exists());
}
