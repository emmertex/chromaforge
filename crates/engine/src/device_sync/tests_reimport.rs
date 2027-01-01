//! A photo removed from the catalogue, then imported and shared again, is newly met: its blank values don't replace
//! what another device holds (`docs/sync.md` ▸ A photo removed and imported again).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lcc_catalog::PhotoId;
use serde_json::{Value, json};

use super::testing::*;
use crate::Session;

/// rating, flag, label, exposure, caption, keywords
type Values = (u8, String, String, f64, String, Vec<String>);

fn values(s: &Session, id: u64) -> Values {
    let p = s.catalog.photo(PhotoId(id)).unwrap();
    let exposure = lcc_develop::controls::get(&p.develop, "light.exposure").unwrap_or_default();
    let caption = serde_json::to_value(&p.meta).unwrap()["caption"].as_str().unwrap_or_default().to_string();
    let mut keywords = p.meta.keywords.clone();
    keywords.sort();
    (p.rating, format!("{:?}", p.flag), format!("{:?}", p.label), exposure, caption, keywords)
}

fn run(s: &mut Session, id: u64, command: &str, mut params: Value) {
    // (so that each edit has a later time than the one before)
    std::thread::sleep(std::time::Duration::from_millis(5));
    s.selection = crate::Selection::single(PhotoId(id));
    params["ids"] = json!([id]);
    s.execute(command, &params).unwrap();
}

fn everything(s: &mut Session, id: u64, rating: u8, flag: &str, label: &str, exposure: f64, words: &str) {
    run(s, id, "photo.rate", json!({"rating": rating}));
    run(s, id, "photo.flag", json!({"flag": flag}));
    run(s, id, "photo.label", json!({"label": label}));
    run(s, id, "develop.set", json!({"control": "light.exposure", "value": exposure}));
    run(s, id, "photo.setMeta", json!({"caption": words, "keywords": [words]}));
}

struct Pair {
    a: Session,
    ap: lcc_peer::Peer,
    b: Session,
    bp: lcc_peer::Peer,
    /// the photo at A, and at B
    ia: u64,
    ib: u64,
    dir: lcc_testkit::TempDir,
}

impl Pair {
    /// A's photo, listed at B.
    fn new(name: &str) -> Pair {
        let dir = lcc_testkit::TempDir::new(&format!("lcc-engine-reimport-{name}"));
        let (a, ap, b, bp, ia, _key, ib) = shared_n(&dir, "thumbnails", 1);
        Pair { a, ap, b, bp, ia, ib: ib.0, dir }
    }

    fn sync(&mut self) {
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
    }

    fn remove(&mut self) {
        run(&mut self.a, self.ia, "photo.removeFromCatalog", json!({}));
    }

    /// The same file imported again at A, and put back into the shared collection.
    fn import_again(&mut self) {
        self.import_only();
        self.share_again();
    }

    fn import_only(&mut self) {
        let path = self.dir.join("photo0.png");
        let added = self.a.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        self.ia = added["imported"][0].as_u64().expect("imported again");
    }

    fn share_again(&mut self) {
        let trip = self.a.catalog.albums().find(|x| x.name == "Trip").unwrap().id.0;
        self.a.execute("album.addPhotos", &json!({"id": trip, "ids": [self.ia]})).unwrap();
    }

    fn both(&self, what: &str) -> Values {
        let (a, b) = (values(&self.a, self.ia), values(&self.b, self.ib));
        assert_eq!(a, b, "{what}");
        a
    }

    fn quiet(&self, what: &str) {
        let owes = |s: &Session, to: &lcc_peer::Peer| s.device_sync.lib.as_ref().unwrap().replica.has_outgoing(&to.device_id);
        assert!(!owes(&self.a, &self.bp) && !owes(&self.b, &self.ap), "{what}: nothing more to send");
    }

    /// Writes A's replica, forgets it and reads it again: what a restart does.
    fn restart_a(&mut self) {
        super::flush(&mut self.a);
        self.a.device_sync.lib = None;
        super::ensure_lib(&mut self.a);
    }

    /// B's tick: its edit gets its time now, not when the next exchange comes.
    fn look_b(&mut self) {
        let mut l = self.b.device_sync.lib.take().unwrap();
        super::catalog::scan(&self.b, &mut l);
        self.b.device_sync.lib = Some(l);
    }

    /// The tick's look at A's catalogue.
    fn look(&mut self) {
        let mut l = self.a.device_sync.lib.take().unwrap();
        super::catalog::scan(&self.a, &mut l);
        self.a.device_sync.lib = Some(l);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    /// the removal is exchanged before the photo is imported again
    Exchanged,
    /// sync looked at the catalogue in between, then the app was restarted
    Restarted,
    /// the app was closed before sync looked at the catalogue (it looks when it starts)
    RestartedUnseen,
    /// removed and imported again between two looks
    AtOnce,
}

const WHENS: [When; 4] = [When::Exchanged, When::Restarted, When::RestartedUnseen, When::AtOnce];

fn remove_and_import_again(p: &mut Pair, when: When, between: impl FnOnce(&mut Pair)) {
    p.remove();
    match when {
        When::Exchanged => p.sync(),
        When::Restarted => {
            p.look();
            p.restart_a();
        }
        When::RestartedUnseen => {
            p.restart_a();
            p.look();
        }
        When::AtOnce => {}
    }
    between(p);
    p.import_again();
    p.sync();
}

#[test]
fn a_photo_imported_again_takes_back_what_the_other_device_holds() {
    for when in WHENS {
        let what = format!("{when:?}");
        let mut p = Pair::new(&format!("back-{when:?}"));
        everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
        p.sync();
        let was = p.both(&what);
        remove_and_import_again(&mut p, when, |_| {});
        assert_eq!(p.both(&what), was, "{what}");
        p.quiet(&what);
    }
}

/// Taken out of its collection first, the photo is in none when it is removed: nothing but the photo itself changes then.
#[test]
fn a_photo_in_no_collection_when_it_is_removed_is_met_anew_too() {
    for at_once in [false, true] {
        let what = format!("at once: {at_once}");
        let mut p = Pair::new(&format!("loose-{at_once}"));
        everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
        p.sync();
        let was = p.both(&what);
        let trip = p.a.catalog.albums().find(|x| x.name == "Trip").unwrap().id.0;
        p.a.execute("album.removePhotos", &json!({"id": trip, "ids": [p.ia]})).unwrap();
        p.look();
        p.remove();
        if !at_once {
            p.look();
        }
        p.import_only();
        p.look();
        p.share_again();
        p.sync();
        p.ib = p.b.catalog.photos().next().unwrap().id.0;
        assert_eq!(p.both(&what), was, "{what}");
    }
}

#[test]
fn edits_made_on_the_leftover_come_to_the_photo_imported_again() {
    for when in WHENS {
        let what = format!("{when:?}");
        let mut p = Pair::new(&format!("leftover-{when:?}"));
        everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
        p.sync();
        remove_and_import_again(&mut p, when, |p| {
            everything(&mut p.b, p.ib, 2, "reject", "blue", -0.5, "leftover");
            p.look_b();
            std::thread::sleep(std::time::Duration::from_millis(5));
        });
        let v = p.both(&what);
        assert_eq!((v.0, v.3, v.4.as_str(), v.5.as_slice()), (2, -0.5, "leftover", ["leftover".to_string()].as_slice()), "{what}: {v:?}");
        p.quiet(&what);
        // from now on the latest wins
        run(&mut p.a, p.ia, "photo.rate", json!({"rating": 1}));
        p.sync();
        assert_eq!(p.both(&what).0, 1, "{what}: an edit afterwards");
        run(&mut p.b, p.ib, "photo.rate", json!({"rating": 0}));
        p.sync();
        assert_eq!(p.both(&what).0, 0, "{what}: a rating cleared");
    }
}

#[test]
fn an_edit_made_after_importing_again_wins() {
    for shared_first in [true, false] {
        let what = format!("shared before the edit: {shared_first}");
        let mut p = Pair::new(&format!("edit-after-{shared_first}"));
        everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
        p.sync();
        p.remove();
        p.sync();
        p.import_only();
        if shared_first {
            p.share_again();
        }
        // (the tick after the import)
        p.look();
        run(&mut p.a, p.ia, "photo.rate", json!({"rating": 5}));
        if !shared_first {
            p.look();
            p.share_again();
        }
        p.sync();
        let v = p.both(&what);
        assert_eq!((v.0, v.4.as_str()), (5, "before"), "{what}: {v:?}");
    }
}

/// A PNG the same each time, with `rating` and `caption` in its XMP.
fn write_rated(path: &std::path::Path, rating: i8, caption: &str) {
    let img = lcc_raster::Rgba8 { width: 16, height: 12, data: (0..16 * 12).map(|i| [(i % 16 * 9) as u8, 3, 7, 255]).collect() };
    let mut file = lcc_meta::Metadata { rating: Some(rating), ..Default::default() };
    file.caption = Some(caption.into());
    let xmp = lcc_meta::write_xmp(&file, None);
    let meta = lcc_codecs::EncodeMeta { xmp: Some(&xmp), ..Default::default() };
    std::fs::write(path, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &meta).unwrap()).unwrap();
}

#[test]
fn what_the_file_carries_is_old_and_what_was_set_wins() {
    for set in [true, false] {
        let what = format!("set on the other: {set}");
        let mut p = Pair::new(&format!("file-{set}"));
        // (the collection's photo is replaced by one whose file says something)
        let src = p.dir.join("rated.png");
        write_rated(&src, 3, "from the file");
        let added = p.a.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        p.ia = added["imported"][0].as_u64().unwrap();
        p.share_again();
        p.sync();
        let key = key_of(&p.a, p.ia).unwrap();
        p.ib = p.b.device_sync.lib.as_ref().unwrap().keys[&key].0;
        if set {
            run(&mut p.b, p.ib, "photo.rate", json!({"rating": 2}));
        } else {
            run(&mut p.b, p.ib, "photo.rate", json!({"rating": 0}));
        }
        run(&mut p.b, p.ib, "photo.setMeta", json!({"caption": ""}));
        p.sync();
        p.remove();
        p.sync();
        let added = p.a.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        p.ia = added["imported"][0].as_u64().unwrap();
        p.share_again();
        p.sync();
        let v = p.both(&what);
        // (a rating set, or cleared, by a person beats the file's; a caption removed by one stays removed)
        assert_eq!(v.0, if set { 2 } else { 0 }, "{what}: {v:?}");
        assert_eq!(v.4, "from the file", "{what}: the file's caption reaches a device that has none, {v:?}");
    }
}

#[test]
fn undoing_the_removal_is_not_a_new_import() {
    for exchanged in [false, true] {
        let what = format!("exchanged: {exchanged}");
        let mut p = Pair::new(&format!("undo-{exchanged}"));
        everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
        p.sync();
        let was = p.both(&what);
        p.remove();
        p.look();
        if exchanged {
            p.sync();
        }
        // a later edit at B, which the undo must not replace with what A had
        run(&mut p.b, p.ib, "photo.rate", json!({"rating": 2}));
        run(&mut p.a, p.ia, "edit.undo", json!({}));
        p.sync();
        let v = p.both(&what);
        assert_eq!((v.0, v.1.clone(), v.4.clone()), (2, was.1.clone(), was.4.clone()), "{what}: {v:?}");
        p.quiet(&what);
    }
}

#[test]
fn an_edit_not_yet_sent_survives_a_removal_that_is_undone() {
    let mut p = Pair::new("undo-unsent");
    everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
    p.look();
    p.remove();
    p.look();
    run(&mut p.a, p.ia, "edit.undo", json!({}));
    p.sync();
    assert_eq!(p.both("unsent").0, 4);
}

#[test]
fn a_third_device_gets_and_keeps_the_same() {
    let mut p = Pair::new("three");
    let (mut c, cp) = offline(&p.dir, "c");
    let g = {
        let la = p.a.device_sync.lib.as_mut().unwrap();
        la.replica.invited.insert(cp.device_id.clone());
        la.replica.group.clone().unwrap()
    };
    c.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &cp.name, super::now_ms()).unwrap();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    let cid = {
        let trip = p.a.catalog.albums().find(|x| x.name == "Trip").unwrap().id.0;
        p.a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string()
    };
    c.execute("sync.take", &json!({"collection": cid, "take": "thumbnails"})).unwrap();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    let key = key_of(&p.a, p.ia).unwrap();
    let ic = c.device_sync.lib.as_ref().unwrap().keys[&key].0;
    everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
    p.sync();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    p.remove();
    p.sync();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    // only C edits its leftover
    run(&mut c, ic, "photo.rate", json!({"rating": 2}));
    p.import_again();
    p.sync();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    p.sync();
    let v = p.both("three");
    assert_eq!((v.0, v.4.as_str()), (2, "before"), "{v:?}");
    assert_eq!(values(&c, ic), v, "C");
}

#[test]
fn a_leftover_deleted_meanwhile_is_listed_again() {
    let mut p = Pair::new("deleted");
    everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
    p.sync();
    p.remove();
    p.sync();
    run(&mut p.b, p.ib, "photo.delete", json!({}));
    p.look_b();
    p.import_again();
    p.sync();
    assert!(!p.b.catalog.photo(PhotoId(p.ib)).unwrap().deleted);
    assert_eq!(p.both("deleted").0, 4);
    // deleted after that, it goes from both as ever
    run(&mut p.b, p.ib, "photo.delete", json!({}));
    p.sync();
    assert!(p.a.catalog.photo(PhotoId(p.ia)).unwrap().deleted);
}

#[test]
fn a_removal_undone_on_the_receiving_device_is_as_if_it_had_not_been() {
    for exchanged in [false, true] {
        let what = format!("exchanged: {exchanged}");
        let mut p = Pair::new(&format!("undo-there-{exchanged}"));
        everything(&mut p.a, p.ia, 4, "pick", "red", 1.0, "before");
        p.sync();
        let was = p.both(&what);
        let key = key_of(&p.a, p.ia).unwrap();
        run(&mut p.b, p.ib, "photo.removeFromCatalog", json!({}));
        p.look_b();
        if exchanged {
            p.sync();
        }
        run(&mut p.b, p.ib, "edit.undo", json!({}));
        p.look_b();
        p.sync();
        assert_eq!(p.both(&what), was, "{what}");
        for (s, id) in [(&p.a, p.ia), (&p.b, p.ib)] {
            let r = &s.device_sync.lib.as_ref().unwrap().replica;
            assert!(r.photos.get(&key).is_some_and(|e| e.ghost.is_none()), "{what}: known as a photo that is here");
            let trip = s.catalog.albums().find(|x| x.name == "Trip").unwrap();
            assert!(trip.photos.contains(&PhotoId(id)), "{what}: still in the collection");
            let listed = r.collection_of_album(trip.id.0).unwrap().to_string();
            assert!(r.members_of(&listed).any(|k| *k == key), "{what}: still shared");
        }
        // an edit afterwards still goes over
        run(&mut p.b, p.ib, "photo.rate", json!({"rating": 1}));
        p.sync();
        assert_eq!(p.both(&what).0, 1, "{what}");
    }
}
