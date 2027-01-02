//! The Library while device sync is still bringing photos: one whose original this device was never sent is not a
//! missing file. A file this device did hold and lost, and a thumbnail that can't be read, still say so.

use std::time::Duration;

use lcc_catalog::PhotoId;
use lcc_engine::Session;
use lcc_engine::device_sync::testing;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const SETTLE: Duration = Duration::from_secs(120);
const SIZE: [usize; 2] = [160, 120];
const LOCATE: [&str; 3] = ["Auto Locate This Photo", "Locate Missing File…", "Find Missing Photos…"];
const WAITING: &str = "Waiting for the other device…";

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-sync-library-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app(session: Session, compact: bool) -> Headless {
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    app.ui.settings.compact_layout = compact;
    app.ui.view = ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    run(&mut h);
    h
}

/// Frames until the renders and the file checks (on worker threads) have answered and been drawn.
fn run(h: &mut Headless) {
    for _ in 0..3 {
        h.settle(SETTLE);
        for _ in 0..10 {
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn has(h: &Headless, prefix: &str, id: PhotoId) -> bool {
    let name = format!("{prefix}{}", id.0);
    h.app.widgets.iter().any(|(w, _)| *w == name)
}

fn says(h: &Headless, text: &str) -> bool {
    h.painted_text().iter().any(|t| t == text)
}

fn right_click(h: &mut Headless, id: PhotoId) {
    let name = format!("thumb:{}", id.0);
    let at = h.app.widgets.iter().find(|(w, _)| *w == name).map(|(_, r)| r.center()).expect("the cell");
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
    }
    for _ in 0..6 {
        h.step();
    }
}

fn missing(h: &mut Headless) -> Vec<u64> {
    let r: Value = h.app.session.execute("library.missing", &json!({})).unwrap();
    r.as_array().unwrap().iter().map(|m| m["id"].as_u64().unwrap()).collect()
}

fn open_viewer(h: &mut Headless, id: PhotoId) {
    h.app.session.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = h.request("ui.set", json!({"view": "detail"}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    run(h);
}

#[test]
fn a_photo_still_on_its_way_loads_and_is_not_marked_missing() {
    for compact in [false, true] {
        let dir = Scratch::new(&format!("coming-{compact}"));
        let (session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
        let mut h = app(session, compact);
        for (_, id) in &photos {
            assert!(!has(&h, "badge:missing:", *id), "compact {compact}: no missing badge");
            assert!(crate::auto_locate::badge_lines(&h.app, *id).is_none(), "compact {compact}: no \"File not found\"");
            assert!(has(&h, "badge:loading:", *id), "compact {compact}: the cell is still loading");
        }
        assert!(!says(&h, "!"), "compact {compact}: nothing has failed");
        open_viewer(&mut h, photos[0].1);
        for (_, id) in &photos {
            assert!(!has(&h, "badge:missing:", *id), "compact {compact}: no missing mark in the filmstrip");
            assert!(has(&h, "film:badge:loading:", *id), "compact {compact}: the tile is still loading");
        }
        assert!(!says(&h, "!"), "compact {compact}: nothing has failed in the viewer");
        for wrong in ["This photo can't be opened", "Original offline · no smart preview"] {
            assert!(!says(&h, wrong), "compact {compact}: {wrong}: {:?}", h.painted_text());
        }
        assert!(says(&h, WAITING), "compact {compact}: the viewer says what it waits for: {:?}", h.painted_text());
    }
}

#[test]
fn a_photo_still_on_its_way_offers_no_locating_and_is_not_counted() {
    let dir = Scratch::new("menu");
    let (session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
    let mut h = app(session, false);
    assert!(!says(&h, "Missing Photos"), "no Missing Photos row in the sidebar: {:?}", h.painted_text());
    assert_eq!(missing(&mut h), Vec::<u64>::new());
    right_click(&mut h, photos[0].1);
    assert!(says(&h, "Show Alternatives"), "the menu is open");
    for label in LOCATE {
        assert!(!says(&h, label), "{label}: {:?}", h.painted_text());
    }
}

#[test]
fn the_thumbnail_appears_when_it_arrives() {
    let dir = Scratch::new("arrives");
    let (session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
    let mut h = app(session, false);
    testing::deliver_thumbnails(&mut h.app.session, &testing::thumbnail_file());
    run(&mut h);
    for (_, id) in &photos {
        assert!(h.app.renderer.thumb(*id).is_some(), "{id:?} has its picture without a restart");
        assert!(!has(&h, "badge:missing:", *id), "{id:?}: no missing badge on a thumbnail-only photo");
        assert!(!has(&h, "badge:loading:", *id));
    }
    assert!(!says(&h, "!"));
}

#[test]
fn a_photo_imported_here_whose_file_is_gone_stays_marked() {
    let dir = Scratch::new("imported");
    let (mut session, photos) = testing::holding_originals(&dir.0, 2, SIZE);
    let id = photos[0].1;
    testing::lose_original(&mut session, id);
    let mut h = app(session, false);
    assert!(has(&h, "badge:missing:", id));
    assert!(!has(&h, "badge:missing:", photos[1].1));
    assert!(says(&h, "Missing Photos"), "the sidebar row");
    assert_eq!(missing(&mut h), vec![id.0]);
    right_click(&mut h, id);
    for label in LOCATE {
        assert!(says(&h, label), "{label}: {:?}", h.painted_text());
    }
}

#[test]
fn an_original_sync_brought_that_is_gone_stays_marked_and_is_the_only_one_counted() {
    let dir = Scratch::new("full");
    let (mut session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
    let (key, id) = photos[0].clone();
    testing::deliver_original(&mut session, &key, id);
    testing::lose_original(&mut session, id);
    let mut h = app(session, false);
    assert!(has(&h, "badge:missing:", id), "held at Full and gone");
    let lines = crate::auto_locate::badge_lines(&h.app, id).expect("the hover text");
    assert!(lines[2].ends_with(": 1"), "the photos still coming are not counted: {lines:?}");
    assert_eq!(missing(&mut h), vec![id.0]);
}

#[test]
fn a_thumbnail_that_cannot_be_read_still_says_so() {
    let dir = Scratch::new("unreadable");
    let (session, photos) = testing::awaiting_thumbnails(&dir.0, 2, SIZE);
    let mut h = app(session, false);
    testing::deliver_thumbnails(&mut h.app.session, b"not a picture");
    run(&mut h);
    assert!(says(&h, "!"), "{:?}", h.painted_text());
    for (_, id) in &photos {
        assert!(!has(&h, "badge:loading:", *id));
    }
}

/// A photo sync listed whose file was since put elsewhere, and lost there, is missing like any other.
fn assert_missing(mut session: Session, id: PhotoId) {
    testing::lose_original(&mut session, id);
    let mut h = app(session, false);
    assert!(has(&h, "badge:missing:", id));
    let lines = crate::auto_locate::badge_lines(&h.app, id).expect("the hover text");
    assert!(lines[2].ends_with(": 1"), "{lines:?}");
    assert_eq!(missing(&mut h), vec![id.0]);
    right_click(&mut h, id);
    for label in LOCATE {
        assert!(says(&h, label), "{label}: {:?}", h.painted_text());
    }
    h.app.session.execute("library.source", &json!({"kind": "missing"})).unwrap();
    assert_eq!(h.app.session.visible_cloned(), vec![id], "the Missing Photos view");
}

#[test]
fn a_listed_photo_located_elsewhere_and_lost_is_marked() {
    let dir = Scratch::new("relinked");
    let (mut session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
    let id = photos[0].1;
    let file = dir.0.join("found.png");
    std::fs::write(&file, b"the original").unwrap();
    session.execute("photo.relink", &json!({"id": id.0, "path": file.to_string_lossy()})).unwrap();
    assert!(!session.original_elsewhere(id));
    assert_missing(session, id);
}

#[test]
fn a_fetched_immich_original_that_is_lost_is_marked() {
    let dir = Scratch::new("immich");
    let (mut session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
    let id = photos[0].1;
    testing::fetch_immich_original(&mut session, id, &dir.0.join("fetched.png"));
    assert_missing(session, id);
}

#[test]
fn a_photo_nothing_will_come_of_stops_loading_without_being_missing() {
    for take_none in [true, false] {
        let dir = Scratch::new(&format!("nothing-{take_none}"));
        let (mut session, photos) = testing::awaiting_thumbnails(&dir.0, 2, SIZE);
        assert!(photos.iter().all(|(_, id)| session.sync_picture_coming(*id)));
        for (key, _) in &photos {
            if take_none {
                testing::take_nothing(&mut session, key);
            } else {
                testing::answer_not_here(&mut session, key);
            }
        }
        let h = app(session, false);
        for (_, id) in &photos {
            assert!(!has(&h, "badge:loading:", *id), "take none {take_none}");
            assert!(!has(&h, "badge:missing:", *id), "take none {take_none}");
        }
        assert!(says(&h, "!"), "take none {take_none}: {:?}", h.painted_text());
    }
}

#[test]
fn the_folders_sync_lists_photos_in_are_no_place_to_search() {
    let dir = Scratch::new("neighbours");
    let (mut session, photos) = testing::awaiting_thumbnails(&dir.0, 3, SIZE);
    let path = |s: &Session, id: PhotoId| match &s.catalog.photo(id).unwrap().source {
        lcc_catalog::Source::File { path } => std::path::PathBuf::from(path),
        other => panic!("{other:?}"),
    };
    std::fs::create_dir_all(path(&session, photos[1].1).parent().unwrap()).unwrap();
    let file = dir.0.join("found.png");
    std::fs::write(&file, b"the original").unwrap();
    session.execute("photo.relink", &json!({"id": photos[0].1.0, "path": file.to_string_lossy()})).unwrap();
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    let folders = crate::auto_locate::search_folders(&mut app, photos[0].1);
    assert!(folders.is_empty(), "{folders:?}");
}
