//! A smart album's rule that the matcher can't give a meaning (a field this build doesn't know, an operator the field
//! doesn't have, text with nothing to look for, an "isn't" of a collection that is gone) answers "unknown", and groups
//! combine the answers as Kleene's logic does: a photo is listed only on a yes, so such a rule is never "everyone"
//! because a `none` group or an `isn't` wraps it, and never takes away what another rule of an any-group lists. The
//! same after a replayed log, an undo and a collection removed.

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

/// What the grid shows of a collection (a filter on it), the collection's list and its counts are one answer.
fn assert_views_agree(c: &Catalog, what: &str) {
    for a in c.albums() {
        let list = listed(c, a.id);
        let filter = Filter { album: Some(a.id), ..Default::default() };
        let view: BTreeSet<u64> = c.query(&filter, &Sort::default()).iter().map(|p| p.0).collect();
        assert_eq!(view, list, "{what}: the grid view of {:?} is its list", a.name);
        assert_eq!(c.count(&filter), list.len(), "{what}: the count of the view of {:?}", a.name);
        assert_eq!(c.album_count(a.id), list.len(), "{what}: the count of {:?}", a.name);
    }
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

/// Every rule below is one the check refuses and the matcher can't evaluate: it answers unknown, so alone or in a none
/// group it lists no photo, and beside a rule another photo meets in an any-group it lists what that rule lists.
#[test]
fn a_rule_that_cannot_be_read_lists_no_photo_whatever_group_it_is_in() {
    let (mut c, ids) = library();
    let everyone: BTreeSet<u64> = ids.iter().map(|p| p.0).collect();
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
    let matches_all = json!({"field": "rating", "op": "gte", "value": 0});
    let matches_none = json!({"field": "rating", "op": "gte", "value": 6});
    // (shape, rule set, whether it lists every photo: only where another rule settles the group)
    let wrap = |rule: &Value| -> Vec<(&'static str, Value, bool)> {
        vec![
            ("alone", all_of(json!([rule])), false),
            ("any", json!({"match": "any", "rules": [rule]}), false),
            ("none", json!({"match": "none", "rules": [rule]}), false),
            ("none of a group", json!({"match": "none", "rules": [{"group": all_of(json!([rule]))}]}), false),
            ("all beside a rule that matches", all_of(json!([matches_all, rule])), false),
            ("none beside a rule that matches", all_of(json!([matches_all, {"group": {"match": "none", "rules": [rule]}}])), false),
            ("any beside a rule that matches", json!({"match": "any", "rules": [matches_all, rule]}), true),
            ("any beside a rule that fails", json!({"match": "any", "rules": [matches_none, rule]}), false),
            // not all of (a rule that fails, this one): the first settles it, whatever this one says
            ("not all, beside a rule that fails", json!({"match": "none", "rules": [{"group": all_of(json!([matches_none, rule]))}]}), true),
            ("not all, beside a rule that matches", json!({"match": "none", "rules": [{"group": all_of(json!([matches_all, rule]))}]}), false),
        ]
    };
    let mut wrong = Vec::new();
    for (what, rule) in &unreadable {
        for (shape, set, lists_all) in wrap(rule) {
            let id = smart(&mut c, &format!("{what}, {shape}"), set);
            let found = listed(&c, id);
            let want = if lists_all { everyone.clone() } else { BTreeSet::new() };
            if found != want {
                wrong.push(format!("{what}, {shape}: lists {found:?}"));
            }
            assert_eq!(c.album_count(id), want.len(), "{what}, {shape}: counts what it lists");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_views_agree(&c, "unreadable rules in every shape");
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
    j.append(&c, &ops).unwrap();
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
        j.append(&c, &[op]).unwrap();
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

/// Three collections of one photo each, and the photos: 1 in A, 2 in B, 3 in C (C is deleted by the tests).
fn three_collections() -> (Catalog, [PhotoId; 3], [AlbumId; 3]) {
    let (mut c, ids) = library();
    for id in ids {
        c.apply(Op::SetRating { id, rating: 4 }).unwrap();
    }
    let a = plain(&mut c, "A", &ids[..1]);
    let b = plain(&mut c, "B", &ids[1..2]);
    let d = plain(&mut c, "C", &ids[2..]);
    (c, ids, [a, b, d])
}

fn is(album: AlbumId) -> Value {
    json!({"field": "album", "op": "is", "value": album.0})
}

fn is_not(album: AlbumId) -> Value {
    json!({"field": "album", "op": "isNot", "value": album.0})
}

fn set(ids: &[PhotoId]) -> BTreeSet<u64> {
    ids.iter().map(|p| p.0).collect()
}

/// A collection that is gone is no for "is in it" and unknown for "isn't in it": a group that lists photos of the
/// collections that are left (Lightroom's imported "collection is A, B or C", any-group) still does, and a group that
/// would list the photos the gone one held (isn't, none of, not all) lists nothing.
#[test]
fn an_any_group_with_a_collection_that_is_gone_still_lists_the_others() {
    let (mut c, ids, [a, b, gone]) = three_collections();
    let any = smart(&mut c, "Any of three", json!({"match": "any", "rules": [is(a), is(b), is(gone)]}));
    let nested = smart(
        &mut c,
        "Rated, in any of three",
        all_of(json!([{"field": "rating", "op": "gte", "value": 3}, {"group": {"match": "any", "rules": [is(a), is(b), is(gone)]}}])),
    );
    let isnt = smart(&mut c, "Rated, not in C", all_of(json!([{"field": "rating", "op": "gte", "value": 3}, is_not(gone)])));
    let none_of = smart(&mut c, "None of C", json!({"match": "none", "rules": [is(gone)]}));
    let none_of_group =
        smart(&mut c, "None of (in C, in A)", json!({"match": "none", "rules": [{"group": {"match": "any", "rules": [is(gone), is(a)]}}]}));
    let not_all = smart(
        &mut c,
        "Not all of (rated, in C)",
        json!({"match": "none", "rules": [{"group": all_of(json!([{"field": "rating", "op": "gte", "value": 3}, is(gone)]))}]}),
    );
    let any_isnt = smart(&mut c, "Any of (in A, not in C)", json!({"match": "any", "rules": [is(a), is_not(gone)]}));
    let all_is = smart(&mut c, "All of (in A, not in C)", all_of(json!([is(a), is_not(gone)])));
    assert_eq!(listed(&c, any), set(&ids), "before: all three");
    assert_eq!(listed(&c, isnt), set(&ids[..2]), "before: rated and not in C");
    c.apply(Op::RemoveAlbum { id: gone }).unwrap();
    assert_eq!(listed(&c, any), set(&ids[..2]), "any of: the two that are left");
    assert_eq!(listed(&c, nested), set(&ids[..2]), "any of, in an all-group");
    assert!(listed(&c, isnt).is_empty(), "rated and not in the gone one: unknown, so nothing");
    assert!(listed(&c, none_of).is_empty(), "none of a gone one: unknown, so nothing");
    assert!(listed(&c, none_of_group).is_empty(), "none of (in a gone one, in A): the first is unknown for everyone A's photo is not in");
    assert!(listed(&c, not_all).is_empty(), "not all of (rated, in a gone one): unknown, so nothing");
    assert_views_agree(&c, "any-groups with a gone collection");
    assert_eq!(listed(&c, any_isnt), set(&ids[..1]), "any of (in A, not in a gone one): A's photo is a yes, the rest unknown");
    assert!(listed(&c, all_is).is_empty(), "all of (in A, not in a gone one): never a yes");
}

/// An any-group keeps what its other rules list, and an all-group loses nothing it did not already lose, with a rule
/// the matcher can't read beside them; and the opposite of unknown stays unknown, so a none group around one lists
/// nothing, while a none group around a rule that fails for sure still lists everyone.
#[test]
fn an_unreadable_rule_in_an_any_group_leaves_the_photos_the_others_list() {
    let (mut c, ids) = library();
    let unknown = json!({"field": "aFieldFromANewerBuild", "op": "is", "value": "x"});
    let blank = json!({"field": "title", "op": "contains", "value": " "});
    let picked = json!({"field": "flag", "op": "is", "value": "pick"});
    let rejected = json!({"field": "flag", "op": "is", "value": "reject"});
    let lists = |c: &mut Catalog, rs: Value| {
        let id = smart(c, "shape", rs);
        listed(c, id)
    };
    // any
    assert_eq!(lists(&mut c, json!({"match": "any", "rules": [unknown, picked]})), set(&ids[..1]));
    assert_eq!(lists(&mut c, json!({"match": "any", "rules": [blank, picked, rejected]})), set(&ids[..2]));
    // a group inside an all-group (an imported collection list) beside another rule
    assert_eq!(
        lists(
            &mut c,
            all_of(json!([{"group": {"match": "any", "rules": [unknown, picked, rejected]}}, {"field": "rating", "op": "gte", "value": 0}]))
        ),
        set(&ids[..2])
    );
    // all: unknown with a no is a no, with a yes is unknown: never a yes
    assert!(lists(&mut c, all_of(json!([unknown, picked]))).is_empty());
    // none of (an any-group with an unknown member): the photos another member lists are out, the rest unknown
    assert!(lists(&mut c, json!({"match": "none", "rules": [{"group": {"match": "any", "rules": [unknown, picked]}}]})).is_empty());
    // not all of (a no, unknown) is a yes for everyone: the no settles it
    assert_eq!(
        lists(&mut c, json!({"match": "none", "rules": [{"group": all_of(json!([{"field": "rating", "op": "is", "value": 9}, unknown]))}]})),
        set(&ids)
    );
    // a group nested three deep keeps the same logic
    let deep = json!({"match": "any", "rules": [{"group": {"match": "any", "rules": [{"group": {"match": "any", "rules": [unknown, rejected]}}]}}]});
    assert_eq!(lists(&mut c, deep), set(&ids[1..2]));
}

/// A smart album whose own album field names a collection that is gone lists nothing, and so is unknown to a smart
/// album that says "isn't in it" (the collection view saved as a smart collection, then the collection deleted).
#[test]
fn a_smart_albums_own_album_field_counts_for_the_smart_albums_that_test_it() {
    let (mut c, ids, [a, ..]) = three_collections();
    let view = |c: &mut Catalog, name: &str, album: AlbumId| {
        let id = c.alloc_album_id();
        let filter: Filter =
            serde_json::from_value(json!({"album": album.0, "ruleSet": all_of(json!([{"field": "rating", "op": "gte", "value": 3}]))})).unwrap();
        c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, name) } }).unwrap();
        id
    };
    let of_a = view(&mut c, "Rated in A", a);
    let not_in_view = smart(&mut c, "Not in the view", all_of(json!([is_not(of_a)])));
    assert_eq!(listed(&c, of_a), set(&ids[..1]));
    assert_eq!(listed(&c, not_in_view), set(&ids[1..]), "before: the others");
    let undo = c.apply(Op::RemoveAlbum { id: a }).unwrap();
    assert!(listed(&c, of_a).is_empty(), "the view of a gone collection lists nothing");
    assert!(listed(&c, not_in_view).is_empty(), "and not being in it is unknown, not everyone");
    assert_views_agree(&c, "view of a gone collection");
    c.apply(undo).unwrap();
    assert_eq!(listed(&c, not_in_view), set(&ids[1..]), "undo: back");
}

/// Smart albums that test one another: one that can't be read as a whole (here, one of its collections is gone) still
/// lists what its readable rules list, to the albums that say "in it"; "isn't in it" and a none group are unknown;
/// and so on through a second level.
#[test]
fn smart_albums_testing_a_smart_album_that_lost_a_collection() {
    let (mut c, ids, [a, b, gone]) = three_collections();
    let s = smart(&mut c, "A or C", json!({"match": "any", "rules": [is(a), is(gone)]}));
    let in_s_or_b = smart(&mut c, "In that, or B", json!({"match": "any", "rules": [is(s), is(b)]}));
    let in_that = smart(&mut c, "In the one before", all_of(json!([is(in_s_or_b)])));
    let not_in_s = smart(&mut c, "Not in A or C", all_of(json!([is_not(s)])));
    let none_of_s = smart(&mut c, "None of A or C", json!({"match": "none", "rules": [is(s)]}));
    assert_eq!(listed(&c, in_s_or_b), set(&ids));
    assert_eq!(listed(&c, not_in_s), set(&ids[1..2]));
    c.apply(Op::RemoveAlbum { id: gone }).unwrap();
    assert_eq!(listed(&c, s), set(&ids[..1]));
    assert_eq!(listed(&c, in_s_or_b), set(&ids[..2]), "in S (A's photo) or in B");
    assert_eq!(listed(&c, in_that), set(&ids[..2]), "a level further");
    assert_views_agree(&c, "nested smart albums");
    assert!(listed(&c, not_in_s).is_empty(), "not in a smart album that lost a collection: unknown");
    assert!(listed(&c, none_of_s).is_empty());
}

/// A plug-in number field tested with `is` or `isn't` and a value that is no number is unreadable: it is a number
/// operator, so the value is checked as a number, and it is not "everyone who has no value" in a none group.
#[test]
fn a_plugin_number_field_with_a_value_that_is_no_number_is_unknown() {
    rules::set_numeric_plugin_fields(["com.ex.num/rank".to_string()]);
    let (mut c, ids) = library();
    let mut p = (**c.photo(ids[0]).unwrap()).clone();
    p.plugin_fields.insert("com.ex.num/rank".into(), json!(10));
    c.set_plugin_fields(ids[0], p.plugin_fields).unwrap();
    let field = rules::plugin_field_id("com.ex.num", "rank");
    let lists = |c: &mut Catalog, mode: &str, op: &str, value: Value| {
        let id = smart(c, "rank", json!({"match": mode, "rules": [{"field": field, "op": op, "value": value}]}));
        listed(c, id)
    };
    for (mode, op) in [("all", "is"), ("all", "isNot"), ("none", "is"), ("none", "isNot"), ("any", "isNot")] {
        assert!(lists(&mut c, mode, op, json!("n/a")).is_empty(), "{mode} {op} \"n/a\"");
    }
    // the same rules with a number, and the text operators, keep their meaning
    assert_eq!(lists(&mut c, "all", "is", json!(10)), set(&ids[..1]));
    assert_eq!(lists(&mut c, "all", "isNot", json!(10)), set(&ids[1..]));
    assert_eq!(lists(&mut c, "all", "contains", json!("10")), set(&ids[..1]));
}

/// A chain of smart albums, each in the one before: read to the depth evaluation goes. At 31 albums below the one that
/// asks, "not in the last" is a real answer; one further and the innermost would hold nothing, so it is unknown.
#[test]
fn a_chain_of_smart_albums_is_read_to_the_depth_evaluation_goes() {
    for (depth, widens) in [(31usize, false), (32, true)] {
        let (mut c, ids) = library();
        let base = plain(&mut c, "Base", &ids[..1]);
        let mut last = base;
        for i in 0..depth {
            last = smart(&mut c, &format!("level {i}"), all_of(json!([is(last)])));
        }
        let top = smart(&mut c, "Not in the last", all_of(json!([is_not(last)])));
        let found = listed(&c, top);
        if widens {
            assert!(found.is_empty(), "{depth} deep: too deep to be sure, so unknown (not everyone): {found:?}");
        } else {
            assert_eq!(found, set(&ids[1..]), "{depth} deep: a real answer");
        }
    }
}

/// How smart albums are read is kept for a revision, and not past an edit: one photo after another asked "in it?" gets
/// the answer for the catalog as it is.
#[test]
fn asking_one_photo_after_another_follows_edits_to_the_albums_and_photos() {
    let (mut c, ids, [a, ..]) = three_collections();
    let s = smart(&mut c, "Picks not in A", all_of(json!([{"field": "flag", "op": "is", "value": "pick"}, is_not(a)])));
    let p = |c: &Catalog, i: usize| c.photo(ids[i]).unwrap().clone();
    assert!(!c.album_contains(s, &p(&c, 1)));
    c.apply(Op::SetFlag { id: ids[1], flag: Flag::Pick }).unwrap();
    assert!(c.album_contains(s, &p(&c, 1)), "a photo edit is seen");
    assert!(!c.album_contains(s, &p(&c, 0)), "photo 0 is a pick, but in A");
    c.apply(Op::SetAlbumPhotos { id: a, photos: vec![ids[1]] }).unwrap();
    assert!(!c.album_contains(s, &p(&c, 1)) && c.album_contains(s, &p(&c, 0)), "an edit to the collection is seen");
    let undo = c.apply(Op::RemoveAlbum { id: a }).unwrap();
    assert!(!c.album_contains(s, &p(&c, 1)) && !c.album_contains(s, &p(&c, 0)), "a gone collection: unknown");
    c.apply(undo).unwrap();
    assert!(c.albums_of(ids[1]).contains(&a));
}

/// The grid view of a smart collection with a rule it can't read (one gone collection in an any-group, an unknown field
/// beside a rule that lists) shows what the list shows: it is the same reading of "in it" as an `album is` rule.
#[test]
fn the_view_of_a_smart_collection_is_its_list_and_its_count() {
    let (mut c, ids, [a, b, gone]) = three_collections();
    let any = smart(&mut c, "Any of three", json!({"match": "any", "rules": [is(a), is(b), is(gone)]}));
    let unknown_beside = smart(
        &mut c,
        "Rated or from a newer build",
        json!({"match": "any", "rules": [{"field": "flag", "op": "is", "value": "pick"}, {"field": "aFieldFromANewerBuild", "op": "is", "value": 1}]}),
    );
    let lost_one = smart(&mut c, "A or C", json!({"match": "any", "rules": [is(a), is(gone)]}));
    let in_that = smart(&mut c, "In A or C, or B", json!({"match": "any", "rules": [is(lost_one), is(b)]}));
    let two_levels = smart(&mut c, "In the one before", all_of(json!([is(in_that)])));
    let isnt = smart(&mut c, "Not in A or C", all_of(json!([is_not(lost_one)])));
    c.apply(Op::RemoveAlbum { id: gone }).unwrap();
    assert_eq!(listed(&c, any), set(&ids[..2]));
    assert_eq!(listed(&c, unknown_beside), set(&ids[..1]));
    assert_eq!(listed(&c, in_that), set(&ids[..2]));
    assert_eq!(listed(&c, two_levels), set(&ids[..2]));
    assert!(listed(&c, isnt).is_empty());
    assert_views_agree(&c, "after the removal");
    // a view of a smart collection that tests a smart collection that lost one: the same rule one level further
    let view_of_nested = {
        let id = c.alloc_album_id();
        let filter: Filter =
            serde_json::from_value(json!({"album": a.0, "ruleSet": all_of(json!([{"field": "rating", "op": "gte", "value": 3}]))})).unwrap();
        c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, "Rated in A") } }).unwrap();
        id
    };
    assert_eq!(listed(&c, view_of_nested), set(&ids[..1]));
    assert_views_agree(&c, "with a view of a collection");
}

/// A collection set that holds a smart collection that lost a collection is as unknown as that smart collection:
/// "isn't in the set" lists nothing instead of everyone; "in the set" lists what its collections list.
#[test]
fn a_set_holding_a_smart_collection_that_lost_a_collection_is_unknown_to_isnt() {
    let (mut c, ids, [a, b, gone]) = three_collections();
    let set_id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(set_id, "Set") } }).unwrap();
    let inside = |c: &mut Catalog, name: &str, rules: Value| {
        let id = c.alloc_album_id();
        let filter: Filter = serde_json::from_value(json!({ "ruleSet": rules })).unwrap();
        c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), parent: Some(set_id), ..Album::new(id, name) } }).unwrap();
        id
    };
    inside(&mut c, "Picked, not in C", all_of(json!([{"field": "flag", "op": "is", "value": "pick"}, is_not(gone)])));
    inside(&mut c, "A or C", json!({"match": "any", "rules": [is(a), is(gone)]}));
    let not_in_set = smart(&mut c, "Not in the set", all_of(json!([is_not(set_id)])));
    let in_set_or_b = smart(&mut c, "In the set, or B", json!({"match": "any", "rules": [is(set_id), is(b)]}));
    let none_of_set = smart(&mut c, "None of the set", json!({"match": "none", "rules": [is(set_id)]}));
    assert_eq!(listed(&c, not_in_set), set(&ids[1..2]), "before: the photo in neither (the picked one and C's are in the set)");
    c.apply(Op::RemoveAlbum { id: gone }).unwrap();
    assert!(listed(&c, not_in_set).is_empty(), "not in a set that holds a smart collection that lost a collection: unknown");
    assert!(listed(&c, none_of_set).is_empty());
    assert_eq!(listed(&c, in_set_or_b), set(&ids[..2]), "in the set (A's photo) or in B");
    assert_views_agree(&c, "a set holding a smart collection that lost a collection");
    // a set of plain collections stays readable
    let plain_set = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(plain_set, "Plain set") } }).unwrap();
    c.apply(Op::MoveAlbum { id: b, parent: Some(plain_set) }).unwrap();
    let not_in_plain = smart(&mut c, "Not in the plain set", all_of(json!([is_not(plain_set)])));
    assert_eq!(listed(&c, not_in_plain), set(&[ids[0], ids[2]]));
}

/// A ladder of smart albums that each test the one below twice, over a base that can't be read as a whole, is asked
/// once per album and photo: it ends at once at any height (not 2^height evaluations).
#[test]
fn a_ladder_of_smart_albums_over_one_that_cannot_be_read_ends_at_once() {
    let started = std::time::Instant::now();
    for levels in [12usize, 20, 40] {
        let (mut c, ids) = library();
        let mut below = smart(
            &mut c,
            "base",
            json!({"match": "any", "rules": [{"field": "aFieldFromANewerBuild", "op": "is", "value": 1}, {"field": "flag", "op": "is", "value": "pick"}]}),
        );
        for k in 0..levels {
            below = smart(&mut c, &format!("level {k}"), json!({"match": "any", "rules": [is(below), is(below)]}));
        }
        let found = listed(&c, below);
        if levels <= 20 {
            assert_eq!(found, set(&ids[..1]), "{levels} levels: the picked photo");
        }
        assert_eq!(c.album_count(below), found.len());
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "took {:?}", started.elapsed());
}

/// The three answers, group by group, against an independent reading of the rules in this file's header: every
/// shape of up to three levels of all/any/none groups over nine kinds of rule, for four photos. (The kinds that
/// differ by "negated" are the ones a none inside a none or a not-all gets wrong if it counts the nones wrongly.)
#[test]
fn groups_answer_as_the_three_valued_rules_say() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum V {
        T,
        F,
        U,
    }
    enum Node {
        Atom(usize),
        Group(&'static str, Vec<Node>),
    }
    let (mut c, ids, [a, _, gone]) = three_collections();
    // photos 1..3 are in A, B, C(gone) and flagged by `library`: 1 picked, 2 rejected; a fourth is plain
    let fourth = photo(&mut c, "fourth.jpg");
    let photos = [ids[0], ids[1], ids[2], fourth];
    let picked: [bool; 4] = [true, false, false, false];
    let in_a: [bool; 4] = [true, false, false, false];
    let degraded = smart(
        &mut c,
        "Picked, or from a newer build",
        json!({"match": "any", "rules": [{"field": "flag", "op": "is", "value": "pick"}, {"field": "aFieldFromANewerBuild", "op": "is", "value": 1}]}),
    );
    c.apply(Op::RemoveAlbum { id: gone }).unwrap();
    let atoms = [
        json!({"field": "flag", "op": "is", "value": "pick"}),
        json!({"field": "aFieldFromANewerBuild", "op": "is", "value": 1}),
        is(a),
        is(gone),
        is_not(gone),
        is(degraded),
        is_not(degraded),
        json!({"field": "rating", "op": "is", "value": 9}),
        json!({"field": "rating", "op": "gte", "value": 0}),
    ];
    let atom = |kind: usize, ph: usize, negated: bool| match kind {
        0 => {
            if picked[ph] {
                V::T
            } else {
                V::F
            }
        }
        1 | 4 | 6 => V::U,
        2 => {
            if in_a[ph] {
                V::T
            } else {
                V::F
            }
        }
        3 => {
            if negated {
                V::U
            } else {
                V::F
            }
        }
        5 => {
            if negated {
                V::U
            } else if picked[ph] {
                V::T
            } else {
                V::F
            }
        }
        7 => V::F,
        _ => V::T,
    };
    fn ask(n: &Node, ph: usize, negated: bool, atom: &dyn Fn(usize, usize, bool) -> V) -> V {
        match n {
            Node::Atom(k) => atom(*k, ph, negated),
            Node::Group(mode, kids) => {
                if kids.is_empty() {
                    return if *mode == "any" { V::F } else { V::T };
                }
                let inner = negated != (*mode == "none");
                let answers: Vec<V> = kids.iter().map(|k| ask(k, ph, inner, atom)).collect();
                let (settles, otherwise) = if *mode == "all" { (V::F, V::T) } else { (V::T, V::F) };
                let r = if answers.contains(&settles) {
                    settles
                } else if answers.contains(&V::U) {
                    V::U
                } else {
                    otherwise
                };
                if *mode == "none" {
                    match r {
                        V::T => V::F,
                        V::F => V::T,
                        V::U => V::U,
                    }
                } else {
                    r
                }
            }
        }
    }
    fn json_of(n: &Node, atoms: &[Value]) -> Value {
        match n {
            Node::Atom(k) => atoms[*k].clone(),
            Node::Group(mode, kids) => json!({"group": {"match": mode, "rules": kids.iter().map(|k| json_of(k, atoms)).collect::<Vec<_>>()}}),
        }
    }
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) as usize) % n
    };
    fn build(depth: usize, next: &mut dyn FnMut(usize) -> usize) -> Node {
        if depth == 0 || next(4) == 0 {
            return Node::Atom(next(9));
        }
        let mode = ["all", "any", "none"][next(3)];
        Node::Group(mode, (0..next(4)).map(|_| build(depth - 1, next)).collect())
    }
    let mut none_in_none = 0;
    for _ in 0..1500 {
        let Node::Group(mode, kids) = build(3, &mut next) else { continue };
        let tree = Node::Group(mode, kids);
        let set_json = {
            let Value::Object(o) = json_of(&tree, &atoms) else { continue };
            o["group"].clone()
        };
        if set_json.to_string().matches("\"none\"").count() >= 2 {
            none_in_none += 1;
        }
        let rs: RuleSet = serde_json::from_value(set_json.clone()).unwrap();
        for (i, p) in photos.iter().enumerate() {
            let want = ask(&tree, i, false, &atom) == V::T;
            let photo = c.photo(*p).unwrap().clone();
            assert_eq!(rs.matches(&photo, &c), want, "photo {i} of {set_json}");
        }
        // the grid's way in agrees with the single photo's
        let by_filter: BTreeSet<u64> = c.query(&Filter { rule_set: Some(rs), ..Default::default() }, &Sort::default()).iter().map(|p| p.0).collect();
        let by_oracle: BTreeSet<u64> = photos.iter().enumerate().filter(|(i, _)| ask(&tree, *i, false, &atom) == V::T).map(|(_, p)| p.0).collect();
        assert_eq!(by_filter, by_oracle, "{set_json}");
    }
    assert!(none_in_none > 100, "the table has to reach none inside none: {none_in_none}");
}

/// How rules on a plug-in field were read is kept for the revision and the plug-in number fields' setting: when the
/// engine says a field holds numbers, the rule on it is read again for the photo asked about next.
#[test]
fn a_change_of_the_plugin_number_fields_is_read_again_by_single_photo_callers() {
    rules::set_numeric_plugin_fields(["com.ex.num/rank".to_string()]);
    let (mut c, ids) = library();
    let field = rules::plugin_field_id("com.ex.gen", "rank");
    let s = smart(&mut c, "Not n/a", all_of(json!([{"field": field, "op": "isNot", "value": "n/a"}])));
    let photo = c.photo(ids[0]).unwrap().clone();
    assert!(c.album_contains(s, &photo), "a text field: the photo has no such text");
    rules::set_numeric_plugin_fields(["com.ex.num/rank".to_string(), "com.ex.gen/rank".to_string()]);
    assert!(!c.album_contains(s, &photo), "a number field with a value that is no number: unknown");
    rules::set_numeric_plugin_fields(["com.ex.num/rank".to_string()]);
    assert!(c.album_contains(s, &photo), "and back");
}

/// One collection asked every way: its list, the grid view, the count of the view, its sidebar count (alone and in the
/// whole tally), and each photo on its own. They must be one answer; returns how many photos it lists.
fn asked_every_way(c: &Catalog, id: AlbumId, what: &str) -> usize {
    let list = listed(c, id);
    let filter = Filter { album: Some(id), ..Default::default() };
    let view: BTreeSet<u64> = c.query(&filter, &Sort::default()).iter().map(|p| p.0).collect();
    let single: BTreeSet<u64> = c.photos().filter(|p| c.album_contains(id, p)).map(|p| p.id.0).collect();
    let tally = crate::tally::AlbumTally::of(c);
    assert_eq!(view, list, "{what}: the grid view");
    assert_eq!(single, list, "{what}: one photo at a time");
    assert_eq!(c.count(&filter), list.len(), "{what}: the count of the view");
    assert_eq!(c.album_count(id), list.len(), "{what}: the sidebar count of the one");
    assert_eq!(tally.counts().get(&id).copied(), Some(list.len()), "{what}: the sidebar count in the whole tally");
    list.len()
}

/// A ladder of `levels` smart albums, each `all[in the one below]`, over `base`; `through_sets` puts each album in a
/// collection set of its own that the next level tests instead. Returns the top (and the last set).
fn ladder(c: &mut Catalog, base: AlbumId, levels: usize, through_sets: bool) -> (AlbumId, AlbumId) {
    let (mut below, mut tested) = (base, base);
    for i in 0..levels {
        below = smart(c, &format!("level {i}"), all_of(json!([is(tested)])));
        tested = below;
        if through_sets {
            let set_id = c.alloc_album_id();
            c.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(set_id, format!("set {i}")) } }).unwrap();
            c.apply(Op::MoveAlbum { id: below, parent: Some(set_id) }).unwrap();
            tested = set_id;
        }
    }
    (below, tested)
}

fn degraded_base(c: &mut Catalog) -> AlbumId {
    smart(
        c,
        "base",
        json!({"match": "any", "rules": [{"field": "aFieldFromANewerBuild", "op": "is", "value": 1}, {"field": "flag", "op": "is", "value": "pick"}]}),
    )
}

fn plain_base(c: &mut Catalog, ids: &[PhotoId]) -> AlbumId {
    plain(c, "Base", &ids[..2])
}

/// At the depth evaluation goes to (32 smart albums on the stack, the one asked about the last) every way of asking
/// agrees: the view as the list, the counts and one photo at a time, for a ladder over an album that can't be read as a
/// whole, over a plain one, and with "isn't in" at the top.
#[test]
fn every_way_of_asking_agrees_at_the_depth_limit() {
    for (levels, positive_over_degraded, positive_over_plain, isnt_over_plain) in
        [(30usize, 2usize, 2usize, 3usize), (31, 2, 2, 3), (32, 0, 2, 0), (33, 0, 0, 0)]
    {
        let (mut c, ids) = library();
        for id in ids {
            c.apply(Op::SetRating { id, rating: 4 }).unwrap();
        }
        let base = degraded_base(&mut c);
        let (top, _) = ladder(&mut c, base, levels, false);
        // (the library has two picked photos less than it has: one picked)
        let picked = 1;
        assert_eq!(
            asked_every_way(&c, top, &format!("{levels} levels over an album that can't be read")),
            if positive_over_degraded > 0 { picked } else { 0 }
        );
        let (mut c, ids) = library();
        let base = plain_base(&mut c, &ids);
        let (top, _) = ladder(&mut c, base, levels, false);
        assert_eq!(asked_every_way(&c, top, &format!("{levels} levels over a plain collection")), if positive_over_plain > 0 { 2 } else { 0 });
        let not_in = smart(&mut c, "isn't in the last", all_of(json!([is_not(top)])));
        assert_eq!(asked_every_way(&c, not_in, &format!("isn't in {levels} levels")), if isnt_over_plain > 0 { 1 } else { 0 });
    }
}

/// A collection set between the levels is no step of evaluation: a ladder with a set at every level is read as deep as
/// the smart albums in it, and the answer is the same every way, the sidebar count included.
#[test]
fn a_set_between_the_levels_of_a_chain_is_no_extra_depth() {
    // over an album that can't be read as a whole: 31 levels and the base are 32 albums
    for (levels, lists) in [(15usize, 1usize), (16, 1), (17, 1), (30, 1), (31, 1), (32, 0), (33, 0), (36, 0)] {
        let (mut c, _ids) = library();
        let base = degraded_base(&mut c);
        let (top, _) = ladder(&mut c, base, levels, true);
        assert_eq!(asked_every_way(&c, top, &format!("{levels} levels with a set at each, over an album that can't be read")), lists);
    }
    // "isn't in the last set" over plain collections, nothing unreadable anywhere
    for levels in [8usize, 15, 16, 17, 24, 30] {
        let (mut c, ids) = library();
        let base = plain_base(&mut c, &ids);
        let (top, last_set) = ladder(&mut c, base, levels, true);
        let not_in = smart(&mut c, "isn't in the last set", all_of(json!([is_not(last_set)])));
        assert_eq!(asked_every_way(&c, top, &format!("{levels} sets")), 2);
        assert_eq!(asked_every_way(&c, not_in, &format!("isn't in {levels} sets")), 1, "{levels} sets: the photo outside the chain");
    }
}

/// What a smart album reads inside an evaluation (one that asks about a collection inside a set) continues the count of
/// the albums above it: an `isn't in` of an album deeper than evaluation goes is unknown, not "everyone".
#[test]
fn reading_inside_an_evaluation_continues_its_depth() {
    for (levels, lists) in [(29usize, 1usize), (30, 1), (31, 0), (32, 0)] {
        let (mut c, ids) = library();
        let base = plain_base(&mut c, &ids);
        // the album that holds nothing once it is the 33rd on the stack: its "isn't in" would be everyone
        let deep = smart(&mut c, "In the base", all_of(json!([is(base)])));
        let mut below = smart(&mut c, "Not in the deep one", all_of(json!([is_not(deep)])));
        let mut tested = below;
        for i in 0..levels {
            let set_id = c.alloc_album_id();
            c.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(set_id, format!("set {i}")) } }).unwrap();
            c.apply(Op::MoveAlbum { id: below, parent: Some(set_id) }).unwrap();
            tested = set_id;
            below = smart(&mut c, &format!("level {i}"), all_of(json!([is(tested)])));
        }
        let _ = tested;
        assert_eq!(asked_every_way(&c, below, &format!("{levels} levels above an isn't")), lists);
    }
}

/// The sidebar count and a filter's count are not kept across a change of the plug-in number fields: how a rule on a
/// plug-in field reads changed with no op.
#[test]
fn counts_made_before_a_change_of_the_plugin_number_fields_are_made_again() {
    rules::set_numeric_plugin_fields(Vec::<String>::new());
    let (mut c, _) = library();
    let field = rules::plugin_field_id("com.ex.gen", "rank");
    let rule = json!({"field": field, "op": "isNot", "value": "n/a"});
    let s = smart(&mut c, "Not n/a", all_of(json!([rule.clone()])));
    let filter = Filter { rule_set: Some(serde_json::from_value(all_of(json!([rule]))).unwrap()), ..Default::default() };
    let mut tally = crate::tally::AlbumTally::of(&c);
    let mut counted = crate::tally::FilterTally::of(&c, &filter);
    assert_eq!((tally.counts()[&s], counted.len()), (3, 3), "a text field: no photo has the text");
    rules::set_numeric_plugin_fields(["com.ex.gen/rank".to_string()]);
    assert!(!tally.update(&c), "not followed: made again");
    assert!(!counted.update(&c, &filter));
    assert_eq!(crate::tally::AlbumTally::of(&c).counts()[&s], 0, "a number field with a value that is no number: unknown");
    assert_eq!(crate::tally::FilterTally::of(&c, &filter).len(), 0);
    // made again under the new setting, they follow edits as before
    let (mut tally, mut counted) = (crate::tally::AlbumTally::of(&c), crate::tally::FilterTally::of(&c, &filter));
    c.apply(Op::SetRating { id: PhotoId(1), rating: 2 }).unwrap();
    assert!(tally.update(&c) && counted.update(&c, &filter));
}

/// A plug-in text rule with a yes/no value reads the field's text, as it did: `done is true` finds "true".
#[test]
fn a_plugin_text_rule_with_a_yes_no_value_reads_the_text() {
    let (mut c, ids) = library();
    let fields = std::collections::BTreeMap::from([("com.ex.flag/done".to_string(), json!(true))]);
    c.set_plugin_fields(ids[0], fields).unwrap();
    let field = rules::plugin_field_id("com.ex.flag", "done");
    let is_true = smart(&mut c, "Done", all_of(json!([{"field": field, "op": "is", "value": true}])));
    let not_done = smart(&mut c, "Not done", json!({"match": "none", "rules": [{"field": field, "op": "is", "value": true}]}));
    assert_eq!(listed(&c, is_true), set(&ids[..1]));
    assert_eq!(listed(&c, not_done), set(&ids[1..]));
}

/// Rule groups nest only so deep in a smart album's rules: a deeper set is refused (an actionable error) before anything
/// walks it, so no walk can run out of stack on one; the depth that is allowed is.
#[test]
fn rules_nested_past_the_limit_are_refused_and_never_walked() {
    let nested = |depth: usize| {
        let mut rs = RuleSet { mode: Match::All, rules: vec![Rule::Field { field: "rating".into(), op: "gte".into(), value: json!(0) }] };
        for i in 1..depth {
            rs = RuleSet {
                mode: if depth > rules::MAX_RULE_NESTING { [Match::None, Match::All, Match::Any][i % 3] } else { Match::All },
                rules: vec![Rule::Group { group: rs }],
            };
        }
        rs
    };
    let (mut c, _) = library();
    let album = |c: &mut Catalog, name: &str, rs: RuleSet| {
        let id = c.alloc_album_id();
        let filter = Filter { rule_set: Some(rs), ..Default::default() };
        (id, c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, name) } }))
    };
    assert_eq!(nested(1).nesting(), 1);
    assert_eq!(nested(rules::MAX_RULE_NESTING).nesting(), rules::MAX_RULE_NESTING);
    let (at_limit, added) = album(&mut c, "at the limit", nested(rules::MAX_RULE_NESTING));
    added.unwrap();
    assert_eq!(c.album_photos(at_limit).len(), 3);
    let (past, refused) = album(&mut c, "past the limit", nested(rules::MAX_RULE_NESTING + 1));
    assert!(refused.is_err_and(|e| e.to_string().contains("nest")), "an error that says why");
    assert!(c.album(past).is_none());
    // far past it (a replayed log, a direct op): refused, and nothing recursed over it
    for depth in [1_000usize, 7_000] {
        let rs = nested(depth);
        assert_eq!(rs.nesting(), depth);
        let (id, refused) = album(&mut c, "hostile", nested(depth));
        assert!(refused.is_err());
        assert!(c.album(id).is_none());
        let set_rules = c.apply(Op::SetAlbumRules { id: at_limit, rules: Box::new(Filter { rule_set: Some(rs), ..Default::default() }) });
        assert!(set_rules.is_err());
    }
    assert_eq!(c.album_photos(at_limit).len(), 3, "the album is as it was");
}

/// A collection set counts the photos of the collections in it, each once, as its list and grid show them: plain and
/// smart collections together, a photo in two of them once, a trashed photo not at all, and a set within a set. (It
/// used to count 0 while its list showed photos.) The sidebar's tally keeps no count for a set.
#[test]
fn a_collection_set_counts_the_photos_of_the_collections_in_it() {
    let (mut c, ids) = library();
    let set_id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(set_id, "Set") } }).unwrap();
    assert_eq!(c.album_count(set_id), 0, "an empty set");
    let in_set = |c: &mut Catalog, id: AlbumId, parent: AlbumId| c.apply(Op::MoveAlbum { id, parent: Some(parent) }).unwrap();
    let held = plain(&mut c, "Held", &ids[..2]);
    in_set(&mut c, held, set_id);
    assert_eq!(c.album_count(set_id), 2, "a plain collection");
    let picked = smart(&mut c, "Picked", all_of(json!([{"field": "flag", "op": "is", "value": "pick"}])));
    in_set(&mut c, picked, set_id);
    assert_eq!(c.album_count(set_id), 2, "a smart collection holding a photo the plain one holds counts it once");
    let rejected = smart(&mut c, "Plain ones", all_of(json!([{"field": "flag", "op": "is", "value": "none"}])));
    in_set(&mut c, rejected, set_id);
    assert_eq!(c.album_count(set_id), 3, "a smart collection holding a photo no other holds");
    assert_views_agree(&c, "a set of mixed collections");
    let inner = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { folder: true, parent: Some(set_id), ..Album::new(inner, "Inner set") } }).unwrap();
    let other = plain(&mut c, "Other", &ids[2..]);
    in_set(&mut c, other, inner);
    assert_eq!(c.album_count(set_id), 3, "a set within the set adds nothing already counted");
    assert_eq!(c.album_count(inner), 1);
    c.apply(Op::SetDeleted { id: ids[0], deleted: true }).unwrap();
    assert_eq!(c.album_count(set_id), listed(&c, set_id).iter().filter(|p| !c.photo(PhotoId(**p)).unwrap().deleted).count());
    assert_eq!(c.album_count(set_id), 2, "a trashed photo is not counted");
    let view = Filter { album: Some(set_id), ..Default::default() };
    assert_eq!(c.count(&view), 2, "the grid of the set leaves it out as well");
    let tally = tally::AlbumTally::of(&c);
    assert!(!tally.counts().contains_key(&set_id) && !tally.counts().contains_key(&inner), "the tally keeps no count for a set");
    assert!(tally.counts().contains_key(&held) && tally.counts().contains_key(&picked), "but one for each collection");
    assert_eq!(tally.counts().get(&held).copied(), Some(c.album_count(held)));
}

fn issues(c: &Catalog, album: AlbumId) -> Vec<(Vec<usize>, rules::Issue)> {
    c.smart_album_problems(album).into_iter().map(|p| (p.path, p.issue)).collect()
}

/// A smart collection that tests a smart collection whose rules need fixing says so at the rule that tests it, through
/// a chain of them and inside a group; the collection it tests says what is wrong with it as before. One that tests
/// only sound collections has no mark. The fix is in the other collection, so the collection's own editor
/// ([`RuleSet::check_for`]) does not call it a problem and saving it stays possible.
#[test]
fn a_smart_collection_that_tests_a_broken_one_is_marked() {
    let (mut c, _ids, [a, _b, gone]) = three_collections();
    let broken = smart(&mut c, "Broken", all_of(json!([is(gone)])));
    let sound = smart(&mut c, "Sound", all_of(json!([{"field": "flag", "op": "is", "value": "pick"}])));
    let tests_sound = smart(&mut c, "Tests sound", all_of(json!([is(sound), is(a)])));
    let tests_broken = smart(&mut c, "Tests broken", all_of(json!([is(a), is(broken)])));
    let in_group = smart(&mut c, "In a group", all_of(json!([is(a), {"group": {"match": "any", "rules": [is(sound), is(broken)]}}])));
    let chain = smart(&mut c, "Chain", all_of(json!([is(tests_broken)])));
    let undo = c.apply(Op::RemoveAlbum { id: gone }).unwrap();
    assert_eq!(issues(&c, broken), vec![(vec![0], rules::Issue::NoSuchAlbum)], "its own problem, as before");
    assert!(issues(&c, sound).is_empty() && issues(&c, tests_sound).is_empty(), "sound albums have no mark");
    assert_eq!(issues(&c, tests_broken), vec![(vec![1], rules::Issue::UnreadableAlbum)]);
    assert_eq!(issues(&c, in_group), vec![(vec![1, 1], rules::Issue::UnreadableAlbum)], "inside a group, at the rule's place");
    assert_eq!(issues(&c, chain), vec![(vec![0], rules::Issue::UnreadableAlbum)], "through a chain of smart collections");
    let Some(Album { smart: Some(own), .. }) = c.album(tests_broken) else { panic!("a smart collection") };
    let mut rule_set = own.rule_set.clone().unwrap();
    rule_set.upgrade();
    assert!(rule_set.check_for(&c, Some(tests_broken)).is_empty(), "the editor sees nothing wrong with it: saving is not blocked");
    // undo brings the deleted collection back: no mark anywhere
    c.apply(undo).unwrap();
    for album in [broken, tests_broken, in_group, chain] {
        assert!(issues(&c, album).is_empty(), "{album:?} is sound again");
    }
}

/// The walk down the collections a smart collection tests ends at a depth and on a loop: a very long chain of them
/// (a replayed log) takes no stack and no time to speak of, and a broken album past the depth is not seen.
#[test]
fn the_mark_for_a_broken_collection_it_tests_has_a_depth_and_no_recursion() {
    let (mut c, _ids) = library();
    let mut below = smart(&mut c, "base", all_of(json!([{"field": "aFieldFromANewerBuild", "op": "is", "value": 1}])));
    let base = below;
    let mut by_height = vec![base];
    for k in 0..3_000 {
        below = smart(&mut c, &format!("level {k}"), all_of(json!([is(below)])));
        by_height.push(below);
    }
    let started = std::time::Instant::now();
    let near = by_height[rules::MAX_ALBUM_DEPTH];
    let far = by_height[rules::MAX_ALBUM_DEPTH + 2];
    assert_eq!(issues(&c, near), vec![(vec![0], rules::Issue::UnreadableAlbum)], "the base is within the depth of this one");
    assert!(issues(&c, far).is_empty(), "past the depth the walk has ended");
    assert!(issues(&c, below).is_empty());
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
}

/// A smart collection whose On This Day settings can't be read lists no photo and says so; a day that exists
/// (February 29 included) is fine.
#[test]
fn a_smart_collection_with_an_unreadable_on_this_day_is_marked() {
    let (mut c, _ids) = library();
    let with = |c: &mut Catalog, day: Option<&str>, year: Option<i32>| {
        let id = c.alloc_album_id();
        let filter = Filter { capture_month_day: day.map(String::from), capture_before_year: year, ..Default::default() };
        c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, "On This Day") } }).unwrap();
        id
    };
    let bad = [("02-30", None), ("13-01", None), ("2-29", None), ("", None)];
    for (day, year) in bad {
        let id = with(&mut c, Some(day), year);
        assert_eq!(issues(&c, id), vec![(vec![], rules::Issue::BadMemoriesDay)], "{day:?}");
        assert!(c.album_photos(id).is_empty(), "{day:?} lists nothing");
    }
    let year_without_day = with(&mut c, None, Some(2020));
    assert_eq!(issues(&c, year_without_day), vec![(vec![], rules::Issue::BadMemoriesDay)]);
    let year_out_of_range = with(&mut c, Some("08-14"), Some(10_000));
    assert_eq!(issues(&c, year_out_of_range), vec![(vec![], rules::Issue::BadMemoriesDay)]);
    for day in ["02-29", "01-01", "12-31"] {
        let id = with(&mut c, Some(day), Some(2026));
        assert!(issues(&c, id).is_empty(), "{day} is a day");
    }
    // a collection that tests a broken On This Day one is marked too
    let broken = with(&mut c, Some("02-30"), None);
    let tests = smart(&mut c, "Tests it", all_of(json!([is(broken)])));
    assert_eq!(issues(&c, tests), vec![(vec![0], rules::Issue::UnreadableAlbum)]);
}
