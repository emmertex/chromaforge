//! The Export popup and the naming box: presets in groups, the changed mark, several presets in one
//! press, "like you never left", and the same files as an export without the popup.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn demo() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.settle(T);
    // the popup is the new look's: the Compact layout
    let r = h.request("engine.execute", json!({"command": "view.compactLayout", "params": {"on": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    h
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn select(h: &mut Headless, n: usize) -> Vec<u64> {
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(n).map(|p| p.0).collect();
    assert_eq!(ids.len(), n);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), T);
    ids
}

/// Every file the app writes while `h` runs: (file name, bytes).
fn capture(h: &mut Headless) -> Arc<Mutex<Vec<(String, Vec<u8>)>>> {
    let seen: Arc<Mutex<Vec<(String, Vec<u8>)>>> = Default::default();
    let out = seen.clone();
    h.app.services.write_shared = Some(Arc::new(move |path: &str, bytes: &[u8]| {
        let name = path.replace('\\', "/").rsplit('/').next().unwrap_or_default().to_string();
        out.lock().unwrap().push((name, bytes.to_vec()));
        Ok(())
    }));
    seen
}

fn save_preset(h: &mut Headless, name: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": "export.savePreset", "params": {"name": name, "params": params}}), T);
    assert_eq!(r["ok"], true, "{r}");
}

fn finish(h: &mut Headless) {
    assert!(h.step_until(Duration::from_secs(120), |h| h.app.export.is_none() && h.app.export_queue.is_empty()), "the export finished");
    h.step();
}

#[test]
fn export_is_a_popup_and_never_changes_the_module() {
    let mut h = demo();
    let module = h.app.ui.module;
    select(&mut h, 3);
    for command in ["file.export", "module.export"] {
        h.request("engine.execute", json!({"command": command, "params": {}}), T);
        h.step();
        assert!(matches!(h.app.ui.dialog, Some(Dialog::Export { .. })), "{command} opens the popup");
        assert_eq!(h.app.ui.module, module, "{command} leaves the module as it is");
        assert_eq!(h.app.session.selection.ids.len(), 3, "and the selection");
        h.request("ui.dialog.cancel", json!({}), T);
        h.step();
    }
    assert_eq!(h.app.session.selection.ids.len(), 3, "Cancel leaves the selection");
    assert!(has(&h, "button:exportNewPreset") || h.app.ui.dialog.is_none());
}

#[test]
fn the_popup_opens_like_you_never_left() {
    let mut h = demo();
    select(&mut h, 2);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, dir, .. }) = &mut h.app.ui.dialog {
        opts.quality = 61;
        opts.naming = "{text:Couple}-{seq:4}".into();
        opts.texts.insert("Couple".into(), "Smith-Jones".into());
        opts.start_number = 17;
        *dir = "/kept".into();
    }
    h.step();
    h.step();
    h.request("ui.dialog.cancel", json!({}), T);
    h.step();
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    let Some(Dialog::Export { opts, dir, .. }) = &h.app.ui.dialog else { panic!("no popup") };
    assert_eq!(opts.quality, 61, "the settings come back after Cancel");
    assert_eq!((opts.start_number, opts.texts.get("Couple").map(String::as_str)), (17, Some("Smith-Jones")));
    assert_eq!(dir, "/kept");
    // and after a restart: the memory is saved with the app's settings
    let saved = serde_json::to_value(&h.app.ui.settings).unwrap();
    let back: crate::state::AppSettings = serde_json::from_value(saved).unwrap();
    assert_eq!(back.export_popup.draft.as_ref().and_then(|d| d["quality"].as_u64()), Some(61));
    // settings saved before the popup existed have no memory and open as before
    let old: crate::state::AppSettings = serde_json::from_value(json!({"askBeforeDelete": true})).unwrap();
    assert_eq!(old.export_popup, Default::default());
}

#[test]
fn a_loaded_preset_shows_changed_and_update_preset_saves_it() {
    let mut h = demo();
    select(&mut h, 1);
    save_preset(&mut h, "Client full size", json!({"format": "jpeg", "quality": 90, "longEdge": 0}));
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    let name = "Client full size";
    {
        let mut dlg = h.app.ui.dialog.take();
        let Some(Dialog::Export { opts, full_size, resize, limit_kb, dir, preset_name, .. }) = &mut dlg else { panic!("no popup") };
        let mut f = crate::panels::dialogs::ExportForm { opts, full_size, resize, preset_name, limit_kb, dir };
        crate::export_popup::load_preset(&mut h.app, name, &mut f);
        assert_eq!(f.opts.quality, 90);
        h.app.ui.dialog = dlg;
    }
    h.step();
    assert!(
        !h.app.widgets.iter().any(|(w, _)| w == "button:exportUpdatePreset"),
        "unchanged: no Update Preset: {:?}",
        crate::export_popup::why_changed(&mut h.app)
    );
    if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.quality = 85;
    }
    h.step();
    assert!(has(&h, "button:exportUpdatePreset"), "changed: Update Preset is there");
    let r = h.request("ui.clickWidget", json!({"id": "button:exportUpdatePreset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let saved = h.app.session.export_presets.iter().find(|p| p.name == name).unwrap();
    assert_eq!(saved.params["quality"], 85, "the change is saved into the preset");
    assert!(!has(&h, "button:exportUpdatePreset"), "and the mark goes away");
    // typing the couple's names or the start number never marks a preset as changed
    if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.texts.insert("Couple".into(), "X".into());
        opts.start_number = 9;
    }
    h.step();
    assert!(!has(&h, "button:exportUpdatePreset"));
}

#[test]
fn two_ticked_presets_export_three_photos_in_one_press() {
    let mut h = demo();
    let seen = capture(&mut h);
    select(&mut h, 3);
    save_preset(&mut h, "Full", json!({"format": "jpeg", "quality": 80, "longEdge": 64, "subfolder": "Full"}));
    save_preset(&mut h, "Web", json!({"format": "png", "longEdge": 48, "subfolder": "Web"}));
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *dir = "/lc-popup-out".into();
    }
    h.app.ui.settings.export_popup.ticked = vec!["Full".into(), "Web".into()];
    h.app.ui.settings.export_popup.loaded = "Full".into();
    assert_eq!(crate::export_popup::confirm_label(&mut h.app), "Export 3 × 2");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish(&mut h);
    let files = seen.lock().unwrap().clone();
    assert!(h.app.last_export_result.is_some(), "{:?}", h.app.last_export_result);
    let jpg = files.iter().filter(|(n, _)| n.ends_with(".jpg")).count();
    let png = files.iter().filter(|(n, _)| n.ends_with(".png")).count();
    assert_eq!((jpg, png), (3, 3), "each photo twice, once per preset: {:?}", files.iter().map(|f| &f.0).collect::<Vec<_>>());
    assert_eq!(h.app.session.selection.ids.len(), 3, "the selection is as it was");
}

#[test]
fn another_export_running_makes_the_button_add_to_queue() {
    let mut h = demo();
    let _seen = capture(&mut h);
    h.app.services.write_shared = Some(Arc::new(|_: &str, _: &[u8]| {
        std::thread::sleep(Duration::from_millis(150));
        Ok(())
    }));
    select(&mut h, 3);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *full_size = false;
        *resize = lcc_engine::export::Resize::long_edge(48);
        *dir = "/lc-popup-q".into();
    }
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(h.app.export.is_some());
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    assert_eq!(crate::export_popup::confirm_label(&mut h.app), "Add to queue");
    h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(h.app.export_queue.len(), 1, "waits its turn");
    finish(&mut h);
}

/// What differs between two runs' files, sorted by name: empty when they are the same. A failure that shows only on
/// another machine has to say enough by itself: which file, where in it, and which pixels.
fn differences(direct: &[(String, Vec<u8>)], popup: &[(String, Vec<u8>)]) -> String {
    let names = |v: &[(String, Vec<u8>)]| v.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
    if names(direct) != names(popup) {
        return format!("file names: {:?} from app.export, {:?} from the popup", names(direct), names(popup));
    }
    let mut out = Vec::new();
    for ((name, a), (_, b)) in direct.iter().zip(popup) {
        if a == b {
            continue;
        }
        let at = a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
        let apart: Vec<_> = a.iter().zip(b).enumerate().filter(|(_, (x, y))| x != y).map(|(i, _)| i).collect();
        let last = apart.last().copied().unwrap_or(at);
        // a few bytes from each, to tell a header or a date from picture data
        let around = |v: &[u8]| v.get(at.saturating_sub(8)..v.len().min(at.saturating_add(8))).unwrap_or_default().escape_ascii().to_string();
        let mut line = format!(
            "{name}: {} and {} bytes, first differing at {at} ({} positions differ, the last at {last}; around the first: \"{}\" from app.export, \"{}\" from the popup)",
            a.len(),
            b.len(),
            apart.len(),
            around(a),
            around(b)
        );
        match (image::load_from_memory(a), image::load_from_memory(b)) {
            (Ok(a), Ok(b)) => {
                let (a, b) = (a.to_rgb8(), b.to_rgb8());
                if a.dimensions() != b.dimensions() {
                    line += &format!("; {:?} and {:?} pixels", a.dimensions(), b.dimensions());
                } else {
                    let changed: Vec<_> = a.enumerate_pixels().zip(b.pixels()).filter(|((_, _, p), q)| p != q).collect();
                    line += &format!("; {} decoded pixels differ", changed.len());
                    if let Some(((x, y, p), q)) = changed.first() {
                        line += &format!(", the first at ({x}, {y}): {:?} from app.export, {:?} from the popup", p.0, q.0);
                    }
                }
            }
            _ => line += "; not both decodable",
        }
        out.push(line);
    }
    out.join("\n")
}

#[test]
fn a_difference_between_two_runs_is_described_by_file_byte_and_pixel() {
    let png = |changed: bool| {
        let img = image::RgbImage::from_fn(4, 3, |x, y| if changed && (x, y) == (2, 1) { image::Rgb([9, 8, 7]) } else { image::Rgb([1, 2, 3]) });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    };
    let (same, other) = (png(false), png(true));
    let run = |b: &[u8]| vec![("a.png".to_string(), same.clone()), ("b.png".to_string(), b.to_vec())];
    assert_eq!(differences(&run(&same), &run(&same)), "");
    let report = differences(&run(&same), &run(&other));
    let at = same.iter().zip(&other).position(|(x, y)| x != y).unwrap();
    let apart = same.iter().zip(&other).filter(|(x, y)| x != y).count();
    assert!(
        report.starts_with(&format!("b.png: {} and {} bytes, first differing at {at} ({apart} positions differ, ", same.len(), other.len())),
        "{report}"
    );
    assert!(report.ends_with("; 1 decoded pixels differ, the first at (2, 1): [1, 2, 3] from app.export, [9, 8, 7] from the popup"), "{report}");
    // bytes that differ without changing a pixel: one added after the picture's end
    let longer = [&same[..], b"!"].concat();
    let report = differences(&run(&same), &run(&longer));
    let n = same.len();
    let tail = same[n - 8..].escape_ascii().to_string();
    assert_eq!(
        report,
        format!(
            "b.png: {n} and {} bytes, first differing at {n} (0 positions differ, the last at {n}; around the first: \"{tail}\" from app.export, \"{tail}!\" from the popup); 0 decoded pixels differ",
            n + 1
        )
    );
    assert!(differences(&run(&same), &run(&same)[..1]).starts_with("file names:"));
}

/// The same settings give the same files and names through the popup as through `app.export`.
#[test]
fn the_popup_writes_what_the_export_command_writes() {
    let mut h = demo();
    let seen = capture(&mut h);
    select(&mut h, 3);
    let params = json!({"format": "jpeg", "quality": 77, "longEdge": 72, "colorSpace": "srgb", "sharpen": "screen", "naming": "{name}-{seq:3}", "destinationMode": "specificFolder", "dir": "/lc-same", "background": true});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": params}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish(&mut h);
    let mut direct = std::mem::take(&mut *seen.lock().unwrap());
    // through the popup: open it, load the same settings, press Export
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, full_size, resize, limit_kb, dir, preset_name, .. }) = &mut h.app.ui.dialog {
        let f = crate::panels::dialogs::ExportForm { opts, full_size, resize, preset_name, limit_kb, dir };
        let p = lcc_engine::export::ExportOptions::from_json(&params);
        *f.full_size = p.resize.is_none();
        *f.resize = p.resize.unwrap_or_default();
        *f.dir = "/lc-same".into();
        *f.opts = p;
    }
    h.app.ui.settings.export_popup.ticked.clear();
    h.request("ui.dialog.confirm", json!({}), T);
    finish(&mut h);
    let mut popup = std::mem::take(&mut *seen.lock().unwrap());
    direct.sort();
    popup.sort();
    assert_eq!(direct.len(), 3);
    let differ = differences(&direct, &popup);
    assert!(differ.is_empty(), "same names, same bytes:\n{differ}");
}

#[test]
fn the_rename_box_comes_back_as_it_was_last_used() {
    let mut h = demo();
    select(&mut h, 3);
    h.request("engine.execute", json!({"command": "dialog.rename", "params": {}}), T);
    h.step();
    if let Some(Dialog::Rename { template, start, texts }) = &mut h.app.ui.dialog {
        *template = "{text:Couple}-{seq:4}".into();
        *start = 17;
        texts.insert("Couple".into(), "Smith-Jones".into());
    } else {
        panic!("no Rename dialog");
    }
    h.step();
    h.step();
    h.request("ui.dialog.cancel", json!({}), T);
    h.step();
    h.request("engine.execute", json!({"command": "dialog.rename", "params": {}}), T);
    let Some(Dialog::Rename { template, start, texts }) = &h.app.ui.dialog else { panic!("no Rename dialog") };
    assert_eq!((template.as_str(), *start), ("{text:Couple}-{seq:4}", 17));
    assert_eq!(texts.get("Couple").map(String::as_str), Some("Smith-Jones"));
    // saved with the library, so a restart brings it back too
    assert_eq!(h.app.session.naming_memory.get("rename").map(|m| m.start), Some(17));
}

#[test]
fn old_modules_and_ids_still_resolve() {
    let mut h = demo();
    h.app.ui.settings.compact_layout = true;
    // a session saved on the Export tab opens in the module it came from
    h.app.ui.module = crate::module::ModuleId::Export;
    h.step();
    h.step();
    assert_ne!(h.app.ui.module, crate::module::ModuleId::Export);
    assert!(crate::module::ModuleId::parse("export").is_some(), "the name still parses");
}

/// Real files: three demo photos, two presets ticked, one press. Files land in a temp folder that
/// goes when the test ends.
#[test]
fn two_ticked_presets_write_real_files() {
    let mut h = demo();
    let out = lcc_testkit::TempDir::new("cf-export-popup-real");
    let dir = out.to_string_lossy().to_string();
    // (the test app has no writer of its own: this one puts the files on disk)
    h.app.services.write_shared = Some(Arc::new(|path: &str, bytes: &[u8]| {
        if let Some(parent) = std::path::Path::new(path).parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }));
    select(&mut h, 3);
    save_preset(&mut h, "Full", json!({"format": "jpeg", "quality": 80, "longEdge": 600, "subfolder": "Full"}));
    save_preset(&mut h, "Web", json!({"format": "png", "longEdge": 300, "subfolder": "Web"}));
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, dir: d, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *d = dir.clone();
    }
    h.app.ui.settings.export_popup.ticked = vec!["Full".into(), "Web".into()];
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish(&mut h);
    let count = |sub: &str, ext: &str| {
        std::fs::read_dir(out.join(sub)).map(|d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == ext)).count()).unwrap_or(0)
    };
    assert_eq!((count("Full", "jpg"), count("Web", "png")), (3, 3), "three of each, in each preset's folder");
}

/// Real files: two target names already exist, so the Rename window counts them, offers "Start at N",
/// and pressing it sets the start number so no name is in use.
#[test]
fn rename_offers_the_first_free_start_number_for_real_files() {
    let dir = lcc_testkit::TempDir::new("cf-rename-free-start");
    let jpeg = |name: &str| {
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgb8(32, 24).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().to_string()
    };
    let paths: Vec<String> = (1..=4).map(|i| jpeg(&format!("IMG_{i:04}.jpg"))).collect();
    jpeg("Trip-0002.jpg");
    jpeg("Trip-0003.jpg");
    let mut h = demo();
    h.app.session.execute("library.import", &json!({"paths": paths})).unwrap();
    h.settle(T);
    h.app.session.execute("library.source", &json!({"kind": "all"})).unwrap();
    let ids: Vec<u64> = h
        .app
        .session
        .visible_cloned()
        .iter()
        .filter(|p| h.app.session.catalog.photo(**p).is_some_and(|ph| ph.file_name.starts_with("IMG_")))
        .map(|p| p.0)
        .collect();
    assert_eq!(ids.len(), 4);
    select_ids(&mut h, &ids);
    h.request("engine.execute", json!({"command": "dialog.rename", "params": {"template": "Trip-{seq:4}"}}), T);
    h.settle(T);
    assert!(has(&h, "button:renameStartAtFree"), "the key shows when names are in use and a free start exists");
    let r = h.request("ui.clickWidget", json!({"id": "button:renameStartAtFree"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // (a new summary is planned once the start number has stayed put for a moment)
    let t0 = std::time::Instant::now();
    h.step_until(T, |_| t0.elapsed() > Duration::from_millis(800));
    h.settle(T);
    let Some(Dialog::Rename { start, .. }) = &h.app.ui.dialog else { panic!("no Rename dialog") };
    assert_eq!(*start, 4, "names 2 and 3 are taken, so four photos start at 4");
    assert!(!has(&h, "button:renameStartAtFree"), "nothing is in use any more");
}

/// The popup shows "Next to the originals" and two presets are ticked, one of them without a
/// `destinationMode`: both write next to the originals.
#[test]
fn ticked_presets_without_a_destination_follow_the_popups_next_to_the_originals() {
    let dir = lcc_testkit::TempDir::new("cf-ticked-next-to-originals");
    let paths: Vec<String> = (1..=2)
        .map(|i| {
            let mut bytes = Vec::new();
            image::DynamicImage::new_rgb8(32, 24).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg).unwrap();
            let path = dir.join(format!("IMG_{i:04}.jpg"));
            std::fs::write(&path, bytes).unwrap();
            path.to_string_lossy().to_string()
        })
        .collect();
    let mut h = demo();
    h.app.session.execute("library.import", &json!({"paths": paths})).unwrap();
    h.settle(T);
    h.app.session.execute("library.source", &json!({"kind": "all"})).unwrap();
    let ids: Vec<u64> = h
        .app
        .session
        .visible_cloned()
        .iter()
        .filter(|p| h.app.session.catalog.photo(**p).is_some_and(|ph| ph.file_name.starts_with("IMG_")))
        .map(|p| p.0)
        .collect();
    assert_eq!(ids.len(), 2);
    select_ids(&mut h, &ids);
    // (the files are small stand-ins: no decoder is wired into the test app)
    h.app.session.media.file_loader = Some(Arc::new(|_, _, _| Ok((lcc_raster::Rgb32f::new(48, 32), Default::default()))));
    let written: Arc<Mutex<Vec<String>>> = Default::default();
    let out = written.clone();
    h.app.services.write_shared = Some(Arc::new(move |path: &str, _bytes: &[u8]| {
        out.lock().unwrap().push(path.to_string());
        Ok(())
    }));
    // one preset names no destination at all, the other says where it goes (the originals' folder too)
    save_preset(&mut h, "Plain", json!({"format": "jpeg", "quality": 80, "longEdge": 300}));
    save_preset(&mut h, "Same", json!({"format": "png", "longEdge": 200, "destinationMode": "sameAsOriginal"}));
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SameAsOriginal;
    }
    h.app.ui.settings.export_popup.ticked = vec!["Plain".into(), "Same".into()];
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish(&mut h);
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    let home = norm(&dir.to_string_lossy());
    let files = written.lock().unwrap().clone();
    assert_eq!(files.len(), 4, "two photos, two presets: {files:?}");
    for f in &files {
        assert!(norm(f).starts_with(&home), "{f} is written next to the originals in {home}");
    }
}

#[test]
fn a_ticked_preset_with_its_own_folder_keeps_it() {
    let dir = lcc_testkit::TempDir::new("cf-ticked-own-folder");
    let own = lcc_testkit::TempDir::new("cf-ticked-own-folder-target");
    let paths: Vec<String> = (1..=2)
        .map(|i| {
            let mut bytes = Vec::new();
            image::DynamicImage::new_rgb8(32, 24).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg).unwrap();
            let path = dir.join(format!("IMG_{i:04}.jpg"));
            std::fs::write(&path, bytes).unwrap();
            path.to_string_lossy().to_string()
        })
        .collect();
    let mut h = demo();
    h.app.session.execute("library.import", &json!({"paths": paths})).unwrap();
    h.settle(T);
    h.app.session.execute("library.source", &json!({"kind": "all"})).unwrap();
    let ids: Vec<u64> = h
        .app
        .session
        .visible_cloned()
        .iter()
        .filter(|p| h.app.session.catalog.photo(**p).is_some_and(|ph| ph.file_name.starts_with("IMG_")))
        .map(|p| p.0)
        .collect();
    assert_eq!(ids.len(), 2);
    select_ids(&mut h, &ids);
    // (the files are small stand-ins: no decoder is wired into the test app)
    h.app.session.media.file_loader = Some(Arc::new(|_, _, _| Ok((lcc_raster::Rgb32f::new(48, 32), Default::default()))));
    let written: Arc<Mutex<Vec<String>>> = Default::default();
    let out = written.clone();
    h.app.services.write_shared = Some(Arc::new(move |path: &str, _bytes: &[u8]| {
        out.lock().unwrap().push(path.to_string());
        Ok(())
    }));
    // one preset holds its own folder and no destination mode, the other names neither
    save_preset(&mut h, "Own", json!({"format": "png", "longEdge": 200, "dir": own.to_string_lossy()}));
    save_preset(&mut h, "Plain", json!({"format": "jpeg", "quality": 80, "longEdge": 300}));
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SameAsOriginal;
    }
    h.app.ui.settings.export_popup.ticked = vec!["Own".into(), "Plain".into()];
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish(&mut h);
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    let home = norm(&dir.to_string_lossy());
    let theirs = norm(&own.to_string_lossy());
    let files = written.lock().unwrap().clone();
    assert_eq!(files.len(), 4, "two photos, two presets: {files:?}");
    for f in &files {
        let want = if norm(f).ends_with(".png") { &theirs } else { &home };
        assert!(norm(f).starts_with(want.as_str()), "{f} is written into {want}");
    }
    assert_eq!(files.iter().filter(|f| norm(f).ends_with(".png")).count(), 2, "{files:?}");
}

/// "Save as new preset" under a name that is taken (whatever its case) asks Replace or Cancel
/// beside the list instead of replacing the preset.
#[test]
fn a_taken_preset_name_asks_before_it_is_replaced() {
    let quality = |h: &Headless| h.app.session.export_params(&json!({"preset": "Mine"})).unwrap()["quality"].as_u64();
    for replace in [false, true] {
        let mut h = demo();
        select(&mut h, 1);
        save_preset(&mut h, "Mine", json!({"format": "jpeg", "quality": 50}));
        h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
        h.step();
        if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
            opts.quality = 90;
        }
        // New Preset, then the name typed in the list (a name that is taken, in another case)
        let r = h.request("ui.clickWidget", json!({"id": "button:exportNewPreset"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..4 {
            h.step();
        }
        assert!(has(&h, "field:exportPresetNew"), "the name row is open");
        let r = h.request("ui.clickWidget", json!({"id": "field:exportPresetNew"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let r = h.request("ui.text", json!({"text": "mine"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let r = h.request("ui.key", json!({"key": "Enter"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..4 {
            h.step();
        }
        assert!(has(&h, "button:exportReplaceYes") && has(&h, "button:exportReplaceNo"), "it asks");
        assert_eq!(quality(&h), Some(50), "nothing is replaced before the answer");
        let id = if replace { "button:exportReplaceYes" } else { "button:exportReplaceNo" };
        let r = h.request("ui.clickWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..4 {
            h.step();
        }
        assert!(!has(&h, "button:exportReplaceYes") && !has(&h, "button:exportReplaceNo"), "the question is gone");
        assert_eq!(quality(&h), Some(if replace { 90 } else { 50 }), "replace={replace}");
        assert_eq!(h.app.session.export_presets.iter().filter(|p| p.name.eq_ignore_ascii_case("mine")).count(), 1, "one preset of that name");
    }
}

/// A built-in preset cannot be replaced, so its name is refused at once and the field stays open.
#[test]
fn a_built_in_preset_name_is_refused_and_the_field_stays() {
    let mut h = demo();
    select(&mut h, 1);
    let name = h.app.session.all_export_presets().into_iter().find(|(_, built_in)| *built_in).map(|(p, _)| p.name).unwrap();
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:exportNewPreset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    let r = h.request("ui.clickWidget", json!({"id": "field:exportPresetNew"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.text", json!({"text": name}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.key", json!({"key": "Enter"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    assert!(!has(&h, "button:exportReplaceYes"), "nothing to replace");
    assert_eq!(h.app.session.export_presets.len(), 0, "no preset is saved");
    assert!(has(&h, "field:exportPresetNew"), "another name can be typed");
}

/// With no preset of your own yet, "New Preset" still shows its name field, so the first can be saved.
#[test]
fn the_first_preset_can_be_named_and_saved() {
    let mut h = demo();
    select(&mut h, 1);
    assert!(h.app.session.export_presets.is_empty());
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:exportNewPreset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    assert!(has(&h, "field:exportPresetNew"), "the name field is shown");
    let r = h.request("ui.clickWidget", json!({"id": "field:exportPresetNew"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.text", json!({"text": "First"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.key", json!({"key": "Enter"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    assert_eq!(h.app.session.export_presets.len(), 1, "the preset is saved");
    assert_eq!(h.app.session.export_presets[0].name, "First");
    assert!(!has(&h, "field:exportPresetNew"), "the name field is gone");
}

fn select_ids(h: &mut Headless, ids: &[u64]) {
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), T);
}
