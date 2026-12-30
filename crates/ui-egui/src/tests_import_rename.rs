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

// The screen itself: the field in the import window and in the Import tab, and whole imports run from their buttons.

/// The layouts both import screens are drawn in.
const LAYOUTS: [&str; 3] = ["classic", "compact", "modern"];

/// An app on a catalog on disk under `dir`, with Cull before import as given.
fn screen(dir: &Path, layout: &str, cull_before_import: bool) -> Headless {
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    let mut app = LccApp::new(s, Services { png: None, ..Default::default() });
    app.ui.settings.import_as_tab = cull_before_import;
    match layout {
        "compact" => app.ui.settings.compact_layout = true,
        "modern" => app.ui.modern.enabled = true,
        _ => {}
    }
    let mut h = Headless::new(app, [1600.0, 1100.0], 1.0);
    h.settle(T);
    h
}

fn ask(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    h.settle(T);
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    ask(h, "engine.execute", json!({"command": command, "params": params}));
}

fn click(h: &mut Headless, id: &str) {
    ask(h, "ui.clickWidget", json!({"id": id}));
}

fn drawn(h: &mut Headless, id: &str) -> bool {
    for _ in 0..3 {
        h.step();
    }
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Click the field, replace what it holds with `text` and confirm, as a user does.
fn type_into(h: &mut Headless, id: &str, text: &str) {
    click(h, id);
    ask(h, "ui.key", json!({"key": "a", "cmd": true}));
    ask(h, "ui.text", json!({"text": text}));
    ask(h, "ui.key", json!({"key": "Enter"}));
}

fn sources(dir: &Path, seeds: [u8; 3]) -> Vec<String> {
    seeds
        .iter()
        .map(|seed| {
            let p = dir.join(format!("src{}/p{seed}.png", seeds[0]));
            png(&p, *seed);
            p.to_string_lossy().into_owned()
        })
        .collect()
}

fn imported(h: &mut Headless, dest: &Path, n: usize) {
    assert!(h.step_until(T, |h| h.app.import.is_none() && std::fs::read_dir(dest).is_ok_and(|d| d.count() >= n)), "the import ends");
    h.settle(T);
}

fn tab_start(h: &Headless) -> u32 {
    h.app.ui.settings.import_tab.opts.rename_start
}

#[test]
fn the_import_tab_draws_start_at_only_while_the_template_has_seq() {
    for layout in LAYOUTS {
        let dir = lcc_testkit::TempDir::new(&format!("lc-import-start-tab-{layout}"));
        let src = sources(&dir, [1, 2, 3]);
        let mut h = screen(&dir, layout, true);
        exec(&mut h, "import.configure", json!({"copy": true, "destination": dir.join("dest").to_string_lossy()}));
        exec(&mut h, "library.browse", json!({"path": Path::new(&src[0]).parent().unwrap().to_string_lossy()}));
        assert!(drawn(&mut h, "field:importRename"), "{layout}: the Rename row");
        assert!(!drawn(&mut h, "field:importRenameStart"), "{layout}: no template, no number");
        h.app.ui.settings.import_tab.opts.rename_start = 77;
        type_into(&mut h, "field:importRename", "{name}");
        assert!(!drawn(&mut h, "field:importRenameStart"), "{layout}: a template without {{seq}}, no number");
        type_into(&mut h, "field:importRename", "A_{seq:3}");
        assert!(drawn(&mut h, "field:importRenameStart"), "{layout}: with a width");
        assert!(h.painted_text().iter().any(|t| t == "77"), "{layout}: prefilled with the remembered number");
        type_into(&mut h, "field:importRename", "A_");
        assert!(!drawn(&mut h, "field:importRenameStart"), "{layout}: hidden again with the tag removed");
        assert_eq!(tab_start(&h), 77, "{layout}: the hidden number is kept");
        type_into(&mut h, "field:importRename", "A_{seq}");
        assert!(drawn(&mut h, "field:importRenameStart"), "{layout}");
        assert!(h.painted_text().iter().any(|t| t == "77"), "{layout}: the same number again");
    }
}

#[test]
fn the_import_window_draws_start_at_prefilled_however_it_was_opened() {
    for layout in LAYOUTS {
        for empty_first in [true, false] {
            let dir = lcc_testkit::TempDir::new(&format!("lc-import-start-win-{layout}-{empty_first}"));
            let src = sources(&dir, [1, 2, 3]);
            let mut h = screen(&dir, layout, false);
            h.app.ui.settings.import_tab.opts.rename_start = 500;
            if empty_first {
                // File ▸ Import…: the window opens with nothing in it, the files come after
                h.app.run("dialog.import", json!({})).unwrap();
                h.settle(T);
                assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
            }
            h.app.run("file.addPhotos", json!({"paths": src})).unwrap();
            assert!(h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(crate::state::Dialog::Import { opts }) if opts.candidates.len() == 3)));
            h.settle(T);
            // the Rename row is a copy's
            click(&mut h, "button:importCopy");
            assert!(!drawn(&mut h, "field:importRenameStart"), "{layout}: no template, no number");
            type_into(&mut h, "field:importRename", "Shot-{seq}");
            assert!(drawn(&mut h, "field:importRenameStart"), "{layout}, empty first {empty_first}");
            let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the window is open") };
            assert_eq!(opts.rename_start, 500, "{layout}, empty first {empty_first}: prefilled");
            type_into(&mut h, "field:importRename", "Shot");
            assert!(!drawn(&mut h, "field:importRenameStart"), "{layout}: hidden again with the tag removed");
            type_into(&mut h, "field:importRename", "Shot-{seq:3}");
            assert!(drawn(&mut h, "field:importRenameStart"), "{layout}: with a width");
            let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the window is open") };
            assert_eq!(opts.rename_start, 500, "{layout}: the hidden number was kept");
        }
    }
}

#[test]
fn the_import_tab_numbers_from_the_typed_start_and_keeps_the_next_one() {
    for layout in LAYOUTS {
        for preset_first in [true, false] {
            let case = format!("{layout}, preset chosen {}", if preset_first { "before" } else { "after" });
            let dir = lcc_testkit::TempDir::new(&format!("lc-import-start-e2e-{layout}-{preset_first}"));
            let (src, dest) = (sources(&dir, [1, 2, 3]), dir.join("dest"));
            let mut h = screen(&dir, layout, true);
            exec(
                &mut h,
                "import.configure",
                json!({"copy": true, "destination": dest.to_string_lossy(), "organize": "flat", "rename": "Shot_{seq}"}),
            );
            exec(&mut h, "import.saveSettings", json!({"name": "Card"}));
            // away from the preset, so that choosing it changes the settings
            exec(&mut h, "import.configure", json!({"keywords": "x"}));
            exec(&mut h, "library.browse", json!({"path": Path::new(&src[0]).parent().unwrap().to_string_lossy()}));
            exec(&mut h, "library.selectAll", json!({}));
            let choose = |h: &mut Headless| {
                click(h, "combo:importPreset");
                click(h, "button:importPreset-0");
            };
            if preset_first {
                choose(&mut h);
                type_into(&mut h, "field:importRenameStart", "5001");
            } else {
                type_into(&mut h, "field:importRenameStart", "5001");
                choose(&mut h);
            }
            assert_eq!(tab_start(&h), 5001, "{case}");
            assert_eq!(h.app.ui.settings.import_tab.preset_name, "Card", "{case}: the preset stays chosen");
            click(&mut h, "importGo");
            imported(&mut h, &dest, 3);
            assert_eq!(names(&dest), ["Shot_5001.png", "Shot_5002.png", "Shot_5003.png"], "{case}");
            assert_eq!(tab_start(&h), 5004, "{case}");

            // as ui.json holds it, through a restart
            let saved = serde_json::to_string(&h.app.ui).unwrap();
            drop(h);
            let mut h = screen(&dir, layout, true);
            h.app.ui = serde_json::from_str(&saved).unwrap();
            exec(&mut h, "view.importTab", json!({}));
            assert!(drawn(&mut h, "field:importRenameStart"), "{case}: after a restart");
            assert_eq!(tab_start(&h), 5004, "{case}: after a restart");
            assert!(h.painted_text().iter().any(|t| t == "5004"), "{case}: the next import shows it");
        }
    }
}

#[test]
fn the_import_window_numbers_from_the_typed_start_and_keeps_the_next_one() {
    for layout in LAYOUTS {
        let dir = lcc_testkit::TempDir::new(&format!("lc-import-start-e2e-win-{layout}"));
        let (src, dest) = (sources(&dir, [1, 2, 3]), dir.join("dest"));
        let mut h = screen(&dir, layout, false);
        let open = |h: &mut Headless, src: Vec<String>| {
            h.app.run("dialog.import", json!({})).unwrap();
            h.settle(T);
            h.app.run("file.addPhotos", json!({"paths": src})).unwrap();
            assert!(h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(crate::state::Dialog::Import { opts }) if opts.candidates.len() == 3)));
            h.settle(T);
            if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
                opts.copy = true;
                opts.destination = dest.to_string_lossy().into_owned();
                opts.organize = "flat".into();
            }
            h.settle(T);
        };
        open(&mut h, src);
        type_into(&mut h, "field:importRename", "Shot_{seq}");
        type_into(&mut h, "field:importRenameStart", "5001");
        click(&mut h, "import:go");
        imported(&mut h, &dest, 3);
        assert_eq!(names(&dest), ["Shot_5001.png", "Shot_5002.png", "Shot_5003.png"], "{layout}");
        assert_eq!(tab_start(&h), 5004, "{layout}");

        let saved = serde_json::to_string(&h.app.ui).unwrap();
        drop(h);
        let mut h = screen(&dir, layout, false);
        h.app.ui = serde_json::from_str(&saved).unwrap();
        open(&mut h, sources(&dir, [4, 5, 6]));
        type_into(&mut h, "field:importRename", "Shot_{seq}");
        let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the window is open") };
        assert_eq!(opts.rename_start, 5004, "{layout}: the next import shows it after a restart");
    }
}

#[test]
fn an_import_whose_template_writes_no_number_leaves_it_alone() {
    let dir = lcc_testkit::TempDir::new("lc-import-rename-noseq");
    let (src, dest) = (sources(&dir, [1, 2, 3]), dir.join("dest"));
    let mut h = session(&dir);
    h.app.ui.settings.import_tab.opts.rename_start = 42;
    run(&mut h, &copying(&dest, "Kept-{name}", 42), src);
    assert_eq!(names(&dest), ["Kept-p1.png", "Kept-p2.png", "Kept-p3.png"]);
    assert_eq!(h.app.ui.settings.import_tab.opts.rename_start, 42, "no number was written");
    for t in ["{seq}", "a_{seq:4}", "{n}", "{ SEQ :2}"] {
        assert!(lcc_engine::rename::uses_seq(t), "{t}");
    }
    for t in ["", "{name}", "{date}_{num}", "seq", "{sequence}"] {
        assert!(!lcc_engine::rename::uses_seq(t), "{t}");
    }
}

#[test]
fn an_import_of_nothing_but_duplicates_keeps_the_number_and_says_so() {
    for layout in LAYOUTS {
        let dir = lcc_testkit::TempDir::new(&format!("lc-import-start-dups-{layout}"));
        let (src, dest) = (sources(&dir, [1, 2, 3]), dir.join("dest"));
        // the same three pictures again, in another folder
        let again = dir.join("again");
        std::fs::create_dir_all(&again).unwrap();
        for path in &src {
            std::fs::copy(path, again.join(Path::new(path).file_name().unwrap())).unwrap();
        }
        let mut h = screen(&dir, layout, true);
        exec(&mut h, "import.configure", json!({"copy": true, "destination": dest.to_string_lossy(), "organize": "flat", "rename": "Shot_{seq}"}));
        exec(&mut h, "library.browse", json!({"path": Path::new(&src[0]).parent().unwrap().to_string_lossy()}));
        exec(&mut h, "library.selectAll", json!({}));
        type_into(&mut h, "field:importRenameStart", "5001");
        click(&mut h, "importGo");
        imported(&mut h, &dest, 3);
        assert_eq!(tab_start(&h), 5004, "{layout}");

        exec(&mut h, "view.importTab", json!({}));
        exec(&mut h, "library.browse", json!({"path": again.to_string_lossy()}));
        exec(&mut h, "library.selectAll", json!({}));
        // not `click`: it settles, and the message is gone again before slow previews are built
        let r = h.request("ui.clickWidget", json!({"id": "importGo"}), T);
        assert_eq!(r["ok"], true, "{layout}: {r}");
        let said = |h: &Headless| h.painted_text().iter().any(|t| t.contains("Already in the catalog: 3 photos"));
        assert!(h.step_until(T, said), "{layout}: {:?}", h.painted_text());
        assert!(h.step_until(T, |h| h.app.import.is_none()), "{layout}: the import ends");
        h.settle(T);
        assert_eq!(names(&dest), ["Shot_5001.png", "Shot_5002.png", "Shot_5003.png"], "{layout}: nothing more was copied");
        assert_eq!(tab_start(&h), 5004, "{layout}: no number was written");
    }
}
