//! `show: true` on the commands that make a collection.

use serde_json::{Value, json};

use crate::{LibrarySource, Session};
use lcc_catalog::AlbumId;

fn run(s: &mut Session, command: &str, p: Value) -> Value {
    s.execute(command, &p).unwrap_or_else(|e| panic!("{command} {p}: {e}"))
}

fn made(s: &mut Session, command: &str, p: Value) -> AlbumId {
    AlbumId(run(s, command, p)["id"].as_u64().expect("an id"))
}

#[test]
fn a_collection_is_shown_only_when_asked_for() {
    let mut s = Session::with_demo();
    run(&mut s, "library.source", json!({"kind": "picks"}));
    made(&mut s, "album.create", json!({"name": "A"}));
    let b = made(&mut s, "album.createSmart", json!({"name": "B", "rules": {"rating": 3}}));
    made(&mut s, "album.duplicate", json!({"id": b.0}));
    assert_eq!(s.source, LibrarySource::Picks, "no `show`: the view stays");

    let c = made(&mut s, "album.create", json!({"name": "C", "show": true}));
    assert_eq!(s.source, LibrarySource::Album(c));
    assert!(s.visible().is_empty(), "nothing was added to it");
    run(&mut s, "library.sourceBack", json!({}));
    assert_eq!(s.source, LibrarySource::Picks, "Go Back returns to what was shown before");

    let d = made(&mut s, "album.createSmart", json!({"name": "D", "rules": {"rating": 3}, "show": true}));
    assert_eq!(s.source, LibrarySource::Album(d));
    assert_eq!(s.visible().len() as u64, s.catalog.album_count(d) as u64);
    let e = made(&mut s, "album.duplicate", json!({"id": d.0, "show": true}));
    assert_eq!(s.source, LibrarySource::Album(e));
}

#[test]
fn a_new_set_is_not_shown_but_a_duplicated_one_is() {
    let mut s = Session::with_demo();
    let before = s.source;
    let set = made(&mut s, "album.create", json!({"name": "Set", "folder": true, "show": true}));
    assert_eq!(s.source, before, "an empty set has nothing to show");
    let first = s.visible()[0].0;
    run(&mut s, "library.select", json!({"ids": [first]}));
    made(&mut s, "album.create", json!({"name": "In", "parent": set.0, "addSelected": true}));
    let copy = made(&mut s, "album.duplicate", json!({"id": set.0, "show": true}));
    assert_eq!(s.source, LibrarySource::Album(copy));
    assert_eq!(s.visible().len(), 1);
}

#[test]
fn a_refused_collection_leaves_the_view_alone() {
    let mut s = Session::with_demo();
    run(&mut s, "library.source", json!({"kind": "picks"}));
    for (command, p) in [
        ("album.create", json!({"name": "  ", "show": true})),
        ("album.createSmart", json!({"name": "  ", "show": true})),
        ("album.createSmart", json!({"name": "X", "rules": 7, "show": true})),
        ("album.duplicate", json!({"id": 999_999, "show": true})),
    ] {
        assert!(s.execute(command, &p).is_err(), "{command} {p}");
        assert_eq!(s.source, LibrarySource::Picks, "{command} {p}");
    }
}

#[test]
fn a_new_collection_replaces_several_shown_sources() {
    let mut s = Session::with_demo();
    run(&mut s, "library.source", json!({"sources": [{"kind": "picks"}, {"kind": "recentlyAdded"}]}));
    assert!(s.union().is_some());
    let a = made(&mut s, "album.create", json!({"name": "A", "show": true}));
    assert!(s.union().is_none());
    assert_eq!(s.source, LibrarySource::Album(a));
}

#[test]
fn saving_the_view_keeps_the_filter_bar_and_the_photos() {
    for locked in [true, false] {
        let mut s = Session::with_demo();
        run(&mut s, "library.lockFilters", json!({"on": locked}));
        run(&mut s, "library.filter", json!({"rating": 3}));
        let photos = s.visible().len();
        let filter = s.filter.clone();
        assert!(photos > 0 && photos < s.catalog.photos().count(), "the filter narrows the demo library");
        let a = made(&mut s, "album.createSmart", json!({"name": "Saved", "show": true}));
        assert_eq!(s.source, LibrarySource::Album(a));
        assert_eq!(s.filter, filter, "locked: {locked}");
        assert_eq!(s.visible().len(), photos, "locked: {locked}");
    }
}

#[test]
fn undo_returns_to_what_was_shown_before_it_takes_the_collection_away() {
    let mut s = Session::with_demo();
    let original = made(&mut s, "album.create", json!({"name": "Original"}));
    for (command, p) in [
        ("album.create", json!({"name": "A", "show": true})),
        ("album.createSmart", json!({"name": "B", "rules": {"rating": 3}, "show": true})),
        ("album.duplicate", json!({"id": original.0, "show": true})),
    ] {
        run(&mut s, "library.source", json!({"kind": "album", "id": original.0}));
        let new = made(&mut s, command, p);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(s.source, LibrarySource::Album(original), "{command}: the first Undo goes back");
        assert!(s.catalog.album(new).is_some(), "{command}: the collection is still there");
        run(&mut s, "edit.undo", json!({}));
        assert!(s.catalog.album(new).is_none(), "{command}: the second takes it away");
        assert_eq!(s.source, LibrarySource::Album(original), "{command}");
    }
}

#[test]
fn saving_the_quick_collection_and_importing_a_definition_show_the_result_when_asked() {
    let mut s = Session::with_demo();
    let first = s.visible()[0].0;
    for show in [false, true] {
        run(&mut s, "library.select", json!({"ids": [first]}));
        run(&mut s, "album.toggleTarget", json!({}));
        run(&mut s, "library.source", json!({"kind": "quickCollection"}));
        let a = made(&mut s, "album.saveQuick", json!({"show": show}));
        assert_eq!(s.source == LibrarySource::Album(a), show, "Save Quick Collection, show: {show}");
        run(&mut s, "library.source", json!({"kind": "picks"}));

        let definition = run(&mut s, "album.exportDefinition", json!({"id": a.0}));
        let b = made(&mut s, "album.importDefinition", json!({"definition": definition, "show": show}));
        assert_eq!(s.source == LibrarySource::Album(b), show, "Import Collection Definition, show: {show}");
        if show {
            assert_eq!(s.visible().len(), 1);
        }
        run(&mut s, "library.source", json!({"kind": "picks"}));
    }
    assert!(s.execute("album.importDefinition", &json!({"definition": {"nonsense": 1}, "show": true})).is_err());
    assert_eq!(s.source, LibrarySource::Picks);
}
