use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn links_on(h: &mut Headless, tab: &str) -> BTreeSet<String> {
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": tab}}), T);
    assert_eq!(r["ok"], true, "app.settings {tab}: {r}");
    h.settle(T);
    for _ in 0..3 {
        h.step();
    }
    h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("help:")).map(str::to_string).collect()
}

#[test]
fn settings_help_links_name_known_topics_and_open_the_manual() {
    let opened = Arc::new(Mutex::new(Vec::<String>::new()));
    let o = opened.clone();
    let services = Services {
        open_url: Some(Box::new(move |u: &str| {
            o.lock().unwrap().push(u.to_string());
            Ok(())
        })),
        ..Services::default()
    };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1600.0, 1000.0], 1.0);
    h.settle(T);

    let mut shown = BTreeSet::new();
    for (tab, _) in crate::panels::settings::shown_tabs() {
        let on_tab = links_on(&mut h, tab);

        for topic in &on_tab {
            assert!(crate::help_link::target(topic).is_some(), "Settings ▸ {tab} shows a help link to unknown topic {topic}");
        }
        shown.extend(on_tab);
    }

    let conditional = [
        "autoImport",
        "folderPolling",
        "xmpSidecars",
        "importMetadata",
        "smartPreviews",
        "sam3",
        "semanticSearch",
        // shown once the AI model folder lists a model, like semanticSearch
        "aiAesthetic",
        "autoOrient",
        "faceScan",
        "denoiseModels",
        "rawDecoder",
        // shown where the host can open a control port (the desktop app), not in this test's bare services
        "externalControl",
    ];

    let guide = ["gettingStarted", "tourImport", "tourLibrary", "tourDevelop", "tourAi", "tourOutput", "tourExport"];
    for (topic, _) in crate::help_link::TOPICS {
        if !conditional.contains(topic) && !guide.contains(topic) {
            assert!(shown.contains(*topic), "no Settings page shows the help link {topic}; shown: {shown:?}");
        }
    }

    links_on(&mut h, "general");
    let r = h.request("ui.clickWidget", json!({"id": "help:catalog"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }

    assert_eq!(opened.lock().unwrap().as_slice(), [crate::help_link::url("catalog").unwrap()]);
}

/// The three headings of Settings ▸ External Editing share a topic; each has a help icon of its own.
#[test]
fn each_help_icon_of_external_editing_takes_the_focus_on_its_own_and_opens_the_manual() {
    let opened = Arc::new(Mutex::new(Vec::<String>::new()));
    let o = opened.clone();
    let services = Services {
        open_url: Some(Box::new(move |u: &str| {
            o.lock().unwrap().push(u.to_string());
            Ok(())
        })),
        ..Services::default()
    };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1600.0, 1400.0], 1.0);
    h.settle(T);
    links_on(&mut h, "external");
    let icons: Vec<egui::Rect> = h.app.widgets.iter().filter(|(w, _)| w == "help:externalEditing").map(|(_, r)| *r).collect();
    assert_eq!(icons.len(), 3, "one beside each heading");

    let mut reached = BTreeSet::new();
    for _ in 0..200 {
        if reached.len() == 3 {
            break;
        }
        let r = h.request("ui.key", json!({"key": "Tab"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        let at = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id)).map(|r| r.rect.center());
        let Some(icon) = at.and_then(|at| icons.iter().position(|r| r.contains(at))) else { continue };
        if reached.insert(icon) {
            let before = opened.lock().unwrap().len();
            let r = h.request("ui.key", json!({"key": "Enter"}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(T);
            assert_eq!(opened.lock().unwrap().len(), before + 1, "Enter on icon {icon} opens the manual");
        }
    }
    assert_eq!(reached.len(), 3, "Tab reaches every icon: {reached:?}");
    let url = crate::help_link::url("externalEditing").unwrap();
    assert_eq!(*opened.lock().unwrap(), [url.clone(), url.clone(), url]);
}
