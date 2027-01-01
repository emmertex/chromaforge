//! No two widgets of a window share an ID: egui keeps the focus and a widget's state by it. A debug build's egui
//! paints a warning where two do, and only for what it draws, so every surface is opened here.

use std::collections::BTreeSet;
use std::{path::Path, time::Duration};

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::tests_all_windows::{NOT_OPENED, app};
use crate::tests_worst_case::{put_up, surfaces};
use crate::theme::UiFontSize;

const T: Duration = Duration::from_secs(60);
/// Tall, so a long list draws its rows.
const SIZE: [f32; 2] = [1600.0, 3000.0];

#[derive(Clone, Copy, Debug)]
enum Layout {
    Classic,
    Compact,
    Modern,
}

const LAYOUTS: [Layout; 3] = [Layout::Classic, Layout::Compact, Layout::Modern];

fn laid_out(layout: Layout) -> Headless {
    // (nor the installed plug-ins: the manager stays in memory, unless another test opened it first)
    lcc_engine::cmd::plugins::use_in_memory_manager();
    let mut h = app(SIZE, UiFontSize::Small, matches!(layout, Layout::Compact));
    // (saved editors, presets and actions stay in memory: never the settings folder's files)
    h.app.session.workflow = lcc_engine::cmd::actions::Workflow::in_dir(None);
    // (egui's default is for debug builds only)
    h.view.ctx.options_mut(|o| o.warn_on_id_clash = true);
    h.app.ui.modern.enabled = matches!(layout, Layout::Modern);
    h.app.ui.settings.settings_size = Some([1100.0, SIZE[1] - 100.0]);
    (0..4).for_each(|_| h.step());
    h
}

/// What egui warned of while the frames ran, and what they drew: texts, controls and windows.
fn watch(h: &mut Headless) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut warnings, mut drew) = (BTreeSet::new(), BTreeSet::new());
    for _ in 0..16 {
        h.step();
        for text in h.painted_text() {
            if text.starts_with('🔥') { &mut warnings } else { &mut drew }.insert(text);
        }
        drew.extend(h.app.widgets.iter().map(|(widget, _)| format!("control {widget}")));
        drew.extend(crate::dialog_window::drawn(&h.view.ctx).iter().map(|w| format!("window {:?}", w.rect)));
    }
    (warnings, drew)
}

/// Runs on a thread of its own: some questions are held by the thread and would stay up over the next surface.
fn alone<R: Send>(run: impl FnOnce() -> R + Send) -> R {
    std::thread::scope(|s| s.spawn(run).join()).unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The floating windows the Modern layout doesn't have: its histogram is part of the screen, and its mask panel has
/// neither the detached list nor the Roles button.
const NOT_IN_MODERN: [&str; 4] = ["Histogram", "Masks", "Roles, none", "Roles"];

const OWN_CONTROL: [(&str, &str); 3] = [
    ("the Marketplace's signer question", "button:marketplaceSignerCancel"),
    ("a plug-in update's question", "button:pluginUpdateCancel"),
    ("the custom metadata window", "dialog:exportCustomMetadata"),
];

type Open<'a> = &'a (dyn Fn(&mut Headless) + Sync);

/// What is wrong with a surface that `open` puts up: a clash, or nothing drawn to find one in.
fn check(layout: Layout, name: &str, behind: &BTreeSet<String>, open: Open, problems: &mut Vec<String>) {
    let (warnings, drew) = alone(|| {
        let mut h = laid_out(layout);
        save_editor(&mut h, "Retouch");
        save_editor(&mut h, "Stitch");
        open(&mut h);
        watch(&mut h)
    });
    if !warnings.is_empty() {
        problems.push(format!("{layout:?} / {name}: {warnings:?}"));
    }
    // a full screen, or part of a panel, is told by its controls; anything else by its window
    let no_window = matches!(name, "import" | "export" | "the Export sheet")
        || (matches!(layout, Layout::Modern) && (name == "settings" || name.starts_with("Settings")))
        || (matches!(layout, Layout::Compact) && name == "Masks");
    // over another window, where "a new window" says nothing: a control of its own
    if let Some((_, control)) = OWN_CONTROL.iter().find(|(n, _)| *n == name)
        && !drew.contains(&format!("control {control}"))
    {
        problems.push(format!("{layout:?} / {name}: {control} not drawn"));
    }
    let new = |kind: &str| drew.difference(behind).any(|d| d.starts_with(kind));
    if !new(if no_window { "control " } else { "window " }) {
        problems.push(format!("{layout:?} / {name}: not drawn, so nothing was checked"));
    }
}

/// The plug-in questions and windows with everything in them that they can show.
fn full_plug_in_surfaces() -> Vec<(String, Box<dyn Fn(&mut Headless) + Sync>)> {
    let shown = ["approveAll", "dialogFields", "updateAll"].into_iter().map(|which| {
        let open = move |h: &mut Headless| crate::panels::plugins::show_for_test(&h.view.ctx, which);
        (format!("plug-in {which}"), Box::new(open) as Box<dyn Fn(&mut Headless) + Sync>)
    });
    let asks = lcc_plugins::Group::ALL.into_iter().map(|group| {
        let open = move |h: &mut Headless| {
            let request = lcc_plugins::Request { group, value: Some("example.org".into()) };
            let ask = lcc_engine::cmd::plugins::PluginAsk { plugin: "p".into(), plugin_name: "P".into(), request, rerun: json!({}), prepare: false };
            h.app.session.plugin_asks.push(ask);
        };
        (format!("permission question {group:?}"), Box::new(open) as Box<dyn Fn(&mut Headless) + Sync>)
    });
    shown.chain(asks).collect()
}

#[test]
fn no_surface_has_two_widgets_with_one_id() {
    let mut problems = Vec::new();
    let names: Vec<String> = surfaces().into_iter().map(|(name, _)| name).collect();
    for layout in LAYOUTS {
        let (_, behind) = alone(|| watch(&mut laid_out(layout)));
        for (i, name) in names.iter().enumerate() {
            if matches!(layout, Layout::Modern) && NOT_IN_MODERN.contains(&name.as_str()) {
                continue;
            }
            check(layout, name, &behind, &|h| put_up(h, &surfaces()[i].1), &mut problems);
        }
        for (name, open) in full_plug_in_surfaces() {
            check(layout, &name, &behind, &*open, &mut problems);
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn save_editor(h: &mut Headless, name: &str) {
    h.app.session.execute("editIn.savePreset", &json!({"name": name})).unwrap();
}

fn click(h: &mut Headless, widget: &str) {
    let r = h.request("ui.clickWidget", json!({"id": widget}), T);
    assert_eq!(r["ok"], true, "{widget}: {r}");
}

const EDITOR_A: &str = "unlaunched-editor-a";
const EDITOR_B: &str = "unlaunched-editor-b";

fn editor_presets_on_disk(dir: &Path) -> Value {
    use lcc_engine::{Session, cmd::actions::Workflow};

    let mut fresh = Session::new();
    fresh.workflow = Workflow::in_dir(Some(dir.to_path_buf()));
    fresh.execute("editIn.presets", &json!({})).unwrap()["user"].clone()
}

fn editor_settings(dir: &Path) -> Headless {
    let mut h = laid_out(Layout::Classic);
    h.app.session.workflow = lcc_engine::cmd::actions::Workflow::in_dir(Some(dir.to_path_buf()));
    for (name, app, depth) in [("A", EDITOR_A, 8), ("B", EDITOR_B, 16)] {
        h.app.session.execute("editIn.savePreset", &json!({"name": name, "app": app, "bitDepth": depth})).unwrap();
    }
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "external"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(T));
    h
}

fn editor_click(h: &mut Headless, id: &str) {
    click(h, id);
    assert!(h.settle(T), "after {id}");
}

#[test]
fn external_editor_save_keeps_both_presets_after_switching_rows() {
    let scenarios: &[(&[&str], &str)] = &[(&["B"], EDITOR_B), (&["A", "A", "B"], EDITOR_B), (&["A", "B"], EDITOR_B), (&["A", "B", "A"], EDITOR_A)];
    let mut problems = Vec::new();
    for (i, &(rows, expected_app)) in scenarios.iter().enumerate() {
        problems.extend(alone(move || {
            let dir = lcc_testkit::TempDir::new(&format!("cf-editor-switch-{i}"));
            let mut h = editor_settings(&dir);
            let before = editor_presets_on_disk(&dir);
            for name in rows {
                editor_click(&mut h, &format!("button:editorRow-{name}"));
            }
            let shown = crate::panels::settings_external::draft_application();
            assert_eq!(editor_presets_on_disk(&dir), before, "{rows:?}: switching must not write presets");
            editor_click(&mut h, "button:editorSave");
            drop(h);
            let after = editor_presets_on_disk(&dir);
            (shown.as_deref() != Some(expected_app) || after != before)
                .then(|| format!("{rows:?}: expected {expected_app}, showed {shown:?}, reloaded {after}"))
        }));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn external_editor_cancel_and_rename_keep_row_drafts_separate() {
    alone(|| {
        let dir = lcc_testkit::TempDir::new("cf-editor-cancel-and-rename");
        let mut h = editor_settings(&dir);
        let before = editor_presets_on_disk(&dir);
        editor_click(&mut h, "button:editorRow-A");
        assert!(crate::panels::settings_external::set_draft_application("discard-this-path"));
        editor_click(&mut h, "button:editorCancel");
        assert_eq!(editor_presets_on_disk(&dir), before);

        editor_click(&mut h, "button:editorRow-B");
        assert_eq!(crate::panels::settings_external::draft_application().as_deref(), Some(EDITOR_B));
        editor_click(&mut h, "field:editorName");
        let cursor = h.request("ui.key", json!({"key": "ArrowRight"}), T);
        assert_eq!(cursor["ok"], true, "{cursor}");
        let text = h.request("ui.text", json!({"text": " revised"}), T);
        assert_eq!(text["ok"], true, "{text}");
        editor_click(&mut h, "button:editorSave");
        let mut renamed = before;
        renamed[1]["name"] = json!("B revised");
        assert_eq!(editor_presets_on_disk(&dir), renamed);

        editor_click(&mut h, "button:editorRow-A");
        assert_eq!(crate::panels::settings_external::draft_application().as_deref(), Some(EDITOR_A));
        editor_click(&mut h, "button:editorSave");
        drop(h);
        assert_eq!(editor_presets_on_disk(&dir), renamed);
    });
}

/// Settings ▸ External Editing with each of its rows open in turn, without and with an editor of the user's.
#[test]
fn external_editing_has_no_clash_in_any_of_its_states() {
    // each state: the rows' button to click, and a control that shows the row opened
    let states: [(&str, bool, Option<(&str, &str)>); 5] = [
        ("no editor saved", false, None),
        ("one saved", true, None),
        ("one open for editing", true, Some(("button:editorRow-Retouch", "field:editorName"))),
        ("the default editor open", true, Some(("button:editorRow-default", "defaultFile"))),
        ("PhotoCraft open", true, Some(("button:editorRow-photocraft", "field:photocraftPath"))),
    ];
    for layout in LAYOUTS {
        for (state, saved, open) in states {
            // (a thread of its own: the page remembers which row is open)
            alone(|| {
                let mut h = laid_out(layout);
                if saved {
                    save_editor(&mut h, "Retouch");
                }
                let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "external"}}), T);
                assert_eq!(r["ok"], true, "{r}");
                let (mut warnings, _) = watch(&mut h);
                let shows = |h: &Headless, widget: &str| h.app.widgets.iter().any(|(w, _)| w.contains(widget));
                if let Some((button, opened)) = open {
                    assert!(!shows(&h, opened), "{layout:?}, {state}: closed before the click");
                    click(&mut h, button);
                    warnings.extend(watch(&mut h).0);
                    assert!(
                        shows(&h, opened),
                        "{layout:?}, {state}: the row opened: {:?}",
                        h.app.widgets.iter().map(|(w, _)| w).filter(|w| w.contains("ditor") || w.contains("field:")).collect::<Vec<_>>()
                    );
                }
                assert_eq!(shows(&h, "button:editorRow-Retouch"), saved, "{layout:?}, {state}");
                assert!(warnings.is_empty(), "{layout:?}, {state}: {warnings:?}");
            });
        }
    }
}

const PLUGIN: &str = "test.survey";

/// A plug-in that asks for permissions and has a setting of every kind, so every tab of its page has its controls.
fn plugin() -> Vec<u8> {
    // (a folder must be absolute, which looks different on each system)
    let folder = json!(std::env::temp_dir().join("survey")).to_string();
    let manifest = format!(
        r#"{{"id":"{PLUGIN}","name":"Survey","version":"1.0.0","author":"A","requires":["folderSettings","programs","sftp"],"permissions":{{"catalog":true,"pixels":true,"crop":true,"network":["example.org","example.net"],"fs":[{{"path":{folder},"write":true}}],"sftp":["files.example.org"],"programs":[{{"id":"conv","name":"Converter","macBundleIds":["org.example.conv"],"windowsExe":"conv.exe","linuxExe":"conv"}}]}},"settings":[{{"key":"a","label":"A","type":"text"}},{{"key":"b","label":"B","type":"bool"}},{{"key":"c","label":"C","type":"number","min":0,"max":10,"default":1}},{{"key":"d","label":"D","type":"choice","options":["x","y"]}},{{"key":"e","label":"E","type":"folder"}},{{"key":"f","label":"F","type":"folder","write":true}}],"commands":[{{"id":"go","label":"Go"}},{{"id":"stop","label":"Stop"}}]}}"#
    );
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 8192))))"#,
        m = manifest.replace('\\', "\\\\").replace('"', "\\\""),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

#[test]
fn an_installed_plug_ins_page_has_no_clash_on_any_tab() {
    let _installed = crate::tests_plugin_guard::Installed::new(PLUGIN, &plugin());
    for layout in LAYOUTS {
        alone(|| {
            let mut h = laid_out(layout);
            h.app.run("plugins.manager", json!({"open": true})).unwrap();
            let (mut warnings, _) = watch(&mut h);
            click(&mut h, &format!("pluginEntry:{PLUGIN}"));
            warnings.extend(watch(&mut h).0);
            let tabs: Vec<String> = h.app.widgets.iter().map(|(w, _)| w.clone()).filter(|w| w.contains("pluginPage")).collect();
            assert_eq!(tabs.len(), 4, "{layout:?}: Settings, Permissions, About and Log: {tabs:?}");
            let mut pages = BTreeSet::new();
            for tab in tabs {
                click(&mut h, &tab);
                let (found, _) = watch(&mut h);
                // (what each tab alone draws shows that the click got there)
                let shows = |prefix: &str| h.app.widgets.iter().any(|(w, _)| w.starts_with(prefix));
                assert_eq!(shows("pluginText:settings:"), tab.ends_with("settings"), "{layout:?} {tab}");
                pages.insert(h.painted_text());
                warnings.extend(found);
            }
            assert_eq!(pages.len(), 4, "{layout:?}: each tab shows a page of its own");
            assert!(warnings.is_empty(), "{layout:?}: {warnings:?}");
        });
    }
}

/// The check that keeps `windows.json` and the survey together: a new window needs a way to open it here.
#[test]
fn every_window_of_windows_json_is_surveyed_or_says_why_not() {
    let list: Value = serde_json::from_str(include_str!("../windows.json")).unwrap();
    let surveyed: BTreeSet<String> = surfaces().into_iter().map(|(name, _)| name).collect();
    let mut missing = Vec::new();
    for window in list["windows"].as_array().unwrap() {
        let shows = window["shows"].as_array().cloned().unwrap_or_else(|| vec![window.clone()]);
        for w in shows {
            // a row may be named by the survey's name, the window's, or its `Dialog`'s kind
            let names: Vec<&str> = [&w["survey"], &w["name"]].into_iter().filter_map(Value::as_str).collect();
            let opens = names.iter().any(|name| {
                let kind = name[..1].to_lowercase() + &name[1..];
                let row = format!("{name} (");
                surveyed.iter().any(|s| s == name || *s == kind || s.starts_with(&row) || name.starts_with(&format!("{s} (")))
                    || NOT_OPENED.iter().any(|(n, _)| n == name)
            });
            if !opens {
                missing.push(names.join(" / "));
            }
        }
    }
    assert!(missing.is_empty(), "no surface opens these windows of windows.json: {missing:#?}");
}
