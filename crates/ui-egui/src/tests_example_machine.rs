//! `example_machine`: pictures for publication show a made-up computer, never the one they are taken on.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services, example_machine};

const SETTLE: Duration = Duration::from_secs(60);

fn screen(example: bool, command: &str, params: serde_json::Value) -> (Headless, String) {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services::default());
    app.example_machine = example.then(|| Box::new(example_machine::Machine::pictures()));
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    let r = h.request("engine.execute", json!({"command": command, "params": params}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..90 {
        h.step();
    }
    h.settle(SETTLE);
    let text = h.painted_text().join("\n");
    (h, text)
}

#[test]
fn settings_sync_shows_a_made_up_computer_and_starts_nothing() {
    let (h, text) = screen(true, "app.settings", json!({"tab": "sync"}));
    assert!(text.contains(example_machine::ADDRESS), "the documentation address is shown: {text}");
    assert_eq!(h.app.peer_sync.shown_name(), example_machine::DEVICE_NAME, "not this computer's name");
    assert!(!h.app.peer_sync.started, "the sync service is not started for a picture");
    assert!(text.contains("/ 10 GB"), "made-up room for previews: {text}");
    // (this demo session can't sync: a search it had asked for would have left its error here)
    assert!(h.app.peer_sync.errors.is_empty(), "no search of the network was asked for: {:?}", h.app.peer_sync.errors);
}

#[test]
fn getting_started_describes_the_made_up_computer_only_when_asked() {
    let (_, text) = screen(true, "app.gettingStarted", json!({"step": 0}));
    assert!(text.contains(example_machine::GRAPHICS_CARD) && text.contains("16 GB"), "{text}");
    let (_, text) = screen(false, "app.gettingStarted", json!({"step": 0}));
    assert!(!text.contains(example_machine::GRAPHICS_CARD), "a person sees their own computer: {text}");
}

#[test]
fn settings_ai_models_shows_a_made_up_model_folder_only_when_asked() {
    // the folder is below the model list, which is longer in a build of the whole workspace: scroll to it
    let ai = |example| {
        let (mut h, _) = screen(example, "app.settings", json!({"tab": "ai"}));
        crate::settings_screen::reveal(&mut h, "button:samFolderChoose");
        h.painted_text().join("\n")
    };
    let text = ai(true);
    assert!(text.contains(example_machine::SAM3_DIR), "{text}");
    let text = ai(false);
    assert!(text.contains("SAM 3 model folder"), "the folder's section is on screen: {text}");
    assert!(!text.contains(example_machine::SAM3_DIR), "a person sees their own folder: {text}");
}

#[test]
fn the_made_up_computer_has_found_and_paired_no_device() {
    let mut status = json!({"found": [{"name": "a"}], "paired": [{"name": "b"}], "offers": [{}], "addresses": ["10.0.0.2:1"]});
    example_machine::sync_status(&mut status, example_machine::DEVICE_NAME);
    for list in ["found", "paired", "offers"] {
        assert_eq!(status[list], json!([]), "{list}");
    }
    assert_eq!(status["addresses"], json!([example_machine::ADDRESS]));
}
