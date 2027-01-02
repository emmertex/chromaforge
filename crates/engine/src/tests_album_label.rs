//! The colour label of a collection, smart collection or collection set: `album.label`, and where it goes from there.

use lcc_catalog::{AlbumId, ColorLabel};
use serde_json::json;

use crate::Session;

fn label(s: &Session, id: u64) -> Option<ColorLabel> {
    s.catalog.album(AlbumId(id)).unwrap().label
}

/// Each kind of collection takes a label, loses it and gets it back with Undo, and has it when the library is opened again.
#[test]
fn every_kind_of_collection_takes_a_label_that_stays_and_can_be_undone() {
    let root = lcc_testkit::TempDir::new("lcc-album-label");
    let open = || {
        let mut s = Session::new().with_fs();
        s.open_library(root.join("lib"), false).unwrap();
        s
    };
    let mut s = open();
    let mut make = |command: &str, params| s.execute(command, &params).unwrap()["id"].as_u64().unwrap();
    let ids = [
        make("album.create", json!({"name": "Trip"})),
        make("album.create", json!({"name": "Set", "folder": true})),
        make("album.createSmart", json!({"name": "Best", "rules": {"rating": 5}})),
    ];
    for id in ids {
        s.execute("album.label", &json!({"id": id, "label": "green"})).unwrap();
        s.execute("album.label", &json!({"id": id, "label": "none"})).unwrap();
        assert_eq!(label(&s, id), None);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(label(&s, id), Some(ColorLabel::Green));
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(label(&s, id), None);
        s.execute("edit.redo", &json!({})).unwrap();
    }
    s.persist().unwrap();
    drop(s);
    let mut s = open();
    assert!(ids.iter().all(|id| label(&s, *id) == Some(ColorLabel::Green)));
    let listed = s.execute("albums.list", &json!({})).unwrap();
    assert!(listed.as_array().unwrap().iter().all(|a| a["label"] == json!(ColorLabel::Green)), "{listed}");
}

#[test]
fn a_copy_of_a_collection_has_its_label() {
    let mut s = Session::new();
    let set = s.execute("album.create", &json!({"name": "Set", "folder": true})).unwrap()["id"].clone();
    let trip = s.execute("album.create", &json!({"name": "Trip", "parent": set})).unwrap()["id"].clone();
    s.execute("album.label", &json!({"id": set, "label": "red"})).unwrap();
    s.execute("album.label", &json!({"id": trip, "label": "blue"})).unwrap();
    let copy = s.execute("album.duplicate", &json!({"id": set})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(label(&s, copy), Some(ColorLabel::Red));
    assert_eq!(s.catalog.album_children(Some(AlbumId(copy)))[0].label, Some(ColorLabel::Blue));
}

#[test]
fn a_label_that_is_no_colour_or_for_no_collection_is_refused_and_changes_nothing() {
    let mut s = Session::with_demo();
    let id = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.label", &json!({"id": id, "label": "red"})).unwrap();
    for p in [json!({"id": id}), json!({"id": id, "label": "orange"}), json!({"id": 999_999, "label": "red"}), json!({"label": "red"})] {
        assert!(s.execute("album.label", &p).is_err(), "{p}");
    }
    assert_eq!(label(&s, id), Some(ColorLabel::Red));
    let photo = s.catalog.photos().next().unwrap().id.0;
    s.execute("album.toggleTarget", &json!({"ids": [photo]})).unwrap();
    let quick = s.catalog.quick_collection().unwrap().0;
    assert!(s.execute("album.label", &json!({"id": quick, "label": "red"})).is_err(), "the Quick Collection takes none");
}
