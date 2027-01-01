//! Photos both devices imported for themselves, shared afterwards: at that first meeting the sharing device's values
//! count where both set something, what only one set is kept, and no deletion made before takes the other's copy.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lcc_catalog::PhotoId;
use lcc_sync::pill::Depth;
use lcc_sync::proto::Batch;
use lcc_sync::replica::Item;
use serde_json::{Value, json};

use super::testing::*;
use crate::Session;

/// How the collection and the photo's details reach B.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Route {
    OneBatch,
    TwoBatches,
    /// B is told of the photo before it imports it: `reconcile` joins the two
    Adopt,
}

const ROUTES: [Route; 3] = [Route::OneBatch, Route::TwoBatches, Route::Adopt];

/// A photo both import: A's and B's commands on it, and what both then have.
struct Case {
    name: &'static str,
    /// what the file itself says
    file: lcc_meta::Metadata,
    a: Vec<(&'static str, Value)>,
    b: Vec<(&'static str, Value)>,
    /// rating, flag, exposure, caption, keywords, has a location, deleted
    want: (u8, &'static str, f64, &'static str, &'static [&'static str], bool, bool),
}

type Values = (u8, String, f64, String, Vec<String>, bool, bool);

fn values(s: &Session, id: u64) -> Values {
    let p = s.catalog.photo(PhotoId(id)).unwrap();
    let exposure = lcc_develop::controls::get(&p.develop, "light.exposure").unwrap_or_default();
    let mut keywords = p.meta.keywords.clone();
    keywords.sort();
    let caption = serde_json::to_value(&p.meta).unwrap()["caption"].as_str().unwrap_or_default().to_string();
    (p.rating, format!("{:?}", p.flag), exposure, caption, keywords, p.meta.gps.is_some(), p.deleted)
}

fn set(s: &mut Session, id: u64, command: &str, mut params: Value) {
    s.selection = crate::Selection::single(PhotoId(id));
    params["ids"] = json!([id]);
    s.execute(command, &params).unwrap();
}

fn write_photo(path: &std::path::Path, file: &lcc_meta::Metadata) {
    let data: Vec<[u8; 4]> = (0..16 * 12).map(|i| [(i % 16 * 9) as u8, (i / 16 * 13) as u8, 7, 255]).collect();
    let img = lcc_raster::Rgba8 { width: 16, height: 12, data };
    let (exif, xmp) = (lcc_meta::write_exif(file).unwrap(), lcc_meta::write_xmp(file, None));
    let meta = lcc_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() };
    std::fs::write(path, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &meta).unwrap()).unwrap();
}

/// `a` and `b` each keep their own catalogue and share only the collections allowed.
fn offline_collections(a: &mut Session, ap: &lcc_peer::Peer, b: &mut Session, bp: &lcc_peer::Peer) {
    let la = a.device_sync.lib.as_mut().unwrap();
    la.replica.start_group("g", lcc_sync::Mode::Collections, None, &ap.name, super::now_ms()).unwrap();
    la.replica.invited.insert(bp.device_id.clone());
    let g = la.replica.group.clone().unwrap();
    b.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &bp.name, super::now_ms()).unwrap();
    swap(a, ap, b, bp);
}

/// One tick of `b` with `batch` from `a`, as `Job::Apply` does it.
fn apply(b: &mut Session, ap: &lcc_peer::Peer, batch: &Batch) {
    let mut lb = b.device_sync.lib.take().unwrap();
    super::catalog::scan(b, &mut lb);
    super::catalog::apply(b, &mut lb, ap, batch).unwrap();
    lb.generation = lb.generation.wrapping_add(1);
    lb.dirty = true;
    b.device_sync.lib = Some(lb);
}

struct Pair {
    a: Session,
    ap: lcc_peer::Peer,
    b: Session,
    bp: lcc_peer::Peer,
    ia: u64,
    ib: u64,
    /// where both libraries are, for as long as they are used
    _dir: lcc_testkit::TempDir,
    /// B's virtual copy of the photo, and its values
    copy: Option<(u64, Values)>,
}

/// Runs `case` over `route`. `a_unhashed`: A names the photo by the older key. `between` runs on B after the first
/// meeting and before the details come (two batches).
fn meet(case: &Case, route: Route, a_unhashed: bool, between: &[(&str, Value)]) -> Pair {
    let what = format!("{} over {route:?}{}", case.name, if a_unhashed { ", older key" } else { "" });
    // (a folder for each case and route: tests run beside each other)
    let dir = lcc_testkit::TempDir::new(&format!("lcc-engine-own-{}-{route:?}-{a_unhashed}", case.name.replace(' ', "-")));
    let src = dir.join("one.png");
    write_photo(&src, &case.file);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let import = |s: &mut Session| s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let ia = import(&mut a);
    assert_eq!(a.catalog.photo(PhotoId(ia)).unwrap().meta.gps.is_some(), case.file.gps.is_some(), "{what}: the file's location");
    if a_unhashed {
        a.apply_system(lcc_catalog::Op::SetSha1 { id: PhotoId(ia), sha1: None }).unwrap();
    }
    let mut ib = if route == Route::Adopt { 0 } else { import(&mut b) };
    let edit_b = |b: &mut Session, ib: u64| {
        for (command, params) in &case.b {
            set(b, ib, command, params.clone());
        }
        b.selection = crate::Selection::single(PhotoId(ib));
        let copy = b.execute("photo.virtualCopy", &json!({"ids": [ib]})).unwrap()["ids"][0].as_u64().unwrap();
        set(b, copy, "photo.rate", json!({"rating": 1}));
        (copy, values(b, copy))
    };
    offline_collections(&mut a, &ap, &mut b, &bp);
    for (command, params) in &case.a {
        set(&mut a, ia, command, params.clone());
    }
    let mut copy = (route != Route::Adopt).then(|| edit_b(&mut b, ib));

    let trip = a.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    a.selection = crate::Selection::single(PhotoId(ia));
    a.execute("album.addPhotos", &json!({"id": trip, "ids": [ia]})).unwrap();
    a.execute("sync.allow", &json!({"album": trip, "allow": "sync"})).unwrap();
    let cid = a.device_sync.lib.as_ref().unwrap().replica.collection_of_album(trip).unwrap().to_string();
    // (the collection's photos are sent once B takes it)
    swap(&mut a, &ap, &mut b, &bp);
    b.execute("sync.take", &json!({"collection": cid, "take": "fullSync"})).unwrap();
    hand_over(&mut b, &bp, &mut a, &ap);

    let mut la = a.device_sync.lib.take().unwrap();
    super::catalog::scan(&a, &mut la);
    let (batch, out) = super::catalog::prepare(&a, &la, &bp.device_id);
    a.device_sync.lib = Some(la);
    let (details, rest): (Vec<Item>, Vec<Item>) = batch.items.iter().cloned().partition(|i| matches!(i, Item::Photo { .. }));
    assert!(!details.is_empty() && rest.iter().any(|i| matches!(i, Item::Member { .. })), "{what}: both are sent");
    // (B's values are stamped later than A's)
    std::thread::sleep(std::time::Duration::from_millis(5));
    match route {
        Route::OneBatch => apply(&mut b, &ap, &batch),
        Route::TwoBatches => {
            apply(&mut b, &ap, &Batch { items: rest, ..batch.clone() });
            // (the next tick's look at the catalogue)
            let mut lb = b.device_sync.lib.take().unwrap();
            super::catalog::scan(&b, &mut lb);
            b.device_sync.lib = Some(lb);
            let lb = b.device_sync.lib.as_ref().unwrap();
            let key = key_of(&b, ib).unwrap();
            assert_eq!(lb.replica.photos.get(&key).map(|e| e.have), Some(Depth::Full), "{what}: held, and entered so");
            for (command, params) in between {
                set(&mut b, ib, command, params.clone());
            }
            apply(&mut b, &ap, &Batch { items: details, ..batch.clone() });
        }
        Route::Adopt => {
            apply(&mut b, &ap, &Batch { items: rest, ..batch.clone() });
            let lb = b.device_sync.lib.as_mut().unwrap();
            for item in &details {
                let Item::Photo { key, info, fields, .. } = item else { continue };
                lb.replica.merge_ghost(key, info, fields, &ap.device_id, super::now_ms());
            }
            ib = import(&mut b);
            copy = Some(edit_b(&mut b, ib));
            apply(&mut b, &ap, &Batch::default());
        }
    }
    a.device_sync.lib.as_mut().unwrap().replica.confirmed(&bp.device_id, &out);
    swap(&mut a, &ap, &mut b, &bp);
    Pair { a, ap, b, bp, ia, ib, _dir: dir, copy }
}

fn check(case: &Case, route: Route, a_unhashed: bool) {
    let what = format!("{} over {route:?}{}", case.name, if a_unhashed { ", older key" } else { "" });
    let mut p = meet(case, route, a_unhashed, &[]);
    let (rating, flag, exposure, caption, keywords, located, deleted) = case.want;
    let want: Values = (rating, flag.into(), exposure, caption.into(), keywords.iter().map(|k| k.to_string()).collect(), located, deleted);
    assert_eq!(values(&p.b, p.ib), want, "{what}: at B");
    assert_eq!(values(&p.a, p.ia), want, "{what}: at A");
    let (copy, was) = p.copy.take().unwrap();
    assert_eq!(values(&p.b, copy), was, "{what}: B's virtual copy is its own");
    let key = key_of(&p.b, p.ib).unwrap();
    let held = p.b.device_sync.lib.as_ref().unwrap().replica.photos.get(&key).map(|e| e.have);
    assert_eq!(held, Some(Depth::Full), "{what}");
    assert!(wants_of(&mut p.b, &p.ap.device_id).is_empty(), "{what}: nothing is asked for that is held");
    swap(&mut p.a, &p.ap, &mut p.b, &p.bp);
    quiet(&p.a, &p.bp, &p.b, &p.ap, &what);
    // from now on the latest wins, whichever device
    set(&mut p.b, p.ib, "photo.rate", json!({"rating": 1}));
    set(&mut p.b, p.ib, "photo.setMeta", json!({"caption": "later, at B"}));
    swap(&mut p.a, &p.ap, &mut p.b, &p.bp);
    let after = values(&p.a, p.ia);
    assert_eq!((after.0, after.3.as_str()), (1, "later, at B"), "{what}: an edit made afterwards");
}

fn all_routes(case: Case) {
    for route in ROUTES {
        check(&case, route, false);
    }
}

fn none() -> lcc_meta::Metadata {
    lcc_meta::Metadata::default()
}

fn located() -> lcc_meta::Metadata {
    lcc_meta::Metadata { gps: Some(lcc_meta::Gps { latitude: 51.5, longitude: -0.1, altitude: None }), ..none() }
}

fn rate(n: u8) -> (&'static str, Value) {
    ("photo.rate", json!({"rating": n}))
}

fn caption(text: &str) -> (&'static str, Value) {
    ("photo.setMeta", json!({"caption": text}))
}

fn exposure(v: f64) -> (&'static str, Value) {
    ("develop.set", json!({"control": "light.exposure", "value": v}))
}

fn both_set() -> Case {
    Case {
        name: "both set",
        file: none(),
        a: vec![rate(4), ("photo.reject", json!({})), exposure(1.0), caption("from A")],
        b: vec![rate(2), ("photo.pick", json!({})), exposure(-0.5), caption("from B")],
        want: (4, "Reject", 1.0, "from A", &[], false, false),
    }
}

#[test]
fn where_both_set_something_the_sharing_device_wins() {
    for route in ROUTES {
        let case = both_set();
        check(&case, route, false);
        let p = meet(&case, route, false, &[]);
        let versions = &p.b.catalog.photo(PhotoId(p.ib)).unwrap().versions;
        let kept = |v: &lcc_catalog::Version| lcc_develop::controls::get(&v.settings, "light.exposure") == Some(-0.5);
        assert!(versions.iter().any(kept), "{route:?}: the edit made here is kept as a version");
    }
}

#[test]
fn what_only_this_device_set_is_kept_and_told() {
    all_routes(Case {
        name: "only here",
        file: none(),
        a: vec![],
        b: vec![rate(2), ("photo.pick", json!({})), exposure(-0.5), caption("from B")],
        want: (2, "Pick", -0.5, "from B", &[], false, false),
    });
}

#[test]
fn metadata_is_filled_up_part_by_part() {
    all_routes(Case {
        name: "a location in the file, a caption at the sharer",
        file: located(),
        a: vec![caption("from A")],
        b: vec![],
        want: (0, "None", 0.0, "from A", &[], true, false),
    });
    all_routes(Case {
        name: "a location in the file, a caption here",
        file: located(),
        a: vec![],
        b: vec![caption("from B")],
        want: (0, "None", 0.0, "from B", &[], true, false),
    });
    all_routes(Case {
        name: "keywords on both",
        file: lcc_meta::Metadata { keywords: vec!["file".into()], ..none() },
        a: vec![("photo.setMeta", json!({"keywords": ["file", "theirs"]}))],
        b: vec![("photo.setMeta", json!({"keywords": ["file", "mine"]}))],
        want: (0, "None", 0.0, "", &["file", "mine", "theirs"], false, false),
    });
}

#[test]
fn a_rating_from_the_file_gives_way_to_one_the_sharer_set() {
    all_routes(Case {
        name: "a rating in the file",
        file: lcc_meta::Metadata { rating: Some(3), ..none() },
        a: vec![rate(5)],
        b: vec![],
        want: (5, "None", 0.0, "", &[], false, false),
    });
}

#[test]
fn a_photo_deleted_here_is_listed_again_and_the_sharers_is_untouched() {
    all_routes(Case {
        name: "deleted here",
        file: none(),
        a: vec![rate(4)],
        b: vec![("photo.delete", json!({}))],
        want: (4, "None", 0.0, "", &[], false, false),
    });
}

#[test]
fn a_deletion_at_the_sharer_before_sharing_takes_nothing_here() {
    all_routes(Case {
        name: "deleted at the sharer",
        file: none(),
        a: vec![("photo.delete", json!({}))],
        b: vec![rate(2)],
        want: (2, "None", 0.0, "", &[], false, false),
    });
}

#[test]
fn the_rule_holds_for_a_photo_known_by_its_older_key() {
    for route in ROUTES {
        check(&both_set(), route, true);
    }
}

#[test]
fn an_edit_made_here_after_the_first_meeting_wins() {
    let case = Case {
        name: "edited between the batches",
        file: none(),
        a: vec![rate(4), caption("from A")],
        b: vec![],
        want: (0, "None", 0.0, "", &[], false, false),
    };
    let p = meet(&case, Route::TwoBatches, false, &[rate(2), caption("after meeting")]);
    for (s, id) in [(&p.a, p.ia), (&p.b, p.ib)] {
        let v = values(s, id);
        assert_eq!((v.0, v.3.as_str()), (2, "after meeting"));
    }
}

/// Neither has anything more to send the other.
fn quiet(a: &Session, bp: &lcc_peer::Peer, b: &Session, ap: &lcc_peer::Peer, what: &str) {
    assert!(!a.device_sync.lib.as_ref().unwrap().replica.has_outgoing(&bp.device_id), "{what}: A is done");
    assert!(!b.device_sync.lib.as_ref().unwrap().replica.has_outgoing(&ap.device_id), "{what}: B is done");
}

fn plain(name: &'static str, a: Vec<(&'static str, Value)>, b: Vec<(&'static str, Value)>) -> Case {
    Case { name, file: none(), a, b, want: (0, "None", 0.0, "", &[], false, false) }
}

fn words(k: &[&str]) -> (&'static str, Value) {
    ("photo.setMeta", json!({"keywords": k}))
}

impl Pair {
    fn sync(&mut self) {
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
    }

    fn set_at(&mut self, at_b: bool, command: &str, params: Value) {
        std::thread::sleep(std::time::Duration::from_millis(5));
        if at_b {
            set(&mut self.b, self.ib, command, params);
        } else {
            set(&mut self.a, self.ia, command, params);
        }
    }

    /// The same on both, and returns it.
    fn both(&self, what: &str) -> Values {
        let (a, b) = (values(&self.a, self.ia), values(&self.b, self.ib));
        assert_eq!(a, b, "{what}");
        a
    }
}

/// Writes the replica, forgets it and reads it again.
fn reload(s: &mut Session) {
    super::flush(s);
    s.device_sync.lib = None;
    super::ensure_lib(s);
}

#[test]
fn what_is_removed_after_the_meeting_stays_removed() {
    let text = || vec![caption("there before"), words(&["there before"])];
    for (name, a, b) in [("removal, set here", vec![], text()), ("removal, set there", text(), vec![])] {
        for route in ROUTES {
            for at_b in [false, true] {
                for reloaded in [false, true] {
                    let what = format!("{name} over {route:?}, removed at B: {at_b}, reloaded: {reloaded}");
                    let mut p = meet(&plain(name, a.clone(), b.clone()), route, false, &[]);
                    assert_eq!(p.both(&what).3, "there before", "{what}");
                    if reloaded {
                        reload(&mut p.a);
                        reload(&mut p.b);
                    }
                    p.set_at(at_b, "photo.setMeta", json!({"caption": "", "keywords": []}));
                    p.sync();
                    p.sync();
                    let v = p.both(&what);
                    assert_eq!((v.3.as_str(), v.4.len()), ("", 0), "{what}: gone");
                    quiet(&p.a, &p.bp, &p.b, &p.ap, &what);
                }
            }
        }
    }
}

#[test]
fn a_rating_and_a_removed_keyword_made_apart_both_hold() {
    for route in ROUTES {
        let what = format!("{route:?}");
        let mut p = meet(&plain("apart", vec![words(&["one", "two"])], vec![]), route, false, &[]);
        p.set_at(false, "photo.rate", json!({"rating": 3}));
        p.set_at(true, "photo.setMeta", json!({"keywords": ["one"]}));
        p.sync();
        p.sync();
        let v = p.both(&what);
        assert_eq!((v.0, v.4), (3, vec!["one".to_string()]), "{what}");
    }
}

/// A imports the photo, B has its own copy only `both`; A's collection "Trip" has it (and B takes nothing yet).
struct Two {
    a: Session,
    ap: lcc_peer::Peer,
    b: Session,
    bp: lcc_peer::Peer,
    ia: u64,
    ib: u64,
    /// the shared id of "Trip"
    trip: String,
    dir: lcc_testkit::TempDir,
}

fn import(s: &mut Session, path: &std::path::Path) -> u64 {
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap()
}

/// A collection of `s`'s own with `id` in it, that the other devices may sync.
fn own_album(s: &mut Session, name: &str, ids: &[u64]) -> (u64, String) {
    let album = s.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
    if !ids.is_empty() {
        s.selection = crate::Selection::single(PhotoId(ids[0]));
        s.execute("album.addPhotos", &json!({"id": album, "ids": ids})).unwrap();
    }
    s.execute("sync.allow", &json!({"album": album, "allow": "sync"})).unwrap();
    (album, s.device_sync.lib.as_ref().unwrap().replica.collection_of_album(album).unwrap().to_string())
}

/// The next tick's look at the catalogue.
fn look(s: &mut Session) {
    let mut l = s.device_sync.lib.take().unwrap();
    super::catalog::scan(s, &mut l);
    s.device_sync.lib = Some(l);
}

fn two(name: &str, both: bool) -> Two {
    two_of(name, both, &none())
}

fn two_of(name: &str, both: bool, file: &lcc_meta::Metadata) -> Two {
    let dir = lcc_testkit::TempDir::new(&format!("lcc-engine-own-two-{name}"));
    let src = dir.join("one.png");
    write_photo(&src, file);
    let (mut a, ap) = offline(&dir, "a");
    let (mut b, bp) = offline(&dir, "b");
    let ia = import(&mut a, &src);
    let ib = if both { import(&mut b, &src) } else { 0 };
    offline_collections(&mut a, &ap, &mut b, &bp);
    Two { a, ap, b, bp, ia, ib, trip: String::new(), dir }
}

impl Two {
    fn share(&mut self) {
        self.trip = own_album(&mut self.a, "Trip", &[self.ia]).1;
        look(&mut self.a);
    }

    fn sync(&mut self) {
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
    }

    fn take(&mut self, take: &str) {
        swap(&mut self.a, &self.ap, &mut self.b, &self.bp);
        self.b.execute("sync.take", &json!({"collection": self.trip, "take": take})).unwrap();
        self.sync();
        if self.ib == 0 {
            let key = key_of(&self.a, self.ia).unwrap();
            self.ib = self.b.device_sync.lib.as_ref().unwrap().keys.get(&key).expect("B lists the photo").0;
        }
    }

    fn both(&self, what: &str) -> Values {
        let (a, b) = (values(&self.a, self.ia), values(&self.b, self.ib));
        assert_eq!(a, b, "{what}");
        a
    }

    /// What A has to send now.
    fn batch(&mut self) -> (Batch, lcc_sync::replica::Outgoing) {
        let mut la = self.a.device_sync.lib.take().unwrap();
        super::catalog::scan(&self.a, &mut la);
        let out = super::catalog::prepare(&self.a, &la, &self.bp.device_id);
        self.a.device_sync.lib = Some(la);
        out
    }

    /// A's next batch at B, `split`: the details after the rest, each in a batch of its own.
    fn deliver(&mut self, split: bool, between: impl FnOnce(&mut Self)) {
        let (batch, out) = self.batch();
        let (details, rest): (Vec<Item>, Vec<Item>) = batch.items.iter().cloned().partition(|i| matches!(i, Item::Photo { .. }));
        if split {
            apply(&mut self.b, &self.ap, &Batch { items: rest, ..batch.clone() });
            between(self);
            apply(&mut self.b, &self.ap, &Batch { items: details, ..batch.clone() });
        } else {
            apply(&mut self.b, &self.ap, &batch);
        }
        self.a.device_sync.lib.as_mut().unwrap().replica.confirmed(&self.bp.device_id, &out);
    }
}

#[test]
fn a_rating_and_a_removed_keyword_hold_where_only_one_had_the_photo() {
    let mut p = two("one-side", false);
    set(&mut p.a, p.ia, "photo.setMeta", json!({"keywords": ["one", "two"]}));
    p.share();
    p.take("fullSync");
    assert_eq!(p.both("taken").4.len(), 2);
    set(&mut p.a, p.ia, "photo.rate", json!({"rating": 3}));
    set(&mut p.b, p.ib, "photo.setMeta", json!({"keywords": ["one"]}));
    p.sync();
    p.sync();
    let v = p.both("apart");
    assert_eq!((v.0, v.4), (3, vec!["one".to_string()]));
}

#[test]
fn a_deletion_after_the_meeting_reaches_both() {
    for at_b in [false, true] {
        let mut p = meet(&plain("deleted later", vec![rate(4)], vec![]), Route::OneBatch, false, &[]);
        p.set_at(at_b, "photo.delete", json!({}));
        p.sync();
        assert!(p.both("deleted later").6, "at B: {at_b}");
    }
}

#[test]
fn a_deletion_between_entry_and_meeting_takes_nothing_of_the_others() {
    for at_b in [false, true] {
        let what = format!("deleted at B: {at_b}");
        let mut p = two(&format!("between-{at_b}"), true);
        p.share();
        own_album(&mut p.b, "Mine", &[p.ib]);
        look(&mut p.b);
        std::thread::sleep(std::time::Duration::from_millis(5));
        if at_b {
            set(&mut p.b, p.ib, "photo.delete", json!({}));
            look(&mut p.b);
        } else {
            set(&mut p.a, p.ia, "photo.delete", json!({}));
            look(&mut p.a);
        }
        p.take("fullSync");
        p.sync();
        assert!(!p.both(&what).6, "{what}: listed again");
        set(&mut p.a, p.ia, "photo.delete", json!({}));
        p.sync();
        assert!(p.both(&what).6, "{what}: deleted again, gone from both");
    }
}

#[test]
fn a_clock_running_ahead_does_not_make_an_old_deletion_new() {
    for (split, answered) in [(false, false), (true, false), (true, true)] {
        let what = format!("split: {split}, B answered between: {answered}");
        let mut p = two(&format!("fast-{split}-{answered}"), true);
        let ahead = lcc_sync::Stamp { t: super::now_ms() + 4 * 60 * 1000, c: 0, d: 1 };
        p.a.device_sync.lib.as_mut().unwrap().replica.clock.observe(ahead);
        p.share();
        set(&mut p.a, p.ia, "photo.delete", json!({}));
        swap(&mut p.a, &p.ap, &mut p.b, &p.bp);
        p.b.execute("sync.take", &json!({"collection": p.trip, "take": "fullSync"})).unwrap();
        hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
        p.deliver(split, |p| {
            if answered {
                hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
            }
        });
        p.sync();
        assert!(!p.both(&what).6, "{what}");
    }
}

/// B holds the photo and A adds its own copy to a collection of B's.
#[test]
fn a_photo_added_to_a_collection_of_the_device_that_holds_it_meets_there_too() {
    for deleted in [false, true] {
        for split in [false, true] {
            let what = format!("deleted: {deleted}, split: {split}");
            let mut p = two(&format!("into-{deleted}-{split}"), true);
            set(&mut p.b, p.ib, "photo.rate", json!({"rating": 2}));
            set(&mut p.b, p.ib, "photo.setMeta", json!({"caption": "from B"}));
            if deleted {
                set(&mut p.b, p.ib, "photo.delete", json!({}));
            }
            set(&mut p.a, p.ia, "photo.rate", json!({"rating": 4}));
            let (_, mine) = own_album(&mut p.b, "Mine", &[]);
            p.sync();
            p.a.execute("sync.take", &json!({"collection": mine, "take": "fullSync"})).unwrap();
            p.sync();
            let album = p.a.device_sync.lib.as_ref().unwrap().replica.albums[&mine];
            p.a.selection = crate::Selection::single(PhotoId(p.ia));
            p.a.execute("album.addPhotos", &json!({"id": album, "ids": [p.ia]})).unwrap();
            p.deliver(split, |_| {});
            p.sync();
            p.sync();
            let v = p.both(&what);
            assert_eq!((v.0, v.3.as_str(), v.6), (4, "from B", false), "{what}");
        }
    }
}

#[test]
fn two_values_from_before_either_heard_of_the_other_end_the_same_and_the_edit_that_gave_way_is_kept() {
    for a_first in [false, true] {
        // (the device ids are drawn at random: until they are in the order looked for)
        let mut p = (0..64)
            .map(|i| two(&format!("tie-{a_first}-{i}"), true))
            .find(|p| (lcc_sync::clock::device_tag(&p.ap.device_id) < lcc_sync::clock::device_tag(&p.bp.device_id)) == a_first)
            .unwrap();
        for (s, id, rating, flag, label, ev) in [(&mut p.a, p.ia, 4, "photo.reject", "red", 1.0), (&mut p.b, p.ib, 2, "photo.pick", "blue", -0.5)] {
            set(s, id, "photo.rate", json!({"rating": rating}));
            set(s, id, flag, json!({}));
            set(s, id, "photo.label", json!({"label": label}));
            set(s, id, "develop.set", json!({"control": "light.exposure", "value": ev}));
        }
        p.share();
        own_album(&mut p.b, "Mine", &[p.ib]);
        look(&mut p.b);
        p.take("fullSync");
        p.sync();
        let what = format!("A's id lower: {a_first}");
        let v = p.both(&what);
        let label = |s: &Session, id: u64| s.catalog.photo(PhotoId(id)).unwrap().label;
        assert_eq!(label(&p.a, p.ia), label(&p.b, p.ib), "{what}");
        let (loser, id, lost) = if v.2 == 1.0 { (&p.b, p.ib, -0.5) } else { (&p.a, p.ia, 1.0) };
        let versions = &loser.catalog.photo(PhotoId(id)).unwrap().versions;
        let kept = |x: &lcc_catalog::Version| lcc_develop::controls::get(&x.settings, "light.exposure") == Some(lost);
        assert!(versions.iter().any(kept), "{what}: {versions:?}");
        quiet(&p.a, &p.bp, &p.b, &p.ap, &what);
    }
}

fn leave_and_rejoin(p: &mut Two, apart: impl FnOnce(&mut Two)) {
    p.b.execute("sync.leave", &json!({})).unwrap();
    p.a.device_sync.lib.as_mut().unwrap().replica.leave(&p.bp.device_id, super::now_ms()).unwrap();
    apart(p);
    let la = p.a.device_sync.lib.as_mut().unwrap();
    la.replica.invited.insert(p.bp.device_id.clone());
    let g = la.replica.group.clone().unwrap();
    // (joining is later than being taken off the list, to the millisecond)
    std::thread::sleep(std::time::Duration::from_millis(5));
    let lb = p.b.device_sync.lib.as_mut().unwrap();
    lb.replica.join_group(&g, &p.bp.name, super::now_ms()).unwrap();
    lb.revision = None;
    // (the one that joins speaks first, as the exchange thread does: the other doesn't call a device it has off its list)
    hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
    p.sync();
    p.sync();
}

#[test]
fn edits_made_while_apart_win_as_the_latest() {
    let mut p = two("rejoin", true);
    p.share();
    p.take("fullSync");
    leave_and_rejoin(&mut p, |p| {
        set(&mut p.a, p.ia, "photo.rate", json!({"rating": 3}));
        look(&mut p.a);
        set(&mut p.b, p.ib, "photo.setMeta", json!({"caption": "while apart"}));
        std::thread::sleep(std::time::Duration::from_millis(5));
        set(&mut p.b, p.ib, "photo.rate", json!({"rating": 5}));
    });
    let v = p.both("rejoined");
    assert_eq!((v.0, v.3.as_str()), (5, "while apart"));
}

#[test]
fn a_deletion_made_while_apart_reaches_a_copy_sync_brought() {
    let mut p = two("rejoin-synced", false);
    p.share();
    p.take("fullSync");
    leave_and_rejoin(&mut p, |p| set(&mut p.a, p.ia, "photo.delete", json!({})));
    assert!(p.both("rejoined").6);
}

#[test]
fn a_lost_replica_has_its_captions_joined_and_its_edit_kept_as_a_version() {
    let mut p = two("lost", true);
    p.share();
    p.take("fullSync");
    set(&mut p.a, p.ia, "photo.rate", json!({"rating": 4}));
    set(&mut p.a, p.ia, "develop.set", json!({"control": "light.exposure", "value": 1.0}));
    set(&mut p.a, p.ia, "photo.setMeta", json!({"caption": "from A"}));
    p.sync();
    super::flush(&mut p.b);
    let lib = p.b.device_sync.lib.take().unwrap();
    std::fs::remove_file(lib.dir.join("sync").join("replica.json")).unwrap();
    super::ensure_lib(&mut p.b);
    set(&mut p.b, p.ib, "photo.rate", json!({"rating": 2}));
    set(&mut p.b, p.ib, "develop.set", json!({"control": "light.exposure", "value": -0.5}));
    set(&mut p.b, p.ib, "photo.setMeta", json!({"keywords": ["meanwhile"]}));
    // (A drops B from the group when it says it has none, and it is asked in again)
    let la = p.a.device_sync.lib.as_mut().unwrap();
    la.replica.leave(&p.bp.device_id, super::now_ms()).unwrap();
    la.replica.invited.insert(p.bp.device_id.clone());
    let g = la.replica.group.clone().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    p.b.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &p.bp.name, super::now_ms()).unwrap();
    // (A sends the collection's photos again when what B takes of it changes)
    p.take("none");
    p.take("fullSync");
    p.sync();
    let v = p.both("replica lost");
    assert_eq!((v.0, v.2, v.3.as_str(), v.4), (4, 1.0, "from A", vec!["meanwhile".to_string()]));
    let versions = &p.b.catalog.photo(PhotoId(p.ib)).unwrap().versions;
    let kept = |x: &lcc_catalog::Version| lcc_develop::controls::get(&x.settings, "light.exposure") == Some(-0.5);
    assert!(versions.iter().any(kept), "{versions:?}");
}

/// The camera roll: the PC (`b`) has the photo in its replica and has worked on it; the phone (`a`) imports the same
/// bytes, is never told of the PC's, and shares them.
#[test]
fn a_photo_worked_on_here_keeps_that_when_another_device_shares_the_same_file() {
    for deleted in [false, true] {
        let what = format!("deleted at the PC before: {deleted}");
        let mut p = two_of(&format!("roll-{deleted}"), true, &located());
        own_album(&mut p.b, "Mine", &[p.ib]);
        look(&mut p.b);
        std::thread::sleep(std::time::Duration::from_millis(5));
        set(&mut p.b, p.ib, "photo.rate", json!({"rating": 5}));
        set(&mut p.b, p.ib, "develop.set", json!({"control": "light.exposure", "value": 1.0}));
        set(&mut p.b, p.ib, "photo.setMeta", json!({"keywords": ["pc"]}));
        if deleted {
            set(&mut p.b, p.ib, "photo.delete", json!({}));
        }
        look(&mut p.b);
        set(&mut p.a, p.ia, "photo.setMeta", json!({"caption": "from the phone"}));
        p.share();
        p.take("fullSync");
        p.sync();
        let v = p.both(&what);
        assert_eq!((v.0, v.2, v.3.as_str(), v.4, v.5, v.6), (5, 1.0, "from the phone", vec!["pc".to_string()], true, false), "{what}");
        quiet(&p.a, &p.bp, &p.b, &p.ap, &what);
        set(&mut p.b, p.ib, "photo.delete", json!({}));
        p.sync();
        assert!(p.both(&what).6, "{what}: deleted again, gone from both");
    }
}

/// What a released 26.52.1 sends: each value that isn't the default stamped when it was first entered, the rest
/// with the earliest stamp.
#[test]
fn a_released_sharer_wins_and_its_old_deletion_takes_nothing() {
    for deleted in [false, true] {
        let what = format!("deleted at the released one: {deleted}");
        let mut p = two(&format!("released-{deleted}"), true);
        set(&mut p.a, p.ia, "photo.rate", json!({"rating": 4}));
        set(&mut p.a, p.ia, "photo.setMeta", json!({"caption": "from A"}));
        if deleted {
            set(&mut p.a, p.ia, "photo.delete", json!({}));
        }
        set(&mut p.b, p.ib, "photo.rate", json!({"rating": 2}));
        set(&mut p.b, p.ib, "photo.setMeta", json!({"keywords": ["mine"]}));
        p.share();
        swap(&mut p.a, &p.ap, &mut p.b, &p.bp);
        p.b.execute("sync.take", &json!({"collection": p.trip, "take": "fullSync"})).unwrap();
        hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
        let (mut batch, _) = p.batch();
        let now = lcc_sync::Stamp { t: super::now_ms(), c: 0, d: lcc_sync::clock::device_tag(&p.ap.device_id) };
        for item in &mut batch.items {
            let Item::Photo { fields, .. } = item else { continue };
            for (name, f) in fields.iter_mut() {
                let default = match name.as_str() {
                    "rating" => f.v == json!(0),
                    "meta" => f.v == json!({}),
                    "deleted" => f.v == json!(false),
                    "develop" => true,
                    _ => f.v.is_null() || f.v == json!("none"),
                };
                f.s = if default { lcc_sync::Stamp::ZERO } else { now };
            }
        }
        apply(&mut p.b, &p.ap, &batch);
        let v = values(&p.b, p.ib);
        assert_eq!((v.0, v.3.as_str(), v.4, v.6), (4, "from A", vec!["mine".to_string()], false), "{what}");
    }
}

fn located_at(s: &Session, id: u64) -> Option<(f64, f64)> {
    s.catalog.photo(PhotoId(id)).unwrap().meta.gps
}

#[test]
fn two_different_locations_leave_the_sharers_and_the_rest_of_the_metadata_is_joined() {
    for route in ROUTES {
        let case = plain(
            "two locations",
            vec![("photo.setMeta", json!({"gps": [10.0, 20.0], "keywords": ["theirs"]}))],
            vec![("photo.setMeta", json!({"gps": [30.0, 40.0], "caption": "from B", "keywords": ["mine"]}))],
        );
        let mut p = meet(&case, route, false, &[]);
        p.sync();
        let v = p.both(&format!("{route:?}"));
        assert_eq!((v.3.as_str(), v.4), ("from B", vec!["mine".to_string(), "theirs".to_string()]), "{route:?}");
        assert_eq!((located_at(&p.a, p.ia), located_at(&p.b, p.ib)), (Some((10.0, 20.0)), Some((10.0, 20.0))), "{route:?}");
    }
}

/// The entry of `s`'s photo `id` as a released 26.52.1 wrote it: the default with the earliest stamp there is (so
/// "not deleted"), anything else as new.
fn as_released(s: &mut Session, id: u64) {
    let key = key_of(s, id).unwrap();
    let p = s.catalog.photo(PhotoId(id)).unwrap().clone();
    let fields = super::record::digests(&p, &s.catalog);
    let replica = &mut s.device_sync.lib.as_mut().unwrap().replica;
    let me = lcc_sync::clock::device_tag(&replica.device);
    let entry = replica.photos.get_mut(&key).expect("entered");
    for (name, _, default) in fields {
        entry.fields.get_mut(name).unwrap().s = if default { lcc_sync::Stamp::ZERO } else { lcc_sync::Stamp { t: super::now_ms(), c: 0, d: me } };
    }
}

#[test]
fn a_deletion_from_before_sharing_takes_no_photo_of_an_existing_library() {
    let mut p = two("existing", true);
    set(&mut p.b, p.ib, "photo.rate", json!({"rating": 2}));
    own_album(&mut p.b, "Mine", &[p.ib]);
    look(&mut p.b);
    as_released(&mut p.b, p.ib);
    set(&mut p.a, p.ia, "photo.delete", json!({}));
    p.share();
    p.take("fullSync");
    p.sync();
    assert!(!p.both("an existing library").6);
}

#[test]
fn a_deletion_from_before_sharing_takes_nothing_from_a_device_a_third_has_heard() {
    // (the ids are drawn at random: the fault shows where the deleting device's is the higher)
    let mut p = (0..64)
        .map(|i| two(&format!("third-{i}"), true))
        .find(|p| lcc_sync::clock::device_tag(&p.ap.device_id) > lcc_sync::clock::device_tag(&p.bp.device_id))
        .unwrap();
    let (mut c, cp) = offline(&p.dir, "c");
    let lb = p.b.device_sync.lib.as_mut().unwrap();
    lb.replica.invited.insert(cp.device_id.clone());
    let g = lb.replica.group.clone().unwrap();
    c.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &cp.name, super::now_ms()).unwrap();
    swap(&mut p.b, &p.bp, &mut c, &cp);
    let (_, mine) = own_album(&mut p.b, "Mine", &[p.ib]);
    look(&mut p.b);
    swap(&mut p.b, &p.bp, &mut c, &cp);
    c.execute("sync.take", &json!({"collection": mine, "take": "fullSync"})).unwrap();
    swap(&mut p.b, &p.bp, &mut c, &cp);
    set(&mut p.a, p.ia, "photo.delete", json!({}));
    p.share();
    p.take("fullSync");
    p.sync();
    assert!(!p.both("heard by a third").6);
}

/// A seeded source of chance (SplitMix64): a failing run is repeated from its seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

struct Device {
    s: Session,
    peer: lcc_peer::Peer,
    /// the photo here, once imported or listed
    id: Option<u64>,
    imported: bool,
    /// its own copy was there and not deleted when the run began
    live_own: bool,
}

#[derive(Default)]
struct Told {
    /// someone deleted the photo after it was in that device's replica: a choice about everyone's
    deleted_since: bool,
    removed: std::collections::BTreeSet<String>,
    had: std::collections::BTreeSet<String>,
    captioned: bool,
    placed: bool,
    /// someone took the caption or the location off
    uncaptioned: bool,
    unplaced: bool,
    /// an edit of `meta` before hearing of the others may replace theirs whole (docs/sync.md)
    meta_edited: bool,
    meta_editors: std::collections::BTreeSet<usize>,
    released: usize,
}

/// A batch from one device to another that is still on its way, or its confirmation on the way back.
struct Flight {
    batch: Batch,
    out: lcc_sync::replica::Outgoing,
    applied: bool,
}

struct Run {
    devices: Vec<Device>,
    flights: std::collections::BTreeMap<(usize, usize), Flight>,
    key: String,
    src: std::path::PathBuf,
    trip: String,
    told: Told,
    log: Vec<String>,
    _dir: lcc_testkit::TempDir,
}

const WORDS: [&str; 4] = ["k0", "k1", "k2", "k3"];

impl Run {
    fn has_entry(&mut self, d: usize) -> bool {
        self.devices[d].s.device_sync.lib.as_ref().unwrap().replica.photos.contains_key(&self.key)
    }

    fn find(&mut self, d: usize) -> Option<u64> {
        let dev = &mut self.devices[d];
        let listed = dev.s.device_sync.lib.as_ref().and_then(|l| l.keys.get(&self.key)).map(|id| id.0);
        dev.id = listed.filter(|id| dev.s.catalog.photo(PhotoId(*id)).is_some()).or(dev.id);
        dev.id
    }

    fn words(&mut self, d: usize) -> std::collections::BTreeSet<String> {
        let Some(id) = self.find(d) else { return Default::default() };
        values(&self.devices[d].s, id).4.into_iter().collect()
    }

    /// One random edit of the photo on device `d`. `sharing`: the devices are already sharing.
    fn edit(&mut self, d: usize, dice: &mut Dice, sharing: bool) {
        let Some(id) = self.find(d) else { return };
        let (command, params) = match dice.below(10) {
            0 => ("photo.rate", json!({"rating": dice.below(6)})),
            1 => (["photo.pick", "photo.reject", "photo.unflag"][dice.below(3)], json!({})),
            2 => ("develop.set", json!({"control": "light.exposure", "value": (dice.below(5) as f64 - 2.0) / 2.0})),
            3 => ("photo.setMeta", json!({"caption": (["", "one", "two"][dice.below(3)])})),
            4 => ("photo.setMeta", json!({"gps": ([Value::Null, json!([10.0, 20.0]), json!([30.0, 40.0])][dice.below(3)])})),
            5 => ("photo.setMeta", json!({"addKeywords": [WORDS[dice.below(4)]]})),
            6 => ("photo.setMeta", json!({"removeKeywords": [WORDS[dice.below(4)]]})),
            7 => ("photo.delete", json!({})),
            8 => ("photo.restore", json!({})),
            _ => ("photo.label", json!({"label": (["red", "blue", "none"][dice.below(3)])})),
        };
        let entry = self.has_entry(d);
        // (two edits of `meta` made apart: one replaces the other whole, as any two do. So does an edit made before
        // another's, no longer its first word, has arrived)
        let stamp = |o: usize| {
            let replica = &self.devices[o].s.device_sync.lib.as_ref().unwrap().replica;
            replica.photos.get(&self.key).and_then(|p| p.fields.get("meta")).map(|f| f.s)
        };
        let apart = (0..self.devices.len()).filter(|o| *o != d).any(|o| {
            stamp(o).is_some_and(|theirs| (theirs.t > 2 || theirs.c != 0) && stamp(d).is_some_and(|mine| (mine.t, mine.d) != (theirs.t, theirs.d)))
        });
        let before = self.words(d);
        self.log.push(format!("{d}: {command} {params}"));
        let dev = &mut self.devices[d];
        dev.s.selection = crate::Selection::single(PhotoId(id));
        let mut params = params;
        params["ids"] = json!([id]);
        // (restoring what isn't deleted and the like are refused: nothing happens)
        if dev.s.execute(command, &params).is_err() {
            return;
        }
        let after = self.words(d);
        self.told.removed.extend(before.difference(&after).cloned());
        self.told.had.extend(after);
        match command {
            "photo.delete" => self.told.deleted_since |= entry,
            "photo.setMeta" => {
                // (an edit of another's that no look has seen yet counts too, and one made while what this device sent
                // is still on its way: what is joined to it there replaces the edit)
                let on_the_way = self.flights.iter().any(|((from, _), f)| *from == d && !f.applied);
                self.told.meta_edited |= entry && (apart || on_the_way || self.told.meta_editors.iter().any(|o| *o != d));
                if entry {
                    self.told.meta_editors.insert(d);
                }
                self.told.uncaptioned |= params.get("caption").is_some_and(|c| c == "");
                self.told.unplaced |= params.get("gps").is_some_and(Value::is_null);
            }
            _ => {}
        }
        if sharing && dice.one_in(2) {
            look(&mut self.devices[d].s);
        }
    }

    fn import(&mut self, d: usize) {
        if self.devices[d].imported {
            return;
        }
        let dev = &mut self.devices[d];
        let done = dev.s.execute("library.import", &json!({"paths": [self.src.to_string_lossy()]})).unwrap();
        dev.imported = true;
        dev.id = done["imported"][0].as_u64().or(dev.id);
        self.log.push(format!("{d}: import"));
    }

    /// Device `d` takes one of the others' collections it has heard of, `which` picks.
    fn take(&mut self, d: usize, which: usize) {
        let replica = &self.devices[d].s.device_sync.lib.as_ref().unwrap().replica;
        let others: Vec<String> = replica.collections.iter().filter(|(_, c)| c.c.owner != replica.device).map(|(id, _)| id.clone()).collect();
        for id in others.iter().skip(which % others.len().max(1)).take(1) {
            match self.devices[d].s.execute("sync.take", &json!({"collection": id, "take": "fullSync"})) {
                Ok(_) => self.log.push(format!("{d}: take {}", &id[..4])),
                Err(e) => self.log.push(format!("{d}: can't take: {e}")),
            }
        }
    }

    /// The next thing that happens between `from` and `to`: a batch is made, or arrives (`split`: the details after
    /// the rest), or its confirmation does. As in the exchange, one batch at a time goes each way.
    fn advance(&mut self, from: usize, to: usize, split: bool) {
        let (fp, tp) = (self.devices[from].peer.clone(), self.devices[to].peer.clone());
        match self.flights.remove(&(from, to)) {
            None => {
                self.log.push(format!("{from}>{to} made"));
                let f = &mut self.devices[from].s;
                let mut lf = f.device_sync.lib.take().unwrap();
                super::catalog::scan(f, &mut lf);
                let (batch, out) = super::catalog::prepare(f, &lf, &tp.device_id);
                f.device_sync.lib = Some(lf);
                let batch: Batch = serde_json::from_slice(&serde_json::to_vec(&batch).unwrap()).unwrap();
                self.flights.insert((from, to), Flight { batch, out, applied: false });
            }
            Some(mut flight) if !flight.applied => {
                self.log.push(format!("{from}>{to} arrives{}", if split { " split" } else { "" }));
                let t = &mut self.devices[to].s;
                let batch = &flight.batch;
                if split {
                    let (details, rest): (Vec<Item>, Vec<Item>) = batch.items.iter().cloned().partition(|i| matches!(i, Item::Photo { .. }));
                    apply(t, &fp, &Batch { items: rest, ..batch.clone() });
                    apply(t, &fp, &Batch { items: details, ..batch.clone() });
                } else {
                    apply(t, &fp, batch);
                }
                flight.applied = true;
                self.flights.insert((from, to), flight);
            }
            Some(flight) => {
                self.log.push(format!("{from}>{to} confirmed"));
                let lib = self.devices[from].s.device_sync.lib.as_mut().unwrap();
                lib.replica.confirmed(&tp.device_id, &flight.out);
                lib.dirty = true;
            }
        }
    }

    /// The batch or the confirmation on its way from `from` to `to`, if any, never comes.
    fn lose(&mut self, from: usize, to: usize) {
        if let Some(f) = self.flights.remove(&(from, to)) {
            self.log.push(format!("{from}>{to} {} lost", if f.applied { "confirmation" } else { "batch" }));
        }
    }

    /// What is on its way arrives, then a batch goes from `from` to `to` and is confirmed.
    fn exchange(&mut self, from: usize, to: usize) {
        while self.flights.contains_key(&(from, to)) {
            self.advance(from, to, false);
        }
        for _ in 0..3 {
            self.advance(from, to, false);
        }
    }

    fn all(&self) -> Vec<(usize, usize)> {
        let n = self.devices.len();
        (0..n).flat_map(|a| (0..n).filter(move |b| *b != a).map(move |b| (a, b))).collect()
    }

    fn new(seed: u64, dice: &mut Dice) -> Run {
        let dir = lcc_testkit::TempDir::new(&format!("lcc-engine-own-random-{seed}"));
        let src = dir.join("one.png");
        let file = lcc_meta::Metadata {
            keywords: if dice.one_in(3) { vec!["k0".into()] } else { Vec::new() },
            ..if dice.one_in(4) { located() } else { none() }
        };
        write_photo(&src, &file);
        let n = if dice.one_in(2) { 3 } else { 2 };
        let devices: Vec<Device> = ["a", "b", "c"][..n]
            .iter()
            .map(|name| {
                let (s, peer) = offline(&dir, name);
                Device { s, peer, id: None, imported: false, live_own: false }
            })
            .collect();
        let mut run = Run {
            devices,
            flights: Default::default(),
            key: String::new(),
            src,
            trip: String::new(),
            told: Told::default(),
            log: Vec::new(),
            _dir: dir,
        };
        let ids: Vec<String> = run.devices.iter().map(|d| d.peer.device_id.clone()).collect();
        let first = &mut run.devices[0];
        let la = first.s.device_sync.lib.as_mut().unwrap();
        la.replica.start_group("g", lcc_sync::Mode::Collections, None, &first.peer.name, super::now_ms()).unwrap();
        let g = la.replica.group.clone().unwrap();
        for (i, dev) in run.devices.iter_mut().enumerate() {
            let replica = &mut dev.s.device_sync.lib.as_mut().unwrap().replica;
            replica.invited.extend(ids.iter().skip(i + 1).cloned());
            if i > 0 {
                replica.join_group(&g, &dev.peer.name, super::now_ms()).unwrap();
            }
            // (as the service does: a reload reads what was saved)
            dev.s.device_sync.lib.as_mut().unwrap().dirty = true;
            super::flush(&mut dev.s);
        }
        // what each has before anything is heard
        for d in 0..n {
            if d > 0 && !dice.one_in(2) {
                continue;
            }
            run.import(d);
            if run.key.is_empty() {
                let id = run.devices[0].id.unwrap();
                run.key = key_of(&run.devices[0].s, id).unwrap();
            }
            for _ in 0..dice.below(5) {
                run.edit(d, dice, false);
            }
            // (often a word all have and one of its own: what one says is then all another says and more)
            if dice.one_in(2) {
                let id = run.devices[d].id.unwrap();
                let words = if dice.one_in(2) { vec!["k0"] } else { vec!["k0", WORDS[1 + d]] };
                set(&mut run.devices[d].s, id, "photo.setMeta", json!({"addKeywords": words}));
                run.log.push(format!("{d}: add {words:?}"));
            }
        }
        for d in 0..n {
            let Some(id) = run.devices[d].id else { continue };
            // in the replica already or not, and as this version or a released one wrote it
            let entry = dice.below(3);
            if d > 0 && entry > 0 {
                own_album(&mut run.devices[d].s, "Mine", &[id]);
                look(&mut run.devices[d].s);
            } else if d == 0 {
                let album = own_album(&mut run.devices[0].s, "Trip", &[id]);
                run.trip = album.1;
                look(&mut run.devices[0].s);
            }
            if entry == 2 {
                as_released(&mut run.devices[d].s, id);
                run.told.released += 1;
                // (a released version's deletion has a time of its own: nothing says it is from before)
                run.told.deleted_since |= values(&run.devices[d].s, id).6;
                run.log.push(format!("{d}: released"));
            }
        }
        for d in 0..n {
            let words = run.words(d);
            run.told.had.extend(words);
            if let Some(id) = run.devices[d].id {
                let v = values(&run.devices[d].s, id);
                run.devices[d].live_own = !v.6;
                run.told.captioned |= !v.3.is_empty();
                run.told.placed |= v.5;
            }
        }
        run
    }

    fn check(&mut self) -> Result<(), String> {
        // (the collection has to be heard of before it can be taken)
        for round in 0..6 {
            for (a, b) in self.all() {
                self.exchange(a, b);
            }
            if round == 1 {
                for d in 0..self.devices.len() {
                    // (the sharer's collection only: taking every collection at the end would set right what a
                    // run left different)
                    if d > 0 {
                        let done = self.devices[d].s.execute("sync.take", &json!({"collection": self.trip, "take": "fullSync"}));
                        self.log.push(format!("{d}: take the trip: {}", done.is_ok()));
                    }
                }
            }
        }
        let n = self.devices.len();
        let mut seen = Vec::new();
        for d in 0..n {
            let Some(id) = self.find(d) else { return Err(format!("{d} has no photo")) };
            let s = &self.devices[d].s;
            let p = s.catalog.photo(PhotoId(id)).unwrap();
            seen.push((values(s, id), p.label, p.meta.gps));
        }
        if let Some(d) = (1..n).find(|d| seen[*d] != seen[0]) {
            return Err(format!("0 and {d} differ: {:?} / {:?}", seen[0], seen[d]));
        }
        let (v, _, gps) = &seen[0];
        if !self.told.deleted_since && v.6 && self.devices.iter().any(|d| d.live_own) {
            return Err("a deletion from before took a device's own copy".into());
        }
        // (two entries of a released version hold times: the latest of them replaces the others, as it did. With three
        // devices, two that join their own `meta` with the sharer's apart replace each other's: docs/sync.md)
        if self.told.released > 1 || n > 2 {
            return Ok(());
        }
        let gone: Vec<&String> = self.told.had.difference(&self.told.removed).filter(|k| !v.4.contains(*k)).collect();
        if !self.told.meta_edited {
            if !gone.is_empty() {
                return Err(format!("keywords gone: {gone:?}"));
            }
            if self.told.captioned && !self.told.uncaptioned && v.3.is_empty() {
                return Err("the caption is gone".into());
            }
            if self.told.placed && !self.told.unplaced && gps.is_none() {
                return Err("the location is gone".into());
            }
        }
        Ok(())
    }
}

fn random_run(seed: u64) {
    let mut dice = Dice(seed);
    let mut run = Run::new(seed, &mut dice);
    let n = run.devices.len();
    // (in half the runs nothing ever makes everything arrive at once: long waits are then the rule)
    let kinds = if dice.one_in(2) { 15 } else { 16 };
    // (and in half no edit is made while they sync: an edit hides what was left different before it)
    let edits = dice.one_in(2);
    for _ in 0..dice.below(100) {
        let d = dice.below(n);
        let to = (d + 1 + dice.below(n - 1)) % n;
        match dice.below(kinds) {
            0..=7 => run.advance(d, to, dice.one_in(3)),
            8 => run.lose(d, to),
            9 | 10 if edits => run.edit(d, &mut dice, true),
            9 | 10 => run.advance(d, to, false),
            11 => {
                if dice.one_in(2) {
                    run.import(d);
                } else {
                    look(&mut run.devices[d].s);
                }
            }
            12 | 13 => run.take(d, dice.below(4)),
            14 => {
                // (what it sent or was sent is gone with the connection)
                for other in (0..n).filter(|o| *o != d) {
                    run.lose(d, other);
                    run.lose(other, d);
                }
                reload(&mut run.devices[d].s);
                run.log.push(format!("{d}: reload"));
            }
            _ => {
                for (a, b) in run.all() {
                    run.exchange(a, b);
                }
            }
        }
    }
    if let Err(what) = run.check() {
        panic!("seed {seed}: {what}\n{}", run.log.join("\n"));
    }
}

/// Random first values, edits and exchanges with real sessions. `LCC_RANDOM_SECONDS` runs on for that long;
/// `LCC_RANDOM_SEED` starts there.
#[test]
fn devices_in_any_order_end_the_same_and_lose_nothing_nobody_removed() {
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (start, seconds) = (number("LCC_RANDOM_SEED").unwrap_or(1), number("LCC_RANDOM_SECONDS"));
    let since = std::time::Instant::now();
    for seed in start.. {
        match seconds {
            Some(s) if since.elapsed().as_secs() >= s => {
                eprintln!("PROBE {} random runs from seed {start}", seed - start);
                break;
            }
            None if seed - start == 400 => break,
            _ => {}
        }
        if std::panic::catch_unwind(|| random_run(seed)).is_err() {
            panic!("the random run of seed {seed} failed");
        }
    }
}

/// A's word reaches C and its confirmation is still on the way when A takes B's, which says more but is ordered lower.
#[test]
fn a_third_device_holding_the_sharers_word_gets_what_was_joined_to_it() {
    // (the ids are drawn at random: A's word is the later of the two where A's id is the higher)
    let mut p = (0..64)
        .map(|i| two(&format!("relay-{i}"), true))
        .find(|p| lcc_sync::clock::device_tag(&p.ap.device_id) > lcc_sync::clock::device_tag(&p.bp.device_id))
        .unwrap();
    let (mut c, cp) = offline(&p.dir, "c");
    let la = p.a.device_sync.lib.as_mut().unwrap();
    la.replica.invited.insert(cp.device_id.clone());
    let g = la.replica.group.clone().unwrap();
    c.device_sync.lib.as_mut().unwrap().replica.join_group(&g, &cp.name, super::now_ms()).unwrap();
    set(&mut p.a, p.ia, "photo.setMeta", json!({"keywords": ["x"]}));
    set(&mut p.b, p.ib, "photo.setMeta", json!({"keywords": ["x", "y"]}));
    p.share();
    let (_, mine) = own_album(&mut p.b, "Mine", &[p.ib]);
    look(&mut p.b);
    hand_over(&mut c, &cp, &mut p.a, &p.ap);
    hand_over(&mut p.a, &p.ap, &mut c, &cp);
    c.execute("sync.take", &json!({"collection": p.trip, "take": "fullSync"})).unwrap();
    hand_over(&mut c, &cp, &mut p.a, &p.ap);
    let mut la = p.a.device_sync.lib.take().unwrap();
    super::catalog::scan(&p.a, &mut la);
    let (batch, _unconfirmed) = super::catalog::prepare(&p.a, &la, &cp.device_id);
    p.a.device_sync.lib = Some(la);
    apply(&mut c, &p.ap, &batch);
    // (B's word comes to A over B's own collection, before A's reaches B)
    hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
    p.a.execute("sync.take", &json!({"collection": mine, "take": "fullSync"})).unwrap();
    hand_over(&mut p.a, &p.ap, &mut p.b, &p.bp);
    hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
    assert_eq!(values(&p.a, p.ia).4, ["x", "y"], "A has B's word");
    hand_over(&mut p.a, &p.ap, &mut c, &cp);
    for _ in 0..3 {
        swap(&mut p.a, &p.ap, &mut c, &cp);
        p.sync();
    }
    let ic = c.device_sync.lib.as_ref().unwrap().keys[&key_of(&p.a, p.ia).unwrap()].0;
    assert_eq!(values(&p.a, p.ia).4, ["x", "y"]);
    assert_eq!(values(&c, ic).4, ["x", "y"], "C");
}

#[test]
fn a_photo_no_record_of_which_was_sent_is_not_heard() {
    let mut p = two("unsent", true);
    p.share();
    // (B takes the collection: A now owes it the photo's record)
    p.sync();
    p.b.execute("sync.take", &json!({"collection": p.trip, "take": "fullSync"})).unwrap();
    hand_over(&mut p.b, &p.bp, &mut p.a, &p.ap);
    let key = key_of(&p.a, p.ia).unwrap();
    let mut la = p.a.device_sync.lib.take().unwrap();
    // (an entry the catalogue has no photo for, as far as sending goes)
    la.keys.remove(&key);
    let (batch, out) = super::catalog::prepare(&p.a, &la, &p.bp.device_id);
    assert!(!batch.items.iter().any(|i| matches!(i, Item::Photo { .. })));
    la.replica.confirmed(&p.bp.device_id, &out);
    assert_eq!(la.replica.photos[&key].fields["meta"].s.c, 0, "not sent, not heard");
    assert_eq!(la.replica.photos[&key].fields["deleted"].s.c, 0, "not sent, not heard");
}
