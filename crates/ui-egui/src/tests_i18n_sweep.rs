use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::i18n::Locale;
use crate::{LccApp, Services};

pub(crate) const T: Duration = Duration::from_secs(20);
pub(crate) const SETTLE: Duration = Duration::from_secs(120);

pub(crate) const FRAMES: usize = 20;

pub(crate) fn screens() -> Vec<(String, Vec<(&'static str, serde_json::Value)>)> {
    let mut out: Vec<(String, Vec<(&'static str, serde_json::Value)>)> = vec![
        ("Library grid".into(), vec![("module.library", json!({})), ("view.photoGrid", json!({}))]),
        ("Library loupe".into(), vec![("module.library", json!({})), ("view.detail", json!({}))]),
        ("Library compare".into(), vec![("module.library", json!({})), ("view.compare", json!({}))]),
        ("Library survey".into(), vec![("module.library", json!({})), ("view.survey", json!({}))]),
    ];
    for panel in ["edit", "crop", "masking", "remove", "redeye", "presets", "profiles", "activity", "versions", "info", "keywords"] {
        out.push((format!("Develop {panel}"), vec![("module.develop", json!({})), (leak(format!("panel.{panel}")), json!({}))]));
    }

    for category in ["unknown", "suggested", "confirmed"] {
        out.push((format!("People {category}"), vec![("view.people", json!({})), ("people.category", json!({"category": category}))]));
    }
    for module in ["map", "book", "slideshow", "print", "web"] {
        out.push((format!("{module} module"), vec![("module.switch", json!({"module": module}))]));
    }
    for (tab, _) in crate::panels::settings::TABS {
        out.push((format!("Settings {tab}"), vec![("app.settings", json!({"tab": tab}))]));
    }
    for dialog in [
        "app.about",
        "app.shortcuts",
        "dialog.export",
        "dialog.import",
        "dialog.catalogSettings",
        "dialog.newAlbum",
        "dialog.newSmartAlbum",
        "dialog.createPreset",
        "dialog.copySettings",
        "dialog.syncSettings",
        "dialog.rename",
        "dialog.captureTime",
        "dialog.viewOptions",
        "dialog.watermark",
        "dialog.contactSheet",
        "dialog.aiModels",
        "dialog.presetsManager",
        "dialog.profileManager",
        "dialog.labelNames",
        "dialog.editInPresets",
        "dialog.autoStack",
        "plugins.manager",
        "plugins.marketplace",
    ] {
        out.push((dialog.to_string(), vec![("module.library", json!({})), (dialog, json!({}))]));
    }

    let radial = json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2, "name": "Lantern 7"});
    out.push((
        "Mask menu".into(),
        vec![("module.develop", json!({})), ("panel.masking", json!({})), ("mask.add", radial), (RIGHT_CLICK, json!({"widget": "mask:1"}))],
    ));
    out.push((
        "Preset group menu".into(),
        vec![("module.develop", json!({})), (SHOW_PRESETS, json!({})), (RIGHT_CLICK, json!({"widget": "presetGroup:"}))],
    ));
    out
}

pub(crate) const RIGHT_CLICK: &str = "rightClick";

pub(crate) const SHOW_PRESETS: &str = "showPresets";

const NOT_UI_TEXT: &[(&str, &str)] = &[
    ("Mountains", "an album name in the demo library"),
    ("Default", "the name of the control-surface profile the settings created"),
    ("User Presets", "the default user preset group, shown by its stored name"),
    ("1 min", "the auto-stack gap, typed back in the field in this form; Settings has a choice of the same words"),
];

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

pub(crate) fn demo() -> Headless {
    demo_on(None)
}

/// [`demo`] on a made-up computer, from the first frame.
pub(crate) fn demo_on(machine: Option<Box<crate::example_machine::Machine>>) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut session = lcc_engine::Session::with_demo();
    // no actions or editor presets that another test saved in the settings folder
    session.workflow = lcc_engine::cmd::actions::Workflow::in_dir(None);
    session.selection = lcc_engine::Selection::single(session.visible_cloned()[0]);
    let mut app = LccApp::new(session, services);
    app.example_machine = machine;
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.settle(SETTLE);
    h
}

fn untranslated(h: &mut Headless, language: Locale) -> BTreeMap<String, Vec<String>> {
    crate::i18n::set_language(language);
    let translations = crate::i18n::translations(language);
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    h.app.ui.language = language;
    walk(h, |screen, h| {
        for text in h.painted_text() {
            let text = text.trim();
            // The shortcut reference also lists fixed keys (Home, End) absent from the editable keymap.
            if matches!(screen, "Settings shortcuts" | "app.shortcuts") && crate::shortcuts::parse(text).is_some() {
                continue;
            }
            let shown = language.tr(text) != text && !translations.contains(text);
            if shown && !NOT_UI_TEXT.iter().any(|(t, _)| *t == text) {
                let screens = found.entry(text.to_string()).or_default();
                if !screens.iter().any(|s| s == screen) {
                    screens.push(screen.to_string());
                }
            }
        }
    });
    crate::i18n::set_language(Locale::En);
    found
}

/// Opens each screen of [`screens`] in turn and hands it to `look` once it has settled.
pub(crate) fn walk(h: &mut Headless, mut look: impl FnMut(&str, &mut Headless)) {
    for (screen, steps) in screens() {
        h.app.ui.dialog = None;
        h.request("ui.key", json!({"key": "Escape"}), T);
        h.app.ui.left_panel = true;
        for (id, params) in steps {
            let r = if id == RIGHT_CLICK {
                let widget = params["widget"].as_str().unwrap_or_default();
                match h.app.widgets.iter().find(|(w, _)| w.starts_with(widget)).map(|(_, r)| r.center()) {
                    Some(c) => h.request("ui.click", json!({"x": c.x, "y": c.y, "button": "right"}), T),
                    None => json!({"ok": false, "error": format!("no widget {widget}")}),
                }
            } else if id == SHOW_PRESETS {
                if crate::panels::presets::shown(&h.app) {
                    json!({"ok": true})
                } else {
                    h.request("engine.execute", json!({"command": "panel.presets"}), T)
                }
            } else {
                h.request("engine.execute", json!({"command": id, "params": params}), T)
            };
            assert_eq!(r["ok"], true, "{screen}: {id} should open the screen: {r}");
            h.step();
        }
        for _ in 0..FRAMES {
            h.step();
        }
        look(&screen, h);
    }
}

#[test]
fn every_screen_paints_its_built_in_text_translated() {
    let mut lines = Vec::new();
    let mut h = demo();

    let checked: Vec<Locale> = [Locale::De, Locale::Ja].into_iter().filter(|language| language.in_build()).collect();
    if checked.is_empty() {
        lcc_testkit::skip!(Fonts, "this single-language build offers neither German nor Japanese to check");
        return;
    }
    for language in checked {
        for (text, screens) in untranslated(&mut h, language) {
            lines.push(format!("{}: {text:?} on {}", language.code(), screens.join(", ")));
        }
    }
    assert!(lines.is_empty(), "{} text(s) shown in English though the catalog translates them:\n{}", lines.len(), lines.join("\n"));
}
