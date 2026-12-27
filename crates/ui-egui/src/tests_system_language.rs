//! Settings ▸ General ▸ Language ▸ System default: the language follows the one the host read from the
//! system, until a language is chosen.

use lcc_engine::Session;
use serde_json::{Value, json};

use crate::LccApp;
use crate::UiState;
use crate::headless::Headless;
use crate::i18n::{Locale, set_default_language, set_language};

/// The host's answer, for one test: put back to English when it ends, however it ends.
struct System;

impl System {
    /// None, with a note, in a single-language build: it offers only its language and English.
    fn speaks(language: Locale) -> Option<Self> {
        if lcc_engine::fonts::BUILD_LANGUAGE.is_some() {
            lcc_testkit::skip!(Fonts, "a single-language build offers only its language and English");
            return None;
        }
        set_default_language(language);
        Some(System)
    }
}

impl Drop for System {
    fn drop(&mut self) {
        set_default_language(Locale::En);
        set_language(Locale::En);
    }
}

fn app() -> LccApp {
    LccApp::new(Session::with_demo(), Default::default())
}

fn loaded(saved: &str) -> UiState {
    serde_json::from_str::<UiState>(saved).expect("saved settings").sanitized()
}

#[test]
fn a_new_install_starts_in_the_systems_language() {
    let Some(_system) = System::speaks(Locale::De) else { return };
    let ui = UiState::default();
    assert!(ui.language_system, "a new install follows the system");
    assert_eq!(ui.language, Locale::De);
}

#[test]
fn settings_from_before_keep_their_language() {
    let Some(_system) = System::speaks(Locale::De) else { return };
    for (saved, language) in [(r#"{"language": "en"}"#, Locale::En), (r#"{"language": "fr"}"#, Locale::Fr)] {
        let ui = loaded(saved);
        assert!(!ui.language_system, "{saved}: a saved language is a choice");
        assert_eq!(ui.language, language, "{saved}");
    }
}

#[test]
fn a_saved_system_default_follows_a_changed_system() {
    let Some(_system) = System::speaks(Locale::Ja) else { return };
    let ui = loaded(r#"{"language": "de", "languageSystem": true}"#);
    assert_eq!(ui.language, Locale::Ja, "the system's language now, not the one it resolved to last time");
    let chosen = loaded(r#"{"language": "de", "languageSystem": false}"#);
    assert_eq!(chosen.language, Locale::De, "a chosen language overrides the system");
}

#[test]
fn a_chosen_language_is_saved_and_system_default_returns_to_the_system() {
    let Some(_system) = System::speaks(Locale::De) else { return };
    let mut app = app();
    assert_eq!(crate::menubar::checked(&app, "app.language.system"), Some(true));
    assert_eq!(crate::menubar::checked(&app, "app.language.german"), Some(false), "System default is the one checked");

    // choosing the language the system already has is still a choice
    app.run("app.language.german", json!({})).expect("german");
    assert!(!app.ui.language_system);
    assert_eq!(crate::menubar::checked(&app, "app.language.german"), Some(true));
    assert_eq!(crate::menubar::checked(&app, "app.language.system"), Some(false));

    app.run("app.language.french", json!({})).expect("french");
    let saved = serde_json::to_string(&app.ui).expect("saved");
    assert_eq!(loaded(&saved).language, Locale::Fr, "kept across launches");

    app.run("app.language.system", json!({})).expect("system default");
    assert!(app.ui.language_system);
    assert_eq!(app.ui.language, Locale::De);
    assert_eq!(crate::i18n::language(), Locale::De, "applied at once");
}

#[test]
fn a_script_setting_a_language_chooses_it() {
    let Some(_system) = System::speaks(Locale::De) else { return };
    let mut h = Headless::new(app(), [1280.0, 800.0], 1.0);
    let t = std::time::Duration::from_secs(10);
    let reply = h.request("ui.set", json!({"language": "fr"}), t);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(!h.app.ui.language_system, "a named language overrides the system");
    assert_eq!(h.app.ui.language, Locale::Fr);
    let reply = h.request("ui.set", json!({"languageSystem": true}), t);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(h.app.ui.language, Locale::De);
}

#[test]
fn the_settings_row_offers_system_default() {
    let Some(_system) = System::speaks(Locale::De) else { return };
    let mut h = Headless::new(app(), [1280.0, 900.0], 1.0);
    let t = std::time::Duration::from_secs(10);
    h.app.run("app.language.french", json!({})).expect("french");
    let reply: Value = h.request("engine.execute", json!({"command": "app.settings"}), t);
    assert_eq!(reply["ok"], true, "{reply}");
    h.settle(t);
    let click = |h: &mut Headless, id: &str| {
        let reply = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(reply["ok"], true, "{id}: {reply}");
        h.settle(t);
    };
    click(&mut h, "combo:settingsLanguage");
    click(&mut h, "button:settingsLanguage-system");
    assert!(h.app.ui.language_system, "System default chosen in Settings");
    assert_eq!(h.app.ui.language, Locale::De);
    // the language the system already has, picked from the list, is a choice too
    let german = Locale::for_picker().iter().position(|l| *l == Locale::De).expect("German is listed");
    click(&mut h, "combo:settingsLanguage");
    click(&mut h, &format!("button:settingsLanguage-{german}"));
    assert!(!h.app.ui.language_system, "a language chosen in Settings");
    assert_eq!(h.app.ui.language, Locale::De);
}

#[test]
fn undoing_the_setup_guides_changes_brings_system_default_back() {
    let Some(_system) = System::speaks(Locale::De) else { return };
    let mut app = app();
    app.run("app.gettingStarted", json!({"step": crate::onboarding::STEP_INTERFACE})).expect("the guide");
    let mut h = Headless::new(app, [1280.0, 900.0], 1.0);
    let t = std::time::Duration::from_secs(10);
    h.settle(t);
    let french = Locale::for_picker().iter().position(|l| *l == Locale::Fr).expect("French is listed");
    for id in ["combo:wizardLanguage".to_string(), format!("button:wizardLanguage-{french}")] {
        let reply = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(reply["ok"], true, "{id}: {reply}");
        h.settle(t);
    }
    assert!(!h.app.ui.language_system, "French chosen in the guide");
    let reply = h.request("ui.clickWidget", json!({"id": "button:wizardUndoLook"}), t);
    assert_eq!(reply["ok"], true, "{reply}");
    h.settle(t);
    assert!(h.app.ui.language_system);
    assert_eq!(h.app.ui.language, Locale::De);
}
