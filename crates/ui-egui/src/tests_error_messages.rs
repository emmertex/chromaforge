//! How a command's error reads in another language, and what agents get.

use serde_json::json;

use crate::headless::Headless;
use crate::i18n::{Locale, set_language};
use crate::{LccApp, Services, ToastKind};

fn bad() -> serde_json::Value {
    json!({"control": "no.such.control", "value": 1.0})
}

fn app() -> LccApp {
    LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

fn errors(app: &LccApp) -> Vec<String> {
    app.ui.toasts.iter().filter(|t| t.kind == ToastKind::Error).map(|t| t.text.clone()).collect()
}

/// The toast after `develop.set` of an unknown control fails in `language`, and the engine's own message.
fn failed_set(language: Locale) -> (String, String) {
    let mut app = app();
    let message = app.run("develop.set", bad()).unwrap_err();
    set_language(language);
    let ctx = egui::Context::default();
    let mut toast = String::new();
    let mut output = ctx.run_ui(Default::default(), |ui| {
        assert!(app.run_reported(ui.ctx(), "develop.set", bad()).is_none(), "the command fails");
        toast = errors(&app).join("|");
    });
    output.textures_delta.clear();
    set_language(Locale::En);
    (toast, message)
}

#[test]
fn in_another_language_a_command_error_says_first_what_failed() {
    let (toast, message) = failed_set(Locale::De);
    let label = lcc_engine::command_specs().iter().find(|c| c.id == "develop.set").unwrap().label;
    let what = Locale::De.tr(label).trim_end_matches('…');
    assert_ne!(what, label.trim_end_matches('…'), "the label is translated");
    assert!(toast.starts_with(&format!("„{what}“ ist fehlgeschlagen: ")), "{toast}");
    assert!(toast.ends_with(&crate::state::plain_toast_text(message)), "and then the reason: {toast}");
}

#[test]
fn in_english_a_command_error_is_the_reason_alone() {
    let (toast, message) = failed_set(Locale::En);
    assert_eq!(toast, crate::state::plain_toast_text(message));
}

#[test]
fn braces_and_line_breaks_in_a_reason_are_shown_as_written() {
    set_language(Locale::De);
    let hostile = "no file {what} {e} {\n}".to_string();
    let shown = crate::command_error::with_lead_in("develop.set", hostile.clone());
    set_language(Locale::En);
    assert!(shown.starts_with('„') && shown.ends_with(&hostile), "{shown}");
}

#[test]
fn a_reason_already_in_the_language_gets_no_lead_in() {
    set_language(Locale::De);
    let german = Locale::De.tr(crate::video_ui::NOT_FOR_VIDEO).to_string();
    let shown = crate::command_error::with_lead_in("develop.set", german.clone());
    set_language(Locale::En);
    assert_ne!(german, crate::video_ui::NOT_FOR_VIDEO, "the catalog has it");
    assert_eq!(shown, german);
}

#[test]
fn a_menu_or_window_that_toasts_the_error_itself_says_what_failed_too() {
    let mut app = app();
    set_language(Locale::De);
    let ctx = egui::Context::default();
    let message = app.run("develop.set", bad()).unwrap_err();
    app.toast_error(&ctx, message.clone());
    app.toast_error(&ctx, "something else");
    let toasts = errors(&app);
    set_language(Locale::En);
    assert!(toasts.iter().any(|t| t.starts_with('„') && t.ends_with(&crate::state::plain_toast_text(message.clone()))), "{toasts:?}");
    assert!(toasts.iter().any(|t| t == "something else"), "other text is left alone: {toasts:?}");
}

#[test]
fn the_status_line_says_what_failed_and_keeps_the_english_reason_stored() {
    let mut h = Headless::new(app(), [1600.0, 900.0], 1.0);
    h.app.ui.language = Locale::De;
    h.step();
    set_language(Locale::De);
    let message = h.app.run("develop.set", bad()).unwrap_err();
    h.step();
    h.step();
    let painted = h.view.painted_text().join("\n");
    set_language(Locale::En);
    assert_eq!(h.app.ui.status, message, "what agents read");
    assert!(painted.contains("ist fehlgeschlagen: "), "{painted}");
}

#[test]
fn a_command_of_the_app_is_named_by_its_menu_label() {
    set_language(Locale::De);
    let (id, label) = crate::menus::ui_commands().map(|c| (c.0, c.1)).find(|c| c.1.ends_with('…') && Locale::De.tr(c.1) != c.1).unwrap();
    let shown = crate::command_error::with_lead_in(id, "no reason".to_string());
    let unknown = crate::command_error::with_lead_in("no.such.command", "no reason".to_string());
    set_language(Locale::En);
    let what = Locale::De.tr(label).trim_end_matches('…');
    assert!(shown.contains(&format!("„{what}“")), "{shown}");
    assert_eq!(unknown, "no reason");
}

#[test]
fn an_engine_command_run_on_the_session_says_what_failed_too() {
    let mut app = app();
    set_language(Locale::De);
    app.toast_command_error(&egui::Context::default(), "keyword.export", "no reason");
    let toasts = errors(&app);
    set_language(Locale::En);
    assert!(toasts.iter().any(|t| t.starts_with('„') && t.ends_with("no reason")), "{toasts:?}");
}

#[test]
fn an_ai_command_that_fails_says_what_failed() {
    let mut app = app();
    set_language(Locale::De);
    let failed = app.run("photo.autoOrient", json!({"ids": "not a list"})).is_err();
    let toasts = errors(&app);
    set_language(Locale::En);
    assert!(failed, "the command fails");
    assert!(toasts.iter().all(|t| t.starts_with('„')) && !toasts.is_empty(), "{toasts:?}");
}

#[test]
fn an_agent_reads_the_english_reason_in_any_language() {
    let mut h = Headless::new(app(), [1200.0, 800.0], 1.0);
    let ask = |h: &mut Headless| {
        h.request("engine.execute", json!({"command": "develop.set", "params": bad()}), std::time::Duration::from_secs(30))["error"].clone()
    };
    let english = ask(&mut h);
    h.app.ui.language = Locale::De;
    set_language(Locale::De);
    let german = ask(&mut h);
    set_language(Locale::En);
    assert!(english.as_str().is_some_and(|e| !e.is_empty()), "the command fails: {english}");
    assert_eq!(german, english);
}
