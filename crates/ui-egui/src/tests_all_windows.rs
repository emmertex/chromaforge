//! What holds for every window of the app (`docs/dialog-windows.md`). [`dialogs`] has one of each `Dialog`, and
//! `tests_dialogs::window_rows` and [`more_windows`] open the windows that aren't one.

use std::time::Duration;

use serde_json::{Value, json};

use crate::dialog_window::{Drawn, Kind, drawn};
use crate::headless::Headless;
use crate::state::Dialog;
use crate::theme::UiFontSize;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

/// One of each `Dialog`, by its `kind`, with what it would show in use. (The publish dialogs need a catalog on disk.)
fn samples() -> Vec<Value> {
    let export = serde_json::to_value(lcc_engine::export::ExportOptions::default()).unwrap();
    let resize = serde_json::to_value(lcc_engine::export::Resize::default()).unwrap();
    let folder = "/Users/me/Pictures/2026/Weddings/Anna and Robert, the long weekend by the lake";
    let groups = json!(["light", "color", "detail"]);
    let form = serde_json::to_value(crate::panels::publish::Form::default()).unwrap();
    let rules =
        json!({"match": "all", "rules": [{"field": "rating", "op": ">=", "value": 3}, {"field": "keywords", "op": "contains", "value": "lake"}]});
    let labels: Vec<Value> =
        ["Keeper", "The ones Anna asked for, to be printed and framed before the end of the year", "Later", "4", "5", "6", "7", "8", "9"]
            .iter()
            .map(|name| json!({"name": name, "photos": 1204, "color": null}))
            .collect();
    vec![
        json!({"kind": "printReview", "review": {"destination": "printer", "photos": 900, "pages": 450, "sheets": 900, "paperAreaMm2": 56_000_000,
            "wholeLibrary": true, "reduced": 12, "triggers": ["sheets", "photos", "pages", "paperArea"]}}),
        json!({"kind": "jobRefusal", "refusal": {"needed": 9_000_000_000u64, "granted": 2_000_000_000u64, "basis": "poolReducedByPressure",
            "holder": {"kind": "pressure"}, "advice": [{"kind": "fewerPhotos"}, {"kind": "smallerOutput"},
            {"kind": "useDisk", "scratchBytes": 9_000_000_000u64, "freeBytes": 90_000_000_000u64}, {"kind": "closeOtherApps"}]}}),
        json!({"kind": "publishService", "form": form, "opts": export, "full_size": true, "resize": resize, "limit_kb": 0, "was": {}}),
        json!({"kind": "publishRepublish", "service": "Studio Server", "name": "Anna and Robert", "photos": 240}),
        json!({"kind": "cropOverlays", "picked": ["thirds", "grid"]}),
        json!({"kind": "bookPrefs", "prefs": {}}),
        json!({"kind": "timelapse", "fps": 24, "size": "1080p", "fill": true, "hold": 1, "crossfade": 0, "prores": false, "quality": 80}),
        json!({"kind": "runPresets", "picked": []}),
        json!({"kind": "emailPhoto", "long_edge": 2048, "quality": 80}),
        json!({"kind": "lightroomResult", "summary": "Imported 1,204 photos and 38 collections.", "library": folder,
            "details": ["12 photos were not found", "3 smart collections use rules this app doesn't have"], "first": 1, "capture_one": false}),
        json!({"kind": "contactSheet", "options": {}}),
        json!({"kind": "newAlbum", "name": "Anna and Robert", "folder": false}),
        json!({"kind": "renameAlbum", "id": 1, "name": "Anna and Robert"}),
        json!({"kind": "textPrompt", "title": "New Folder in “Weddings”", "hint": "Folder name (created on disk)", "value": "", "command": "folder.create",
            "params": {}, "key": "name"}),
        json!({"kind": "captureTime", "mode": "shift", "time": "2026-06-20 14:00:00", "days": 0, "hours": 1, "minutes": 0, "zone": 0.0}),
        json!({"kind": "import", "opts": {"sources": [folder], "copy": true}}),
        json!({"kind": "labelNames", "names": ["Main", "Travel 2026", "Garden", "Deserts", "Night Sky"], "save_as": ""}),
        json!({"kind": "renamePhoto", "id": 1, "name": "DSC_0001.NEF"}),
        json!({"kind": "rename", "template": "{date}-{text:Event}-{seq:3}", "start": 1}),
        json!({"kind": "renamePerson", "from": "Anna", "to": "Anna B", "merge": true}),
        json!({"kind": "keywordTag", "editing": null, "name": "lake", "parent": null, "inside": false, "synonyms": "", "include_on_export": true,
            "export_containing": true, "export_synonyms": true, "person": false, "add_to_selected": true}),
        json!({"kind": "keywordSet", "replaces": null, "name": "Weddings", "slots": ["bride", "groom", "rings", "cake", "dance", "", "", "", ""]}),
        json!({"kind": "keywordCategories", "groups": [{"name": "Places", "included": true, "keywords": [{"path": "lake", "included": true}]}]}),
        json!({"kind": "moveKeyword", "keyword": "lake", "parent": "places"}),
        json!({"kind": "deleteKeyword", "keyword": "lake", "count": 12}),
        json!({"kind": "autoStack", "gap": 2.0}),
        json!({"kind": "advancedSearch"}),
        json!({"kind": "newSmartAlbum", "name": "Best"}),
        json!({"kind": "whatsNew"}),
        json!({"kind": "cull", "reject_below": 0.3, "pick_best": true, "burst_gap": 2.0, "similarity": 0.9}),
        json!({"kind": "faceMaintenance"}),
        json!({"kind": "qualityScanner", "scope": "visible", "accepted": 0.7, "rejected": 0.3, "apply_flags": true, "rescan": false,
            "weights": [1.0, 1.0, 1.0, 1.0], "face_aware": true, "auto_rate": true, "overwrite_metadata": false, "star_breaks": [0.2, 0.4, 0.6, 0.8, 0.9]}),
        json!({"kind": "denoiseModel", "info": {"kind": "unsupported", "name": "a model"}, "accepted": false}),
        json!({"kind": "faceModel", "path": folder, "info": {"name": "a model"}, "accepted": false}),
        json!({"kind": "systemInfo", "rows": [["Graphics", "a very long name of a graphics card with its driver and its version, 26.5.1"], ["Memory", "64 GB"]]}),
        json!({"kind": "dngValidation", "summary": "Checked 40 files: 1 is damaged.", "damaged": [folder], "unverifiable": [folder]}),
        json!({"kind": "update"}),
        json!({"kind": "allMetadata", "title": "DSC_0001.NEF", "rows": [], "search": ""}),
        json!({"kind": "smartRules", "id": null, "name": "Best of the lake", "rules": rules}),
        json!({"kind": "createPreset", "name": "Warm", "group": "User Presets"}),
        json!({"kind": "createPresetFolder", "name": "Weddings", "parent": null}),
        json!({"kind": "copySettings", "groups": groups}),
        json!({"kind": "syncSettings", "groups": groups, "controls": []}),
        json!({"kind": "syncCopies", "groups": groups}),
        json!({"kind": "syncSnapshots", "groups": groups}),
        json!({"kind": "updatePreset", "id": "warm", "name": "Warm", "groups": groups}),
        json!({"kind": "pasteSettings", "groups": groups}),
        json!({"kind": "export", "opts": export, "full_size": false, "resize": resize, "limit_kb": 0, "dir": folder}),
        json!({"kind": "enhance", "opts": {}}),
        json!({"kind": "merge", "opts": {"command": "merge.hdr"}}),
        json!({"kind": "pixelShiftOffer", "command": "merge.hdr"}),
        json!({"kind": "confirmDeleteSources", "id": 1, "count": 5}),
        json!({"kind": "settings", "tab": "general"}),
        json!({"kind": "chartProfile", "opts": {}}),
        json!({"kind": "samModel", "then": null}),
        json!({"kind": "aiModels"}),
        json!({"kind": "lightroomCatalog", "folder": folder, "catalog": null}),
        json!({"kind": "lightroomDestination", "catalog": format!("{folder}/Main.lrcat"), "library": "Main", "photos": 1200, "new_library": true,
            "name": "Main", "location": folder, "dont_ask": false, "generation": 0}),
        json!({"kind": "lightroomQuestion", "counting": false, "command": "library.importLightroom", "params": {},
            "question": {"question": "unfinished", "source": format!("{folder}/Main.lrcat"), "imports": [
                {"import": "00000000000000000000000000000001", "source": format!("{folder}/Main.lrcat"), "kind": "import", "state": "failed", "failure": "diskFull"},
                {"import": "00000000000000000000000000000002", "source": format!("{folder}/Weddings.lrcat"), "kind": "startOver", "state": "interrupted"}]}}),
        json!({"kind": "lightroomQuestion", "counting": false, "command": "library.importLightroom", "params": {},
            "question": {"question": "labels", "source": format!("{folder}/Main.lrcat"), "names": labels, "moreNames": 12, "morePhotos": 40,
                "useNames": true, "setName": "Main"},
            "review": {"colors": ["red", "red", null, "green", "green", "blue", "blue", "purple", "purple"], "picks": [null, null, null, null, null],
                "save_set": true, "set_name": "Main", "replace_set": false, "use_names": true, "generation": 0}}),
        json!({"kind": "lightroomQuestion", "counting": false, "command": "library.importLightroom", "params": {},
            "question": {"question": "discard", "import": "00000000000000000000000000000001", "source": format!("{folder}/Main.lrcat"),
                "counts": {"photosToRemove": 680000, "photosToRemoveChangedSince": 12000, "photosToRemoveGone": 3, "photosToRemoveLinked": 4000,
                    "photosToRestore": 5000, "photosKeptChangedSince": 600, "photosToRestoreGone": 2, "albumsToRemove": 120,
                    "albumsToRemoveWithOtherPhotos": 8, "albumsKept": 4, "albumsGone": 1, "stacksToRemove": 900, "stacksGone": 1,
                    "otherAlbumsHoldingRemoved": 14, "otherCopiesOfRemoved": 30, "otherStacksHoldingRemoved": 25}}}),
        json!({"kind": "lightroomStopped", "summary": "The import stopped: the drive is full.",
            "details": ["12,000 of 680,000 photos are imported.", "Free some room on the drive, then continue."],
            "goes_on": ["library.continueImport", {}], "rejected": null}),
        json!({"kind": "saveEffect", "name": "Soft skin", "group": "", "fields": ["texture", "clarity"], "amount": true, "brush": false}),
        json!({"kind": "manageEffects", "search": "", "selected": [], "rename": null, "confirm_delete": false, "new_group": ""}),
        json!({"kind": "presetsManager", "query": "", "confirm": null, "rename": null}),
        json!({"kind": "profileManager", "query": "", "confirm": null, "rename": null}),
        json!({"kind": "deleteEffects", "names": ["Soft skin", "Bright eyes"]}),
        json!({"kind": "genfillSend", "plan": "no plan is waiting"}),
        json!({"kind": "stopWaiting", "id": 1, "task": "Moving photos", "warning": "The files already copied stay where they are."}),
        json!({"kind": "vignettingCreateAnyway", "photo": 1, "reasons": "The frame isn't evenly lit."}),
        json!({"kind": "vignettingReplace", "photo": 1, "question": "This lens has a calibration at 35 mm, f/2 already. Replace it?"}),
        json!({"kind": "confirmDelete", "count": 12, "disk_files": 12}),
        json!({"kind": "confirmPurge", "count": 12, "all": true}),
        json!({"kind": "confirmRemoval", "mask": 0, "mode": "fill", "question": "Remove what is in Mask 1?"}),
        json!({"kind": "movePhotos", "ids": [1, 2], "folder": folder, "name": "the lake", "dont_ask": false, "library": 0}),
        json!({"kind": "moveFolder", "path": folder, "into": folder, "name": "Weddings", "into_name": "2026", "dont_ask": false}),
        json!({"kind": "deleteRejected", "count": 12, "recycle": true}),
        json!({"kind": "removeFolder", "path": folder, "name": "Weddings", "count": 1200, "disk": false}),
        json!({"kind": "synchronizeFolder", "path": folder, "name": "Weddings", "counts": null, "import_new": true, "remove_missing": false,
            "read_metadata": true}),
        json!({"kind": "about"}),
        json!({"kind": "shortcuts"}),
        json!({"kind": "viewOptions"}),
        json!({"kind": "newPhotoDefault"}),
        json!({"kind": "watermark", "wm": {}}),
    ]
}

/// Every dialog, with its `kind`.
pub(crate) fn dialogs() -> Vec<(String, Dialog)> {
    samples()
        .into_iter()
        .map(|v| {
            let kind = v["kind"].as_str().unwrap().to_string();
            let dialog = serde_json::from_value(v).unwrap_or_else(|e| panic!("{kind}: {e}"));
            (kind, dialog)
        })
        .collect()
}

/// The variants of `Dialog`, read from its source.
fn variants() -> Vec<String> {
    // (a Windows checkout may end its lines with CRLF)
    let source = include_str!("state.rs").replace("\r\n", "\n");
    let body = source.split("pub enum Dialog {").nth(1).unwrap().split("\n}\n").next().unwrap();
    let name = |l: &str| {
        let l = l.strip_prefix("    ")?;
        let end = l.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(l.len());
        (l.starts_with(|c: char| c.is_ascii_uppercase()) && end > 0).then(|| l[..1].to_lowercase() + &l[1..end])
    };
    body.lines().filter_map(name).collect()
}

#[test]
fn there_is_a_sample_of_every_dialog() {
    let (have, all) = (dialogs(), variants());
    assert!(all.len() > 70, "the variants are read from the source: {all:?}");
    let missing: Vec<_> = all.iter().filter(|v| !have.iter().any(|(k, _)| k == *v)).collect();
    assert!(missing.is_empty(), "a new Dialog needs a sample here, so the rules for windows are checked on it: {missing:?}");
}

/// Not a window in this layout: a full screen (Export only outside the Compact layout), or part of the panel (Masks in
/// the Compact layout).
pub(crate) fn no_window(name: &str, dense: bool) -> bool {
    match name {
        "import" | "the Export sheet" => true,
        "export" => !dense,
        "Masks" => dense,
        _ => false,
    }
}

pub(crate) fn app(size: [f32; 2], font: UiFontSize, dense: bool) -> Headless {
    app_on(None, size, font, dense)
}

/// [`app`] on a made-up computer, from the first frame.
pub(crate) fn app_on(machine: Option<Box<crate::example_machine::Machine>>, size: [f32; 2], font: UiFontSize, dense: bool) -> Headless {
    let mut session = lcc_engine::Session::with_demo();
    // no actions or editor presets that another test saved in the settings folder
    session.workflow = lcc_engine::cmd::actions::Workflow::in_dir(None);
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), size, 1.0);
    h.app.example_machine = machine;
    h.app.ui.settings.ui_font_size = font;
    h.app.ui.settings.compact_layout = dense;
    h.settle(T);
    h
}

/// The windows of `windows.json` that aren't opened here, and why.
pub(crate) const NOT_OPENED: [(&str, &str); 1] = [("Live View", "needs a connected camera; the user sizes it")];

thread_local! {
    /// Holds up the task that Upgrading and Opening your catalog are about, until it is dropped.
    pub(crate) static KEEP: std::cell::Cell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::Cell::new(None) };
}

/// The windows neither a `Dialog` nor in the survey of those that wait over the app.
pub(crate) fn more_windows() -> Vec<(&'static str, fn(&mut Headless))> {
    use crate::catalog_ui::CatalogDialog as C;
    use crate::panels::library_problem::LibraryProblem;
    fn masks(h: &mut Headless) {
        h.app.ui.view = crate::state::ViewMode::Detail;
        assert_eq!(h.request("engine.execute", json!({"command": "panel.masking"}), T)["ok"], true);
        h.app.run("mask.add", json!({"kind": "radial"})).unwrap();
    }
    // (these two windows close when the task of their name has ended)
    fn waiting(h: &mut Headless, label: &'static str) {
        // (its end is dropped with this test's thread)
        let (keep, ended) = std::sync::mpsc::channel::<()>();
        KEEP.set(Some(keep));
        let wait = move || {
            let _ = ended.recv();
        };
        crate::tasks::spawn(&mut h.app, label, crate::tasks::Row::None("keeps the window up"), wait, |_, _, _| {}).unwrap();
    }
    vec![
        ("Actions", |h| drop(h.app.run("panel.actions", json!({"show": true})).unwrap())),
        ("Edit Location", |h| {
            h.app.run("module.map", json!({})).unwrap();
            h.app.map.editor = Some(crate::map::LocationEditor {
                original: Some("Lake".into()),
                name: "Lake".into(),
                centre: lcc_geo::LatLon { lat: 48.0, lon: 11.0 },
                radius: 500.0,
                private: true,
                km: false,
                error: Some("There is a location of that name already; give this one another.".into()),
            });
        }),
        ("a catalog that couldn't be opened", |h| h.app.library_problem = Some(LibraryProblem::new("/nowhere", "unreadable"))),
        ("Upgrading your catalog", |h| {
            waiting(h, "Upgrade catalog");
            h.app.library_problem = Some(LibraryProblem { upgrading: true, ..LibraryProblem::new("/nowhere", "") });
        }),
        ("Opening your catalog", |h| {
            waiting(h, "Open catalog");
            h.app.library_problem = Some(LibraryProblem { opening: true, ..LibraryProblem::new("/nowhere", "") });
        }),
        ("Histogram", |h| {
            h.app.ui.view = crate::state::ViewMode::Detail;
            h.app.ui.right = crate::state::RightPanel::Edit;
            h.app.run("view.histogram.float", json!({"on": true})).unwrap();
        }),
        ("Masks", |h| {
            h.app.ui.settings.masks_detached = true;
            masks(h);
        }),
        ("Roles, none", |h| {
            masks(h);
            h.app.ui.roles_window = true;
        }),
        ("Roles", |h| {
            masks(h);
            h.app.ui.roles_window = true;
            h.settle(T);
            let p = json!({"role": "Bride", "person": "Anna Magdalena Wilhelmina Katharina of Weimar", "scope": {"ids": [1]}});
            h.app.run("people.setRole", p).unwrap();
            crate::panels::masking::forget_roles(&h.view.ctx);
        }),
        ("Welcome", |h| {
            let (parent, name) = ("/Users/me/Pictures".into(), "x".into());
            h.app.catalog_ui.dialog = Some(C::Welcome { parent, name, demo: false, updates: false, foreign: Vec::new() });
        }),
        ("Catalog Settings", |h| {
            let settings = h.app.run("catalog.settings", json!({})).unwrap_or_default();
            h.app.catalog_ui.dialog = Some(C::Settings { settings });
        }),
        ("Export as Catalog", |h| {
            let (parent, name, scope) = ("/Users/me/Pictures".into(), "x".into(), "all".into());
            h.app.catalog_ui.dialog = Some(C::ExportCatalog { parent, name, scope, originals: true, previews: true });
        }),
        ("Import from Another Catalog", |h| {
            let changed: Vec<Value> = (0..30).map(|i| json!({"fileName": format!("LC{i}.NEF"), "settingsDiffer": true})).collect();
            let plan = Ok(json!({"changed": changed}));
            h.app.catalog_ui.dialog = Some(C::ImportCatalog { path: "/Users/me/Pictures/Other".into(), plan, rule: "keep".into() });
        }),
        ("the XMP conflict", |h| {
            h.app.catalog_ui.dialog = Some(C::XmpConflict { command: "photo.saveMetadataToFile".into(), ids: vec![1], affected: 1 });
        }),
        ("Restore Catalog from Backup", |h| h.app.catalog_ui.dialog = Some(C::RestoreCatalog(backups()))),
        ("Metadata in Image Files", |h| h.app.catalog_ui.dialog = Some(C::EmbeddedSync(image_file_preview()))),
    ]
}

/// A preview of a synchronization with photos in every state, and every choice there is.
fn image_file_preview() -> crate::embedded_ui::Shown {
    let photos: Vec<Value> = (0..30)
        .map(|i| json!({"id": i, "state": "conflict", "changed": ["title", "keywords", "copyright"], "held": ["people", "gps"], "why": "both sides changed: say which one wins"}))
        .collect();
    let report = json!({
        "command": "photo.syncMetadataWithImageFiles", "preview": true, "total": 88, "done": 88, "cancelled": false, "ids": [1], "photos": photos,
        "counts": {"inSync": 11, "catalogNewer": 11, "fileNewer": 11, "conflict": 11, "unknown": 11, "unsupported": 11, "missing": 11, "unreadable": 11},
        "plan": {"write": 11, "read": 11, "left": 22, "differing": 44}, "truncated": false, "pending": 11,
    });
    crate::embedded_ui::Shown {
        command: "photo.syncMetadataWithImageFiles".into(),
        report: std::sync::Arc::new(report),
        overwrite: false,
        conflicts: "skip".into(),
        scope: Some("selection".into()),
    }
}

/// Thirty backups to choose from.
pub(crate) fn backups() -> crate::restore_ui::Chosen {
    crate::restore_ui::Chosen {
        folder: "/Users/me/Pictures/Backups".into(),
        backups: (0..30).map(|i| json!({"name": format!("backup {i}"), "path": "/nowhere"})).collect(),
        library: None,
        unusable: 0,
        why_unusable: String::new(),
        selected: 0,
        plan: None,
        keep_caches: true,
    }
}

/// Saved where `TEST_SHOTS` says, to look at (nowhere, normally).
fn shot(h: &mut Headless, name: &str) {
    let Some(dir) = lcc_brand::env_os("TEST_SHOTS") else { return };
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let img = h.snapshot(T);
    let [w, hh] = img.size;
    let raw: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
    let mut img = image::RgbaImage::from_raw(w as u32, hh as u32, raw).unwrap();
    let r = drawn(&h.view.ctx).iter().fold(egui::Rect::NOTHING, |all, w| all.union(w.rect)).expand(24.0);
    let (x, y) = (r.left().max(0.0) as u32, r.top().max(0.0) as u32);
    image::imageops::crop(&mut img, x, y, r.width() as u32, r.height() as u32)
        .to_image()
        .save(std::path::Path::new(&dir).join(format!("{name}.png")))
        .unwrap();
}

/// What a window did over 60 frames with the pointer moving over it.
fn watch(h: &mut Headless, name: &str, problems: &mut Vec<String>) -> Vec<egui::Id> {
    // (settling would wait for the task the window is about, and so would a picture of it)
    let waits = h.app.library_problem.as_ref().is_some_and(|p| p.opening || p.upgrading);
    if waits {
        (0..20).for_each(|_| h.step());
    } else {
        h.settle(T);
    }
    let windows: Vec<Drawn> = drawn(&h.view.ctx);
    if windows.is_empty() {
        problems.push(format!("{name}: no window opened"));
        return Vec::new();
    }
    if !waits {
        shot(h, name);
    }
    let mut last = windows.clone();
    for i in 0..60 {
        let at = windows[0].rect.left_top() + egui::vec2(20.0 + (i % 7) as f32 * 9.0, 40.0 + (i % 5) as f32 * 11.0);
        h.events.push(egui::Event::PointerMoved(at));
        h.step();
        last = drawn(&h.view.ctx);
    }
    for w in &windows {
        match last.iter().find(|l| l.id == w.id) {
            None => problems.push(format!("{name}: it closed by itself")),
            // (a height is not on whole points: under half of one isn't a move)
            Some(l) if (l.rect.min - w.rect.min).length() > 0.5 || (l.rect.max - w.rect.max).length() > 0.5 => {
                problems.push(format!("{name}: {:?} became {:?}", w.rect, l.rect))
            }
            Some(_) => {}
        }
        if w.over.is_some_and(|o| o > 1.0) {
            problems.push(format!("{name}: {:.1} points of its content are cut off", w.over.unwrap_or_default()));
        }
    }
    windows.iter().map(|w| w.id).collect()
}

/// The window on top opens in the middle unless it is a palette, and is dragged by the top of it.
fn moves(h: &mut Headless, name: &str, problems: &mut Vec<String>) {
    let ctx = h.view.ctx.clone();
    // (one may be over another, as Custom Metadata is over Export)
    let (all, top) = (drawn(&ctx), crate::widgets::top_modal(&ctx));
    let Some(w) = all.iter().find(|w| top.is_some_and(|t| t.id == w.id)).or(all.last()).cloned() else { return };
    let usable = crate::dialog_frame::usable_rect(&ctx);
    if w.kind != Kind::Palette && (w.rect.center() - usable.center()).length() > 1.0 {
        problems.push(format!("{name}: it opens at {:?}, not in the middle of {usable:?}", w.rect));
    }
    // (on its title, whose text must not take the drag)
    let title = h.app.widgets.iter().rev().find(|(id, r)| id == "dialog:title" && w.rect.contains_rect(*r)).map(|(_, r)| r.center());
    let from = title.unwrap_or(egui::pos2(w.rect.center().x, w.rect.top() + 9.0));
    let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    let by = egui::vec2(24.0, 0.0);
    for event in [egui::Event::PointerMoved(from), press(from, true), egui::Event::PointerMoved(from + by), press(from + by, false)] {
        h.events.push(event);
        h.step();
    }
    (0..3).for_each(|_| h.step());
    match drawn(&ctx).iter().find(|d| d.id == w.id) {
        Some(now) if (now.rect.min - w.rect.min - by).length() < 1.0 && (now.rect.size() - w.rect.size()).length() < 1.0 => {}
        now => problems.push(format!("{name}: dragged by its top from {:?}, it is at {:?}", w.rect, now.map(|n| n.rect))),
    }
}

/// Second looks of `tests_dialogs::window_rows` at a `Dialog` or a notice that is opened here by its own name as well.
const SEEN_BY_ANOTHER_NAME: [&str; 4] =
    ["a Dialog", "Edit Smart Collection…", "New Collection (a text field with the focus)", "the settings-file notice"];

/// How a window on screen differs from what `windows.json` says of it. `name`: the `Dialog`, or the survey's name.
fn unlike_the_list(h: &Headless, name: &str, dense: bool) -> Option<String> {
    use crate::window_list::WINDOWS;
    let windows = drawn(&h.view.ctx);
    let by_id = windows.iter().find_map(|w| WINDOWS.iter().find(|l| l.id == Some(w.id)).map(|l| (vec![w], l)));
    // (one with no id in the list may be over another window: Custom Metadata over Export)
    let (candidates, listed) = match by_id {
        Some(found) => found,
        None => match WINDOWS.iter().find(|l| l.survey == name || l.shows.iter().any(|s| s.name == name)) {
            Some(l) => (windows.iter().collect(), l),
            None if SEEN_BY_ANOTHER_NAME.contains(&name) => return None,
            None => return Some(format!("{name}: windows.json doesn't have it")),
        },
    };
    let says = match listed.shows.as_slice() {
        [one] => one,
        // (the survey names one catalog dialog "New Catalog (a catalog dialog)")
        many => match many.iter().find(|s| s.name == name || name.split(" (").next() == Some(&s.name)) {
            Some(s) => s,
            None if SEEN_BY_ANOTHER_NAME.contains(&name) => return None,
            None => return Some(format!("{name}: windows.json doesn't say what it holds")),
        },
    };
    let width = says.compact_width.filter(|_| dense).or(says.width);
    let same = |w: &&Drawn| {
        let holds = format!("{:?}", w.kind).to_lowercase();
        holds == says.content && (width.is_none() || w.asked.is_none() || w.asked == width)
    };
    let is: Vec<_> = candidates.iter().map(|w| (w.kind, w.asked)).collect();
    (!candidates.iter().any(same)).then(|| format!("{name}: it holds and opens at {is:?}, where windows.json says {says:?}"))
}

#[test]
fn every_window_keeps_its_size_once_it_is_open_and_can_be_moved() {
    let (mut problems, mut opened) = (Vec::new(), std::collections::HashSet::new());
    for (font, dense) in [(UiFontSize::Medium, false), (UiFontSize::Large, true)] {
        let mut h = app([1400.0, 1000.0], font, dense);
        for (kind, mut dialog) in dialogs() {
            if no_window(&kind, dense) {
                continue;
            }
            // (it closes when the task it asks about has ended)
            let task = h.app.session.activity.start("test", "Moving photos", lcc_engine::activity::Cancel::Drop("a test"));
            if let Dialog::StopWaiting { id, .. } = &mut dialog {
                *id = task.id();
            }
            h.app.ui.dialog = Some(dialog);
            opened.extend(watch(&mut h, &format!("{kind} ({font:?}, compact {dense})"), &mut problems));
            problems.extend(unlike_the_list(&h, &kind, dense));
            moves(&mut h, &format!("{kind} ({font:?}, compact {dense})"), &mut problems);
            h.app.ui.dialog = None;
            h.step();
            h.step();
        }
        for (name, open) in crate::tests_dialogs::window_rows().into_iter().map(|(name, open, _)| (name, open)).chain(more_windows()) {
            if no_window(name, dense) {
                continue;
            }
            // (on a thread of its own: some of these windows keep their state per thread)
            let one = std::thread::spawn(move || {
                let (mut h, mut problems) = (app([1400.0, 1000.0], font, dense), Vec::new());
                open(&mut h);
                let ids = watch(&mut h, &format!("{name} ({font:?}, compact {dense})"), &mut problems);
                problems.extend(unlike_the_list(&h, name, dense));
                moves(&mut h, &format!("{name} ({font:?}, compact {dense})"), &mut problems);
                drop(KEEP.take());
                (problems, ids)
            });
            match one.join() {
                Ok((found, ids)) => {
                    problems.extend(found);
                    opened.extend(ids);
                }
                Err(_) => problems.push(format!("{name}: it panicked")),
            }
        }
    }
    for w in crate::window_list::WINDOWS.iter().filter(|w| w.id.is_some_and(|id| !opened.contains(&id))) {
        if !NOT_OPENED.iter().any(|(name, _)| *name == w.name) {
            problems.push(format!("{}: windows.json has it, but nothing here opens it", w.name));
        }
    }
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
}

/// Opens every window in an app of `size` at `zoom` whose top bar is the title bar, and says which are over the bar.
fn over_the_bar(size: [f32; 2], zoom: f32, dense: bool, skip: fn(&str) -> bool) -> Vec<String> {
    let start = move || {
        let mut h = app(size, UiFontSize::Large, dense);
        h.app.integrated_titlebar = true;
        h.view.ctx.set_zoom_factor(zoom);
        h.settle(T);
        h
    };
    let over = move |h: &mut Headless, name: &str| {
        for _ in 0..12 {
            h.step();
        }
        let top = crate::dialog_frame::usable_rect(&h.view.ctx).top();
        assert!(top > 20.0, "there is a title bar");
        let windows = drawn(&h.view.ctx);
        let problem = match windows.iter().find(|w| w.rect.top() < top - 0.5) {
            Some(w) => format!("{:?} is over the bar ({top} tall)", w.rect),
            None if windows.is_empty() => "no window opened".into(),
            None => return None,
        };
        Some(format!("{name} ({size:?}, zoom {zoom}): {problem}"))
    };
    let mut problems = Vec::new();
    let mut h = start();
    for (kind, mut dialog) in dialogs().into_iter().filter(|(kind, _)| !no_window(kind, dense) && !skip(kind)) {
        let task = h.app.session.activity.start("test", "Moving photos", lcc_engine::activity::Cancel::Drop("a test"));
        if let Dialog::StopWaiting { id, .. } = &mut dialog {
            *id = task.id();
        }
        h.app.ui.dialog = Some(dialog);
        problems.extend(over(&mut h, &kind));
        h.app.ui.dialog = None;
        h.step();
        h.step();
    }
    let rest = crate::tests_dialogs::window_rows().into_iter().map(|(name, open, _)| (name, open)).chain(more_windows());
    for (name, open) in rest.filter(|(name, _)| !no_window(name, dense) && !skip(name)) {
        let one = std::thread::spawn(move || {
            let mut h = start();
            open(&mut h);
            let problem = over(&mut h, name);
            drop(KEEP.take());
            problem
        });
        problems.extend(one.join().unwrap_or_else(|_| Some(format!("{name} ({size:?}, zoom {zoom}): it panicked"))));
    }
    problems
}

#[test]
fn no_window_opens_over_the_title_bar() {
    // (the key that opens the custom metadata window is scrolled out of the smallest window)
    let mut problems = over_the_bar([900.0, 560.0], 1.0, false, |name| name == "the custom metadata window");
    // (a usual window at a large UI scale)
    problems.extend(over_the_bar([2100.0, 1500.0], 1.5, true, |_| false));
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
}

#[test]
fn a_tiny_screen_keeps_the_bottom_of_every_phone_sheet() {
    // (the smallest window at the largest UI scale: 300 by 187 points, less than a dialog's header and footer
    // need. Every dialog is a phone's sheet there)
    let mut h = app([900.0, 560.0], UiFontSize::Large, false);
    h.app.integrated_titlebar = true;
    h.view.ctx.set_zoom_factor(3.0);
    h.settle(T);
    // (Settings covers the whole of a small window; the other needs a task to ask about)
    let shown = |kind: &str| !no_window(kind, false) && !["settings", "stopWaiting"].contains(&kind);
    for (kind, dialog) in dialogs().into_iter().filter(|(kind, _)| shown(kind)) {
        h.app.ui.dialog = Some(dialog);
        (0..12).for_each(|_| h.step());
        let usable = crate::dialog_frame::usable_rect(&h.view.ctx);
        assert!(usable.height() >= 160.0, "{usable:?}");
        let windows = drawn(&h.view.ctx);
        assert!(!windows.is_empty(), "{kind} opened");
        for w in windows {
            assert!((w.rect.bottom() - usable.bottom()).abs() < 1.0, "{kind}: {:?} ends off the screen {usable:?}", w.rect);
        }
        h.app.ui.dialog = None;
        h.step();
        h.step();
    }
}

#[test]
fn a_long_list_of_backups_shows_more_than_a_few() {
    let mut h = app([1400.0, 1000.0], UiFontSize::Medium, false);
    h.app.catalog_ui.dialog = Some(crate::catalog_ui::CatalogDialog::RestoreCatalog(backups()));
    h.settle(T);
    let at = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.top()).unwrap_or_else(|| panic!("{id} is missing"));
    let list = at("button:restoreCancel") - at("radio:restoreBackup0");
    assert!((150.0..190.0).contains(&list), "{list} points of list");
}

/// Drags a window from `from` to `to`.
fn drag(h: &mut Headless, from: egui::Pos2, to: egui::Pos2) {
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    let mut step = |e| {
        h.events.push(e);
        h.step();
    };
    step(egui::Event::PointerMoved(from));
    step(egui::Event::PointerMoved(from));
    step(button(from, true));
    (1..=6).for_each(|i| step(egui::Event::PointerMoved(from.lerp(to, i as f32 / 6.0))));
    step(button(to, false));
    // (off the window: nothing under the pointer changes)
    step(egui::Event::PointerGone);
    (0..8).for_each(|_| h.step());
}

/// A key at the foot of each window that has one: of a `Dialog` (the first three), then of the others.
pub(crate) const FOOT_KEYS: [&str; 15] = [
    "button:dialogOk",
    "button:dialogCancel",
    "settings:back",
    "button:catalogCancel",
    "button:restoreCancel",
    "button:welcomeQuit",
    "button:wizardNext",
    "button:libraryQuit",
    "button:duplicates.close",
    "button:importWarnings.close",
    "button:identityPlateCancel",
    "button:pluginRunCancel",
    "button:exportCustomCancel",
    "button:editInPresetsRun",
    "tetherStart",
];
/// The windows with no keys at their foot.
pub(crate) const NO_FOOT: [&str; 2] = ["Review Comments", "Plug-in Manager"];

/// What a window does when its corner is dragged in, as small as it goes, and out again.
fn resize(h: &mut Headless, name: &str) -> Vec<String> {
    let mut problems = Vec::new();
    (0..8).for_each(|_| h.step());
    // (one opened over another: the one on top)
    let all = drawn(&h.view.ctx);
    let on_top = |w: &&Drawn| h.view.ctx.layer_id_at(w.rect.center()).is_some_and(|l| l.id == w.id);
    let Some(first) = all.iter().find(on_top).or(all.last()).cloned() else { return vec![format!("{name}: no window opened")] };
    let now = |h: &Headless| drawn(&h.view.ctx).iter().find(|w| w.id == first.id).map_or(egui::Rect::NOTHING, |w| w.rect);
    for to in [egui::pos2(-2000.0, -2000.0), egui::pos2(3000.0, 3000.0)] {
        let was = now(h);
        let corner = was.right_bottom() - egui::vec2(1.0, 1.0);
        drag(h, corner, to);
        let is = now(h);
        // (named here, not asked of the code: this is the rule)
        if !matches!(first.kind, Kind::Form | Kind::Content) {
            if (is.size() - was.size()).length() > 0.5 {
                problems.push(format!("{name}: a question was resized, {was:?} to {is:?}"));
            }
            continue;
        }
        if (is.size() - was.size()).length() < 10.0 {
            problems.push(format!("{name}: it can't be resized ({was:?})"));
        }
        let screen = crate::dialog_frame::usable_rect(&h.view.ctx);
        if !screen.expand(0.5).contains_rect(is) {
            problems.push(format!("{name}: {is:?} is off the screen"));
        }
        // the keys at its foot, and how far they are above its bottom edge
        let ours = h.app.ui.dialog.as_ref().is_some_and(|d| crate::panels::dialogs::window_id(d) == first.id);
        let of_a_dialog = |w: &str| FOOT_KEYS[..3].contains(&w);
        let keys: Vec<_> =
            h.app.widgets.iter().filter(|(w, _)| FOOT_KEYS.contains(&w.as_str()) && (ours || !of_a_dialog(w))).map(|(_, r)| *r).collect();
        if keys.is_empty() && !NO_FOOT.iter().any(|n| name.starts_with(n)) {
            problems.push(format!("{name}: no key at its foot"));
        }
        for k in keys {
            if !is.contains_rect(k) || is.bottom() - k.bottom() > 40.0 {
                problems.push(format!("{name}: a key at {k:?} isn't at the foot of {is:?}"));
            }
        }
        shot(h, &format!("{name} {}", if to.x < 0.0 { "small" } else { "large" }));
        (0..20).for_each(|_| h.step());
        if (now(h).size() - is.size()).length() > 0.5 {
            problems.push(format!("{name}: {is:?} became {:?} by itself", now(h)));
        }
    }
    problems
}

#[test]
fn what_a_window_holds_decides_whether_it_can_be_resized() {
    let mut problems = Vec::new();
    for dense in [false, true] {
        let mut h = app([1400.0, 1000.0], UiFontSize::Medium, dense);
        for (kind, mut dialog) in dialogs().into_iter().filter(|(kind, _)| !no_window(kind, dense)) {
            let task = h.app.session.activity.start("test", "Moving photos", lcc_engine::activity::Cancel::Drop("a test"));
            if let Dialog::StopWaiting { id, .. } = &mut dialog {
                *id = task.id();
            }
            h.app.ui.dialog = Some(dialog);
            problems.extend(resize(&mut h, &format!("{kind} (compact {dense})")));
            h.app.ui.dialog = None;
            h.step();
            h.step();
        }
        let rest = crate::tests_dialogs::window_rows().into_iter().map(|(name, open, _)| (name, open)).chain(more_windows());
        // (a palette says for itself which of its sides can be dragged)
        let palette = |name: &str| ["Actions", "Edit Location", "Histogram", "Masks", "Roles", "Roles, none"].contains(&name);
        for (name, open) in rest.filter(|(name, _)| !no_window(name, dense) && !palette(name)) {
            let one = std::thread::spawn(move || {
                let mut h = app([1400.0, 1000.0], UiFontSize::Medium, dense);
                open(&mut h);
                let found = resize(&mut h, &format!("{name} (compact {dense})"));
                drop(KEEP.take());
                found
            });
            problems.extend(one.join().unwrap_or_else(|_| vec![format!("{name}: it panicked")]));
        }
    }
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
}

#[test]
fn a_notice_that_follows_another_is_in_the_middle() {
    let mut h = app([1400.0, 1000.0], UiFontSize::Medium, false);
    h.app.notices = vec!["The first file couldn't be read.".into(), "The second file couldn't be read.".into()];
    h.settle(T);
    let mut problems = Vec::new();
    moves(&mut h, "the first notice", &mut problems);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:noticeOk"}), T)["ok"], true);
    h.settle(T);
    assert_eq!(h.app.notices.len(), 1, "the second is up");
    moves(&mut h, "the second notice", &mut problems);
    assert!(problems.is_empty(), "{problems:?}");
}
