use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn edit_open() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.app.ui.only_sections_open(&["light"]);
    h.step();
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn click(h: &mut Headless, params: serde_json::Value) {
    let r = h.request("ui.clickWidget", params.clone(), T);
    assert_eq!(r["ok"], true, "click {params}: {r}");
    h.step();
}

#[test]
fn solo_mode_closes_the_other_sections_when_one_opens() {
    let mut h = edit_open();

    for (command, params) in
        [("view.soloSections", json!({"on": "yes"})), ("section.color", json!({"solo": 1})), ("section.typo", json!({"solo": true}))]
    {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], false, "{command} {params}: {r}");
    }
    assert!(!h.app.ui.solo(crate::module::DEVELOP_RIGHT_COLUMN));
    assert_eq!(h.app.ui.open_sections, ["light"]);
    click(&mut h, json!({"id": "section:mixer"}));
    assert_eq!(h.app.ui.open_sections, ["light", "mixer"], "off: sections open side by side");

    assert_eq!(exec(&mut h, "view.soloSections", json!({})), json!({"soloSections": true}));
    assert_eq!(h.app.ui.open_sections, ["mixer"], "turning it on keeps the section opened last");
    assert_eq!(crate::menubar::checked(&h.app, "view.soloSections"), Some(true));
    h.step();

    click(&mut h, json!({"id": "section:detail"}));
    assert_eq!(h.app.ui.open_sections, ["detail"]);

    exec(&mut h, "section.optics", json!({}));
    assert_eq!(h.app.ui.open_sections, ["optics"]);

    exec(&mut h, "section.optics", json!({}));
    assert!(h.app.ui.open_sections.is_empty());

    assert_eq!(exec(&mut h, "view.soloSections", json!({"on": false})), json!({"soloSections": false}));
    exec(&mut h, "section.light", json!({}));
    exec(&mut h, "section.mixer", json!({}));
    assert_eq!(h.app.ui.open_sections, ["light", "mixer"]);
}

#[test]
fn option_click_opens_just_that_section_and_the_header_menu_turns_solo_mode_on() {
    let mut h = edit_open();
    click(&mut h, json!({"id": "section:mixer"}));

    click(&mut h, json!({"id": "section:light", "alt": true}));
    assert_eq!(h.app.ui.open_sections, ["light"], "⌥-click closes the others");
    click(&mut h, json!({"id": "section:mixer", "alt": true}));
    assert_eq!(h.app.ui.open_sections, ["mixer"], "⌥-click opens a closed section alone");
    assert!(!h.app.ui.solo(crate::module::DEVELOP_RIGHT_COLUMN), "⌥-click doesn't turn Solo Mode on");

    exec(&mut h, "section.calibration", json!({"solo": true}));
    assert_eq!(h.app.ui.open_sections, ["calibration"]);

    click(&mut h, json!({"id": "section:light", "button": "right"}));
    click(&mut h, json!({"id": "columnMenu:solo"}));
    assert!(h.app.ui.solo(crate::module::DEVELOP_RIGHT_COLUMN), "the header's Solo Mode item turns it on");
    assert_eq!(h.app.ui.open_sections, ["calibration"]);
}
