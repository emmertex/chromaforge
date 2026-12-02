//! A smart album's rule that the matcher can't give a meaning (a field this build doesn't know, an operator the field
//! doesn't have, text with nothing to look for, a collection that is gone) makes the whole rule set list no photo,
//! whatever group it sits in: it is never "everyone" because a `none` group or an `isn't` wraps it. The same
//! after a replayed log, an undo and a collection removed.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::*;

fn photo(c: &mut Catalog, name: &str) -> PhotoId {
    let id = c.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: format!("/pics/{name}") }, name, "JPEG", 60, 40, "2026-05-01T10:00:00");
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn smart(c: &mut Catalog, name: &str, rule_set: Value) -> AlbumId {
    let id = c.alloc_album_id();
    let filter: Filter = serde_json::from_value(json!({ "ruleSet": rule_set })).unwrap();
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, name) } }).unwrap();
    id
}

fn plain(c: &mut Catalog, name: &str, photos: &[PhotoId]) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(id, name) }).unwrap();
    c.apply(Op::SetAlbumPhotos { id, photos: photos.to_vec() }).unwrap();
    id
}

fn listed(c: &Catalog, album: AlbumId) -> BTreeSet<u64> {
    c.album_photos(album).iter().map(|p| p.0).collect()
}

fn all_of(rules: Value) -> Value {
    json!({"match": "all", "rules": rules})
}

/// Three photos: 1 picked with GPS and a title, 2 rejected, 3 plain.
fn library() -> (Catalog, [PhotoId; 3]) {
    let mut c = Catalog::new();
    let ids = [photo(&mut c, "picked.jpg"), photo(&mut c, "rejected.jpg"), photo(&mut c, "plain.jpg")];
    c.apply(Op::SetFlag { id: ids[0], flag: Flag::Pick }).unwrap();
    c.apply(Op::SetFlag { id: ids[1], flag: Flag::Reject }).unwrap();
    let mut meta = c.photo(ids[0]).unwrap().meta.clone();
    meta.gps = Some((45.0, 9.0));
    meta.title = "Harbour at dawn".into();
    c.apply(Op::SetMeta { id: ids[0], meta: Box::new(meta) }).unwrap();
    (c, ids)
}

/// Every rule below is one the check refuses and the matcher can't evaluate: no photo comes of it, alone or wrapped
/// in a group of any match (the none group and the "not all" shape are the ones that turned it into everyone).
#[test]
fn a_rule_that_cannot_be_read_lists_no_photo_whatever_group_it_is_in() {
    let (mut c, _) = library();
    let unreadable = [
        ("unknown field", json!({"field": "aFieldFromANewerBuild", "op": "contains", "value": "x"})),
        ("operator the field lacks, choice", json!({"field": "flag", "op": "startsWith", "value": "pick"})),
        ("operator the field lacks, yes/no", json!({"field": "hasGps", "op": "isNot", "value": true})),
        ("operator the field lacks, number", json!({"field": "rating", "op": "contains", "value": 3})),
        ("operator the field lacks, text", json!({"field": "title", "op": "gte", "value": "a"})),
        ("blank text", json!({"field": "title", "op": "contains", "value": " "})),
        ("empty text", json!({"field": "title", "op": "startsWith", "value": ""})),
        ("no text", json!({"field": "title", "op": "notContains", "value": null})),
        ("blank keyword", json!({"field": "keywords", "op": "contains", "value": "  "})),
        ("yes/no that is neither", json!({"field": "hasGps", "op": "is", "value": "maybe"})),
        ("number that is none", json!({"field": "rating", "op": "gte", "value": "lots"})),
        ("between with one value", json!({"field": "rating", "op": "between", "value": [1]})),
        ("date that is none", json!({"field": "captureDate", "op": "after", "value": "someday"})),
        ("unknown unit", json!({"field": "captureDate", "op": "inLast", "value": {"n": 3, "unit": "fortnights"}})),
        ("album with no collection", json!({"field": "album", "op": "isNot", "value": null})),
        ("album that is not a number", json!({"field": "album", "op": "isNot", "value": "the one"})),
    ];
    let wrap = |rule: &Value| -> Vec<(&'static str, Value)> {
        vec![
            ("alone", all_of(json!([rule]))),
            ("any", json!({"match": "any", "rules": [rule]})),
            ("none", json!({"match": "none", "rules": [rule]})),
            ("none of a group", json!({"match": "none", "rules": [{"group": all_of(json!([rule]))}]})),
            (
                "beside a rule that matches",
                all_of(json!([{"field": "rating", "op": "gte", "value": 0}, {"group": {"match": "none", "rules": [rule]}}])),
            ),
            ("any beside a rule that matches", json!({"match": "any", "rules": [{"field": "rating", "op": "gte", "value": 0}, rule]})),
        ]
    };
    let mut wrong = Vec::new();
    for (what, rule) in &unreadable {
        for (shape, set) in wrap(rule) {
            let id = smart(&mut c, &format!("{what}, {shape}"), set);
            let found = listed(&c, id);
            if !found.is_empty() {
                wrong.push(format!("{what}, {shape}: lists {found:?}"));
            }
            assert_eq!(c.album_count(id), 0, "{what}, {shape}: counts none");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What the matcher could always read keeps its meaning, in the same shapes, so the change takes away nothing else:
/// `isn't` on a choice, a rating no photo has, reversed dates, a value that is none of the choices, the legacy
/// Album operators, an empty group.
#[test]
fn rules_that_can_be_read_keep_their_meaning() {
    let (mut c, ids) = library();
    let lists = |c: &mut Catalog, set: Value| {
        let id = smart(c, "readable", set);
        listed(c, id)
    };
    let all: BTreeSet<u64> = ids.iter().map(|p| p.0).collect();
    let set = |ids: &[PhotoId]| ids.iter().map(|p| p.0).collect::<BTreeSet<u64>>();
    assert_eq!(lists(&mut c, all_of(json!([{"field": "flag", "op": "isNot", "value": "pick"}]))), set(&ids[1..]));
    assert_eq!(lists(&mut c, json!({"match": "none", "rules": [{"field": "flag", "op": "is", "value": "pick"}]})), set(&ids[1..]));
    assert_eq!(lists(&mut c, all_of(json!([{"field": "hasGps", "op": "is", "value": true}]))), set(&ids[..1]));
    assert_eq!(lists(&mut c, all_of(json!([{"field": "title", "op": "contains", "value": "harbour dawn"}]))), set(&ids[..1]));
    // a rating no photo has is a rule that matches none, and its opposite every photo
    assert!(lists(&mut c, all_of(json!([{"field": "rating", "op": "is", "value": 9}]))).is_empty());
    assert_eq!(lists(&mut c, all_of(json!([{"field": "rating", "op": "isNot", "value": 9}]))), all);
    // a value that is none of the choices names no photo
    assert!(lists(&mut c, all_of(json!([{"field": "flag", "op": "is", "value": "banana"}]))).is_empty());
    // reversed dates are a span no photo is in
    assert!(lists(&mut c, all_of(json!([{"field": "captureDate", "op": "between", "value": ["2026-12", "2026-01"]}]))).is_empty());
    // "is empty" takes no value
    assert_eq!(lists(&mut c, all_of(json!([{"field": "title", "op": "isEmpty", "value": null}]))), set(&ids[1..]));
    // an empty group constrains nothing under all
    assert_eq!(lists(&mut c, all_of(json!([]))), all);
    // an Album rule saved when Album was a number field (it always meant "isn't") still does
    let first = plain(&mut c, "First", &ids[..1]);
    assert_eq!(lists(&mut c, all_of(json!([{"field": "album", "op": "gte", "value": first.0}]))), set(&ids[1..]));
}

/// The rule set is read as a whole, so a problem found through a smart album an Album rule tests reaches every photo
/// too, for "is" and for "isn't" (a smart album that can't be read holds nothing, and not being in it is not everyone).
#[test]
fn an_album_rule_through_a_smart_album_that_cannot_be_read_lists_no_photo() {
    let (mut c, ids) = library();
    let broken = smart(&mut c, "From a newer build", all_of(json!([{"field": "aFieldFromANewerBuild", "op": "is", "value": "x"}])));
    let tests = |c: &mut Catalog, op: &str| smart(c, op, all_of(json!([{"field": "album", "op": op, "value": broken.0}])));
    let (is, is_not) = (tests(&mut c, "is"), tests(&mut c, "isNot"));
    assert!(listed(&c, broken).is_empty());
    assert!(listed(&c, is).is_empty());
    assert!(listed(&c, is_not).is_empty(), "not in an album that lists nothing because it can't be read is not everyone");
    // a smart album that can be read is a different matter
    let readable = smart(&mut c, "Picks", all_of(json!([{"field": "flag", "op": "is", "value": "pick"}])));
    let not_picks = smart(&mut c, "Not picks", all_of(json!([{"field": "album", "op": "isNot", "value": readable.0}])));
    assert_eq!(listed(&c, not_picks), BTreeSet::from([ids[1].0, ids[2].0]));
    // and the filter's own album field, for a view of one
    assert!(c.query(&Filter { album: Some(broken), ..Default::default() }, &Sort::default()).is_empty());
}

/// A log that carries such a rule replays to the same state as the live apply (the album is neither refused nor
/// dropped, so a catalog from a newer build keeps its smart album), and the rule lists nothing in both.
#[test]
fn replay_keeps_a_smart_album_with_a_rule_it_cannot_read_and_lists_nothing() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    let mut ops = Vec::new();
    for i in 0..3 {
        let id = c.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/pics/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-05-01T10:00:00");
        let add = Op::AddPhoto { photo: Box::new(p) };
        c.apply(add.clone()).unwrap();
        ops.push(add);
    }
    let id = c.alloc_album_id();
    let filter: Filter =
        serde_json::from_value(json!({"ruleSet": {"match": "none", "rules": [{"field": "aFieldFromANewerBuild", "op": "is", "value": 1}]}})).unwrap();
    let add = Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, "From a newer build") } };
    c.apply(add.clone()).unwrap();
    ops.push(add);
    j.append(&ops).unwrap();
    j.flush().unwrap();
    drop(j);
    let (_, loaded, report) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(report.failed, 0, "no record is refused");
    assert!(loaded.album(id).is_some_and(Album::is_smart), "the album is kept");
    assert_eq!(loaded.album_photos(id), c.album_photos(id));
    assert!(loaded.album_photos(id).is_empty());
    assert_eq!(loaded.smart_album_problems(id).len(), 1, "and the check still says what is wrong with it");
}

/// Removing a collection that a smart album says "isn't in" must not make the smart album list the photos the
/// collection held. The collection comes back with an undo, and the smart album lists what it did.
#[test]
fn removing_a_collection_does_not_widen_the_smart_albums_that_test_it() {
    let (mut c, ids) = library();
    for id in ids {
        c.apply(Op::SetRating { id, rating: 4 }).unwrap();
    }
    let excluded = plain(&mut c, "Excluded", &ids[..1]);
    let rated_not_excluded = smart(
        &mut c,
        "Rated, not excluded",
        all_of(json!([{"field": "rating", "op": "gte", "value": 3}, {"field": "album", "op": "isNot", "value": excluded.0}])),
    );
    let in_excluded = smart(&mut c, "In Excluded", all_of(json!([{"field": "album", "op": "is", "value": excluded.0}])));
    let not_in_either =
        smart(&mut c, "Not in Excluded (none of)", json!({"match": "none", "rules": [{"field": "album", "op": "is", "value": excluded.0}]}));
    let unrelated = smart(&mut c, "Picks", all_of(json!([{"field": "flag", "op": "is", "value": "pick"}])));
    let before = (listed(&c, rated_not_excluded), listed(&c, in_excluded), listed(&c, not_in_either));
    assert_eq!(before.0, BTreeSet::from([ids[1].0, ids[2].0]));
    assert_eq!(before.1, BTreeSet::from([ids[0].0]));
    assert_eq!(c.smart_albums_testing(excluded), vec![rated_not_excluded, in_excluded, not_in_either]);
    assert!(c.smart_albums_testing(unrelated).is_empty());

    let undo = c.apply(Op::RemoveAlbum { id: excluded }).unwrap();
    for (name, album) in [("isn't", rated_not_excluded), ("is", in_excluded), ("none of is", not_in_either)] {
        assert!(listed(&c, album).is_empty(), "{name}: a rule naming a collection that is gone lists nothing");
        assert_eq!(c.album_count(album), 0);
    }
    assert_eq!(listed(&c, unrelated), BTreeSet::from([ids[0].0]), "a smart album that tests nothing removed is unchanged");
    // what the smart albums say is wrong with them is still said
    assert_eq!(c.smart_album_problems(rated_not_excluded).len(), 1);
    // a view of a collection that is gone, and one tested through a smart album that tests it
    assert!(c.query(&Filter { album: Some(excluded), ..Default::default() }, &Sort::default()).is_empty());
    let through = smart(&mut c, "Not in the smart one", all_of(json!([{"field": "album", "op": "isNot", "value": rated_not_excluded.0}])));
    assert!(listed(&c, through).is_empty(), "not in a smart album that can't be read is not everyone");

    c.apply(undo).unwrap();
    assert_eq!(listed(&c, rated_not_excluded), before.0, "undo: the collection is back");
    assert_eq!(listed(&c, in_excluded), before.1);
    assert_eq!(listed(&c, not_in_either), before.2);
    assert_eq!(listed(&c, through), BTreeSet::from([ids[0].0]));
}

/// A log that removes a collection replays to what the live apply gave: the smart albums that tested it are kept and
/// list nothing, in both. (A library whose log already holds such a removal, from before, opens the same way.)
#[test]
fn replaying_the_removal_of_a_tested_collection_matches_the_live_apply() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    let mut live = |op: Op, c: &mut Catalog| {
        c.apply(op.clone()).unwrap();
        j.append(&[op]).unwrap();
    };
    let mut ids = Vec::new();
    for i in 0..3 {
        let id = c.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/pics/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-05-01T10:00:00");
        live(Op::AddPhoto { photo: Box::new(p) }, &mut c);
        ids.push(id);
    }
    let excluded = c.alloc_album_id();
    live(Op::AddAlbum { album: Album::new(excluded, "Excluded") }, &mut c);
    live(Op::SetAlbumPhotos { id: excluded, photos: ids[..1].to_vec() }, &mut c);
    let id = c.alloc_album_id();
    let filter: Filter = serde_json::from_value(json!({"ruleSet": all_of(json!([{"field": "album", "op": "isNot", "value": excluded.0}]))})).unwrap();
    live(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, "Not excluded") } }, &mut c);
    assert_eq!(c.album_photos(id).len(), 2);
    live(Op::RemoveAlbum { id: excluded }, &mut c);
    j.flush().unwrap();
    drop(j);
    let (_, loaded, report) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(report.failed, 0);
    assert!(loaded.album(excluded).is_none() && loaded.album(id).is_some_and(Album::is_smart));
    assert_eq!(loaded.album_photos(id), c.album_photos(id));
    assert!(loaded.album_photos(id).is_empty());
    assert_eq!(loaded.to_snapshot(), c.to_snapshot(), "replay and live agree");
}
