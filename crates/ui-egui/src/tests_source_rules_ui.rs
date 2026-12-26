//! Several sources shown together, in the app: menus, the Delete key and the grid's menu follow the source rules
//! (`lcc_engine::source_rules`), every module shows the same sources, and the dialogs and bars that took the first
//! source as the whole view no longer do.
//!
//! Scenarios:
//! - Given two collections shown, the Photo menu's Remove from Collection is on with the Delete key's shortcut, and
//!   the key takes the selected photos out of both; given a collection and a folder, the item is off, the key does
//!   nothing and says why, and the grid's menu item is off too.
//! - Given several sources chosen in the Library, each other module shows the same photos, and those with a source
//!   list (Develop, Map) highlight the same rows.
//! - Given a published collection among several sources, the Publish bar and Mark to Republish are gone; the cull and
//!   Face Maintenance dialogs prefill no collection; New Smart Collection says why it can't save and its button is
//!   off; the folder dialog and the collection's Delete say only that row goes.
use std::time::Duration;

use lcc_catalog::{AlbumId, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// Photos in /pics/{a,b,c}/, collections Alpha (a's photo), Beta (b's) and Gamma (c's).
fn session() -> (lcc_engine::Session, Vec<PhotoId>, Vec<u64>) {
    let mut session = lcc_engine::Session::new();
    let mut photos = Vec::new();
    for dir in ["a", "b", "c"] {
        let id = session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/pics/{dir}/x.jpg") }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        photos.push(id);
    }
    let mut albums = Vec::new();
    for (name, p) in ["Alpha", "Beta", "Gamma"].into_iter().zip(&photos) {
        let id = session.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
        session.execute("album.addPhotos", &json!({"id": id, "ids": [p.0]})).unwrap();
        albums.push(id);
    }
    (session, photos, albums)
}

fn headless(session: lcc_engine::Session) -> Headless {
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1400.0], 1.0);
    h.view.ctx.enable_accesskit();
    // (the Navigator closed, so the collections fit the column)
    crate::panels::classic::toggle(&mut h.app, crate::module::PanelId::Navigator);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command} {params}: {r}");
    h.settle(SETTLE);
    r["result"].clone()
}

fn album(id: u64) -> Value {
    json!({"kind": "album", "id": id})
}

fn folder(path: &str) -> Value {
    json!({"kind": "libraryFolder", "path": path})
}

fn holds(h: &Headless, album: u64, photo: PhotoId) -> bool {
    h.app.session.catalog.album(AlbumId(album)).is_some_and(|al| al.photos.contains(&photo))
}

fn press_delete(h: &mut Headless) {
    let r = h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// The Photo menu's row for command `id` in the menu bar: `None` when the menu leaves it out.
fn menu_row(h: &mut Headless, id: &str) -> Option<Value> {
    fn find(v: &Value, id: &str) -> Option<Value> {
        if v.get("id").and_then(Value::as_str) == Some(id) {
            return Some(v.clone());
        }
        v.as_array()
            .map(|a| a.iter().collect::<Vec<_>>())
            .or_else(|| v.get("children").and_then(Value::as_array).map(|a| a.iter().collect()))
            .and_then(|items| items.into_iter().find_map(|x| find(x, id)))
    }
    let r = h.request("ui.menu.tree", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    find(&r["result"], id)
}

/// Whether a widget labelled `label` is on screen, and whether it is disabled, as the screen reader is told.
fn labelled(h: &mut Headless, label: &str) -> Option<bool> {
    h.step();
    let tree = h.view.access.as_ref()?;
    // (a button's text is its label; plain text is the node's value)
    tree.nodes.iter().find(|(_, n)| n.label().or(n.value()).is_some_and(|l| l.contains(label))).map(|(_, n)| n.is_disabled())
}

#[test]
fn remove_from_collection_follows_the_sources_in_the_photo_menu_the_delete_key_and_the_grids_menu() {
    let (s, p, a) = session();
    let mut h = headless(s);
    // two collections: on, with the Delete key's shortcut; the key takes the photos out of both
    exec(&mut h, "library.source", json!({"sources": [album(a[0]), album(a[1])]}));
    exec(&mut h, "library.select", json!({"ids": [p[0].0, p[1].0]}));
    let row = menu_row(&mut h, "album.removePhotos").expect("Remove from Collection is in the Photo menu");
    assert_eq!(row["enabled"], true, "{row}");
    assert!(row["shortcut"].as_str().is_some_and(|k| !k.is_empty()), "the Delete key is its shortcut: {row}");
    assert!(menu_row(&mut h, "photo.delete").is_some_and(|r| r["shortcut"].is_null()), "Delete Photo gives the key up");
    press_delete(&mut h);
    assert!(!holds(&h, a[0], p[0]) && !holds(&h, a[1], p[1]), "out of both collections");
    assert!(!h.app.session.catalog.photo(p[0]).unwrap().deleted, "still in the library");
    let told = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(told.contains("2 collections"), "{told:?}");
    exec(&mut h, "edit.undo", json!({}));
    assert!(holds(&h, a[0], p[0]) && holds(&h, a[1], p[1]), "one undo step brings both back");
    // the grid's menu does the same, and says so as the key does
    h.app.ui.toasts.clear();
    let r = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", p[0].0), "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:contextAddToAlbum"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "contextMenu:removeFromAlbum"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(!holds(&h, a[0], p[0]) && !holds(&h, a[1], p[1]), "out of both collections from the grid's menu");
    let told = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(told.contains("2 collections"), "the grid's menu says what it did: {told:?}");
    exec(&mut h, "edit.undo", json!({}));

    // a collection and a folder: off, with the folder's reason; the key does nothing and says why
    exec(&mut h, "library.source", json!({"sources": [album(a[0]), folder("/pics/b")]}));
    exec(&mut h, "library.select", json!({"ids": [p[0].0, p[1].0]}));
    let row = menu_row(&mut h, "album.removePhotos").expect("still listed: a collection is among the sources");
    assert_eq!(row["enabled"], false, "{row}");
    let why = h.app.session.commands().into_iter().find(|c| c.id == "album.removePhotos").and_then(|c| c.disabled_reason);
    assert!(why.as_deref().is_some_and(|w| w.contains("“b”") && w.contains("no album")), "{why:?}");
    press_delete(&mut h);
    assert!(holds(&h, a[0], p[0]) && !h.app.session.catalog.photo(p[1]).unwrap().deleted, "nothing removed or deleted");
    let told = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(told.contains("no album"), "{told:?}");
    // the grid's menu: the item is there and off
    let r = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", p[0].0), "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:contextAddToAlbum"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(labelled(&mut h, "Remove from Collection"), Some(true), "on the grid's menu and off");

    // two folders: no collection shown, so the menu leaves the item out and the key deletes
    exec(&mut h, "library.source", json!({"sources": [folder("/pics/a"), folder("/pics/b")]}));
    assert!(menu_row(&mut h, "album.removePhotos").is_none());
    assert!(menu_row(&mut h, "photo.delete").is_some_and(|r| r["shortcut"].as_str().is_some_and(|k| !k.is_empty())));
}

#[test]
fn every_module_shows_and_highlights_the_sources_chosen_in_the_library() {
    let (s, p, a) = session();
    let mut h = headless(s);
    exec(&mut h, "library.source", json!({"sources": [album(a[0]), album(a[2])]}));
    let want = vec![p[0], p[2]];
    for module in ["develop", "map", "book", "slideshow", "print", "web", "library"] {
        let set = if module == "develop" {
            json!({"view": "detail", "right": "edit", "leftPanel": true})
        } else {
            json!({"module": module, "leftPanel": true})
        };
        let r = h.request("ui.set", set, T);
        assert_eq!(r["ok"], true, "{module}: {r}");
        h.settle(SETTLE);
        // (Develop's sources are in its My Photos panel; the other modules show their own columns' panels again)
        if module == "develop" {
            crate::tests_panels::my_photos_only(&mut h);
        } else {
            h.app.ui.hidden_panels.clear();
            h.settle(SETTLE);
        }
        let mut v = h.app.session.visible_cloned();
        v.sort();
        assert_eq!(v, want, "{module} shows the same photos");
        assert_eq!(h.app.session.union().map(<[_]>::len), Some(2), "{module} keeps both sources");
        // the modules with a source list highlight both rows; the others (their own left panels) list none
        let on = crate::tests_source_union_ui::highlighted(&mut h, &["Alpha", "Beta", "Gamma"]);
        let listed = h.app.widgets.iter().any(|(w, _)| w.starts_with("source:album:"));
        if matches!(module, "library" | "develop" | "map") {
            assert_eq!(on, vec!["Alpha".to_string(), "Gamma".to_string()], "{module} highlights both rows");
        } else {
            assert!(!listed && on.is_empty(), "{module} has no source list (a new one must highlight the sources too)");
        }
    }
}

#[test]
fn bars_and_dialogs_take_no_one_source_of_several_as_the_view() {
    let dir = lcc_testkit::TempDir::new("source-rules-ui");
    let mut s = lcc_engine::Session::new();
    s.open_library(dir.path(), false).unwrap();
    // photos in /pics/a and /pics/b, in a library on disk (publishing needs one)
    let mut photos = Vec::new();
    for dir in ["a", "b"] {
        let id = s.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/pics/{dir}/x.jpg") }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
        s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        photos.push(id);
    }
    let alpha = s.execute("album.create", &json!({"name": "Alpha"})).unwrap()["id"].as_u64().unwrap();
    let out = dir.path().join("out");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "original", "naming": "{name}"}}))
        .unwrap();
    s.execute("library.select", &json!({"ids": [photos[0].0]})).unwrap();
    let web = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let mut h = headless(s);

    // the published collection alone: its bar and Mark to Republish
    exec(&mut h, "library.source", album(web));
    assert_eq!(crate::panels::left::classic::library_bar(&h.app), crate::panels::left::classic::PUBLISH_BAR);
    exec(&mut h, "library.select", json!({"ids": [photos[0].0]}));
    assert!(menu_row(&mut h, "publish.markToRepublish").is_some());
    // with another source: the view is theirs together
    exec(&mut h, "library.source", json!({"sources": [album(web), album(alpha)]}));
    exec(&mut h, "library.select", json!({"ids": [photos[0].0]}));
    assert_eq!(crate::panels::left::classic::library_bar(&h.app), crate::panels::left::classic::LIBRARY_BAR);
    assert!(menu_row(&mut h, "publish.markToRepublish").is_none(), "no Mark to Republish for the first collection");

    // the cull dialog prefills no collection; Face Maintenance scopes to the view
    exec(&mut h, "library.select", json!({"ids": []}));
    let r = h.request("ui.menu.invoke", json!({"id": "dialog.cull"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::Cull { collection: None, .. })), "{:?}", h.app.ui.dialog.is_some());
    h.app.ui.dialog = None;
    let face = crate::state::Dialog::face_maintenance(&h.app.session);
    assert!(matches!(&face, crate::state::Dialog::FaceMaintenance { scope, album_ids, .. } if scope == "visible" && album_ids.is_empty()));

    // New Smart Collection says why and its button is off
    let before = h.app.session.catalog.albums().count();
    let r = h.request("ui.menu.invoke", json!({"id": "dialog.newSmartAlbum"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(labelled(&mut h, "Several sources are shown: show one of them to save the view as a smart collection").is_some(), "the dialog says why");
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.catalog.albums().count(), before, "nothing was saved");
    h.step();
    let create = h.view.access.as_ref().and_then(|t| t.nodes.iter().find(|(_, n)| n.label() == Some("Create")).map(|(_, n)| n.is_disabled()));
    assert_eq!(create, Some(true), "the dialog's Create button is off while several sources are shown");
    h.app.ui.dialog = None;

    // the folder dialog says only the folder clicked goes
    exec(&mut h, "library.source", json!({"sources": [folder("/pics/a"), album(alpha)]}));
    h.app.ui.dialog = Some(crate::state::Dialog::RemoveFolder { path: "/pics/a".into(), name: "a".into(), count: 1, disk: false });
    h.settle(SETTLE);
    assert!(labelled(&mut h, "Only this folder is removed: the other sources shown stay as they are.").is_some());
    h.app.ui.dialog = None;
    // ... and not for a folder that isn't one of them
    h.app.ui.dialog = Some(crate::state::Dialog::RemoveFolder { path: "/pics/b".into(), name: "b".into(), count: 1, disk: false });
    h.settle(SETTLE);
    assert!(labelled(&mut h, "Only this folder is removed: the other sources shown stay as they are.").is_none(), "/pics/b isn't shown");
    h.app.ui.dialog = None;
    // ... and not with one source shown
    exec(&mut h, "library.source", folder("/pics/a"));
    h.app.ui.dialog = Some(crate::state::Dialog::RemoveFolder { path: "/pics/a".into(), name: "a".into(), count: 1, disk: false });
    h.settle(SETTLE);
    assert!(labelled(&mut h, "Only this folder is removed: the other sources shown stay as they are.").is_none());
}
