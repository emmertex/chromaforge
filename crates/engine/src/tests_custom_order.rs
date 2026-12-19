//! Custom Order: `album.orderPhotos`, `album.setPhotoOrder` and `library.sort {key: custom}` —
//! one undo step each, kept across reopening the library, and followed by Rename `{seq}`. The
//! same for the photos of one folder of the Folders panel (issue #1583): `folder.orderPhotos`
//! and `folder.setPhotoOrder`.

use lcc_catalog::{AlbumId, Op, Photo, PhotoId, SortKey, Source};
use serde_json::{Value, json};
use std::path::Path;

use crate::{Browse, CustomOrderSource, LibrarySource, Selection, Session};

/// A demo session showing a new album with the first five demo photos.
fn album(s: &mut Session) -> (u64, Vec<u64>) {
    let ids: Vec<u64> = s.visible_cloned().iter().take(5).map(|p| p.0).collect();
    let a = s.execute("album.create", &json!({"name": "Story"})).unwrap()["id"].as_u64().unwrap();
    s.selection = Selection::single(PhotoId(ids[0]));
    s.execute("album.addPhotos", &json!({"id": a, "ids": ids})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    (a, ids)
}

fn shown(s: &mut Session) -> Vec<u64> {
    s.visible_cloned().iter().map(|p| p.0).collect()
}

fn order(r: &Value) -> Vec<u64> {
    r["order"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

#[test]
fn switching_to_custom_starts_from_the_shown_order_and_a_move_switches_to_it() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    let before = shown(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!((s.sort.key, s.sort.ascending), (SortKey::Custom, true));
    assert_eq!(shown(&mut s), before);
    let saved: Vec<u64> = s.catalog.album(AlbumId(a)).unwrap().photo_order.iter().map(|p| p.0).collect();
    assert_eq!(saved, before);

    // moving a photo while another sort is shown switches to Custom
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let o = shown(&mut s);
    s.execute("album.orderPhotos", &json!({"ids": [o[0]]})).unwrap();
    assert_eq!(s.sort.key, SortKey::Custom);
    assert_eq!(shown(&mut s), vec![o[1], o[2], o[3], o[4], o[0]]);
}

#[test]
fn custom_needs_a_regular_album() {
    let mut s = Session::with_demo();
    assert!(s.execute("library.sort", &json!({"key": "custom"})).is_err(), "All Photos has no custom order");
    assert_eq!(s.sort.key, SortKey::CaptureDate);
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    // elsewhere the same sort falls back to capture date
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    let all = shown(&mut s);
    s.execute("library.sort", &json!({"key": "captureDate", "ascending": true})).unwrap();
    assert_eq!(shown(&mut s), all);
    let smart = s.execute("album.createSmart", &json!({"name": "Any"})).unwrap()["id"].as_u64().unwrap();
    assert!(s.execute("album.setPhotoOrder", &json!({"album": smart, "ids": []})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"album": a + 1000, "ids": [1]})).is_err());
}

#[test]
fn order_photos_moves_before_a_photo_or_to_the_end_and_undoes() {
    let mut s = Session::with_demo();
    let (a, _) = album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let o = shown(&mut s);
    // two photos (listed out of order, one twice) before the first: they keep their order
    let r = s.execute("album.orderPhotos", &json!({"ids": [o[4], o[2], o[4]], "before": o[0]})).unwrap();
    assert_eq!(order(&r), vec![o[2], o[4], o[0], o[1], o[3]]);
    assert_eq!(shown(&mut s), order(&r));
    let r = s.execute("album.orderPhotos", &json!({"album": a, "ids": [o[2]]})).unwrap();
    assert_eq!(order(&r), vec![o[4], o[0], o[1], o[3], o[2]], "no `before`: to the end");
    // before one of the moved photos: before the next one that stays
    let r = s.execute("album.orderPhotos", &json!({"ids": [o[0], o[1]], "before": o[1]})).unwrap();
    assert_eq!(order(&r), vec![o[4], o[0], o[1], o[3], o[2]]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(shown(&mut s), vec![o[2], o[4], o[0], o[1], o[3]], "one undo step per move");
    // unknown ids are errors and change nothing
    let other = s.catalog.photos().map(|p| p.id.0).find(|id| !o.contains(id)).unwrap();
    assert!(s.execute("album.orderPhotos", &json!({"ids": [other]})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"ids": [o[0]], "before": other})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"ids": ["x"]})).is_err());
    assert!(s.execute("album.orderPhotos", &json!({"ids": []})).is_err());
    assert_eq!(shown(&mut s), vec![o[2], o[4], o[0], o[1], o[3]]);
}

#[test]
fn set_photo_order_lists_the_rest_after_and_persists() {
    let dir = std::env::temp_dir().join(format!("lc-custom-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new();
    s.open_library(&dir, true).unwrap();
    let (a, ids) = album(&mut s);
    let r = s.execute("album.setPhotoOrder", &json!({"album": a, "ids": [ids[3], ids[1], ids[3]]})).unwrap();
    assert_eq!(order(&r), vec![ids[3], ids[1], ids[0], ids[2], ids[4]]);
    drop(s);
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(shown(&mut s), vec![ids[3], ids[1], ids[0], ids[2], ids[4]], "kept across reopening");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rename_numbers_the_selection_in_custom_order() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": [ids[4], ids[0]]})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    // selected out of grid order: numbered in grid order all the same
    s.selection = Selection { ids: vec![PhotoId(ids[0]), PhotoId(ids[4])], active: Some(PhotoId(ids[0])) };
    let plans = s.execute("photo.renamePreview", &json!({"template": "Story-{seq}"})).unwrap();
    let got: Vec<(u64, String)> =
        plans.as_array().unwrap().iter().map(|p| (p["id"].as_u64().unwrap(), p["to"].as_str().unwrap().to_string())).collect();
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), vec![ids[4], ids[0]]);
    assert!(got[0].1.starts_with("Story-1.") && got[1].1.starts_with("Story-2."), "{got:?}");
}

// Feature: several orders of the same photos — Duplicate Album keeps the Custom Order, and each
// copy is then arranged on its own (Lightroom Classic's way: one collection per order).
#[test]
fn duplicated_and_new_albums_start_from_the_shown_order_and_then_own_theirs() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    let rev: Vec<u64> = ids.iter().rev().copied().collect();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": rev})).unwrap();
    let b = s.execute("album.duplicate", &json!({"id": a})).unwrap()["id"].as_u64().unwrap();
    let order_of = |s: &Session, id: u64| -> Vec<u64> { s.catalog.album_photo_order(AlbumId(id)).iter().map(|p| p.0).collect() };
    assert_eq!(order_of(&s, b), rev);
    assert_eq!(s.catalog.album(AlbumId(b)).unwrap().name, "Story copy");
    s.execute("album.setPhotoOrder", &json!({"album": b, "ids": ids})).unwrap();
    assert_eq!((order_of(&s, a), order_of(&s, b)), (rev.clone(), ids.clone()));
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.album(AlbumId(b)).is_none(), "one undo step each");
    // not for the Quick Collection or unknown ids
    let quick = s.catalog.alloc_album_id();
    s.commit("Quick", Op::AddAlbum { album: lcc_catalog::Album { quick: true, ..lcc_catalog::Album::new(quick, "Quick Collection") } }).unwrap();
    for id in [quick.0, 999_999] {
        assert!(s.execute("album.duplicate", &json!({"id": id})).is_err());
    }
    assert!(s.execute("album.duplicate", &json!({})).is_err());

    // Feature: a new album from selected photos starts in the order they are shown (the album is in `rev` order again).
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let picked = s.execute("album.create", &json!({"name": "Pick", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(order_of(&s, picked), rev, "the new album keeps the shown order");
}

#[test]
fn dropping_in_a_descending_custom_order_lands_where_the_grid_shows_it() {
    let mut s = Session::with_demo();
    album(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    let saved = shown(&mut s);
    s.execute("library.sort", &json!({"key": "custom", "ascending": false})).unwrap();
    let grid = shown(&mut s);
    assert_eq!(grid, saved.iter().rev().copied().collect::<Vec<_>>(), "descending shows the saved order reversed");
    // drag the last photo of the grid onto the left side of the third: it lands just before it on screen
    let r = s.execute("album.orderPhotos", &json!({"ids": [grid[4]], "before": grid[2]})).unwrap();
    let want = vec![grid[0], grid[1], grid[4], grid[2], grid[3]];
    assert_eq!(shown(&mut s), want, "the grid shows the photo before the one it was dropped on");
    assert_eq!(order(&r), want.iter().rev().copied().collect::<Vec<_>>(), "saved in forward order");
    assert!(!s.sort.ascending, "the view stays descending");
}

/// A photo of the library at `path`, captured at `captured`: its id.
fn add(s: &mut Session, path: &str, captured: &str) -> u64 {
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: path.into() }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.captured = Some(captured.into());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id.0
}

/// [`add`], through the journal: the photo is still there when the library is reopened.
fn import(s: &mut Session, path: &str, captured: &str) -> u64 {
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: path.into() }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.captured = Some(captured.into());
    s.commit("Import", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id.0
}

/// A session whose library holds three photos in `/pics/trip` (one per day) and one in
/// `/pics/home`, nothing below either: `/pics/trip`'s ids, and `/pics/home`'s. A folder is chosen
/// with the photos of the folders inside it shown (the default), which for a folder that holds
/// nothing below it is the folder's own photos.
fn folders() -> (Session, Vec<u64>, u64) {
    let mut s = Session::new();
    assert!(s.folder_subfolders, "shown with the photos of the folders inside it, the default");
    let trip: Vec<u64> = (1..=3).map(|day| add(&mut s, &format!("/pics/trip/day{day}.jpg"), &format!("2026-01-0{day}T10:00:00"))).collect();
    let home = add(&mut s, "/pics/home/c.jpg", "2025-01-01T10:00:00");
    (s, trip, home)
}

fn show(s: &mut Session, path: &str) {
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": path})).unwrap();
}

fn show_trip(s: &mut Session) {
    show(s, "/pics/trip");
}

/// The Custom Order of the photos of folder `path`.
fn order_of(s: &Session, path: &str) -> Vec<u64> {
    s.catalog.folder_photo_order(path).iter().map(|p| p.0).collect()
}

#[test]
fn a_folder_shown_on_its_own_sorts_by_custom_order_and_a_move_switches_to_it() {
    let (mut s, trip, _) = folders();
    show_trip(&mut s);
    assert_eq!(shown(&mut s), trip, "capture date, the folder's own photos");
    assert_eq!(s.custom_order_source(), Some(CustomOrderSource::Folder("/pics/trip".into())));
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!((s.sort.key, s.sort.ascending), (SortKey::Custom, true));
    assert_eq!(shown(&mut s), trip, "it starts from the order shown");
    assert_eq!(order_of(&s, "/pics/trip"), trip);

    // the move a drag in the grid makes: the last photo before the second
    let r = s.execute("folder.orderPhotos", &json!({"ids": [trip[2]], "before": trip[1]})).unwrap();
    assert_eq!(order(&r), vec![trip[0], trip[2], trip[1]]);
    assert_eq!(shown(&mut s), vec![trip[0], trip[2], trip[1]]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(shown(&mut s), trip, "one undo step per move");

    // moving a photo while another sort is shown switches the folder to Custom Order
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    let o = shown(&mut s);
    s.execute("folder.orderPhotos", &json!({"folder": "/pics/trip", "ids": [o[0]]})).unwrap();
    assert_eq!(s.sort.key, SortKey::Custom);
    assert_eq!(shown(&mut s), vec![o[1], o[2], o[0]]);
    // a photo imported later follows, whenever it was captured
    let late = add(&mut s, "/pics/trip/day0.jpg", "2020-01-01T10:00:00");
    assert_eq!(shown(&mut s), vec![o[1], o[2], o[0], late]);
}

#[test]
fn a_folder_photo_order_lists_the_rest_after_and_is_kept_across_reopening() {
    let dir = std::env::temp_dir().join(format!("lc-folder-custom-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new();
    s.open_library(&dir, true).unwrap();
    let trip: Vec<u64> = (1..=3).map(|day| import(&mut s, &format!("/pics/trip/day{day}.jpg"), &format!("2026-01-0{day}T10:00:00"))).collect();
    let r = s.execute("folder.setPhotoOrder", &json!({"folder": "/pics/trip", "ids": [trip[2], trip[0], trip[2]]})).unwrap();
    assert_eq!(order(&r), vec![trip[2], trip[0], trip[1]], "repeats ignored, the rest after");
    drop(s);
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    show_trip(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(shown(&mut s), vec![trip[2], trip[0], trip[1]], "kept across reopening");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dropping_in_a_descending_folder_order_lands_where_the_grid_shows_it() {
    let (mut s, trip, _) = folders();
    show_trip(&mut s);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    s.execute("library.sort", &json!({"key": "custom", "ascending": false})).unwrap();
    let grid = shown(&mut s);
    assert_eq!(grid, trip.iter().rev().copied().collect::<Vec<u64>>(), "descending shows the order reversed");
    // the last photo of the grid onto the left side of the first
    let r = s.execute("folder.orderPhotos", &json!({"ids": [grid[2]], "before": grid[0]})).unwrap();
    assert_eq!(shown(&mut s), vec![grid[2], grid[0], grid[1]], "where the grid shows it landing");
    assert_eq!(order(&r), vec![grid[1], grid[0], grid[2]], "saved in forward order");
    assert!(!s.sort.ascending, "the view stays descending");
}

#[test]
fn a_folder_shown_with_the_photos_of_the_folders_inside_it_has_no_one_order() {
    let (mut s, trip, home) = folders();
    assert!(s.execute("library.sort", &json!({"key": "custom"})).is_err(), "All Photos has no custom order");
    assert_eq!(s.sort.key, SortKey::CaptureDate);
    // a folder only browsed in Local: its files aren't the library's
    s.source = LibrarySource::Folder;
    s.browse = Some(Browse { path: "/pics/trip".into(), ..Default::default() });
    assert_eq!(s.custom_order_source(), None);
    assert!(s.execute("library.sort", &json!({"key": "custom"})).is_err());
    s.browse = None;
    show_trip(&mut s);
    // nothing below the folder: its view is its own photos, shown with the folders inside it or without
    assert_eq!(s.custom_order_source(), Some(CustomOrderSource::Folder("/pics/trip".into())));
    // a photo in a folder inside it is taken in: the photos of two folders have no one order
    let inside = add(&mut s, "/pics/trip/inside/d.jpg", "2024-01-01T10:00:00");
    assert_eq!(shown(&mut s), vec![inside, trip[0], trip[1], trip[2]]);
    assert_eq!(s.custom_order_source(), None);
    let e = s.execute("library.sort", &json!({"key": "custom"})).unwrap_err().to_string();
    assert!(e.contains("showSubfolderPhotos"), "the refusal says how to show the folder on its own: {e}");
    assert!(s.execute("folder.orderPhotos", &json!({"ids": [trip[0]]})).is_err());
    s.execute("library.showSubfolderPhotos", &json!({"on": false})).unwrap();
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(shown(&mut s), trip, "on its own");
    // with the folders inside it again, Custom Order falls back to capture date, as it does elsewhere
    s.execute("library.showSubfolderPhotos", &json!({"on": true})).unwrap();
    assert_eq!((s.sort.key, shown(&mut s)), (SortKey::Custom, vec![inside, trip[0], trip[1], trip[2]]));
    s.execute("library.showSubfolderPhotos", &json!({"on": false})).unwrap();
    assert_eq!(shown(&mut s), trip, "and back in the folder's own order");
    assert_eq!(s.custom_order_source(), Some(CustomOrderSource::Folder("/pics/trip".into())));
    // folders that name none, that hold no photo of their own directly, or the wrong type
    for bad in [
        json!({"folder": ".", "ids": [trip[0]]}),
        json!({"folder": "relative/x", "ids": [trip[0]]}),
        json!({"folder": 5, "ids": [trip[0]]}),
        json!({"folder": "/pics", "ids": [trip[0]]}),
    ] {
        assert!(s.execute("folder.orderPhotos", &bad).is_err(), "{bad}");
    }
    assert!(s.execute("folder.setPhotoOrder", &json!({"folder": "/pics", "ids": []})).is_err(), "no photo directly in it");
    assert!(s.execute("folder.setPhotoOrder", &json!({"ids": [trip[0]]})).is_err(), "setPhotoOrder names its folder");
    assert!(s.execute("folder.setPhotoOrder", &json!({"folder": 5, "ids": []})).is_err());
    // photos of another folder, of a folder inside, strangers, not ids, none at all; a `before` from elsewhere
    let before = shown(&mut s);
    for bad in [
        json!({"ids": [home]}),
        json!({"ids": [inside]}),
        json!({"ids": [999_999]}),
        json!({"ids": ["x"]}),
        json!({"ids": []}),
        json!({"ids": [trip[0]], "before": home}),
        json!({"ids": [trip[0]], "before": inside}),
        json!({"ids": [trip[0]], "before": "x"}),
        json!({"ids": [trip[0], 999_999]}),
    ] {
        assert!(s.execute("folder.orderPhotos", &bad).is_err(), "{bad}");
    }
    for bad in
        [json!({"ids": [home]}), json!({"ids": [inside]}), json!({"ids": [999_999]}), json!({"ids": ["x"]}), json!({"ids": [trip[0], 999_999]})]
    {
        assert!(s.execute("folder.setPhotoOrder", &bad).is_err(), "{bad}");
    }
    assert_eq!((shown(&mut s), order_of(&s, "/pics/trip")), (before.clone(), before), "a refused command changes nothing");
    // the collection commands don't take a folder for a collection
    assert!(s.execute("album.orderPhotos", &json!({"ids": [trip[0]]})).is_err(), "a folder is shown, no collection");
    assert_eq!(s.custom_order_source(), Some(CustomOrderSource::Folder("/pics/trip".into())));
}

#[test]
fn rename_numbers_a_folder_selection_in_custom_order() {
    let (mut s, trip, _) = folders();
    show_trip(&mut s);
    s.execute("folder.setPhotoOrder", &json!({"folder": "/pics/trip", "ids": [trip[2], trip[0]]})).unwrap();
    // selected out of grid order: numbered in grid order all the same
    s.selection = Selection { ids: vec![PhotoId(trip[0]), PhotoId(trip[2])], active: Some(PhotoId(trip[0])) };
    let plans = s.execute("photo.renamePreview", &json!({"template": "Trip-{seq}"})).unwrap();
    let got: Vec<(u64, String)> =
        plans.as_array().unwrap().iter().map(|p| (p["id"].as_u64().unwrap(), p["to"].as_str().unwrap().to_string())).collect();
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), vec![trip[2], trip[0]]);
    assert!(got[0].1.starts_with("Trip-1.") && got[1].1.starts_with("Trip-2."), "{got:?}");
}

#[test]
fn a_folder_order_follows_a_renamed_folder_and_undo_brings_it_back() {
    let dir = std::env::temp_dir().join(format!("lc-folder-custom-order-rename-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("trip")).unwrap();
    let trip = dir.join("trip").to_string_lossy().to_string();
    let holiday = dir.join("holiday").to_string_lossy().to_string();
    let mut s = Session::new();
    let ids: Vec<u64> =
        ["a", "b", "c"].iter().enumerate().map(|(i, n)| add(&mut s, &format!("{trip}/{n}.jpg"), &format!("2026-01-0{}T10:00:00", i + 1))).collect();
    show(&mut s, &trip);
    s.execute("folder.setPhotoOrder", &json!({"folder": trip, "ids": [ids[2], ids[0], ids[1]]})).unwrap();
    s.execute("folder.rename", &json!({"path": trip, "name": "holiday"})).unwrap();
    assert!(Path::new(&holiday).is_dir());
    assert_eq!(order_of(&s, &holiday), vec![ids[2], ids[0], ids[1]], "the order is the folder's, wherever the folder is");
    assert!(s.catalog.folder_record(&trip).is_none(), "nothing stays behind");
    show(&mut s, &holiday);
    s.execute("library.sort", &json!({"key": "custom"})).unwrap();
    assert_eq!(shown(&mut s), vec![ids[2], ids[0], ids[1]]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(order_of(&s, &trip), vec![ids[2], ids[0], ids[1]], "undo moves the order back with the folder");
    assert!(s.catalog.folder_record(&holiday).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

fn id_of(r: Value) -> u64 {
    r["id"].as_u64().unwrap()
}

#[test]
fn a_duplicated_smart_collection_keeps_the_rules_and_is_its_own() {
    let mut s = Session::with_demo();
    let set = id_of(s.execute("album.create", &json!({"name": "Sets", "folder": true})).unwrap());
    let rules = json!({"ruleSet": {"match": "any", "rules": [{"field": "rating", "op": "gte", "value": 4}, {"group": {"match": "all", "rules": [{"field": "city", "op": "is", "value": "rome"}]}}]}});
    let a = id_of(s.execute("album.createSmart", &json!({"name": "Good", "parent": set, "rules": rules})).unwrap());
    let b = id_of(s.execute("album.duplicate", &json!({"id": a})).unwrap());
    let (ca, cb) = (s.catalog.album(AlbumId(a)).unwrap().clone(), s.catalog.album(AlbumId(b)).unwrap().clone());
    assert_ne!(a, b);
    assert_eq!(cb.name, "Good copy");
    assert_eq!(cb.parent, ca.parent, "the copy sits beside the original");
    assert_eq!(cb.smart, ca.smart, "same rules");
    assert!(cb.photos.is_empty());
    s.execute("album.setRules", &json!({"id": b, "replace": true, "rules": {"ruleSet": {"rules": []}}})).unwrap();
    assert_ne!(s.catalog.album(AlbumId(b)).unwrap().smart, s.catalog.album(AlbumId(a)).unwrap().smart, "editing the copy leaves the original");
    assert_eq!(s.catalog.album(AlbumId(a)).unwrap().smart, ca.smart);
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.album(AlbumId(b)).is_none(), "one undo removes the copy");
}

#[test]
fn a_duplicated_set_copies_what_is_inside_it_as_one_undo_step() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    let rev: Vec<u64> = ids.iter().rev().copied().collect();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": rev})).unwrap();
    let set = id_of(s.execute("album.create", &json!({"name": "Trip", "folder": true})).unwrap());
    let sub = id_of(s.execute("album.create", &json!({"name": "Day 1", "folder": true, "parent": set})).unwrap());
    s.execute("album.move", &json!({"id": a, "parent": sub})).unwrap();
    let smart = id_of(s.execute("album.createSmart", &json!({"name": "Fives", "parent": set, "rules": {"rating": 5}})).unwrap());
    let creation = s.catalog.alloc_album_id();
    let print = lcc_catalog::Album {
        parent: Some(AlbumId(set)),
        creation: Some(lcc_catalog::Creation { kind: "print".into(), document: "{}".into() }),
        ..lcc_catalog::Album::new(creation, "Print")
    };
    s.commit("Creation", Op::AddAlbum { album: print }).unwrap();
    let before = s.catalog.albums().count();

    let r = s.execute("album.duplicate", &json!({"id": set})).unwrap();
    let copy = AlbumId(id_of(r.clone()));
    assert_eq!(r["skipped"], 1, "the saved print is not copied, and the result says so");
    assert_eq!(s.catalog.albums().count(), before + 4, "the set, its sub-set, its collection and its smart collection");
    let c = s.catalog.album(copy).unwrap();
    assert_eq!((c.name.as_str(), c.folder, c.parent), ("Trip copy", true, None));
    let kids = s.catalog.album_children(Some(copy));
    assert_eq!(kids.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["Day 1", "Fives"], "same nesting; the creation is left out");
    let (day, five) = (kids[0].id, kids[1].id);
    let inner = s.catalog.album_children(Some(day));
    assert_eq!(inner.len(), 1);
    let inner_id = inner[0].id;
    assert_eq!(inner[0].photos, s.catalog.album(AlbumId(a)).unwrap().photos);
    assert_eq!(s.catalog.album_photo_order(inner_id).iter().map(|p| p.0).collect::<Vec<_>>(), rev, "Custom Order carries over");
    assert_eq!(s.catalog.album(five).unwrap().smart, s.catalog.album(AlbumId(smart)).unwrap().smart);

    // the copy and the original are independent, each way
    s.execute("album.rename", &json!({"id": inner_id.0, "name": "Changed"})).unwrap();
    assert_eq!(s.catalog.album(AlbumId(a)).unwrap().name, "Story");
    s.execute("album.rename", &json!({"id": a, "name": "Renamed"})).unwrap();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": ids})).unwrap();
    assert_eq!(s.catalog.album(inner_id).unwrap().name, "Changed");
    assert_eq!(s.catalog.album_photo_order(inner_id).iter().map(|p| p.0).collect::<Vec<_>>(), rev, "the copy keeps its own order");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();

    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.albums().count(), before, "one undo removes the whole copy");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.albums().count(), before + 4, "redo brings it back");
}

#[test]
fn a_set_nested_too_deep_is_refused_and_leaves_nothing_behind() {
    let mut s = Session::with_demo();
    let mut parent = None;
    let mut top = 0;
    for i in 0..40 {
        let mut p = json!({"name": format!("L{i}"), "folder": true});
        if let Some(pa) = parent {
            p["parent"] = json!(pa);
        }
        let id = id_of(s.execute("album.create", &p).unwrap());
        top = if i == 0 { id } else { top };
        parent = Some(id);
    }
    let before = s.catalog.albums().count();
    let err = s.execute("album.duplicate", &json!({"id": top})).unwrap_err().to_string();
    assert!(err.contains("nested more than"), "refused for its depth: {err}");
    assert_eq!(s.catalog.albums().count(), before, "no half-copied set");

    // a set with too many collections is refused whole as well
    let wide = id_of(s.execute("album.create", &json!({"name": "Wide", "folder": true})).unwrap());
    for i in 0..60 {
        s.execute("album.create", &json!({"name": format!("C{i}"), "parent": wide})).unwrap();
    }
    let before = s.catalog.albums().count();
    let err = s.execute("album.duplicate", &json!({"id": wide})).unwrap_err().to_string();
    assert!(err.contains("collections can't be duplicated at once"), "refused for its size: {err}");
    assert_eq!(s.catalog.albums().count(), before, "no half-copied set");
    let set = id_of(s.execute("album.create", &json!({"name": "Only prints", "folder": true})).unwrap());
    let c = s.catalog.alloc_album_id();
    let set_only_creations = Op::AddAlbum {
        album: lcc_catalog::Album {
            parent: Some(AlbumId(set)),
            creation: Some(lcc_catalog::Creation { kind: "book".into(), document: "{}".into() }),
            ..lcc_catalog::Album::new(c, "Book")
        },
    };
    s.commit("Creation", set_only_creations).unwrap();
    assert!(s.execute("album.duplicate", &json!({"id": c.0})).is_err(), "a saved creation itself is not duplicated");
    let r = s.execute("album.duplicate", &json!({"id": set})).unwrap();
    assert_eq!(r["skipped"], 1);
    assert!(s.catalog.album_children(Some(AlbumId(id_of(r)))).is_empty(), "a set of only creations copies as an empty set");
}

/// Issue #2106: a collection put in order by hand opens in that order, whatever the sort was (the
/// sort is the session's, so after an import or a restart it showed in capture-date order and the
/// order looked lost). Leaving it puts the earlier sort back, unless a sort was chosen in between.
#[test]
fn a_hand_ordered_collection_opens_in_its_order_and_leaving_puts_the_sort_back() {
    let mut s = Session::with_demo();
    let (a, ids) = album(&mut s);
    let rev: Vec<u64> = ids.iter().rev().copied().collect();
    s.execute("album.setPhotoOrder", &json!({"album": a, "ids": rev})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    assert_eq!((s.sort.key, s.sort.ascending), (SortKey::Custom, true));
    assert_eq!(shown(&mut s), rev);
    // another hand-ordered collection keeps it; one without an order of its own puts the sort back
    let plain = s.execute("album.create", &json!({"name": "Plain"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": plain, "ids": ids})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": plain})).unwrap();
    assert_eq!((s.sort.key, s.sort.ascending), (SortKey::FileName, false));
    // a sort chosen inside the collection stays when leaving
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    assert_eq!(s.sort.key, SortKey::Custom);
    s.execute("library.sort", &json!({"key": "rating"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert_eq!(s.sort.key, SortKey::Rating);
    // the sort chosen there wasn't Custom: opening it again shows its order again
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    assert_eq!(s.sort.key, SortKey::Custom);
    // Go Back goes through the same
    s.execute("library.sourceBack", &json!({})).unwrap();
    assert_eq!(s.sort.key, SortKey::Rating);
}
