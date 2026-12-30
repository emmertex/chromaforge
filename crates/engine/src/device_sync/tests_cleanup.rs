//! A photo the sharer removed leaves the device that only has its thumbnail (`docs/sync.md` ▸ A photo removed on the
//! sharer), and stays wherever that is in doubt.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use lcc_catalog::{Op, PhotoId, Source};
use lcc_sync::pill::Depth;
use serde_json::{Value, json};

use super::testing::*;
use crate::Session;

fn run(s: &mut Session, ids: &[u64], command: &str, mut params: Value) -> Value {
    // (so that each edit has a later time than the one before)
    std::thread::sleep(std::time::Duration::from_millis(3));
    s.selection = crate::Selection::single(PhotoId(ids[0]));
    params["ids"] = json!(ids);
    s.execute(command, &params).unwrap()
}

/// The tick's look, then its clean-up: how many photos went.
fn clean(s: &mut Session) -> usize {
    let mut l = s.device_sync.lib.take().unwrap();
    super::catalog::scan(s, &mut l);
    let n = super::cleanup::run(s, &mut l, &HashSet::new());
    s.device_sync.lib = Some(l);
    n
}

struct Pair {
    dir: lcc_testkit::TempDir,
    a: Session,
    ap: lcc_peer::Peer,
    b: Session,
    bp: lcc_peer::Peer,
    /// the photos at A and at B
    ia: Vec<u64>,
    ib: Vec<u64>,
    keys: Vec<String>,
    trip: u64,
    cid: String,
}

impl Pair {
    /// A's `n` photos in Trip, listed at B with their thumbnails.
    fn new(name: &str, n: usize, allow: &str, take: &str) -> Pair {
        let dir = lcc_testkit::TempDir::new(&format!("lcc-engine-cleanup-{name}"));
        let (mut a, ap) = offline(&dir, "a");
        let (mut b, bp) = offline(&dir, "b");
        let paths: Vec<String> = (0..n)
            .map(|i| {
                let src = dir.join(format!("photo{i}.png"));
                write_png(&src, 7 + 31 * i);
                src.to_string_lossy().to_string()
            })
            .collect();
        let imported = a.execute("library.import", &json!({"paths": paths})).unwrap();
        let ia: Vec<u64> = imported["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
        run(&mut a, &ia, "album.addPhotos", json!({"id": trip}));
        offline_group(&mut a, &ap, &mut b, &bp);
        a.execute("sync.allow", &json!({"album": trip, "allow": allow})).unwrap();
        let cid = a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
        swap(&mut a, &ap, &mut b, &bp);
        b.execute("sync.take", &json!({"collection": cid, "take": take})).unwrap();
        swap(&mut a, &ap, &mut b, &bp);
        let keys: Vec<String> = ia.iter().map(|id| key_of(&a, *id).unwrap()).collect();
        let ib: Vec<u64> = keys.iter().map(|k| b.device_sync.lib.as_ref().unwrap().keys[k].0).collect();
        let mut p = Pair { dir, a, ap, b, bp, ia, ib, keys, trip, cid };
        p.thumbnails();
        p
    }

    fn plain(name: &str) -> Pair {
        Pair::new(name, 2, "preview", "thumbnails")
    }

    fn sync(&mut self) {
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
    }

    /// The thumbnails B waits for arrive.
    fn thumbnails(&mut self) {
        let bytes = proxy_bytes(64, 40, true);
        for w in wants_of(&mut self.b, &self.ap.device_id) {
            deliver(&mut self.b, &w, &bytes);
        }
    }

    /// A removes its first photo from the catalogue, and B hears of it.
    fn remove(&mut self) {
        run(&mut self.a, &self.ia[..1], "photo.removeFromCatalog", json!({}));
        self.sync();
    }

    fn at_b(&self, i: usize) -> Option<&lcc_catalog::Photo> {
        let id = *self.b.device_sync.lib.as_ref().unwrap().keys.get(&self.keys[i])?;
        self.b.catalog.photo(id).map(|p| &**p)
    }

    fn listed(&self) -> bool {
        self.at_b(0).is_some()
    }

    fn thumbnail_of(&self, id: u64) -> PathBuf {
        let p = self.b.catalog.photo(PhotoId(id)).unwrap();
        crate::smart::sharded_file_path(self.b.media.thumb_dir.as_ref().unwrap(), p)
    }

    fn trip_at_b(&self) -> Vec<PhotoId> {
        self.b.catalog.albums().find(|x| x.name == "Trip").unwrap().photos.clone()
    }

    fn entry(&self) -> lcc_sync::replica::PhotoEntry {
        self.b.device_sync.lib.as_ref().unwrap().replica.photos[&self.keys[0]].clone()
    }

    fn restart_b(&mut self) {
        super::flush(&mut self.b);
        self.b.device_sync.lib = None;
        super::ensure_lib(&mut self.b);
    }

    /// Nothing more goes either way, and A is as it was.
    fn settled(&mut self, what: &str) {
        let held = |s: &Session| {
            let albums: BTreeMap<String, Vec<PhotoId>> = s.catalog.albums().map(|a| (a.name.clone(), a.photos.clone())).collect();
            let photos: BTreeMap<u64, (u8, bool)> = s.catalog.photos().map(|p| (p.id.0, (p.rating, p.deleted))).collect();
            (albums, photos)
        };
        let before = held(&self.a);
        self.sync();
        assert_eq!(held(&self.a), before, "{what}: the sharer is as it was");
        for (s, to) in [(&self.a, &self.bp), (&self.b, &self.ap)] {
            assert!(!s.device_sync.lib.as_ref().unwrap().replica.has_outgoing(&to.device_id), "{what}: nothing more to send");
        }
    }
}

type Values = (u8, String, String, f64, String);

fn values(s: &Session, id: u64) -> Values {
    let p = s.catalog.photo(PhotoId(id)).unwrap();
    let exposure = lcc_develop::controls::get(&p.develop, "light.exposure").unwrap_or_default();
    let caption = serde_json::to_value(&p.meta).unwrap()["caption"].as_str().unwrap_or_default().to_string();
    (p.rating, format!("{:?}", p.flag), format!("{:?}", p.label), exposure, caption)
}

fn everything(s: &mut Session, id: u64, rating: u8, exposure: f64, words: &str) {
    run(s, &[id], "photo.rate", json!({"rating": rating}));
    run(s, &[id], "photo.flag", json!({"flag": "pick"}));
    run(s, &[id], "photo.label", json!({"label": "red"}));
    run(s, &[id], "develop.set", json!({"control": "light.exposure", "value": exposure}));
    run(s, &[id], "photo.setMeta", json!({"caption": words}));
}

#[test]
fn a_photo_removed_on_the_sharer_leaves_with_its_thumbnail() {
    let mut p = Pair::plain("gone");
    let (gone, kept) = (p.thumbnail_of(p.ib[0]), p.thumbnail_of(p.ib[1]));
    assert!(gone.is_file() && kept.is_file());
    let steps = (p.b.undo.len(), p.b.redo.len());
    p.b.selection = crate::Selection::single(PhotoId(p.ib[0]));
    p.remove();
    assert_eq!(clean(&mut p.b), 1);
    assert!(!p.listed() && p.b.catalog.photo(PhotoId(p.ib[0])).is_none());
    assert!(p.at_b(1).is_some() && !gone.exists() && kept.is_file());
    assert_eq!((p.b.undo.len(), p.b.redo.len()), steps, "no undo step");
    assert!(p.b.selection.ids.iter().chain(&p.b.selection.active).all(|id| p.b.catalog.photo(*id).is_some()));
    assert!(p.entry().ghost.is_some() && p.entry().have == Depth::None);
    assert!(wants_of(&mut p.b, &p.ap.device_id.clone()).is_empty(), "not asked for again");
    assert_eq!(clean(&mut p.b), 0);
    p.settled("gone");
    assert!(!p.listed());
    p.restart_b();
    assert_eq!(clean(&mut p.b), 0);
    p.settled("after a restart");
    assert!(!p.listed() && p.entry().ghost.is_some());
}

#[test]
fn leftovers_from_before_go_at_the_first_look() {
    let mut p = Pair::plain("leftover");
    p.remove();
    // (what an older version leaves: out of the collection, still in the catalogue)
    assert!(p.listed() && p.trip_at_b().len() == 1);
    p.restart_b();
    assert_eq!(clean(&mut p.b), 1, "with the sharer away");
    assert!(!p.listed());
}

#[test]
fn taken_out_of_a_collection_and_put_back_it_is_listed_again() {
    let mut p = Pair::plain("put-back");
    everything(&mut p.a, p.ia[0], 4, 1.0, "before");
    p.sync();
    let was = values(&p.b, p.ib[0]);
    run(&mut p.a, &p.ia[..1], "album.removePhotos", json!({"id": p.trip}));
    p.sync();
    assert_eq!(clean(&mut p.b), 1);
    run(&mut p.a, &p.ia[..1], "album.addPhotos", json!({"id": p.trip}));
    p.sync();
    let again = p.at_b(0).expect("listed again").id;
    assert!(p.trip_at_b().contains(&again));
    assert_eq!(values(&p.b, again.0), was);
    p.thumbnails();
    assert!(p.thumbnail_of(again.0).is_file(), "the thumbnail is fetched again");
    assert_eq!(clean(&mut p.b), 0);
    p.settled("put back");
    // and edits go over as before
    run(&mut p.b, &[again.0], "photo.rate", json!({"rating": 1}));
    p.sync();
    assert_eq!(values(&p.a, p.ia[0]).0, 1);
}

#[test]
fn an_undo_on_the_sharer_lists_it_again() {
    let mut p = Pair::plain("undo");
    everything(&mut p.a, p.ia[0], 4, 1.0, "before");
    p.sync();
    let was = values(&p.b, p.ib[0]);
    p.remove();
    assert_eq!(clean(&mut p.b), 1);
    p.a.execute("edit.undo", &json!({})).unwrap();
    p.sync();
    let again = p.at_b(0).expect("listed again").id.0;
    assert_eq!((values(&p.b, again), values(&p.a, p.ia[0])), (was.clone(), was));
    p.settled("undone");
}

/// Removed, cleaned up, imported and shared again: what either side holds comes back.
#[test]
fn a_photo_imported_again_takes_back_the_values_kept() {
    for restart in [false, true] {
        let what = format!("restarted: {restart}");
        let mut p = Pair::plain(&format!("reimport-{restart}"));
        everything(&mut p.a, p.ia[0], 4, 1.0, "before");
        p.sync();
        // (set on the other device only, after)
        everything(&mut p.b, p.ib[0], 2, -0.5, "there");
        p.sync();
        let was = values(&p.a, p.ia[0]);
        assert_eq!(was.4, "there");
        // (the steps there would keep the photo until the app is started again)
        p.b.undo.clear();
        p.remove();
        p.sync();
        assert_eq!(clean(&mut p.b), 1, "{what}");
        if restart {
            p.restart_b();
            super::flush(&mut p.a);
            p.a.device_sync.lib = None;
            super::ensure_lib(&mut p.a);
        }
        let added = p.a.execute("library.import", &json!({"paths": [p.dir.join("photo0.png").to_string_lossy()]})).unwrap();
        p.ia[0] = added["imported"][0].as_u64().unwrap();
        run(&mut p.a, &p.ia[..1], "album.addPhotos", json!({"id": p.trip}));
        p.sync();
        let again = p.at_b(0).expect("listed again").id.0;
        assert_eq!(values(&p.a, p.ia[0]), was, "{what}: at the sharer");
        assert_eq!(values(&p.b, again), was, "{what}: at the other device");
        p.settled(&what);
    }
}

#[test]
fn an_edit_not_yet_confirmed_keeps_the_photo_until_it_is() {
    let mut p = Pair::plain("unsent");
    run(&mut p.b, &p.ib[..1], "photo.rate", json!({"rating": 3}));
    run(&mut p.a, &p.ia[..1], "photo.removeFromCatalog", json!({}));
    // (A's news arrives; B's rating hasn't gone anywhere)
    hand_over(&mut p.a, &p.ap, &mut p.b, &p.bp);
    assert!(p.trip_at_b().len() == 1);
    assert_eq!(clean(&mut p.b), 0);
    assert!(p.listed());
    p.b.undo.clear();
    assert_eq!(clean(&mut p.b), 0, "still not confirmed");
    p.sync();
    assert_eq!(clean(&mut p.b), 1);
    assert_eq!(p.entry().ghost.unwrap().values["rating"], json!(3));
    let added = p.a.execute("library.import", &json!({"paths": [p.dir.join("photo0.png").to_string_lossy()]})).unwrap();
    p.ia[0] = added["imported"][0].as_u64().unwrap();
    run(&mut p.a, &p.ia[..1], "album.addPhotos", json!({"id": p.trip}));
    p.sync();
    assert_eq!(values(&p.a, p.ia[0]).0, 3);
}

/// Each way of being in doubt keeps the photo.
#[test]
fn it_stays_when_nothing_says_the_sharer_removed_it() {
    for case in ["take none", "collection deleted", "grant withdrawn", "this device left", "the sharer left", "not heard of yet"] {
        let mut p = Pair::plain(&format!("keep-{}", case.replace(' ', "-")));
        match case {
            "take none" => {
                p.b.execute("sync.take", &json!({"collection": p.cid, "take": "none"})).unwrap();
                p.sync();
            }
            "collection deleted" => {
                p.a.execute("album.delete", &json!({"id": p.trip})).unwrap();
                p.sync();
            }
            "grant withdrawn" => {
                p.a.execute("sync.allow", &json!({"album": p.trip, "allow": "none"})).unwrap();
                p.sync();
            }
            "this device left" => {
                p.b.execute("sync.leave", &json!({})).unwrap();
            }
            "the sharer left" => {
                p.a.execute("sync.leave", &json!({})).unwrap();
                p.sync();
            }
            _ => {
                run(&mut p.a, &p.ia[..1], "photo.removeFromCatalog", json!({}));
            }
        }
        assert_eq!(clean(&mut p.b), 0, "{case}");
        assert!(p.listed(), "{case}");
    }
}

/// A removal heard of, then the collection let go: still kept.
#[test]
fn it_stays_when_the_collection_is_not_taken_or_the_removal_was_made_here() {
    let mut p = Pair::plain("let-go");
    p.remove();
    p.b.execute("sync.take", &json!({"collection": p.cid, "take": "none"})).unwrap();
    assert_eq!(clean(&mut p.b), 0);
    assert!(p.listed());
    p.b.execute("sync.take", &json!({"collection": p.cid, "take": "thumbnails"})).unwrap();
    assert_eq!(clean(&mut p.b), 1, "taken again, it is a removal again");

    let mut p = Pair::new("taken-out-here", 2, "sync", "fullSync");
    let album = p.b.catalog.albums().find(|x| x.name == "Trip").unwrap().id.0;
    run(&mut p.b, &p.ib[..1], "album.removePhotos", json!({"id": album}));
    p.sync();
    assert_eq!(clean(&mut p.b), 0);
    assert!(p.listed());
}

#[test]
fn it_stays_when_this_device_uses_it() {
    for case in ["album", "virtual copy", "recently deleted", "stack", "editing", "undo step", "redo step", "travelling"] {
        let mut p = Pair::plain(&format!("used-{}", case.replace(' ', "-")));
        let id = p.ib[0];
        match case {
            "album" => {
                let own = p.b.execute("album.create", &json!({"name": "Mine"})).unwrap()["id"].as_u64().unwrap();
                run(&mut p.b, &[id], "album.addPhotos", json!({"id": own}));
                p.b.undo.clear();
            }
            "virtual copy" => {
                run(&mut p.b, &[id], "photo.virtualCopy", json!({}));
                p.b.undo.clear();
            }
            "recently deleted" => {
                run(&mut p.b, &[id], "photo.delete", json!({}));
                p.b.undo.clear();
            }
            "stack" => {
                run(&mut p.b, &p.ib.clone(), "stack.group", json!({}));
                p.b.undo.clear();
            }
            "editing" => {
                p.b.selection = crate::Selection::single(PhotoId(id));
                p.b.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
            }
            "undo step" => {
                run(&mut p.b, &[id], "photo.rate", json!({"rating": 1}));
            }
            "redo step" => {
                run(&mut p.b, &[id], "photo.rate", json!({"rating": 1}));
                p.b.execute("edit.undo", &json!({})).unwrap();
            }
            _ => {}
        }
        p.sync();
        run(&mut p.a, &p.ia[..1], "photo.removeFromCatalog", json!({}));
        p.sync();
        let n = if case == "travelling" {
            let mut l = p.b.device_sync.lib.take().unwrap();
            super::catalog::scan(&p.b, &mut l);
            let n = super::cleanup::run(&mut p.b, &mut l, &HashSet::from([p.keys[0].clone()]));
            p.b.device_sync.lib = Some(l);
            n
        } else {
            clean(&mut p.b)
        };
        assert_eq!(n, 0, "{case}");
        assert!(p.listed() && p.b.catalog.photo(PhotoId(id)).is_some(), "{case}");
        // (and the steps before are still there to undo)
        if case == "undo step" {
            p.b.execute("edit.undo", &json!({})).unwrap();
        }
    }
}

#[test]
fn a_photo_whose_original_is_here_is_never_touched() {
    let mut p = Pair::new("original", 2, "serve", "fullQuality");
    let id = PhotoId(p.ib[0]);
    original_arrives(&mut p.b, id, &p.dir.join("photo0.png"));
    let Some(Source::File { path }) = p.b.catalog.photo(id).map(|x| x.source.clone()) else { panic!("a file") };
    p.remove();
    assert_eq!(clean(&mut p.b), 0);
    assert!(p.listed() && Path::new(&path).is_file());
    // (the drive with it is away, or the file was lost)
    std::fs::rename(&path, p.dir.join("away.png")).unwrap();
    p.b.device_sync.lib.as_mut().unwrap().cleaned = None;
    assert_eq!(clean(&mut p.b), 0);
    assert!(p.listed());

    // nor one whose file is elsewhere
    let mut p = Pair::plain("elsewhere");
    let elsewhere = p.dir.join("not-there.png").to_string_lossy().to_string();
    let name = "not-there.png".to_string();
    p.b.apply_system(Op::Relink { id: PhotoId(p.ib[0]), file_name: name, source: Source::File { path: elsewhere }, format: None }).unwrap();
    p.remove();
    assert_eq!(clean(&mut p.b), 0);
    assert!(p.listed());
}

#[test]
fn three_devices_clean_up_and_none_takes_it_from_another() {
    let mut p = Pair::plain("three");
    let (mut c, cp) = offline(&p.dir, "c");
    let g = {
        let la = p.a.device_sync.lib.as_mut().unwrap();
        la.replica.invited.insert(cp.device_id.clone());
        la.replica.group.clone().unwrap()
    };
    c.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &cp.name, super::now_ms()).unwrap();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    c.execute("sync.take", &json!({"collection": p.cid, "take": "thumbnails"})).unwrap();
    swap(&mut p.a, &p.ap, &mut c, &cp);
    p.sync();
    let key = p.keys[0].clone();
    let ic = c.device_sync.lib.as_ref().unwrap().keys[&key];
    p.remove();
    assert_eq!(clean(&mut p.b), 1);
    // B passes on A's removal, not one of its own
    swap(&mut p.b, &p.bp, &mut c, &cp);
    let by = |s: &Session| s.device_sync.lib.as_ref().unwrap().replica.members[&p.cid][&key].on.s.d;
    assert_eq!(by(&c), lcc_sync::clock::device_tag(&p.ap.device_id));
    swap(&mut p.a, &p.ap, &mut c, &cp);
    assert_eq!(clean(&mut c), 1);
    swap(&mut p.b, &p.bp, &mut c, &cp);
    p.sync();
    assert!(!p.listed() && c.catalog.photo(ic).is_none());
    p.settled("three");
}

/// Catalogue mode with "not in a collection" shared by both.
#[test]
fn a_move_to_no_collection_keeps_it_and_a_removal_takes_it() {
    let mut p = Pair::plain("unfiled");
    p.a.execute("sync.allow", &json!({"unfiled": true, "allow": "preview"})).unwrap();
    p.b.execute("sync.allow", &json!({"unfiled": true, "allow": "preview"})).unwrap();
    p.sync();
    let unfiled = format!("unfiled:{}", p.ap.device_id);
    p.b.execute("sync.take", &json!({"collection": unfiled, "take": "thumbnails"})).unwrap();
    p.sync();
    run(&mut p.a, &p.ia[..1], "album.removePhotos", json!({"id": p.trip}));
    p.sync();
    assert_eq!(clean(&mut p.b), 0, "it moved");
    assert!(p.listed());
    run(&mut p.a, &p.ia[..1], "photo.removeFromCatalog", json!({}));
    p.sync();
    // (B looks at its photos in no collection again: this one isn't its own to share)
    p.b.device_sync.lib.as_mut().unwrap().unfiled_at = None;
    run(&mut p.b, &p.ib[1..], "photo.rate", json!({"rating": 1}));
    assert_eq!(clean(&mut p.b), 1);
    let mine = format!("unfiled:{}", p.bp.device_id);
    let r = &p.b.device_sync.lib.as_ref().unwrap().replica;
    assert!(!r.members_of(&mine).any(|k| *k == p.keys[0]), "never shared back");
    p.sync();
    p.settled("unfiled");
    assert!(!p.listed());
    assert_eq!(p.a.catalog.photos().count(), 1, "not listed again at the sharer");
}

const LOG: &str = "sync/replica.log";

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

/// A kill: the library folder as it then was, put back in its place (photos are listed by their full paths) and
/// opened afresh.
#[test]
fn a_kill_during_the_clean_up_loses_nothing() {
    for point in ["between line and catalogue", "after both"] {
        let mut p = Pair::plain(&format!("kill-{}", point.replace(' ', "-")));
        everything(&mut p.a, p.ia[0], 4, 1.0, "before");
        p.sync();
        p.remove();
        p.b.flush_catalog().unwrap();
        let lib = p.b.catalog_dir().unwrap().to_path_buf();
        let before = p.dir.join("b-killed");
        copy_dir(&lib, &before);
        assert_eq!(clean(&mut p.b), 1);
        let killed = if point == "after both" {
            p.b.flush_catalog().unwrap();
            let after = p.dir.join("b-killed-after");
            copy_dir(&lib, &after);
            after
        } else {
            std::fs::copy(lib.join(LOG), before.join(LOG)).unwrap();
            before
        };
        // (the running one goes first: what it writes while closing is then removed)
        p.b = Session::new();
        std::fs::remove_dir_all(&lib).unwrap();
        copy_dir(&killed, &lib);
        let mut b = Session::new().with_fs();
        b.set_secret_store(std::sync::Arc::new(crate::remote::MemorySecrets::default()));
        b.device_sync.store_path = Some(p.dir.join("b.json"));
        b.open_library(&lib, false).unwrap();
        super::ensure_lib(&mut b);
        p.b = b;
        let still = point != "after both";
        assert_eq!(p.b.catalog.photos().count(), if still { 2 } else { 1 }, "{point}");
        assert_eq!(clean(&mut p.b), usize::from(still), "{point}");
        assert!(!p.listed() && p.entry().ghost.is_some_and(|g| g.values["rating"] == json!(4)), "{point}: values kept");
        p.settled(point);
    }
}

/// A removal of many photos goes in a few steps, none of which walks the library more than a small one would.
#[test]
fn a_large_removal() {
    const N: usize = 12_000;
    let mut p = Pair::plain("large");
    let (coll, from, to) = (p.cid.clone(), p.ap.clone(), p.ib[1]);
    let template = p.b.catalog.photo(PhotoId(to)).unwrap().clone();
    let info = super::record::info(&template);
    let now = super::now_ms();
    let stamp = |c: u32| lcc_sync::clock::Stamp { t: now, c, d: lcc_sync::clock::device_tag(&from.device_id) };
    let mut l = p.b.device_sync.lib.take().unwrap();
    let keys: Vec<String> = (0..N).map(|i| format!("sha1:{i:040x}")).collect();
    for chunk in keys.chunks(lcc_sync::proto::MAX_ITEMS) {
        let items = chunk
            .iter()
            .enumerate()
            .flat_map(|(i, key)| {
                let mut info = info.clone();
                info["file_name"] = json!(format!("{}.png", &key[5..]));
                info["content_hash"] = json!(format!("{key}-{i}"));
                [
                    lcc_sync::replica::Item::Member { coll: coll.clone(), key: key.clone(), on: lcc_sync::clock::Lww::new(true, stamp(1)) },
                    lcc_sync::replica::Item::Photo { key: key.clone(), info, fields: BTreeMap::new(), here: Depth::Full },
                ]
            })
            .collect();
        let batch = lcc_sync::proto::Batch { items, upto: 0, more: true, ack: None, accounts: Vec::new() };
        super::store::receive(&mut p.b, &mut l, &from, &batch).unwrap();
    }
    assert_eq!(p.b.catalog.photos().count(), N + 2);
    let off = keys
        .iter()
        .map(|key| lcc_sync::replica::Item::Member { coll: coll.clone(), key: key.clone(), on: lcc_sync::clock::Lww::new(false, stamp(2)) })
        .collect::<Vec<_>>();
    for chunk in off.chunks(lcc_sync::proto::MAX_ITEMS * 2) {
        let batch = lcc_sync::proto::Batch { items: chunk.to_vec(), upto: 0, more: true, ack: None, accounts: Vec::new() };
        super::store::receive(&mut p.b, &mut l, &from, &batch).unwrap();
    }
    super::catalog::scan(&p.b, &mut l);
    let walks = l.walks;
    let start = Instant::now();
    let mut steps = Vec::new();
    loop {
        let n = super::cleanup::run(&mut p.b, &mut l, &HashSet::new());
        if n == 0 {
            break;
        }
        steps.push((n, start.elapsed()));
        super::catalog::scan(&p.b, &mut l);
    }
    println!("{N} photos taken out in {:?}: {steps:?}", start.elapsed());
    assert_eq!(steps.iter().map(|s| s.0).collect::<Vec<_>>(), [5000, 5000, 2000]);
    assert_eq!(l.walks.reconcile, walks.reconcile);
    assert_eq!(l.walks.index, walks.index, "no full look at the library after it");
    assert_eq!(p.b.catalog.photos().count(), 2);
    let idle = Instant::now();
    assert_eq!(super::cleanup::run(&mut p.b, &mut l, &HashSet::new()), 0);
    println!("a look with nothing to do: {:?}", idle.elapsed());
}
