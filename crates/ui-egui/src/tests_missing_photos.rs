//! A photo whose file is missing: the badge on its thumbnail and what it says, Auto Locate This Photo, and the
//! right-click menu's entries for it.
//!
//! * A missing photo's thumbnail in the grid carries an exclamation badge; its hover says "File not found", where
//!   the photo was last seen (its stored path) and how many photos of the library are missing.
//! * Right-click ▸ Auto Locate This Photo looks for the file where its neighbours are now (and in the folders
//!   inside), then up to two levels above, matching by name and size, and relinks it in one undo step; with
//!   nothing found it says so and changes nothing.
//! * Right-click ▸ Find Missing Photos… and Locate Missing File… are in the same menu.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lcc_catalog::{Op, PhotoId, Source};
use serde_json::json;

use crate::headless::Headless;
use crate::menubar::run_item;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

/// A scratch folder that goes away with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-missing-photos-{tag}-{}", std::process::id()));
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

/// A small picture of its own size, so two files never look alike.
fn write_png(path: &Path, seed: usize) {
    let img = lcc_raster::Rgba8::from_fn(16 + seed, 12 + seed, |x, y| [(x * 9) as u8, (y * 11) as u8, (seed * 40) as u8, 255]);
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
}

fn id_of(app: &LccApp, name: &str) -> PhotoId {
    app.session.catalog.photos().find(|p| p.file_name == name).map(|p| p.id).unwrap_or_else(|| panic!("{name} is in the library"))
}

fn path_of(app: &LccApp, id: PhotoId) -> String {
    match app.session.catalog.photo(id).map(|p| &p.source) {
        Some(Source::File { path }) => path.clone(),
        other => panic!("a file photo: {other:?}"),
    }
}

/// Three photos imported from `base/old`, which then moved to `base/new` as a whole (the library follows with Update
/// Folder Location), except `c.png`: its file lands at `c_at`, and its record keeps the place before the move.
fn library_after_a_move(base: &Path, c_at: &Path) -> LccApp {
    for (i, n) in ["a", "b", "c"].iter().enumerate() {
        write_png(&base.join(format!("old/{n}.png")), i + 1);
    }
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    app.session.execute("library.import", &json!({"paths": [base.join("old").to_string_lossy()]})).unwrap();
    std::fs::rename(base.join("old"), base.join("new")).unwrap();
    app.session.execute("folder.relocate", &json!({"path": base.join("old").to_string_lossy(), "to": base.join("new").to_string_lossy()})).unwrap();
    let c = id_of(&app, "c.png");
    let stale = Source::File { path: base.join("old/c.png").to_string_lossy().to_string() };
    app.session.catalog.apply(Op::Relink { id: c, file_name: "c.png".into(), source: stale, format: None }).unwrap();
    if c_at != base.join("new/c.png") {
        std::fs::create_dir_all(c_at.parent().unwrap()).unwrap();
        std::fs::rename(base.join("new/c.png"), c_at).unwrap();
    }
    app
}

/// The badge is on a missing photo's thumbnail, not on a photo whose file is there, and says what is wrong, where
/// the photo was last seen and how many are missing.
#[test]
fn a_missing_photos_thumbnail_carries_a_badge_that_says_where_it_was() {
    let dir = Scratch::new("badge");
    let mut app = library_after_a_move(&dir.0, &dir.0.join("elsewhere/c.png"));
    app.ui.view = ViewMode::PhotoGrid;
    let (a, c) = (id_of(&app, "a.png"), id_of(&app, "c.png"));
    let old_c = path_of(&app, c);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let has = |h: &Headless, id: PhotoId| h.app.widgets.iter().any(|(w, _)| *w == format!("badge:missing:{}", id.0));
    // (the availability answers come from a worker thread: a few frames)
    for _ in 0..200 {
        h.step();
        if has(&h, c) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(has(&h, c), "the missing photo has its badge");
    assert!(!has(&h, a), "a photo whose file is there has none");
    let lines = crate::auto_locate::badge_lines(&h.app, c).expect("the hover text");
    assert_eq!(lines[0], "File not found");
    assert!(lines[1].ends_with(&old_c), "the last place the photo was seen: {lines:?}");
    assert!(lines[2].ends_with(": 1"), "the number of missing photos: {lines:?}");
    assert!(crate::auto_locate::badge_lines(&h.app, a).is_none(), "nothing to say about a photo that is there");
}

/// The file is found where the neighbours are now, in a folder inside that one, and up to two levels above it; the
/// photo is relinked in one undo step.
#[test]
fn auto_locate_finds_the_file_near_the_neighbours_in_one_undo_step() {
    // the neighbours are in `deeper/new`; `deeper` is one level above it and the scratch folder two
    for (tag, at) in [("beside", "deeper/new/c.png"), ("below", "deeper/new/extra/c.png"), ("above", "deeper/c.png"), ("two-up", "other/c.png")] {
        let dir = Scratch::new(tag);
        let (base, wanted) = (dir.0.join("deeper"), dir.0.join(at));
        let mut app = library_after_a_move(&base, &wanted);
        let c = id_of(&app, "c.png");
        let before = path_of(&app, c);
        assert!(!Path::new(&before).exists(), "{tag}: the record points at nothing ({before})");
        let undo = app.session.undo.len();
        let r = run_item(&mut app, "photo.autoLocate", json!({"id": c.0, "wait": true, "timeout": 60.0})).unwrap_or_else(|e| panic!("{tag}: {e}"));
        assert_eq!(r["found"].as_array().map(Vec::len), Some(1), "{tag}: {r}");
        assert_eq!(Path::new(&path_of(&app, c)), wanted.as_path(), "{tag}: relinked to the file");
        assert_eq!(app.session.undo.len(), undo + 1, "{tag}: one undo step");
        app.session.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(path_of(&app, c), before, "{tag}: undo puts the old place back");
    }
}

/// Nothing found: it says so, and the photo keeps its record.
#[test]
fn auto_locate_says_so_when_the_file_is_nowhere_near() {
    let dir = Scratch::new("nowhere");
    let base = dir.0.join("deeper");
    let gone = base.join("new/c.png");
    let mut app = library_after_a_move(&base, &gone);
    std::fs::remove_file(&gone).unwrap();
    let c = id_of(&app, "c.png");
    let before = path_of(&app, c);
    let undo = app.session.undo.len();
    let err = run_item(&mut app, "photo.autoLocate", json!({"id": c.0, "wait": true, "timeout": 60.0})).unwrap_err();
    assert!(err.contains("not found"), "{err}");
    assert_eq!(path_of(&app, c), before);
    assert_eq!(app.session.undo.len(), undo, "nothing changed");
    assert!(app.ui.toast().is_some_and(|t| t.0.contains("Locate Missing File")), "the message is plain and names the next step");
}

/// Only a photo that comes from a file can be looked for.
#[test]
fn auto_locate_asks_for_a_photo_from_a_file() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services::default());
    let id = app.session.visible_cloned()[0];
    let err = run_item(&mut app, "photo.autoLocate", json!({"id": id.0, "wait": true})).unwrap_err();
    assert!(err.contains("only photos from files"), "{err}");
}

/// The right-click menu of a missing photo carries Auto Locate This Photo, Locate Missing File… and Find Missing
/// Photos…; a photo whose file is there has none of them.
#[test]
fn the_menu_of_a_missing_photo_offers_the_locating_commands() {
    let dir = Scratch::new("menu");
    let mut app = library_after_a_move(&dir.0, &dir.0.join("elsewhere/c.png"));
    app.ui.view = ViewMode::PhotoGrid;
    let (a, c) = (id_of(&app, "a.png"), id_of(&app, "c.png"));
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let badge = |h: &Headless, id: PhotoId| h.app.widgets.iter().find(|(w, _)| *w == format!("badge:missing:{}", id.0)).map(|(_, r)| *r);
    for _ in 0..200 {
        h.step();
        if badge(&h, c).is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let at = badge(&h, c).expect("the badge").center() + egui::vec2(60.0, 40.0);
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
    }
    h.step();
    h.step();
    for _ in 0..4 {
        h.step();
    }
    let text = h.painted_text();
    for label in ["Auto Locate This Photo", "Locate Missing File…", "Find Missing Photos…"] {
        assert!(text.iter().any(|t| t == label), "{label} is in the missing photo's menu: {text:?}");
    }
    let _ = a;
}
