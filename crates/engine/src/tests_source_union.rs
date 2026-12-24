//! Several sources shown together (`library.source {sources}` / `mode: toggle`): the view is the union of their
//! photos, each photo once.
//!
//! Scenarios:
//! - Given two collections that share a photo, when both are shown, then the photo is listed once.
//! - Given a collection set, a smart collection and a collection, then each brings what it shows alone.
//! - Given folders, each with its own subfolders setting, one inside another, then each photo once.
//! - Given each Catalog source, then it joins a collection.
//! - Recently Deleted, Missing Photos and On This Day can't join: asked with others, shown alone, and said.
//! - Toggling adds and takes out one source; the last one stays.
//! - A source that is gone drops out; none left: All Photos.
//! - Counts, Custom Order, Go Back / Go Forward, Undo and a restart follow the union.
//! - Remove from Collection on a union with a folder, and saving the view as a smart collection, are refused.
//! - Removing or renaming a folder of a union keeps the rest; opening another library leaves the union behind.
//! - A malformed `sources` entry is refused; `anyOf` can't get into smart rules by any road.
use lcc_catalog::{AlbumId, Flag, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::{LibrarySource, Session};

fn add(s: &mut Session, path: &str, imported: &str) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, imported);
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn run(s: &mut Session, cmd: &str, params: Value) -> Value {
    s.execute(cmd, &params).unwrap()
}

fn collection(s: &mut Session, name: &str, ids: &[PhotoId]) -> u64 {
    let id = run(s, "album.create", json!({"name": name}))["id"].as_u64().unwrap();
    if !ids.is_empty() {
        run(s, "album.addPhotos", json!({"id": id, "ids": ids.iter().map(|p| p.0).collect::<Vec<_>>()}));
    }
    id
}

fn album(id: u64) -> Value {
    json!({"kind": "album", "id": id})
}

fn shown(s: &mut Session) -> Vec<PhotoId> {
    let mut v = s.visible_cloned();
    v.sort();
    v
}

/// The photos `params` shows alone, then put back what was shown.
fn alone(s: &mut Session, params: Value) -> Vec<PhotoId> {
    let back = s.view_state();
    run(s, "library.source", params);
    let v = shown(s);
    s.apply_view_state(&back);
    v
}

fn can(s: &Session, id: &str) -> Result<(), String> {
    let c = s.commands().into_iter().find(|c| c.id == id).unwrap();
    if c.enabled { Ok(()) } else { Err(c.disabled_reason.unwrap_or_default()) }
}

/// Four photos in two folders; collections A (0, 1) and B (1, 2).
fn session() -> (Session, Vec<PhotoId>, u64, u64) {
    let mut s = Session::new();
    let p = vec![
        add(&mut s, "/lib/2022/10/20/a.jpg", "2026-01-01T10:00:00"),
        add(&mut s, "/lib/2022/10/21/b.jpg", "2026-01-01T10:00:00"),
        add(&mut s, "/lib/2022/10/22/c.jpg", "2026-01-01T10:00:00"),
        add(&mut s, "/lib/2023/d.jpg", "2026-01-01T10:00:00"),
    ];
    let a = collection(&mut s, "A", &[p[0], p[1]]);
    let b = collection(&mut s, "B", &[p[1], p[2]]);
    (s, p, a, b)
}

#[test]
fn two_collections_that_share_a_photo_show_it_once_in_the_sessions_sort() {
    let (mut s, p, a, b) = session();
    let r = run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    assert_eq!((r["count"].as_u64(), r["sources"].as_u64()), (Some(3), Some(2)));
    let listed = s.visible_cloned();
    assert_eq!(listed.len(), 3, "the shared photo once: {listed:?}");
    assert_eq!(shown(&mut s), vec![p[0], p[1], p[2]]);
    assert!(s.union().is_some() && s.source == LibrarySource::Album(AlbumId(a)), "the first is the primary");
    run(&mut s, "library.sort", json!({"key": "fileName", "ascending": false}));
    assert_eq!(s.visible_cloned(), vec![p[2], p[1], p[0]], "the session's sort");
}

#[test]
fn a_set_a_smart_collection_and_a_collection_each_bring_what_they_show_alone() {
    let (mut s, p, a, _) = session();
    let set = run(&mut s, "album.create", json!({"name": "Trips", "folder": true}))["id"].as_u64().unwrap();
    let inside = collection(&mut s, "Inside", &[p[2]]);
    run(&mut s, "album.move", json!({"id": inside, "parent": set}));
    s.commit("Rate", Op::SetRating { id: p[3], rating: 5 }).unwrap();
    let five = run(&mut s, "album.createSmart", json!({"name": "Five", "rules": {"rating": 5}}))["id"].as_u64().unwrap();
    let (by_set, by_smart, by_plain) = (alone(&mut s, album(set)), alone(&mut s, album(five)), alone(&mut s, album(a)));
    assert_eq!((by_set.clone(), by_smart.clone()), (vec![p[2]], vec![p[3]]));
    run(&mut s, "library.source", json!({"sources": [album(set), album(five), album(a)]}));
    let mut want = [by_set, by_smart, by_plain].concat();
    want.sort();
    assert_eq!(shown(&mut s), want);
    // the smart collection's rules stay live: a photo that comes to match them joins the view
    s.commit("Rate", Op::SetRating { id: p[1], rating: 5 }).unwrap();
    s.commit("Rate", Op::SetRating { id: p[0], rating: 5 }).unwrap();
    assert_eq!(shown(&mut s).len(), 4);
}

#[test]
fn folders_keep_the_subfolder_setting_each_was_chosen_with_and_list_each_photo_once() {
    let (mut s, p, _, _) = session();
    let folder = |path: &str, sub: bool| json!({"kind": "libraryFolder", "path": path, "subfolders": sub});
    run(&mut s, "library.source", json!({"sources": [folder("/lib/2022", true), folder("/lib/2022/10/20", true)]}));
    assert_eq!(shown(&mut s), vec![p[0], p[1], p[2]], "one inside the other: each photo once");
    assert_eq!(s.visible_cloned().len(), 3);
    run(&mut s, "library.source", json!({"sources": [folder("/lib/2022", false), folder("/lib/2022/10/21", false), folder("/lib/2023", true)]}));
    assert_eq!(shown(&mut s), vec![p[1], p[3]], "2022 by itself holds no photo of its own");
    // Show Photos in Subfolders turned on now: every folder shown takes it
    run(&mut s, "library.showSubfolderPhotos", json!({"on": true}));
    assert_eq!(shown(&mut s), p);
}

#[test]
fn each_catalog_source_joins_a_collection() {
    let (mut s, p, a, _) = session();
    let fresh = add(&mut s, "/lib/new/e.jpg", "2026-03-01T10:00:00");
    s.commit("Pick", Op::SetFlag { id: p[3], flag: Flag::Pick }).unwrap();
    run(&mut s, "album.toggleTarget", json!({"ids": [p[2].0]}));
    s.record_export(&[p[3]]);
    for kind in ["all", "quickCollection", "previousImport", "previousExport", "picks", "recentlyAdded"] {
        let mut want = [alone(&mut s, json!({"kind": kind})), alone(&mut s, album(a))].concat();
        want.sort();
        want.dedup();
        run(&mut s, "library.source", json!({"sources": [{"kind": kind}, album(a)]}));
        assert!(s.union().is_some(), "{kind} joins a union");
        assert_eq!(shown(&mut s), want, "{kind} with collection A");
        assert_eq!(s.source_total(), Some(want.len()), "{kind}: the source's count is the union's");
    }
    // (what each adds, so the loop above can't pass on two empty sources)
    assert_eq!(alone(&mut s, json!({"kind": "previousImport"})), vec![fresh]);
    assert_eq!(alone(&mut s, json!({"kind": "picks"})), vec![p[3]]);
}

#[test]
fn sources_that_cant_join_are_shown_alone_and_the_result_says_so() {
    let (mut s, p, a, b) = session();
    for kind in ["missing", "recentlyDeleted", "memories"] {
        let r = run(&mut s, "library.source", json!({"sources": [album(a), {"kind": kind}]}));
        assert!(s.union().is_none(), "{kind} replaces the union");
        assert_eq!(s.source.kind(), kind);
        assert!(r["replaced"].as_str().is_some_and(|w| w.contains("can't be shown with other sources")), "{kind}: {r}");
        // toggled onto a union, the same
        run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
        let r = run(&mut s, "library.source", json!({"kind": kind, "mode": "toggle"}));
        assert!(s.union().is_none() && s.source.kind() == kind, "{kind} toggled replaces");
        assert!(r["replaced"].is_string(), "{r}");
        // and a source toggled onto it replaces it in turn
        run(&mut s, "library.source", json!({"kind": "album", "id": a, "mode": "toggle"}));
        assert_eq!((s.source, s.union().is_none()), (LibrarySource::Album(AlbumId(a)), true));
    }
    let _ = p;
}

#[test]
fn toggling_adds_and_takes_out_one_source_and_the_last_one_stays() {
    let (mut s, p, a, b) = session();
    run(&mut s, "library.source", album(a));
    run(&mut s, "library.source", json!({"kind": "album", "id": b, "mode": "toggle"}));
    assert_eq!(shown(&mut s), vec![p[0], p[1], p[2]]);
    run(&mut s, "library.source", json!({"kind": "libraryFolder", "path": "/lib/2023", "mode": "toggle"}));
    assert_eq!(shown(&mut s), p);
    run(&mut s, "library.source", json!({"kind": "album", "id": a, "mode": "toggle"}));
    assert_eq!(s.source, LibrarySource::Album(AlbumId(b)), "taking out the primary makes the next one primary");
    assert_eq!(shown(&mut s), vec![p[1], p[2], p[3]]);
    run(&mut s, "library.source", json!({"kind": "libraryFolder", "path": "/lib/2023", "mode": "toggle"}));
    assert!(s.union().is_none(), "one left: shown alone");
    run(&mut s, "library.source", json!({"kind": "album", "id": b, "mode": "toggle"}));
    assert_eq!(s.source, LibrarySource::Album(AlbumId(b)), "the last one stays");
    // a plain choice goes back to one source
    run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    run(&mut s, "library.source", album(a));
    assert!(s.union().is_none());
    assert!(s.execute("library.source", &json!({"kind": "album", "id": a, "mode": "range"})).is_err(), "no other mode");
    assert!(s.execute("library.source", &json!({"sources": []})).is_err());
    assert!(s.execute("library.source", &json!({"sources": "A"})).is_err());
}

#[test]
fn a_source_that_is_gone_drops_out_and_with_none_left_all_photos_is_shown() {
    let (mut s, p, a, b) = session();
    run(&mut s, "library.source", json!({"sources": [album(a), album(b), {"kind": "libraryFolder", "path": "/lib/2023"}]}));
    run(&mut s, "album.delete", json!({"id": a}));
    assert_eq!(s.source, LibrarySource::Album(AlbumId(b)), "the next one is the primary");
    assert_eq!(shown(&mut s), vec![p[1], p[2], p[3]], "A's own photo is gone from the view, no error");
    // the folder loses its last photo
    run(&mut s, "photo.delete", json!({"ids": [p[3].0]}));
    assert_eq!(shown(&mut s), vec![p[1], p[2]]);
    assert!(s.union().is_none(), "one left: shown alone");
    run(&mut s, "library.source", json!({"sources": [album(b), {"kind": "picks"}]}));
    run(&mut s, "album.delete", json!({"id": b}));
    assert_eq!(s.source, LibrarySource::Picks);
    // asked for with one that is gone: the others are shown, and the result lists what dropped out
    let c = collection(&mut s, "C", &[p[0]]);
    let r = run(&mut s, "library.source", json!({"sources": [album(a), album(c)]}));
    assert_eq!(r["dropped"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(s.execute("library.source", &json!({"sources": [album(a), album(b)]})).is_err(), "none of them left");
    // every source gone: All Photos, as for one source that is gone
    let d = collection(&mut s, "D", &[p[1]]);
    run(&mut s, "library.source", json!({"sources": [album(c), album(d)]}));
    run(&mut s, "album.delete", json!({"id": c}));
    run(&mut s, "album.delete", json!({"id": d}));
    assert_eq!(s.source, LibrarySource::All);
}

#[test]
fn counts_describe_the_union_and_custom_order_is_off_for_it() {
    let (mut s, p, a, b) = session();
    s.commit("Rate", Op::SetRating { id: p[0], rating: 3 }).unwrap();
    s.commit("Pick", Op::SetFlag { id: p[2], flag: Flag::Pick }).unwrap();
    run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    let t = s.tally();
    assert_eq!(t.total, 3, "the filter bar counts the union's photos: {t:?}");
    assert_eq!(t.picks, 1);
    run(&mut s, "library.filter", json!({"rating": 3}));
    assert_eq!((s.visible().len(), s.source_total()), (1, Some(3)), "1 of 3");
    run(&mut s, "library.clearFilter", json!({}));
    let e = s.execute("library.sort", &json!({"key": "custom"})).unwrap_err().to_string();
    assert!(e.contains("several sources are shown"), "{e}");
    assert!(s.custom_order_source().is_none());
    // a collection in its own order comes back to the sort it replaced when shown with another
    run(&mut s, "library.source", album(a));
    run(&mut s, "library.sort", json!({"key": "custom"}));
    run(&mut s, "album.setPhotoOrder", json!({"album": a, "ids": [p[1].0, p[0].0]}));
    run(&mut s, "library.source", json!({"kind": "album", "id": b, "mode": "toggle"}));
    assert_ne!(s.sort.key, lcc_catalog::SortKey::Custom, "no Custom Order for a union");
}

#[test]
fn go_back_and_undo_bring_a_union_back_without_what_is_gone() {
    let (mut s, p, a, b) = session();
    let c = collection(&mut s, "C", &[p[3]]);
    run(&mut s, "library.source", json!({"sources": [album(a), album(b), album(c)]}));
    run(&mut s, "library.source", json!({"kind": "picks"}));
    run(&mut s, "library.sourceBack", json!({}));
    assert_eq!(s.union().map(<[_]>::len), Some(3), "Go Back shows the union again");
    assert_eq!(shown(&mut s), p);
    run(&mut s, "library.sourceForward", json!({}));
    assert_eq!(s.source, LibrarySource::Picks);
    run(&mut s, "album.delete", json!({"id": c}));
    run(&mut s, "library.sourceBack", json!({}));
    assert_eq!(s.union().map(<[_]>::len), Some(2), "without the collection that is gone");
    assert_eq!(shown(&mut s), vec![p[0], p[1], p[2]]);
    // Undo of a source change puts the union back, Redo the source after it
    run(&mut s, "library.source", album(a));
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(s.union().map(<[_]>::len), Some(2), "Undo shows the union again");
    run(&mut s, "edit.redo", json!({}));
    assert!(s.union().is_none());
}

#[test]
fn remove_from_collection_on_a_union_with_a_folder_and_saving_the_view_are_refused() {
    let (mut s, p, a, b) = session();
    // a folder among the sources: it holds no collection to take the photos out of (source_rules: the first refusal)
    run(&mut s, "library.source", json!({"sources": [album(a), {"kind": "libraryFolder", "path": "/lib/2022"}]}));
    run(&mut s, "library.selectAll", json!({}));
    let why = can(&s, "album.removePhotos").unwrap_err();
    assert!(why.contains("“2022”") && why.contains("no album"), "{why}");
    assert!(s.execute("album.removePhotos", &json!({})).is_err());
    assert_eq!(s.catalog.album(AlbumId(a)).unwrap().photos.len(), 2, "nothing taken out");
    // with the collection named it works as before
    let r = run(&mut s, "album.removePhotos", json!({"id": b, "ids": [p[2].0]}));
    assert_eq!(r["removed"].as_u64(), Some(1));
    // one collection again: the menu item is back
    run(&mut s, "library.source", album(a));
    run(&mut s, "library.selectAll", json!({}));
    assert!(can(&s, "album.removePhotos").is_ok());
    run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    let e = s.execute("album.createSmart", &json!({"name": "From view"})).unwrap_err().to_string();
    assert!(e.contains("several sources are shown"), "{e}");
    assert!(s.execute("library.filter", &json!({"anyOf": [{"album": a}]})).is_err(), "the sources are the view's, not the filter's");
}

#[test]
fn a_union_comes_back_after_a_restart_and_a_saved_single_source_loads_as_before() {
    let dir = std::env::temp_dir().join(format!("lc-source-union-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (a, b, p) = {
        let mut s = Session::new();
        s.open_library(&dir, false).unwrap();
        let p = [add(&mut s, "/lib/x/a.jpg", "2026-01-01T10:00:00"), add(&mut s, "/lib/y/b.jpg", "2026-01-01T10:00:00")];
        let a = collection(&mut s, "A", &[p[0]]);
        let b = collection(&mut s, "B", &[p[1]]);
        run(&mut s, "library.source", json!({"sources": [album(a), {"kind": "libraryFolder", "path": "/lib/y", "subfolders": false}]}));
        s.close_library().unwrap();
        (a, b, p)
    };
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    let members = s.union().map(<[_]>::to_vec).expect("the union comes back");
    assert_eq!(members.len(), 2);
    assert!(!members[1].subfolders, "with the folder's own setting");
    let mut v = s.visible_cloned();
    v.sort();
    assert_eq!(v, p.to_vec());
    // one source, saved and opened again: no union in the file, as before
    run(&mut s, "library.source", album(b));
    s.close_library().unwrap();
    drop(s);
    let saved = std::fs::read_to_string(dir.join("view.json")).unwrap();
    assert!(!saved.contains("union"), "{saved}");
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    assert_eq!((s.source, s.union().is_none()), (LibrarySource::Album(AlbumId(b)), true));
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_or_renaming_a_folder_of_a_union_keeps_the_rest() {
    let mut s = Session::new();
    let p = [
        add(&mut s, "/lib/x/a.jpg", "2026-01-01T10:00:00"),
        add(&mut s, "/lib/y/b.jpg", "2026-01-01T10:00:00"),
        add(&mut s, "/lib/w/c.jpg", "2026-01-01T10:00:00"),
    ];
    let c = collection(&mut s, "C", &[p[2]]);
    let folder = |path: &str| json!({"kind": "libraryFolder", "path": path});
    run(&mut s, "library.source", json!({"sources": [folder("/lib/x"), folder("/lib/y"), album(c)]}));
    // the first folder is removed from the library: the other two stay, the next one first
    run(&mut s, "library.removeFolder", json!({"path": "/lib/x"}));
    let members = s.union().map(<[_]>::to_vec).expect("still a union");
    assert_eq!(members.len(), 2, "{members:?}");
    assert_eq!((s.source, s.library_folder.as_deref()), (LibrarySource::LibraryFolder, Some("/lib/y")));
    assert_eq!(shown(&mut s), vec![p[1], p[2]]);
    // a folder of the union moves (renamed on disk): it follows, first or not
    crate::cmd::browse::follow_folder(&mut s, "/lib/y", "/lib/z");
    assert_eq!(s.union().and_then(|m| m.first()).and_then(|m| m.folder.clone()).as_deref(), Some("/lib/z"), "the first one follows");
    run(&mut s, "library.source", json!({"sources": [album(c), folder("/lib/y")]}));
    crate::cmd::browse::follow_folder(&mut s, "/lib/y", "/lib/v");
    assert_eq!(s.union().and_then(|m| m.get(1)).and_then(|m| m.folder.clone()).as_deref(), Some("/lib/v"), "and so does another");
}

#[test]
fn opening_another_library_leaves_the_union_behind() {
    let (mut s, _, a, _) = session();
    run(&mut s, "library.source", json!({"sources": [{"kind": "all"}, album(a)]}));
    assert!(s.union().is_some());
    // another library, with a collection of the same number (collections are numbered within a library)
    let dir = lcc_testkit::TempDir::new("lc-source-union-other-library");
    {
        let mut other = Session::new();
        other.open_library(dir.path(), false).unwrap();
        let x = add(&mut other, "/other/x.jpg", "2026-01-01T10:00:00");
        assert_eq!(collection(&mut other, "Someone else's", &[x]), a, "the same number");
        other.close_library().unwrap();
    }
    s.open_library(dir.path(), false).unwrap();
    let _ = s.visible_cloned();
    assert_eq!((s.source, s.union().is_none()), (LibrarySource::All, true), "the other library's collection isn't shown with it");
}

#[test]
fn a_malformed_source_is_refused_and_any_of_cant_get_into_smart_rules() {
    let (mut s, _, a, b) = session();
    for bad in [json!({"kind": "albumm", "id": a}), json!({"kind": "album"}), json!({"kind": "libraryFolder"})] {
        let e = s.execute("library.source", &json!({"sources": [bad.clone(), album(b)]}));
        assert!(e.is_err(), "{bad} is refused: {e:?}");
    }
    // (a collection deleted since is dropped, not refused: a Go Back to it)
    let r = run(&mut s, "library.source", json!({"sources": [album(999), album(a), album(b)]}));
    assert!(r["dropped"].as_array().is_some_and(|d| d.len() == 1), "{r}");

    run(&mut s, "library.source", album(a));
    let smart = run(&mut s, "album.createSmart", json!({"name": "Rated", "rules": {"rating": 3}}))["id"].as_u64().unwrap();
    let e = s.execute("album.setRules", &json!({"id": smart, "rules": {"anyOf": [{"album": a}]}}));
    assert!(e.is_err(), "rules can't hold anyOf: {e:?}");
    run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    let e = s.execute("album.setRules", &json!({"id": smart, "fromView": true})).unwrap_err().to_string();
    assert!(e.contains("several sources are shown"), "{e}");
    let def =
        json!({"format": "collection-definition", "version": 1, "collections": [{"name": "U", "kind": "smart", "rules": {"anyOf": [{"album": a}]}}]});
    let e = s.execute("album.importDefinition", &json!({"definition": def})).unwrap_err().to_string();
    assert!(e.contains("anyOf"), "{e}");
}

/// A union from anywhere (a host's `set_union`, Undo, a hand-edited `view.json`) keeps only sources that can join,
/// each once: a source that can't would match every photo.
#[test]
fn a_union_from_a_host_or_a_saved_view_keeps_only_sources_that_can_join() {
    use crate::UnionMember;
    let (mut s, p, a, b) = session();
    let members = vec![
        UnionMember::new(LibrarySource::Album(AlbumId(a))),
        UnionMember::new(LibrarySource::Memories),
        UnionMember::new(LibrarySource::Album(AlbumId(a))),
        UnionMember::new(LibrarySource::Missing),
        UnionMember::new(LibrarySource::Album(AlbumId(b))),
    ];
    s.set_union(members.clone());
    assert_eq!(s.union().map(<[_]>::len), Some(2), "{:?}", s.union());
    assert_eq!(shown(&mut s), vec![p[0], p[1], p[2]], "the two collections, not every photo");
    // the same through a saved view state (Undo, Go Back)
    run(&mut s, "library.source", album(a));
    let mut state = s.view_state();
    state.union = members;
    state.source = LibrarySource::Album(AlbumId(a));
    s.apply_view_state(&state);
    assert_eq!(s.union().map(<[_]>::len), Some(2));
    assert_eq!(shown(&mut s), vec![p[0], p[1], p[2]]);
}
