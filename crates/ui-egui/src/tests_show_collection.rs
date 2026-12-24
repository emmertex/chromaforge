//! Making a collection from the interface shows it.

use std::time::Duration;

use lcc_catalog::AlbumId;
use lcc_engine::LibrarySource;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(SETTLE);
    ask(&mut h, "engine.execute", json!({"command": "module.library", "params": {}}));
    ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "picks"}}));
    h
}

fn ask(h: &mut Headless, method: &str, params: Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.settle(SETTLE);
}

fn click(h: &mut Headless, id: &str) {
    ask(h, "ui.clickWidget", json!({"id": id}));
}

/// The collection just made is the one shown.
fn shows_newest(h: &mut Headless, how: &str) -> AlbumId {
    let newest = h.app.session.catalog.albums().map(|a| a.id).max_by_key(|a| a.0).expect("an album");
    assert_eq!(h.app.session.source, LibrarySource::Album(newest), "{how} shows the new collection");
    newest
}

/// Library's Classic column, or Develop's "My Photos" panel.
fn sidebar(classic: bool) -> Headless {
    let mut h = demo();
    if classic {
        ask(&mut h, "ui.set", json!({"view": "photoGrid", "leftPanel": true}));
    } else {
        ask(&mut h, "ui.set", json!({"view": "detail", "right": "edit"}));
        ask(&mut h, "ui.set", json!({"leftPanel": true}));
        crate::tests_panels::my_photos_only(&mut h);
    }
    h
}

#[test]
fn the_plus_menu_shows_the_collection_it_makes_in_both_sidebars() {
    for classic in [true, false] {
        let mut h = sidebar(classic);
        ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "all"}}));
        let two: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": two}}));
        let selected = h.app.session.selected();
        click(&mut h, "icon:albumNew");
        click(&mut h, "button:newCollection");
        ask(&mut h, "ui.text", json!({"text": "Weddings"}));
        click(&mut h, "button:dialogOk");
        let made = shows_newest(&mut h, "New Collection…");
        assert!(h.app.session.catalog.album(made).is_some_and(|a| !a.is_smart()), "classic: {classic}");
        assert_eq!(h.app.session.visible().len(), 2, "the selection was included");
        assert_eq!(h.app.session.selected(), selected, "and stays selected");

        click(&mut h, "icon:albumNew");
        click(&mut h, "button:newSmartCollection");
        click(&mut h, "button:dialogOk");
        let made = shows_newest(&mut h, "Create Smart Collection…");
        assert_eq!(h.app.session.visible().len() as u64, h.app.session.catalog.album_count(made) as u64);

        let before = h.app.session.source;
        click(&mut h, "icon:albumNew");
        click(&mut h, "button:newCollectionSet");
        ask(&mut h, "ui.text", json!({"text": "Jobs"}));
        click(&mut h, "button:dialogOk");
        assert_eq!(h.app.session.source, before, "an empty set is not shown");
    }
}

#[test]
fn the_menu_command_and_its_shortcut_show_the_new_collection() {
    let mut h = demo();
    ask(&mut h, "engine.execute", json!({"command": "dialog.newAlbum", "params": {"name": "From the menu"}}));
    click(&mut h, "button:dialogOk");
    shows_newest(&mut h, "File ▸ New Collection…");

    ask(&mut h, "ui.key", json!({"key": "n", "cmd": true}));
    ask(&mut h, "ui.text", json!({"text": "From the keys"}));
    click(&mut h, "button:dialogOk");
    shows_newest(&mut h, "Cmd+N");
}

#[test]
fn save_as_smart_collection_keeps_the_filter_and_the_photos() {
    for compact in [true, false] {
        let mut h = demo();
        h.app.ui.settings.compact_layout = compact;
        ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "all"}}));
        ask(&mut h, "ui.set", json!({"view": "photoGrid", "filterBar": true}));
        ask(&mut h, "engine.execute", json!({"command": "library.filter", "params": {"rating": 3}}));
        h.app.ui.search = "typed".into();
        let filter = h.app.session.filter.clone();
        let photos = h.app.session.visible().len();
        click(&mut h, "button:filterSave");
        click(&mut h, "button:dialogOk");
        shows_newest(&mut h, "Save as Smart Collection…");
        assert_eq!(h.app.session.filter, filter, "the filter bar is as it was");
        assert_eq!(h.app.ui.search, "typed", "and so is the search box");
        assert_eq!(h.app.session.visible().len(), photos);
    }
}

#[test]
fn the_duplicate_button_shows_the_copy_of_a_collection_or_a_set() {
    let mut h = sidebar(false);
    let id = |h: &mut Headless, params: Value| {
        let r = h.request("engine.execute", json!({"command": "album.create", "params": params}), T);
        h.settle(SETTLE);
        r["result"]["id"].as_u64().expect("an id")
    };
    let collection = id(&mut h, json!({"name": "A one"}));
    let set = id(&mut h, json!({"name": "A set", "folder": true}));
    for (row, made, what) in [("album", collection, "Duplicate Collection"), ("folder", set, "Duplicate Collection Set")] {
        ask(&mut h, "ui.clickWidget", json!({"id": format!("source:{row}:{made}"), "button": "right"}));
        click(&mut h, &format!("albumDuplicate:{made}"));
        shows_newest(&mut h, what);
    }
}

#[test]
fn saving_the_quick_collection_shows_it_for_a_person_and_not_for_a_script() {
    let mut h = demo();
    let save = json!({"command": "album.saveQuick", "params": {}});
    for person in [false, true] {
        ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "all"}}));
        ask(&mut h, "engine.execute", json!({"command": "album.toggleTarget", "params": {}}));
        ask(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "quickCollection"}}));
        if person {
            ask(&mut h, "ui.key", json!({"key": "b", "cmd": true, "alt": true}));
            shows_newest(&mut h, "Cmd+Alt+B");
        } else {
            ask(&mut h, "engine.execute", save.clone());
            assert_eq!(h.app.session.source, LibrarySource::QuickCollection, "a script keeps its view");
        }
    }
}

#[test]
fn importing_a_collection_definition_from_the_plus_menu_shows_it() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-show-import");
    let file = dir.join("trip.json");
    let mut h = sidebar(false);
    let trips = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Trip", "addSelected": true}}), T);
    let id = trips["result"]["id"].as_u64().expect("an id");
    ask(&mut h, "engine.execute", json!({"command": "album.exportDefinition", "params": {"id": id, "path": file.to_string_lossy()}}));
    let path = file.to_string_lossy().into_owned();
    h.app.services.pick_list_file = Some(Box::new(move || vec![path.clone()]));
    click(&mut h, "icon:albumNew");
    click(&mut h, "button:importCollection");
    let made = shows_newest(&mut h, "Import Collection Definition…");
    assert_ne!(made.0, id, "the imported one, not the original");
}

#[test]
fn a_published_collection_made_from_the_panel_is_shown() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-show-publish");
    let mut session = lcc_engine::Session::with_demo().with_fs();
    session.open_library(dir.join("lib"), false).unwrap();
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1300.0], 1.0);
    h.settle(SETTLE);
    ask(&mut h, "engine.execute", json!({"command": "module.library", "params": {}}));
    ask(&mut h, "ui.set", json!({"view": "photoGrid", "leftPanel": true}));
    let out = dir.join("out");
    let service =
        h.request("engine.execute", json!({"command": "publish.createService", "params": {"name": "Disk", "dir": out.to_string_lossy()}}), T);
    assert_eq!(service["ok"], true, "{service}");
    use crate::module::PanelId;
    h.app.ui.hidden_panels = vec![PanelId::Navigator, PanelId::Catalog, PanelId::Folders, PanelId::Collections];
    h.settle(SETTLE);
    let row = h.app.widgets.iter().map(|w| w.0.clone()).find(|w| w.starts_with("publishService:")).expect("the service's row");
    let shown = |h: &Headless| match h.app.session.source {
        LibrarySource::Album(a) => h.app.session.catalog.album(a).map(|a| (a.name.clone(), a.is_smart())),
        _ => None,
    };

    let before = h.app.session.source;
    let scripted = json!({"command": "publish.createCollection", "params": {"service": "Disk", "name": "Scripted"}});
    ask(&mut h, "engine.execute", scripted);
    assert_eq!(h.app.session.source, before, "a script keeps its view");

    ask(&mut h, "ui.clickWidget", json!({"id": row, "button": "right"}));
    click(&mut h, "button:publishNewCollection");
    click(&mut h, "publishCollectionName");
    ask(&mut h, "ui.text", json!({"text": "Web"}));
    ask(&mut h, "ui.key", json!({"key": "enter"}));
    assert_eq!(shown(&h), Some(("Web".into(), false)), "the inline Create");

    ask(&mut h, "ui.clickWidget", json!({"id": row, "button": "right"}));
    click(&mut h, "button:publishNewSmartCollection");
    click(&mut h, "button:dialogOk");
    assert_eq!(shown(&h).map(|(_, smart)| smart), Some(true), "Create Smart Published Collection…");
}
