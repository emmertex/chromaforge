//! The import dialog's "Start at": the number `{seq}` starts at goes out as `renameStart`, an import with renaming
//! leaves the next number for the following import, an Auto Import leaves it alone, and an import preset doesn't
//! carry it.

use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::import::{ImportDialog, ImportTask};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn png(path: &Path, seed: u8) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(32, 24, image::Rgb([seed, 90, 160])).save(path).unwrap();
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// Run `queue` through the dialog `d`'s parameters as the review does, to the end.
fn run(h: &mut Headless, d: &ImportDialog, queue: Vec<String>) {
    let params = d.params().unwrap();
    let undo0 = h.app.session.undo.len();
    h.app.import = Some(ImportTask::new(queue, params, undo0, false));
    assert!(h.step_until(T, |h| h.app.import.is_none()), "the import ends");
}

fn copying(dest: &Path, rename: &str, start: u32) -> ImportDialog {
    ImportDialog {
        copy: true,
        destination: dest.to_string_lossy().into_owned(),
        organize: "flat".into(),
        rename: rename.into(),
        rename_start: start,
        ..Default::default()
    }
}

fn session(dir: &Path) -> Headless {
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    let mut h = Headless::new(LccApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    h
}

#[test]
fn the_start_number_goes_out_as_rename_start_and_only_with_a_template() {
    let mut d = copying(Path::new("/dest"), "Shot-{seq:3}", 7);
    assert_eq!(d.params().unwrap()["renameStart"], 7);
    d.rename_start = 0;
    assert_eq!(d.params().unwrap()["renameStart"], 1, "0 is the engine's 1");
    d.rename_start = u32::MAX;
    assert_eq!(d.params().unwrap()["renameStart"], 999_999, "held to the field's range");
    d.rename.clear();
    assert!(d.params().unwrap().get("renameStart").is_none(), "no renaming, no number");
}

#[test]
fn an_import_leaves_the_next_number_after_the_ones_it_gave_out() {
    let dir = lcc_testkit::TempDir::new("lc-import-rename-start");
    let (src, dest) = (dir.join("src"), dir.join("dest"));
    let (known, dup, a, b) = (src.join("known.png"), src.join("dup.png"), src.join("a.png"), src.join("b.png"));
    png(&known, 1);
    png(&dup, 1); // the picture the library already has: skipped as a duplicate
    png(&a, 2);
    png(&b, 3);
    let mut h = session(&dir);
    h.app.session.execute("library.import", &json!({"paths": [known.to_string_lossy()], "mode": "add"})).unwrap();

    let d = copying(&dest, "Shot-{seq:3}", 7);
    run(&mut h, &d, [a, dup, b].iter().map(|p| p.to_string_lossy().into_owned()).collect());
    assert_eq!(names(&dest), ["Shot-007.png", "Shot-008.png"], "numbered from the chosen start; the duplicate took no number");
    assert_eq!(h.app.ui.settings.import_tab.opts.rename_start, 9, "the next import starts after the last number given out");

    // the review that opens next starts there, and the user may overwrite it
    let c = src.join("c.png");
    png(&c, 4);
    let mut next = copying(&dest, "Shot-{seq:3}", h.app.ui.settings.import_tab.opts.rename_start);
    run(&mut h, &next, vec![c.to_string_lossy().into_owned()]);
    assert_eq!(names(&dest), ["Shot-007.png", "Shot-008.png", "Shot-009.png"]);
    assert_eq!(h.app.ui.settings.import_tab.opts.rename_start, 10);
    next.rename_start = 100;
    let e = src.join("e.png");
    png(&e, 5);
    run(&mut h, &next, vec![e.to_string_lossy().into_owned()]);
    assert!(names(&dest).contains(&"Shot-100.png".to_string()), "{:?}", names(&dest));
    assert_eq!(h.app.ui.settings.import_tab.opts.rename_start, 101);
}

#[test]
fn an_import_that_added_nothing_leaves_the_number_alone() {
    let dir = lcc_testkit::TempDir::new("lc-import-rename-none");
    let (src, dest) = (dir.join("src"), dir.join("dest"));
    let broken = src.join("broken.png");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(&broken, b"not a picture").unwrap();
    let mut h = session(&dir);
    h.app.ui.settings.import_tab.opts.rename_start = 42;
    let d = copying(&dest, "Z-{seq}", 42);
    run(&mut h, &d, vec![broken.to_string_lossy().into_owned()]);
    assert_eq!(h.app.session.catalog.len(), 0);
    assert_eq!(h.app.ui.settings.import_tab.opts.rename_start, 42, "nothing was added: nothing is stored");
}

#[test]
fn an_import_preset_does_not_carry_the_start_number() {
    let mut s = crate::import_tab::ImportSettings::default();
    s.opts.rename = "Shot-{seq}".into();
    s.opts.rename_start = 33;
    let preset = s.to_preset();
    assert_eq!(preset["rename"], "Shot-{seq}");
    assert!(preset.get("renameStart").is_none(), "{preset}");
    let back = crate::import_tab::ImportSettings::from_preset("p", &preset);
    assert_eq!(back.opts.rename, "Shot-{seq}");
    assert_eq!(back.opts.rename_start, 0, "a preset gives the default start");
}

#[test]
fn an_auto_import_does_not_move_the_dialogs_start_number() {
    let dir = lcc_testkit::TempDir::new("lc-import-rename-auto");
    let (src, dest) = (dir.join("src"), dir.join("dest"));
    let (a, b) = (src.join("a.png"), src.join("b.png"));
    png(&a, 1);
    png(&b, 2);
    let mut h = session(&dir);
    h.app.ui.settings.import_tab.opts.rename_start = 50;
    // Auto Import's params come from the auto options: they carry the rename template but no
    // renameStart, so its own numbering starts at 1 and is its own.
    let params = json!({
        "mode": "copy",
        "onDeleted": "skip",
        "destination": dest.to_string_lossy().into_owned(),
        "organize": "flat",
        "rename": "Auto-{seq:3}",
    });
    let undo0 = h.app.session.undo.len();
    h.app.import = Some(ImportTask::new(vec![a.to_string_lossy().into_owned(), b.to_string_lossy().into_owned()], params, undo0, false).auto());
    assert!(h.step_until(T, |h| h.app.import.is_none()), "the auto import ends");
    assert_eq!(names(&dest), ["Auto-001.png", "Auto-002.png"], "the auto import numbers from 1");
    assert_eq!(h.app.ui.settings.import_tab.opts.rename_start, 50, "the dialog's Start at stays put");
}
