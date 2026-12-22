//! The Export dialog's custom metadata choice ([`crate::panels::export_metadata`]), driven as a person would: the
//! "Custom…" button and its window, the summary, the switches, Original, the remembered selection, presets, Export
//! with Previous, the Publish Service dialog, and what lands in the file. Synthetic photo and settings only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use lcc_engine::export::{ExportFormat as F, ExportOptions, MetadataFields, MetadataGroup as G, MetadataPolicy as M};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::export_metadata::{Place, window_selection};
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
/// Tall enough that the Export dialog's sections are on screen without scrolling.
const TALL: [f32; 2] = [1500.0, 1800.0];
const COPYRIGHT: &str = "© Sample Rights Holder";
/// The photo's other values: none may reach a file whose selection leaves their group out.
const MARKERS: [&str; 5] = ["CreatorMarker", "TitleMarker", "CaptionMarker", "KeywordMarker", "CityMarker"];

struct Env {
    _dir: lcc_testkit::TempDir,
    store: PathBuf,
    lib: PathBuf,
    out: PathBuf,
    photo: u64,
}

/// A session as the desktop app has it: an app store for the shared settings, and a library.
fn session(store: &Path, lib: &Path) -> lcc_engine::Session {
    let mut s = lcc_engine::Session::new().with_fs().with_app_store(store);
    s.open_library(lib, false).unwrap();
    s
}

/// A library with one synthetic photo carrying a copyright, a position and values of other groups.
fn env(tag: &str) -> Env {
    let dir = lcc_testkit::TempDir::new(&format!("lc-ui-custom-metadata-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (store, lib, out) = (dir.join("store"), dir.join("lib"), dir.join("out"));
    std::fs::create_dir_all(&out).unwrap();
    let mut s = session(&store, &lib);
    let src = dir.join("sample.png");
    let img = lcc_raster::Rgba8::from_fn(40, 30, |x, y| [(x * 5) as u8, (y * 7) as u8, 90, 255]);
    std::fs::write(&src, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let photo = r["imported"][0].as_u64().unwrap();
    let meta = json!({"ids": [photo], "copyright": COPYRIGHT, "creator": MARKERS[0], "title": MARKERS[1], "caption": MARKERS[2],
        "keywords": [MARKERS[3]], "city": MARKERS[4], "gps": [47.25, 8.5]});
    s.execute("photo.setMeta", &meta).unwrap();
    s.save_prefs().unwrap();
    s.persist().unwrap();
    Env { _dir: dir, store, lib, out, photo }
}

fn app(e: &Env, size: [f32; 2], scale: f32) -> Headless {
    let mut services = Services { png: None, ..Default::default() };
    services.write = Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string())));
    services.write_shared = Some(std::sync::Arc::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string())));
    let app = LccApp::new(session(&e.store, &e.lib), services);
    let mut h = Headless::new(app, size, scale);
    h.settle(SETTLE);
    h.app.run("library.select", json!({"ids": [e.photo]})).unwrap();
    h
}

/// The Export dialog, with Metadata open (and where to and the naming folded, so the rest is on screen).
fn open_export(h: &mut Headless) {
    for (k, open) in [("Location", false), ("Naming", false), ("FileSettings", true), ("Metadata", true)] {
        h.app.ui.group_open.insert(format!("export:{k}"), open);
    }
    let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
}

fn opts(h: &Headless) -> ExportOptions {
    match &h.app.ui.dialog {
        Some(Dialog::Export { opts, .. }) => opts.clone(),
        Some(Dialog::PublishService { opts, .. }) => opts.clone(),
        d => panic!("no Export dialog: {d:?}"),
    }
}

fn edit(h: &mut Headless, f: impl FnOnce(&mut ExportOptions)) {
    match &mut h.app.ui.dialog {
        Some(Dialog::Export { opts, .. }) => f(opts),
        Some(Dialog::PublishService { opts, .. }) => f(opts),
        d => panic!("no Export dialog: {d:?}"),
    }
    h.step();
    h.step();
}

/// What the dialog sends (`app.export` params, without the folder).
fn sent(h: &Headless) -> Value {
    match &h.app.ui.dialog {
        Some(Dialog::Export { opts, full_size, resize, limit_kb, .. }) => {
            crate::panels::dialogs::export_dialog_params(opts, *full_size, resize, *limit_kb)
        }
        Some(Dialog::PublishService { opts, full_size, resize, limit_kb, .. }) => {
            crate::panels::dialogs::export_dialog_params(opts, *full_size, resize, *limit_kb)
        }
        d => panic!("no Export dialog: {d:?}"),
    }
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn key(h: &mut Headless, k: &str) {
    let r = h.request("ui.key", json!({"key": k}), T);
    assert_eq!(r["ok"], true, "{k}: {r}");
    h.step();
    h.step();
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn painted(h: &Headless, text: &str) -> bool {
    h.painted_text().iter().any(|t| t.contains(text))
}

/// The painted texts that mention `about` (for a failure's message).
fn shown_about(h: &Headless, about: &str) -> Vec<String> {
    h.painted_text().into_iter().filter(|t| t.contains(about)).collect()
}

/// Scroll the dialog until `id` is on screen.
fn into_view(h: &mut Headless, id: &str) {
    for _ in 0..40 {
        h.settle(T);
        let screen = h.view.ctx.content_rect();
        // (clear of a bar along the bottom, as the Export screen has)
        let room = egui::Rect::from_min_max(screen.min, egui::pos2(screen.right(), screen.bottom() - 80.0));
        if has(h, id) && room.contains_rect(rect(h, id)) {
            return;
        }
        // (the pointer over a section heading in view: the settings' own scroll area)
        let over =
            h.app.widgets.iter().find(|(w, r)| w.starts_with("section:export") && r.top() > 80.0 && room.contains_rect(*r)).map(|(w, _)| w.clone());
        h.request("ui.hoverWidget", json!({"id": over.unwrap_or_else(|| "dialog:window".into())}), T);
        h.request("ui.scroll", json!({"dy": -120.0}), T);
        h.step();
        h.step();
    }
    let r = h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    panic!(
        "{id} never came into view: {r:?} in {:?}; sections {:?}",
        h.view.ctx.content_rect(),
        h.app.widgets.iter().filter(|(w, _)| w.starts_with("section:export") || w.starts_with("dialog:")).collect::<Vec<_>>()
    );
}

fn window_open(h: &Headless) -> bool {
    has(h, "dialog:exportCustomMetadata")
}

fn keys(f: &MetadataFields) -> Vec<String> {
    f.to_json().as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

/// The groups the window at `place` has ticked.
fn ticked(h: &Headless, place: Place) -> Vec<String> {
    keys(&window_selection(&h.view.ctx, place).expect("the window is open"))
}

fn choice_keys(m: M, format: F, location: bool, person: bool) -> Vec<String> {
    keys(&MetadataFields { groups: G::of_choice(m, format, location, person), unknown: Vec::new() })
}

/// None, then these boxes.
fn tick_only(h: &mut Headless, groups: &[&str]) {
    click(h, "button:exportCustomNone");
    for g in groups {
        click(h, &format!("check:exportCustom-{g}"));
    }
}

/// Export the dialog's photo into `out` (emptied first) and wait for it: the files written.
fn export_now(h: &mut Headless, out: &Path) -> Vec<PathBuf> {
    clear(out);
    if let Some(Dialog::Export { opts, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *dir = out.to_string_lossy().into_owned();
    }
    h.step();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    h.settle(T);
    files(out)
}

fn clear(dir: &Path) {
    for f in files(dir) {
        std::fs::remove_file(f).unwrap();
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_file()).collect();
    v.sort();
    v
}

/// Every file of the settings: the app store's, and the library's own settings.
fn settings_files(e: &Env) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&e.store, &mut out);
    if let Ok(b) = std::fs::read(e.lib.join("prefs.json")) {
        out.insert(e.lib.join("prefs.json"), b);
    }
    out
}

fn shared(e: &Env) -> Value {
    serde_json::from_slice(&std::fs::read(e.store.join("shared.json")).unwrap()).unwrap()
}

/// The fields of a file's metadata that hold something.
fn present(bytes: &[u8]) -> BTreeSet<String> {
    let m = serde_json::to_value(lcc_meta::extract(bytes)).unwrap();
    let empty = serde_json::to_value(lcc_meta::Metadata::default()).unwrap();
    m.as_object().unwrap().iter().filter(|(k, v)| empty.get(*k) != Some(*v)).map(|(k, _)| k.clone()).collect()
}

/// First opening, OK, Cancel, Esc, reopening for a change, and the keyboard: the window always opens from
/// "Custom…"; Cancel and Esc leave the choice, the switches and the selection as they were; OK takes the selection.
#[test]
fn custom_opens_the_window_and_only_ok_changes_the_choice() {
    let e = env("window");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    edit(&mut h, |o| {
        o.metadata = M::All;
        o.remove_location = true;
    });
    assert!(painted(&h, "Remove location info"));

    // first opening: the groups the current choice and switch write; Cancel changes nothing
    click(&mut h, "button:exportMetadata-5");
    assert!(window_open(&h), "Custom… opens the window");
    assert_eq!(ticked(&h, Place::Dialog), choice_keys(M::All, F::Jpeg, true, false));
    click(&mut h, "check:exportCustom-camera");
    click(&mut h, "button:exportCustomCancel");
    assert!(!window_open(&h));
    let o = opts(&h);
    assert_eq!((o.metadata, o.remove_location, o.remove_person_info), (M::All, true, false), "Cancel keeps the choice and switches");

    // Esc closes the window, not the dialog, and changes nothing
    click(&mut h, "button:exportMetadata-5");
    click(&mut h, "check:exportCustom-camera");
    key(&mut h, "Escape");
    assert!(!window_open(&h), "Esc closes the window");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Export { .. })), "and leaves the Export dialog open");
    assert_eq!((opts(&h).metadata, opts(&h).remove_location), (M::All, true));

    // OK: the selection is the choice, the summary names it, the switches are hidden and off
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps"]);
    click(&mut h, "button:exportCustomOk");
    assert!(!window_open(&h));
    let o = opts(&h);
    assert_eq!((o.metadata, keys(&o.metadata_fields), o.remove_location), (M::Custom, vec!["copyright".to_string(), "gps".into()], false));
    assert!(painted(&h, "Custom: Copyright, GPS position"), "{:?}", shown_about(&h, "Custom"));
    assert!(!painted(&h, "Remove location info"), "the switches are hidden under Custom");

    // reopening starts from the active selection; a change takes with OK
    click(&mut h, "button:exportMetadata-5");
    assert_eq!(ticked(&h, Place::Dialog), ["copyright", "gps"]);
    click(&mut h, "check:exportCustom-creator");
    click(&mut h, "button:exportCustomOk");
    assert_eq!(keys(&opts(&h).metadata_fields), ["copyright", "creator", "gps"]);

    // the keyboard: the first box has the focus, Space ticks it, Esc leaves the choice as it was
    click(&mut h, "button:exportMetadata-5");
    key(&mut h, "Space");
    assert_eq!(ticked(&h, Place::Dialog), ["creator", "gps"], "Space unticked the focused first box (Copyright)");
    key(&mut h, "Escape");
    assert_eq!(keys(&opts(&h).metadata_fields), ["copyright", "creator", "gps"]);

    // an empty selection reads as such; more than three groups are shortened, all of them in the tooltip
    click(&mut h, "button:exportMetadata-5");
    click(&mut h, "button:exportCustomNone");
    click(&mut h, "button:exportCustomOk");
    assert!(painted(&h, "Custom: no metadata"));
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "creator", "gps", "keywords", "rating"]);
    click(&mut h, "button:exportCustomOk");
    assert!(painted(&h, "Custom: Copyright, Creator name and 3 more"), "{:?}", shown_about(&h, "Custom"));
    let (_, full) = crate::panels::export_metadata::summary(&opts(&h).metadata_fields);
    assert_eq!(full, "Custom: Copyright, Creator name, GPS position, Keywords, Rating");
}

/// The window starts from the active custom selection, else the remembered one (kept after an export with All and
/// across a restart, in its own key of the store), else the current choice and switches.
#[test]
fn the_window_starts_from_the_active_then_the_remembered_then_the_current_choice() {
    let e = env("order");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    // nothing remembered: the current choice's groups (Copyright writes the creator and the app's name too)
    edit(&mut h, |o| o.metadata = M::Copyright);
    click(&mut h, "button:exportMetadata-5");
    assert_eq!(ticked(&h, Place::Dialog), choice_keys(M::Copyright, F::Jpeg, false, false));
    assert_eq!(ticked(&h, Place::Dialog), ["copyright", "creator", "software"]);
    tick_only(&mut h, &["copyright", "gps"]);
    click(&mut h, "button:exportCustomOk");

    // the active selection before the remembered one
    edit(&mut h, |o| o.metadata_fields = MetadataFields::of(&[G::Creator]));
    click(&mut h, "button:exportMetadata-5");
    assert_eq!(ticked(&h, Place::Dialog), ["creator"]);
    click(&mut h, "button:exportCustomCancel");

    // an export with All, then the window again: the remembered selection
    click(&mut h, "button:exportMetadata-0");
    assert_eq!(opts(&h).metadata, M::All);
    assert_eq!(export_now(&mut h, &e.out).len(), 1);
    assert_eq!(h.app.session.last_export.as_ref().unwrap()["metadata"], "all");
    open_export(&mut h);
    assert_eq!(opts(&h).metadata, M::All, "the dialog opens with the last export's choice");
    click(&mut h, "button:exportMetadata-5");
    assert_eq!(ticked(&h, Place::Dialog), ["copyright", "gps"], "the last selection OK took");
    click(&mut h, "button:exportCustomCancel");
    h.request("ui.dialog.cancel", json!({}), T);
    h.settle(T);

    // in its own key of the store, beside the last export (which has no selection: it was All)
    let v = shared(&e);
    assert_eq!(v["dialogs"]["other"]["exportMetadataFields"], json!({"metadataFields": ["copyright", "gps"]}), "{v}");
    assert!(v["lastExport"].get("metadataFields").is_none(), "{v}");

    // after a restart
    drop(h);
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    click(&mut h, "button:exportMetadata-5");
    assert_eq!(ticked(&h, Place::Dialog), ["copyright", "gps"]);
    click(&mut h, "button:exportCustomCancel");
    // the store keeps the key through another save (the code that reads and writes it is the one older builds have)
    h.app.run("dialog.remember", json!({"dialog": "anotherDialog", "choices": {"x": 1}})).unwrap();
    assert_eq!(shared(&e)["dialogs"]["other"]["exportMetadataFields"]["metadataFields"], json!(["copyright", "gps"]));

    // without a remembered selection, All with Remove Location starts without the position and the place names
    h.app.run("dialog.remember", json!({"dialog": "exportMetadataFields", "choices": null})).unwrap();
    edit(&mut h, |o| {
        o.metadata = M::All;
        o.remove_location = true;
    });
    click(&mut h, "button:exportMetadata-5");
    let t = ticked(&h, Place::Dialog);
    assert_eq!(t, choice_keys(M::All, F::Jpeg, true, false));
    assert!(!t.iter().any(|k| k == "gps" || k == "placeNames"), "{t:?}");
}

/// Under Custom the two switches are hidden and sent as off; All or No camera brings them back as they were. A
/// stored custom choice with a switch on is shown as the selection without those groups, so nothing hidden is in
/// effect.
#[test]
fn the_switches_are_hidden_sent_as_off_and_come_back() {
    let e = env("switches");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    edit(&mut h, |o| {
        o.metadata = M::All;
        o.remove_location = true;
        o.remove_person_info = true;
    });
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps", "placeNames", "personKeywords"]);
    click(&mut h, "button:exportCustomOk");
    let o = opts(&h);
    assert_eq!((o.remove_location, o.remove_person_info), (false, false));
    assert!(!painted(&h, "Remove location info") && !painted(&h, "Remove person info"));
    let p = sent(&h);
    assert!(p["removeLocation"] != json!(true) && p["removePersonInfo"] != json!(true), "sent as off: {p}");
    assert_eq!(p["metadataFields"], json!(["copyright", "gps", "placeNames", "personKeywords"]));

    // No camera in the same dialog: the switches as they were
    click(&mut h, "button:exportMetadata-1");
    let o = opts(&h);
    assert_eq!((o.metadata, o.remove_location, o.remove_person_info), (M::AllExceptCamera, true, true));
    assert!(painted(&h, "Remove location info"));
    h.request("ui.dialog.cancel", json!({}), T);
    h.settle(T);

    // stored by hand (or from the command line) with both switches on: the dialog shows what is in effect
    h.app.session.last_export = Some(json!({"format": "jpeg", "metadata": "custom",
        "metadataFields": ["copyright", "gps", "placeNames", "personKeywords"], "removeLocation": true, "removePersonInfo": true}));
    open_export(&mut h);
    let o = opts(&h);
    assert_eq!((keys(&o.metadata_fields), o.remove_location, o.remove_person_info), (vec!["copyright".to_string()], false, false));
    assert_eq!(sent(&h)["metadataFields"], json!(["copyright"]));
    assert!(sent(&h)["removeLocation"] != json!(true) && sent(&h)["removePersonInfo"] != json!(true));
    // and All gives the stored switches back
    click(&mut h, "button:exportMetadata-0");
    let o = opts(&h);
    assert_eq!((o.metadata, o.remove_location, o.remove_person_info), (M::All, true, true));
}

/// What the dialog sends is what the engine receives and keeps: the Export dialog's export (Export with Previous's
/// settings) and the Publish Service dialog's service.
#[test]
fn the_dialogs_send_what_the_engine_receives() {
    let e = env("sent");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps"]);
    click(&mut h, "button:exportCustomOk");
    let p = sent(&h);
    let dialog_opts = opts(&h);
    assert_eq!(export_now(&mut h, &e.out).len(), 1);
    let got = h.app.session.last_export.clone().unwrap();
    for k in ["metadata", "metadataFields", "removeLocation", "removePersonInfo"] {
        assert_eq!(got[k], p[k], "{k}: {got}");
    }
    assert_eq!(ExportOptions::from_params(&got).unwrap().metadata_fields, dialog_opts.metadata_fields);

    // the Publish Service dialog: the same panel, the same window
    let out = e.out.join("published");
    h.app
        .run("publish.createService", json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "metadata": "all"}}))
        .unwrap();
    h.app.ui.group_open.insert("export:Metadata".into(), true);
    h.request("engine.execute", json!({"command": "dialog.publishService", "params": {"service": "Disk"}}), T);
    h.settle(T);
    click(&mut h, "button:exportMetadata-5");
    assert_eq!(ticked(&h, Place::Publish), ["copyright", "gps"], "the remembered selection");
    click(&mut h, "check:exportCustom-creator");
    click(&mut h, "button:exportCustomOk");
    let p = sent(&h);
    h.request("ui.dialog.confirm", json!({}), T);
    h.settle(T);
    assert!(h.app.ui.dialog.is_none(), "{:?}", h.app.ui.dialog);
    let svc = h.app.run("publish.services", json!({})).unwrap()["services"][0].clone();
    for k in ["metadata", "metadataFields", "removeLocation", "removePersonInfo"] {
        assert_eq!(svc["export"][k], p[k], "{k}: {svc}");
    }
    assert_eq!(svc["export"]["metadataFields"], json!(["copyright", "creator", "gps"]));

    // a service stored with a switch on: the dialog shows and saves what is in effect
    let export = json!({"format": "jpeg", "metadata": "custom", "metadataFields": ["copyright", "gps", "personKeywords"], "removeLocation": true, "removePersonInfo": true});
    h.app.run("publish.updateService", json!({"service": "Disk", "export": export})).unwrap();
    h.request("engine.execute", json!({"command": "dialog.publishService", "params": {"service": "Disk"}}), T);
    h.settle(T);
    let o = opts(&h);
    assert_eq!((keys(&o.metadata_fields), o.remove_location, o.remove_person_info), (vec!["copyright".to_string()], false, false));
    h.request("ui.dialog.confirm", json!({}), T);
    h.settle(T);
    let svc = h.app.run("publish.services", json!({})).unwrap()["services"][0].clone();
    assert_eq!((svc["export"]["metadataFields"].clone(), svc["export"]["removeLocation"].clone()), (json!(["copyright"]), json!(false)), "{svc}");
}

/// A preset saved with a custom selection loads it back; Export with Previous writes the same selection.
#[test]
fn a_preset_keeps_the_selection_and_export_with_previous_repeats_it() {
    let e = env("preset");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps"]);
    click(&mut h, "button:exportCustomOk");
    if let Some(Dialog::Export { preset_name, .. }) = &mut h.app.ui.dialog {
        *preset_name = "Rights and position".into();
    }
    h.step();
    click(&mut h, "button:exportSavePreset");
    let saved = h.app.session.export_presets.iter().find(|p| p.name == "Rights and position").expect("saved").params.clone();
    assert_eq!((saved["metadata"].clone(), saved["metadataFields"].clone()), (json!("custom"), json!(["copyright", "gps"])), "{saved}");

    click(&mut h, "button:exportMetadata-0");
    assert_eq!(opts(&h).metadata, M::All);
    let user =
        h.app.widgets.iter().find(|(w, _)| w.starts_with("button:exportPreset-user-")).map(|(w, _)| w.clone()).expect("the preset in the list");
    click(&mut h, &user);
    let o = opts(&h);
    assert_eq!((o.metadata, keys(&o.metadata_fields)), (M::Custom, vec!["copyright".to_string(), "gps".into()]));
    assert!(painted(&h, "Custom: Copyright, GPS position"));

    let first = export_now(&mut h, &e.out);
    assert_eq!(first.len(), 1);
    let want: BTreeSet<String> = present(&std::fs::read(&first[0]).unwrap());
    clear(&e.out);
    let r = h.request("engine.execute", json!({"command": "app.exportPrevious", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    h.settle(T);
    let again = files(&e.out);
    assert_eq!(again.len(), 1);
    assert_eq!(present(&std::fs::read(&again[0]).unwrap()), want, "Export with Previous writes the same fields");
    assert!(want.contains("copyright") && want.contains("gps") && !want.contains("artist"), "{want:?}");
}

/// A group from a newer version is kept through the window and OK (never exported), and the window says so.
#[test]
fn an_unknown_group_survives_the_window() {
    let e = env("unknown");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    edit(&mut h, |o| {
        o.metadata = M::Custom;
        o.metadata_fields = MetadataFields::from_json(Some(&json!(["copyright", "futureGroup"])));
    });
    click(&mut h, "button:exportMetadata-5");
    assert!(painted(&h, "1 item from a newer version: kept, but not exported."), "{:?}", shown_about(&h, "Custom"));
    click(&mut h, "check:exportCustom-gps");
    click(&mut h, "button:exportCustomOk");
    assert_eq!(keys(&opts(&h).metadata_fields), ["copyright", "gps", "futureGroup"]);
    assert_eq!(sent(&h)["metadataFields"], json!(["copyright", "gps", "futureGroup"]));
    assert_eq!(shared(&e)["dialogs"]["other"]["exportMetadataFields"]["metadataFields"], json!(["copyright", "gps", "futureGroup"]));
}

/// Original files: "Custom…" is off; a custom choice kept while Original is picked says why and blocks the export,
/// never switching to another choice; another format makes it work again.
#[test]
fn original_blocks_custom_until_another_format() {
    let e = env("original");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    // Original with one of the five: Custom… is off
    edit(&mut h, |o| o.metadata = M::All);
    click(&mut h, "button:exportFormat-9");
    assert_eq!(opts(&h).format, F::Original);
    click(&mut h, "button:exportMetadata-5");
    assert!(!window_open(&h), "Custom… is off for Original files");
    click(&mut h, "button:exportFormat-0");

    // a custom choice, then Original: kept, explained, refused
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps"]);
    click(&mut h, "button:exportCustomOk");
    click(&mut h, "button:exportFormat-9");
    let o = opts(&h);
    assert_eq!((o.format, o.metadata, keys(&o.metadata_fields)), (F::Original, M::Custom, vec!["copyright".to_string(), "gps".into()]));
    assert!(has(&h, "label:exportCustomOriginal"), "the panel says why");
    click(&mut h, "button:exportMetadata-5");
    assert!(!window_open(&h));
    clear(&e.out);
    if let Some(Dialog::Export { opts, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *dir = e.out.to_string_lossy().into_owned();
    }
    h.step();
    // (Export, as a person clicks it: the dialog's own button keeps it open on an error)
    click(&mut h, "button:dialogOk");
    h.settle(T);
    assert!(h.app.export.is_none(), "no export runs");
    assert!(files(&e.out).is_empty(), "nothing written");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Export { .. })), "the dialog stays open with its choices");
    assert_eq!(opts(&h).metadata, M::Custom, "never switched to another choice");

    // JPEG again: Custom works
    click(&mut h, "button:exportFormat-0");
    assert!(!has(&h, "label:exportCustomOriginal"));
    assert_eq!(export_now(&mut h, &e.out).len(), 1);
}

/// Opening the dialog (on a stored custom choice with a switch on), the window, Cancel and closing write nothing.
#[test]
fn opening_and_closing_leaves_the_settings_files_as_they_were() {
    let e = env("untouched");
    let mut h = app(&e, TALL, 1.0);
    h.app.session.last_export = Some(json!({"format": "jpeg", "metadata": "custom", "metadataFields": ["copyright", "gps"], "removeLocation": true}));
    h.app.session.save_prefs().unwrap();
    for (k, open) in [("Location", false), ("Naming", false), ("FileSettings", true), ("Metadata", true)] {
        h.app.ui.group_open.insert(format!("export:{k}"), open);
    }
    h.settle(T);
    let before = settings_files(&e);
    assert!(before.keys().any(|p| p.ends_with("shared.json")), "{:?}", before.keys());
    open_export(&mut h);
    click(&mut h, "button:exportMetadata-5");
    click(&mut h, "check:exportCustom-keywords");
    click(&mut h, "button:exportCustomCancel");
    h.request("ui.dialog.cancel", json!({}), T);
    h.settle(T);
    open_export(&mut h);
    key(&mut h, "Escape");
    h.settle(T);
    assert!(h.app.ui.dialog.is_none());
    assert!(settings_files(&e) == before, "a settings file changed");
}

/// End to end: only Copyright and GPS position ticked in the window, a JPEG exported: exactly those fields, and
/// nothing of the photo's other values, nor the app's name.
#[test]
fn copyright_and_gps_ticked_in_the_window_write_exactly_those_fields() {
    let e = env("e2e");
    let mut h = app(&e, TALL, 1.0);
    open_export(&mut h);
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps"]);
    click(&mut h, "button:exportCustomOk");
    let written = export_now(&mut h, &e.out);
    assert_eq!(written.len(), 1);
    let bytes = std::fs::read(&written[0]).unwrap();
    let m = lcc_meta::extract(&bytes);
    assert_eq!(present(&bytes), BTreeSet::from(["copyright".to_string(), "gps".into()]), "{m:?}");
    assert_eq!(m.copyright.as_deref(), Some(COPYRIGHT));
    let gps = serde_json::to_value(m.gps).unwrap();
    let (lat, lon) = (gps["latitude"].as_f64().unwrap(), gps["longitude"].as_f64().unwrap());
    assert!((lat - 47.25).abs() < 1e-4 && (lon - 8.5).abs() < 1e-4, "{gps}");
    let text = String::from_utf8_lossy(&bytes);
    for marker in MARKERS.iter().chain([&lcc_brand::DISPLAY_NAME]) {
        assert!(!text.contains(marker), "{marker} is in the file");
    }
}

/// At 100 %, 150 % and 200 % and in a small window the window fits, OK and Cancel are reachable, and ticking boxes
/// never resizes it (the notes keep their room).
#[test]
fn the_window_fits_and_keeps_its_size() {
    for (size, scale) in [([1400.0, 1000.0], 1.0), ([900.0, 700.0], 1.5), ([560.0, 420.0], 2.0)] {
        let e = env(&format!("fit{}", (scale * 10.0) as u32));
        let mut h = app(&e, size, scale);
        for k in ["Location", "Naming", "FileSettings", "Sizing", "Sharpening", "Watermark", "PostProcessing", "Video"] {
            h.app.ui.group_open.insert(format!("export:{k}"), false);
        }
        h.app.ui.group_open.insert("export:Metadata".into(), true);
        let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        edit(&mut h, |o| o.format = F::Avif);
        into_view(&mut h, "button:exportMetadata-5");
        click(&mut h, "button:exportMetadata-5");
        assert!(window_open(&h), "{size:?} at {scale}");
        let screen = h.view.ctx.content_rect();
        let w = rect(&h, "dialog:exportCustomMetadata");
        assert!(screen.contains_rect(w), "{size:?} at {scale}: the window {w:?} fits {screen:?}");
        for b in ["button:exportCustomOk", "button:exportCustomCancel"] {
            assert!(w.contains_rect(rect(&h, b)), "{size:?} at {scale}: {b} is in the window");
        }
        // (the boxes in view of the window's body, which scrolls when it is small)
        let footer = rect(&h, "button:exportCustomOk").top() - 24.0;
        for g in ["keywords", "placeNames", "creatorContact", "rating", "gps"] {
            let id = format!("check:exportCustom-{g}");
            if has(&h, &id) && rect(&h, &id).top() > w.top() + 40.0 && rect(&h, &id).bottom() < footer {
                click(&mut h, &format!("check:exportCustom-{g}"));
                assert_eq!(rect(&h, "dialog:exportCustomMetadata"), w, "{size:?} at {scale}: ticking {g} resized the window");
            }
        }
        for b in ["button:exportCustomNone", "button:exportCustomAll"] {
            click(&mut h, b);
            assert_eq!(rect(&h, "dialog:exportCustomMetadata"), w, "{size:?} at {scale}: {b} resized the window");
        }
        click(&mut h, "button:exportCustomOk");
        assert!(!window_open(&h) && opts(&h).metadata == M::Custom, "{size:?} at {scale}: OK is reachable and works");
    }
}

/// Every widget but the custom metadata window's and the passing messages over the app, and where it is.
fn behind_the_window(h: &Headless) -> BTreeMap<String, egui::Rect> {
    let of_the_window = |id: &str| id.contains("exportCustom") && !id.starts_with("label:exportCustomSummary");
    h.app
        .widgets
        .iter()
        .filter(|(id, _)| !of_the_window(id) && id != "dialog:title" && !id.starts_with("osd:"))
        .map(|(id, r)| (id.clone(), *r))
        .collect()
}

/// The export settings behind the window stay where they are while it is open and after it closes, at every width
/// and layout, in the Export dialog, the Export module and the Publish Service dialog. The window's narrower label
/// column must not reach the sections below Metadata.
#[test]
fn the_window_moves_nothing_behind_it() {
    let mut moved = Vec::new();
    for (layout, size, place) in [
        ("modern", [1400.0, 1800.0], Place::Dialog),
        ("modern", [480.0, 1800.0], Place::Dialog),
        ("modern", [1400.0, 1800.0], Place::Publish),
        ("classic", [1400.0, 1800.0], Place::Dialog),
        ("classic", [1400.0, 1800.0], Place::Module),
        ("classic", [1400.0, 1800.0], Place::Publish),
        ("compact", [1400.0, 1800.0], Place::Dialog),
        ("compact", [1400.0, 1800.0], Place::Module),
        ("compact", [1400.0, 1800.0], Place::Publish),
    ] {
        let at = format!("{layout} {place:?} {size:?}");
        let e = env(&format!("still-{layout}-{place:?}-{}", size[0] as u32));
        let mut h = app(&e, size, 1.0);
        h.app.ui.modern.enabled = layout == "modern";
        h.app.ui.settings.compact_layout = layout == "compact";
        for k in ["Location", "Naming", "FileSettings", "Sizing", "Sharpening"] {
            h.app.ui.group_open.insert(format!("export:{k}"), false);
        }
        for k in ["Metadata", "Watermark", "PostProcessing"] {
            h.app.ui.group_open.insert(format!("export:{k}"), true);
        }
        let (command, params) = match place {
            Place::Dialog => ("dialog.export", json!({})),
            Place::Module => ("module.export", json!({})),
            Place::Publish => {
                let out = e.out.join("published");
                h.app
                    .run(
                        "publish.createService",
                        json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "metadata": "all"}}),
                    )
                    .unwrap();
                ("dialog.publishService", json!({"service": "Disk"}))
            }
        };
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{at}: {r}");
        h.settle(T);
        into_view(&mut h, "button:exportMetadata-5");
        // (the pointer rests on the button in every reading)
        h.request("ui.hoverWidget", json!({"id": "button:exportMetadata-5"}), T);
        h.settle(T);
        let before = behind_the_window(&h);
        assert!(before.contains_key("check:exportWatermark"), "{at}: the section below Metadata is drawn");
        click(&mut h, "button:exportMetadata-5");
        h.settle(T);
        assert!(window_open(&h), "{at}");
        let during = behind_the_window(&h);
        click(&mut h, "button:exportCustomCancel");
        h.settle(T);
        assert!(!window_open(&h), "{at}");
        let after = behind_the_window(&h);
        for (when, now) in [("during", &during), ("after", &after)] {
            for (id, was) in &before {
                match now.get(id) {
                    Some(r) if r == was => {}
                    Some(r) => moved.push(format!("{at}, {when}: {id} moved by {:?}", r.min - was.min)),
                    None => moved.push(format!("{at}, {when}: {id} is gone")),
                }
            }
        }
    }
    assert!(moved.is_empty(), "{} moved:\n{}", moved.len(), moved.join("\n"));
}

/// Screenshots of the real UI with the synthetic photo, for the review (not a check): run with
/// `LCC_CUSTOM_METADATA_SHOTS=<folder>`.
#[test]
fn screenshots_for_review() {
    let Ok(dir) = std::env::var("LCC_CUSTOM_METADATA_SHOTS") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let save = |h: &mut Headless, name: &str| {
        let shot = h.snapshot(T);
        let [w, hgt] = shot.size;
        let img = lcc_raster::Rgba8 { width: w, height: hgt, data: shot.pixels.iter().map(|c| c.to_array()).collect() };
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    };
    let e = env("shots");
    let mut h = app(&e, [1400.0, 1000.0], 1.0);
    open_export(&mut h);
    // where to: asked at export (no folder shown)
    edit(&mut h, |o| o.destination_mode = lcc_engine::export::DestinationMode::ChooseLater);
    h.app.ui.group_open.insert("export:FileSettings".into(), false);
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps"]);
    save(&mut h, "2-window-jpeg.png");
    click(&mut h, "button:exportCustomOk");
    save(&mut h, "1-panel-custom.png");
    edit(&mut h, |o| o.format = F::Avif);
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps", "keywords", "placeNames", "rating"]);
    save(&mut h, "3-window-avif.png");
    click(&mut h, "button:exportCustomCancel");
    edit(&mut h, |o| o.format = F::Dng);
    click(&mut h, "button:exportMetadata-5");
    tick_only(&mut h, &["copyright", "gps", "developSettings"]);
    save(&mut h, "4-window-dng.png");
    click(&mut h, "button:exportCustomCancel");
    edit(&mut h, |o| o.format = F::Original);
    save(&mut h, "5-panel-original.png");
    edit(&mut h, |o| o.format = F::Jpeg);
    h.app.ui.language = crate::i18n::Locale::De;
    h.settle(T);
    click(&mut h, "button:exportMetadata-5");
    save(&mut h, "6-window-german.png");
    click(&mut h, "button:exportCustomCancel");
    h.app.ui.language = crate::i18n::Locale::En;
}

/// The dialog hides Image Sizing for DNG and originals and says size doesn't apply: it sends none, so a lossy DNG is
/// written at full size, not at the hidden 2048 px. A rendered format sends the size shown.
#[test]
fn the_dialog_sends_no_size_for_a_dng_or_an_original() {
    use lcc_engine::export::{DngCompression, Resize, SIZE_PARAMS};
    let resize = Resize::long_edge(2048);
    for format in [F::Dng, F::Original, F::Jpeg, F::RenderedDng] {
        let opts = ExportOptions { format, dng_compression: DngCompression::Lossy, ..Default::default() };
        let p = crate::panels::dialogs::export_dialog_params(&opts, false, &resize, 0);
        let sent: Vec<&str> = SIZE_PARAMS.iter().copied().filter(|k| p.get(*k).is_some()).collect();
        let read = ExportOptions::from_params(&p).unwrap().resize;
        if format.is_rendered() {
            assert_eq!(read, Some(resize), "{format:?}: {p}");
        } else {
            assert!(sent.is_empty(), "{format:?}: {p}");
            assert_eq!(read, None, "{format:?}");
        }
    }
}

/// OpenEXR writes the creator as `owner` when no copyright notice takes it: the window no longer says it can't hold the
/// creator, and says when it does.
#[test]
fn the_openexr_note_on_the_creator_says_what_is_written() {
    use crate::panels::export_metadata::notes;
    let creator = "OpenEXR holds the creator only for a photo with no copyright notice.";
    let alone = notes(F::Exr, &MetadataFields::of(&[G::Creator]));
    assert!(!alone.iter().any(|n| n.contains("can't hold") || n == creator), "{alone:?}");
    let both = notes(F::Exr, &MetadataFields::of(&[G::Creator, G::Copyright]));
    assert!(both.iter().any(|n| n == creator) && !both.iter().any(|n| n.contains("can't hold")), "{both:?}");
    assert!(!notes(F::Avif, &MetadataFields::of(&[G::Creator, G::Copyright])).iter().any(|n| n == creator));
}
