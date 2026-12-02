//! File ▸ More Exports ▸ Export with Several Presets… (process recipes, as Capture One calls them):
//! tick several export presets in `Dialog::RunPresets` (drawn in `panels::dialogs`) and export the
//! selection with all of them at once. The run is `lcc_engine::run_presets` on a worker: each photo
//! is decoded once for every preset, and its one row in the activity stack has ✕.
//!
//! Sources: own design after Capture One's process recipes (behaviour only).

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::LccApp;
use crate::json_ext::JsonExt as _;
use crate::pick::{PickRequest, Picked};
use crate::state::Dialog;

/// UI commands: (id, label, shortcut, menu).
pub const COMMANDS: &[crate::menus::UiCommand] = &[
    ("dialog.runPresets", "Export with Several Presets…", None, "File>More Exports"),
    // {presetIds, ids?, dir?, pluginDestination?}: asks for a folder when a picked preset names none
    ("app.runPresets", "Export with Several Presets", None, ""),
];

/// Why the web build doesn't run several presets (FX-227): the run writes every file with the native file writer
/// (`lcc_engine::export::write_file`), which the web build doesn't have, so each file would fail. Greyed out there, as
/// the contact sheet, Print and the slideshow export are; the commands refuse too.
const WEB_REFUSAL: &str = "Export with Several Presets isn't available in the web build: it writes files directly";

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    enabled_on(app, id, cfg!(target_arch = "wasm32"))
}

/// [`enabled`] on the web build (`web`) or not: written out so a native test can check the web side.
fn enabled_on(app: &LccApp, id: &str, web: bool) -> Option<bool> {
    COMMANDS.iter().any(|c| c.0 == id).then(|| !web && !app.session.selected().is_empty() && app.export.is_none())
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    run_on(app, id, p, cfg!(target_arch = "wasm32"))
}

/// [`run`] on the web build (`web`) or not.
fn run_on(app: &mut LccApp, id: &str, p: &Value, web: bool) -> Option<Result<Value, String>> {
    if web && COMMANDS.iter().any(|c| c.0 == id) {
        return Some(Err(WEB_REFUSAL.into()));
    }
    Some(match id {
        "dialog.runPresets" => {
            app.ui.dialog = Some(Dialog::RunPresets { picked: Vec::new() });
            Ok(Value::Null)
        }
        "app.runPresets" => {
            if app.export.is_some() {
                return Some(Err("an export is already running".into()));
            }
            let mut params = p.clone();
            // the folder asked for goes to the presets that name none; the others keep their own
            if p.get("dir").is_none() && p.get("fallbackDir").is_none() && needs_folder(app, p) {
                let paths = match crate::pick::ask(app, id, p, "fallbackDir", PickRequest::folder(crate::i18n::tr("Export To")), |_| None) {
                    Picked::Now(paths) => paths,
                    Picked::Later => return Some(Ok(Value::Null)),
                    Picked::Unavailable => return Some(Err("no folder dialog on this platform; supply fallbackDir".into())),
                };
                let Some(dir) = paths.first() else { return Some(Ok(Value::Null)) };
                *params.field_mut("fallbackDir") = json!(dir);
            }
            start(app, &params)
        }
        _ => return None,
    })
}

/// Whether one of the presets `p.presetIds` names no folder of its own (so the run needs `fallbackDir`).
fn needs_folder(app: &LccApp, p: &Value) -> bool {
    let names = p.get("presetIds").and_then(Value::as_array).cloned().unwrap_or_default();
    names.iter().filter_map(Value::as_str).any(|name| {
        let Ok(params) = app.session.export_params(&json!({"preset": name})) else { return false };
        let same = params.get("destinationMode").and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("sameAsOriginal"));
        !same && params.get("dir").and_then(Value::as_str).is_none_or(|d| d.trim().is_empty())
    })
}

/// The dialog's `export.runPresets` params.
pub fn dialog_params(d: &Dialog) -> Option<Value> {
    let Dialog::RunPresets { picked } = d else { return None };
    Some(json!({"presetIds": picked}))
}

/// Prepare on the UI thread (every argument checked), run on a worker with one activity row.
pub fn start(app: &mut LccApp, params: &Value) -> Result<Value, String> {
    if app.export.is_some() {
        return Err("an export is already running".into());
    }
    let prepared = lcc_engine::run_presets::prepare(&mut app.session, params)?;
    let total = prepared.len();
    let (photos, destination) = (prepared.photos(), prepared.plugin_destination().cloned());
    let progress = Arc::new(Mutex::new((0, String::new())));
    let cancel = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancel.clone());
    let (tx, rx) = channel();
    let work = move || {
        let report = prepared.run(&c, &mut |done, name| {
            if let Ok(mut g) = p.lock() {
                *g = (done, name.to_string());
            }
        });
        let _ = tx.send(Ok((report.files.clone(), None, report.cancelled)));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name("run-presets".into()).spawn(work).map_err(|e| e.to_string())?;
    // (not reached on the web: `run` refuses there, see `WEB_REFUSAL`)
    #[cfg(target_arch = "wasm32")]
    work();
    let row = app.session.activity.start("export", "Exporting", lcc_engine::activity::Cancel::Flag(cancel.clone()));
    row.progress(0, total as u64);
    let mut task = crate::export_task::ExportTask::new(total, progress, cancel, rx, row);
    // the plug-in export hooks and the destination run when the files are written ([`crate::export_task::poll`])
    task.plugin_destination = destination;
    app.export = Some(task);
    // the Previous Export source in the Library panel, as for any other export
    app.session.record_export(&photos);
    Ok(json!({"background": true, "total": total}))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn dialog_picks_presets_and_runs_them_together() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-run-presets");
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        assert!(crate::menus::menu_entries(&app).iter().any(|e| e.id == "dialog.runPresets" && e.menu == ["File", "More Exports"]));
        for (name, edge) in [("A", 40), ("B", 56)] {
            let d = dir.join(name);
            app.session
                .execute("export.savePreset", &json!({"name": name, "params": {"format": "jpeg", "longEdge": edge, "dir": d.to_string_lossy()}}))
                .unwrap();
        }
        let ids: Vec<u64> = app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        app.session.execute("library.select", &json!({"ids": ids})).unwrap();
        app.run("dialog.runPresets", json!({})).unwrap();
        let Some(Dialog::RunPresets { picked }) = app.ui.dialog.as_mut() else { panic!("no dialog") };
        picked.extend(["A".to_string(), "B".to_string()]);
        let params = dialog_params(app.ui.dialog.as_ref().unwrap()).unwrap();
        app.ui.dialog = None;
        assert!(app.session.previous_export.is_empty());
        app.run("app.runPresets", params).unwrap();
        // the photos are Previous Export, as after any other export (FX-193)
        assert_eq!(app.session.previous_export.iter().map(|p| p.0).collect::<Vec<_>>(), ids);
        let rows = app.session.activity.list();
        assert_eq!(rows.iter().filter(|r| r.label == "Exporting").count(), 1);
        let mut h = crate::headless::Headless::new(app, [1000.0, 800.0], 1.0);
        let deadline = Instant::now() + Duration::from_secs(120);
        while h.app.last_export_result.is_none() {
            h.step();
            assert!(Instant::now() < deadline, "the run did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        for name in ["A", "B"] {
            assert_eq!(std::fs::read_dir(dir.join(name)).unwrap().count(), 2, "{name}");
        }
        // an unknown preset is refused before anything runs
        assert!(h.app.run("app.runPresets", json!({"presetIds": ["Nope"]})).is_err());
    }

    /// The web build can't write the run's files, so the menu item is greyed out and the commands refuse (FX-227);
    /// natively, with photos selected and no export running, they are on. (`enabled_on` and `run_on` take the build as
    /// an argument: this test runs natively.)
    #[test]
    fn the_web_build_greys_out_and_refuses_several_presets() {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ids: Vec<u64> = app.session.visible_cloned().iter().take(1).map(|p| p.0).collect();
        app.session.execute("library.select", &json!({"ids": ids})).unwrap();
        for id in ["dialog.runPresets", "app.runPresets"] {
            assert_eq!(enabled_on(&app, id, false), Some(true), "{id} native");
            assert_eq!(enabled_on(&app, id, true), Some(false), "{id} web");
            let on_web = run_on(&mut app, id, &json!({"presetIds": ["Nope"]}), true).expect("the command is ours").unwrap_err();
            assert!(on_web.contains("web build"), "{on_web}");
            assert!(app.ui.dialog.is_none() && app.export.is_none(), "{id}: nothing opened or started on the web");
        }
        // not ours: neither build answers
        assert_eq!(enabled_on(&app, "file.export", true), None);
        // natively the dialog opens
        assert!(run_on(&mut app, "dialog.runPresets", &json!({}), false).unwrap().is_ok());
        assert!(matches!(app.ui.dialog, Some(Dialog::RunPresets { .. })));
    }

    /// A run names its plug-in export destination like `app.export` does: the task carries it to the hooks step
    /// that runs when the files are written (FX-193); a malformed one is refused before anything runs.
    #[test]
    fn a_run_carries_its_plugin_destination_to_the_task() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-run-presets-dest");
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        app.session
            .execute("export.savePreset", &json!({"name": "A", "params": {"format": "jpeg", "longEdge": 40, "dir": dir.join("A").to_string_lossy()}}))
            .unwrap();
        let id = app.session.visible_cloned()[0].0;
        let bad = json!({"presetIds": ["A"], "ids": [id], "pluginDestination": "d"});
        assert!(app.run("app.runPresets", bad).is_err());
        assert!(app.export.is_none() && app.session.previous_export.is_empty(), "refused before anything runs");
        let dest = json!({"plugin": "p", "destination": "d"});
        app.run("app.runPresets", json!({"presetIds": ["A"], "ids": [id], "pluginDestination": dest})).unwrap();
        assert_eq!(app.export.as_ref().unwrap().plugin_destination, Some(dest));
    }
}
