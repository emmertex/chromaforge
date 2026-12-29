//! Import from Another Catalog: what a new collection brings along names this library's photos and collections, never
//! the other catalog's (both libraries count their ids from 1), and what can't be named is left out and counted.

use serde_json::json;

use crate::transfer::{self, ConflictRule};
use crate::*;

fn photo(c: &mut Catalog, name: &str, day: u32) -> PhotoId {
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: format!("/shoot/{name}") }, name, "JPEG", 60, 40, "2026-05-01T10:00:00");
    p.captured = Some(format!("2026-03-{day:02}T10:00:00"));
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn album(c: &mut Catalog, name: &str, photos: &[PhotoId]) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(id, name) }).unwrap();
    if !photos.is_empty() {
        c.apply(Op::SetAlbumPhotos { id, photos: photos.to_vec() }).unwrap();
    }
    id
}

fn smart(c: &mut Catalog, name: &str, filter: Filter) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), ..Album::new(id, name) } }).unwrap();
    id
}

fn rules(rule_set: serde_json::Value) -> Filter {
    serde_json::from_value(json!({ "ruleSet": rule_set })).unwrap()
}

/// This library already holds two photos and two collections, so ids 1 and 2 are taken here.
fn here() -> Catalog {
    let mut c = Catalog::new();
    let a = photo(&mut c, "here1.jpg", 1);
    let b = photo(&mut c, "here2.jpg", 2);
    album(&mut c, "Mine1", &[a]);
    album(&mut c, "Mine2", &[b]);
    c
}

/// Import everything of `other` into `here` and return the plan's op applied.
fn import(here: &mut Catalog, other: &Catalog) -> transfer::ImportPlan {
    let plan = transfer::plan_import(here, other);
    let (op, counted) = plan.ops_counted(here, other, ConflictRule::Keep);
    assert_eq!(counted, plan.dropped, "the plan says what the ops leave out");
    here.apply(op).unwrap();
    plan
}

fn named(c: &Catalog, name: &str) -> Album {
    c.albums().find(|a| a.name == name).unwrap_or_else(|| panic!("no collection {name}")).clone()
}

fn file_names(c: &Catalog, ids: &[PhotoId]) -> Vec<String> {
    ids.iter().map(|p| c.photo(*p).map(|p| p.file_name.clone()).unwrap_or_else(|| format!("#{}?", p.0))).collect()
}

/// The other catalog: photos a, b, c (ids 1..3), album "Trip" holding them in Custom Order [c, a, b].
fn other_with_trip() -> (Catalog, AlbumId, [PhotoId; 3]) {
    let mut other = Catalog::new();
    let (a, b, c) = (photo(&mut other, "a.jpg", 1), photo(&mut other, "b.jpg", 2), photo(&mut other, "c.jpg", 3));
    let trip = album(&mut other, "Trip", &[a, b, c]);
    other.apply(Op::SetAlbumPhotoOrder { id: trip, order: vec![c, a, b] }).unwrap();
    (other, trip, [a, b, c])
}

#[test]
fn an_imported_custom_order_names_this_librarys_photos() {
    let (other, _, _) = other_with_trip();
    let mut here = here();
    import(&mut here, &other);
    let trip = named(&here, "Trip");
    assert_eq!(file_names(&here, &trip.photo_order), ["c.jpg", "a.jpg", "b.jpg"]);
    assert_eq!(file_names(&here, &trip.photos), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn an_imported_smart_album_tests_the_imported_collection() {
    let (mut other, trip, _) = other_with_trip();
    // the rule is nested in a group and the collection is written as a numeric string: both forms are read
    smart(&mut other, "InTrip", rules(json!({"match": "all", "rules": [{"field": "album", "op": "is", "value": trip.0}]})));
    smart(
        &mut other,
        "NotInTrip",
        rules(json!({"match": "all", "rules": [{"group": {"rules": [{"field": "album", "op": "isNot", "value": trip.0.to_string()}]}}]})),
    );
    // a field filter on the collection
    smart(&mut other, "FilterTrip", Filter { album: Some(trip), ..Default::default() });
    let mut here = here();
    import(&mut here, &other);
    let new_trip = named(&here, "Trip").id;
    assert_ne!(new_trip, trip, "setup: the collection has another id here");
    let tested = |name: &str| named(&here, name).smart.unwrap().albums_tested();
    assert_eq!(tested("InTrip"), [new_trip]);
    assert_eq!(tested("NotInTrip"), [new_trip]);
    assert_eq!(tested("FilterTrip"), [new_trip]);
    // and they hold what they held there
    let held = |name: &str| file_names(&here, &here.query(&Filter { album: Some(named(&here, name).id), ..Default::default() }, &Sort::default()));
    assert_eq!(held("InTrip").len(), 3);
    assert!(held("NotInTrip").iter().all(|n| n == "here1.jpg" || n == "here2.jpg"), "{:?}", held("NotInTrip"));
}

#[test]
fn an_imported_smart_albums_only_list_names_this_librarys_photos() {
    let (mut other, _, [a, _, c]) = other_with_trip();
    smart(&mut other, "Picks", Filter { only: vec![a, c], ..Default::default() });
    let mut here = here();
    import(&mut here, &other);
    let f = *named(&here, "Picks").smart.unwrap();
    assert_eq!(file_names(&here, &f.only), ["a.jpg", "c.jpg"]);
}

#[test]
fn an_imported_layout_places_this_librarys_photos() {
    let (mut other, trip, [a, _, c]) = other_with_trip();
    let doc = json!({"version": 1, "kind": "print", "page": {}, "pages": [{"cells": [
        {"type": "photo", "photo": a.0.to_string(), "rect": []}, {"type": "text", "text": "keep"},
        {"type": "photo", "photo": c.0.to_string()}, {"type": "photo"}]}]});
    other.apply(Op::SetAlbumCreation { id: trip, creation: Some(Creation { kind: "print".into(), document: doc.to_string() }) }).unwrap();
    let mut here = here();
    import(&mut here, &other);
    let creation = named(&here, "Trip").creation.expect("the layout comes along");
    let v: serde_json::Value = serde_json::from_str(&creation.document).unwrap();
    let cells = v["pages"][0]["cells"].as_array().unwrap();
    let placed = |i: usize| cells[i]["photo"].as_str().and_then(|s| s.parse::<u64>().ok()).map(|id| file_names(&here, &[PhotoId(id)])[0].clone());
    assert_eq!(placed(0).as_deref(), Some("a.jpg"));
    assert_eq!(placed(2).as_deref(), Some("c.jpg"));
    assert_eq!(cells[1]["text"], "keep", "other cells are kept as they were");
    assert!(cells[3].get("photo").is_none(), "an empty slot stays empty");
}

#[test]
fn an_imported_merge_names_the_frames_here() {
    let mut other = Catalog::new();
    let frames: Vec<PhotoId> = (0..3).map(|i| photo(&mut other, &format!("f{i}.dng"), i + 1)).collect();
    let merged = photo(&mut other, "merged.dng", 9);
    let src =
        |i: u16, p: Option<PhotoId>| MergeSource { photo: p, index: i, file_name: format!("f{}.dng", i - 1), captured: String::new(), counter: 0 };
    // the third frame names a photo that is in no catalog
    let sources = MergeSources {
        engine: 1,
        shot_count: 3,
        reference: 1,
        scale: 2,
        frames: vec![src(1, Some(frames[0])), src(2, Some(frames[1])), src(3, Some(PhotoId(404)))],
        registration: None,
    };
    other.apply(Op::SetMergeSources { id: merged, sources: Some(Box::new(sources)) }).unwrap();
    let mut here = here();
    let plan = import(&mut here, &other);
    let m = here.photos().find(|p| p.file_name == "merged.dng").unwrap().clone();
    let got = m.merge_sources.as_ref().unwrap();
    let names: Vec<Option<String>> = got.frames.iter().map(|f| f.photo.map(|p| file_names(&here, &[p])[0].clone())).collect();
    assert_eq!(names, [Some("f0.dng".into()), Some("f1.dng".into()), None], "a frame that is in no catalog names none");
    assert_eq!(plan.dropped.merge_frames, 1);
}

#[test]
fn what_cannot_be_named_here_is_left_out_and_counted() {
    let (mut other, trip, [a, _, _]) = other_with_trip();
    // a collection that is not there, tested by rule and by field; a photo that is not there, in `only` alone
    smart(&mut other, "Ghost rule", rules(json!({"match": "all", "rules": [{"field": "album", "op": "is", "value": 404}]})));
    smart(&mut other, "Ghost not", rules(json!({"match": "all", "rules": [{"field": "album", "op": "isNot", "value": 404}]})));
    smart(&mut other, "Ghost field", Filter { album: Some(AlbumId(404)), ..Default::default() });
    smart(&mut other, "Ghost photos", Filter { only: vec![PhotoId(404), PhotoId(405)], ..Default::default() });
    smart(&mut other, "Half ghost", Filter { only: vec![a, PhotoId(404)], ..Default::default() });
    // a layout of a photo that is not there, and a layout that is no document at all
    let doc = json!({"version": 1, "kind": "print", "page": {}, "pages": [{"cells": [{"type": "photo", "photo": "404"}]}]});
    other.apply(Op::SetAlbumCreation { id: trip, creation: Some(Creation { kind: "print".into(), document: doc.to_string() }) }).unwrap();
    let broken = album(&mut other, "Broken layout", &[a]);
    other.apply(Op::SetAlbumCreation { id: broken, creation: Some(Creation { kind: "print".into(), document: "{ not json".into() }) }).unwrap();
    let mut here = here();
    let plan = import(&mut here, &other);
    let tested = |name: &str| named(&here, name).smart.unwrap();
    // no id of the other catalog survives: an Album rule that names no collection has a null value (what it evaluates
    // to is the rule engine's business, not the import's), and a filter that named one has none and shows nothing
    let rule_value = |name: &str| serde_json::to_value(tested(name).rule_set.unwrap()).unwrap()["rules"][0]["value"].clone();
    assert_eq!(rule_value("Ghost rule"), serde_json::Value::Null);
    assert_eq!(rule_value("Ghost not"), serde_json::Value::Null);
    assert!(tested("Ghost rule").albums_tested().is_empty() && tested("Ghost not").albums_tested().is_empty());
    let field = tested("Ghost field");
    assert_eq!((field.album, field.only_none), (None, true));
    let photos = tested("Ghost photos");
    assert_eq!((photos.only.is_empty(), photos.only_none), (true, true), "a list of photos that are gone never becomes no list at all");
    assert_eq!(file_names(&here, &tested("Half ghost").only), ["a.jpg"]);
    assert_eq!(plan.dropped.album_refs, 3);
    assert_eq!(plan.dropped.filter_photos, 3);
    assert_eq!(plan.dropped.layout_photos, 1);
    assert_eq!(plan.dropped.layouts, 1);
    assert!(named(&here, "Broken layout").creation.is_none());
}

/// A Custom Package's saved print names its photos in `settings.layout.pages`, the copy the Print module opens.
#[test]
fn a_saved_prints_settings_cells_are_mapped_to_this_librarys_photos() {
    let (mut other, trip, [a, _, _]) = other_with_trip();
    let cells = |ids: &[String]| json!([{"cells": ids.iter().map(|p| json!({"type": "photo", "photo": p})).collect::<Vec<_>>()}]);
    let settings = |pages: serde_json::Value| json!({"layout": {"style": "customPackage", "pages": pages}});
    let held = [a.0.to_string(), "404".to_string()];
    // saved by this version (settings only), and by an earlier one (both copies), each with a photo that is gone
    let now = json!({"version": 1, "kind": "print", "page": {}, "pages": [], "settings": settings(cells(&held))});
    let before = json!({"version": 1, "kind": "print", "page": {}, "pages": cells(&held), "settings": settings(cells(&held))});
    let old = album(&mut other, "Earlier print", &[a]);
    for (id, doc) in [(trip, now), (old, before)] {
        other.apply(Op::SetAlbumCreation { id, creation: Some(Creation { kind: "print".into(), document: doc.to_string() }) }).unwrap();
    }
    let mut here = here();
    let plan = import(&mut here, &other);
    for (name, places) in
        [("Trip", &["/settings/layout/pages/0/cells"][..]), ("Earlier print", &["/pages/0/cells", "/settings/layout/pages/0/cells"])]
    {
        let doc: serde_json::Value = serde_json::from_str(&named(&here, name).creation.unwrap().document).unwrap();
        for place in places {
            let cell = |i: usize| doc.pointer(&format!("{place}/{i}/photo")).and_then(serde_json::Value::as_str);
            let mapped = PhotoId(cell(0).unwrap().parse().unwrap());
            assert_ne!(mapped, a, "{name} {place}: the test needs an id that changes");
            assert_eq!(file_names(&here, &[mapped]), ["a.jpg"], "{name} {place}");
            assert_eq!(cell(1), None, "{name} {place}: a photo that is gone leaves its cell empty");
        }
    }
    assert_eq!(plan.dropped.layout_photos, 2, "one lost photo per print, however many copies name it");
}

#[test]
fn an_extended_collection_adds_only_the_missing_photos_in_order() {
    // both catalogs have "Trip": the other's photos join this one's, each once, the existing order kept
    let (other, _, _) = other_with_trip();
    let mut here = Catalog::new();
    let a = photo(&mut here, "a.jpg", 1);
    let z = photo(&mut here, "z.jpg", 5);
    let trip = album(&mut here, "Trip", &[z, a]);
    import(&mut here, &other);
    let t = here.album(trip).unwrap();
    assert_eq!(file_names(&here, &t.photos), ["z.jpg", "a.jpg", "b.jpg", "c.jpg"]);
}

/// Issue #2106: a collection both catalogs have takes the other's Custom Order when it has none of its own; one it
/// has is kept.
#[test]
fn an_extended_collection_takes_the_custom_order_only_when_it_has_none() {
    let (other, _, _) = other_with_trip();
    let mut here = Catalog::new();
    let a = photo(&mut here, "a.jpg", 1);
    let z = photo(&mut here, "z.jpg", 5);
    let trip = album(&mut here, "Trip", &[z, a]);
    import(&mut here, &other);
    assert_eq!(file_names(&here, &here.album_photo_order(trip)), ["c.jpg", "a.jpg", "b.jpg", "z.jpg"], "the other's order, then the rest");
    // an order of its own stays
    let mut here = Catalog::new();
    let a = photo(&mut here, "a.jpg", 1);
    let z = photo(&mut here, "z.jpg", 5);
    let trip = album(&mut here, "Trip", &[z, a]);
    here.apply(Op::SetAlbumPhotoOrder { id: trip, order: vec![a, z] }).unwrap();
    import(&mut here, &other);
    assert_eq!(file_names(&here, &here.album_photo_order(trip)), ["a.jpg", "z.jpg", "b.jpg", "c.jpg"]);
    // an order is brought even when no photo is: the same photos, here without an order
    let (other, _, _) = other_with_trip();
    let mut here = Catalog::new();
    let ids: Vec<PhotoId> = [("a.jpg", 1), ("b.jpg", 2), ("c.jpg", 3)].iter().map(|(n, d)| photo(&mut here, n, *d)).collect();
    let trip = album(&mut here, "Trip", &ids);
    import(&mut here, &other);
    assert_eq!(file_names(&here, &here.album_photo_order(trip)), ["c.jpg", "a.jpg", "b.jpg"]);
}

#[test]
fn a_stack_comes_only_when_all_its_photos_are_new() {
    let mut other = Catalog::new();
    let (a, b, c) = (photo(&mut other, "a.jpg", 1), photo(&mut other, "b.jpg", 2), photo(&mut other, "c.jpg", 3));
    let s1 = other.alloc_stack_id();
    other.apply(Op::AddStack { stack: Stack { id: s1, photos: vec![a, b], collapsed: false } }).unwrap();
    let _ = c;
    let mut here = Catalog::new();
    // `b` is here already: the stack of `a` and `b` is not new
    photo(&mut here, "b.jpg", 2);
    import(&mut here, &other);
    assert_eq!(here.stacks().count(), 0);
    let mut here = Catalog::new();
    import(&mut here, &other);
    assert_eq!(here.stacks().count(), 1);
}

#[test]
fn the_same_import_gives_the_same_ops() {
    let (mut other, trip, _) = other_with_trip();
    smart(&mut other, "InTrip", rules(json!({"match": "all", "rules": [{"field": "album", "op": "is", "value": trip.0}]})));
    let (mut h1, mut h2) = (here(), here());
    let plan = transfer::plan_import(&h1, &other);
    let (a, b) = (plan.ops(&mut h1, &other, ConflictRule::Keep), plan.ops(&mut h2, &other, ConflictRule::Keep));
    assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap(), "replayable: nothing depends on map order");
}

#[test]
fn a_collection_filter_never_names_a_smart_collection_here() {
    // the other catalog's filter names its regular "Trip"; this library has a smart collection of that name and place,
    // which is what the filter would name here and what a collection filter may not name: the one collection is left
    // without it (and says so) instead of the whole import failing
    let (mut other, trip, _) = other_with_trip();
    smart(&mut other, "FilterTrip", Filter { album: Some(trip), ..Default::default() });
    let mut here = here();
    smart(&mut here, "Trip", Filter { rating: 1, ..Default::default() });
    let plan = import(&mut here, &other);
    let f = *named(&here, "FilterTrip").smart.unwrap();
    assert_eq!(f.album, None, "no collection is named");
    assert!(f.only_none, "and it shows nothing, as a filter on a collection that isn't there did");
    assert_eq!(plan.dropped.album_refs, 1);
    // the same import with a regular "Trip" here keeps the filter on it
    let mut here = here_with_regular_trip();
    import(&mut here, &other);
    assert_eq!(named(&here, "FilterTrip").smart.unwrap().album, Some(named(&here, "Trip").id));
}

fn here_with_regular_trip() -> Catalog {
    let mut c = here();
    album(&mut c, "Trip", &[]);
    c
}

/// `other` with `edit` applied to its snapshot JSON (what the ops can't store: a damaged catalog).
fn damaged(other: &Catalog, edit: impl FnOnce(&mut serde_json::Value)) -> Catalog {
    let mut v: serde_json::Value = serde_json::from_str(&other.to_snapshot()).unwrap();
    edit(&mut v);
    Catalog::from_snapshot(&v.to_string()).unwrap()
}

#[test]
fn a_smart_collection_tests_a_collection_both_catalogs_have_as_this_library_names_it() {
    // "Trip" is here already (found by name and place, not created): the other's smart collection tests that one
    let (mut other, trip, _) = other_with_trip();
    smart(&mut other, "InTrip", rules(json!({"match": "all", "rules": [{"field": "album", "op": "is", "value": trip.0}]})));
    let mut here = here();
    let mine = album(&mut here, "Trip", &[]);
    assert_ne!(mine, trip, "setup: the ids differ");
    import(&mut here, &other);
    assert_eq!(named(&here, "InTrip").smart.unwrap().albums_tested(), [mine]);
    assert_eq!(here.albums().filter(|a| a.name == "Trip").count(), 1, "no second Trip");
}

#[test]
fn a_damaged_custom_order_lists_each_member_once() {
    // an order that names a photo twice and a photo that is not a member (the ops normalise these away, so the
    // damaged catalog is made from its snapshot)
    let (mut other, trip, [a, b, c]) = other_with_trip();
    let d = photo(&mut other, "d.jpg", 4);
    let other = damaged(&other, |v| v["albums"][trip.0.to_string()]["photo_order"] = json!([c.0, c.0, a.0, d.0, b.0, 404]));
    let mut here = here();
    let plan = import(&mut here, &other);
    assert_eq!(file_names(&here, &named(&here, "Trip").photo_order), ["c.jpg", "a.jpg", "b.jpg"]);
    assert_eq!(plan.dropped.order_photos, 3, "the repeat, the non-member and the photo that is in no catalog");
}

#[test]
fn photos_a_collection_lists_that_are_in_no_catalog_are_counted() {
    let (mut other, trip, [a, b, c]) = other_with_trip();
    let extra = album(&mut other, "Extra", &[a]);
    let other = damaged(&other, |v| {
        v["albums"][trip.0.to_string()]["photos"] = json!([a.0, b.0, c.0, 404]);
        v["albums"][trip.0.to_string()]["cover"] = json!(405);
        v["albums"][extra.0.to_string()]["photos"] = json!([a.0, 406]);
    });
    // "Extra" is here already: its dangling entry is left out too, and counted
    let mut here = here();
    album(&mut here, "Extra", &[]);
    let plan = import(&mut here, &other);
    assert_eq!(file_names(&here, &named(&here, "Trip").photos), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(named(&here, "Trip").cover, None);
    assert_eq!(plan.dropped.album_photos, 3, "one photo and one cover of the new collection, one photo of the one both have");
}

#[test]
fn photos_of_a_collection_whose_place_here_holds_none_are_counted() {
    // the other catalog's regular "Trip" (3 photos) meets a smart collection, and a folder, of that name here: the photos
    // come in, the collection can't hold them, and the plan says how many were left out of it
    let (other, _, _) = other_with_trip();
    let mut here_smart = here();
    smart(&mut here_smart, "Trip", Filter { rating: 1, ..Default::default() });
    let plan = import(&mut here_smart, &other);
    assert_eq!((plan.dropped.membership, here_smart.photos().count()), (3, 5));
    let mut here_folder = here();
    let f = here_folder.alloc_album_id();
    here_folder.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(f, "Trip") } }).unwrap();
    let plan = import(&mut here_folder, &other);
    assert_eq!(plan.dropped.membership, 3);
    // nothing is counted when the place holds photos
    let mut here_plain = here_with_regular_trip();
    assert_eq!(import(&mut here_plain, &other).dropped.membership, 0);
}

/// The numbers a window shows about an import ("N could not be read", "N changes could not be applied", "N names left
/// out") count each field of the reports once and leave out what is not that kind of thing: a legacy library's
/// put-right lines, the photos and records it did read.
#[test]
fn the_leftover_totals_count_each_field_once() {
    use crate::legacy::LegacyReport;
    use crate::transfer::{ImportDropped, ReadReport};
    // every field its own power of two: a missing or doubled field changes the sum
    let legacy = LegacyReport {
        version: Some(4),
        photos: 900,
        replayed: 901,
        photos_unreadable: 1,
        albums_unreadable: 2,
        stacks_unreadable: 4,
        keywords_unreadable: 8,
        folders_unreadable: 16,
        other_unreadable: 32,
        masks_left_out: 64,
        edits_unreadable: 128,
        records_after_damage: 256,
        skipped_records: 3,
        skipped_batch_ops: 5,
        repaired: 1000,
    };
    let report = ReadReport { legacy: Some(legacy), unreadable_records: 512, damaged_records: 0, log_records_failed: 7 };
    assert_eq!(report.left_out(), 1023, "1 + 2 + … + 512: every thing once, not the put-right lines or the photos read");
    assert_eq!(report.events_failed(), 15, "3 + 5 + 7");
    let native = ReadReport { legacy: None, unreadable_records: 2, damaged_records: 0, log_records_failed: 1 };
    assert_eq!((native.left_out(), native.events_failed()), (2, 1));
    assert_eq!((ReadReport::default().left_out(), ReadReport::default().events_failed()), (0, 0));
    let huge = ReadReport { legacy: None, unreadable_records: usize::MAX, damaged_records: 0, log_records_failed: usize::MAX };
    assert_eq!((huge.left_out(), huge.events_failed()), (usize::MAX, usize::MAX), "saturates");
    let dropped = ImportDropped {
        album_photos: 1,
        membership: 2,
        order_photos: 4,
        filter_photos: 8,
        album_refs: 16,
        layout_photos: 32,
        layouts: 64,
        merge_frames: 128,
        stacks: 256,
    };
    assert_eq!(dropped.total(), 511);
    assert_eq!(ImportDropped::default().total(), 0);
    assert!(dropped.any() && !ImportDropped::default().any());
}

/// What a repair would change is handed to callers as typed data: the kind by its name (`counters`, `stackRemoved`…)
/// and the sentence, so a window can tell an id counter that was behind from a stack that is wrong without reading it.
#[test]
fn a_repair_note_serialises_with_its_kind_by_name() {
    let note = RepairNote { kind: RepairKind::Counters, message: "an id counter was behind".into() };
    assert_eq!(serde_json::to_value(&note).unwrap(), serde_json::json!({"kind": "counters", "message": "an id counter was behind"}));
    for (kind, name) in [
        (RepairKind::FiledAs, "filedAs"),
        (RepairKind::History, "history"),
        (RepairKind::StackMembers, "stackMembers"),
        (RepairKind::StackRemoved, "stackRemoved"),
        (RepairKind::StackShared, "stackShared"),
        (RepairKind::FolderLink, "folderLink"),
        (RepairKind::Counters, "counters"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), serde_json::json!(name));
    }
}
