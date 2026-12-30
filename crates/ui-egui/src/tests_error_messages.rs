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
    app.command_failed("keyword.export", "no reason");
    app.toast_error(&egui::Context::default(), "no reason");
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
fn a_message_with_values_is_shown_translated_with_them() {
    let name = "a {kb}\n.jpg";
    let message = lcc_engine::said::message("cannot fit within {kb} KB", &[("kb", &name)]);
    let app = app();
    set_language(Locale::De);
    let shown = app.as_shown(message.clone());
    let refusal = app.as_shown(format!("invalid parameters for `app.export`: {message}"));
    set_language(Locale::En);
    assert_eq!(shown, format!("passt nicht in {name} KB"));
    assert_eq!(refusal, format!("Passt nicht in {name} KB"), "a refusal that names its command is looked up by its reason");
    assert_eq!(app.as_shown(message.clone()), message, "English is what the engine said");
}

#[test]
fn a_fixed_engine_message_is_shown_translated_without_a_lead_in() {
    const RUNNING: &str = "an export is already running: wait for it to finish, or stop it (activity.cancel)";
    let mut app = app();
    set_language(Locale::De);
    app.command_failed("app.export", RUNNING);
    app.toast_error(&egui::Context::default(), RUNNING);
    let toasts = errors(&app);
    set_language(Locale::En);
    assert_eq!(toasts, [Locale::De.tr(RUNNING).to_string()]);
    assert_ne!(toasts[0], RUNNING);
}

#[test]
fn text_the_catalogs_do_not_have_is_left_as_written() {
    set_language(Locale::De);
    let name = "can't read {app}.jpg".to_string();
    let shown = app().as_shown(name.clone());
    set_language(Locale::En);
    assert_eq!(shown, name);
}

#[test]
fn an_export_that_fails_says_why_in_the_language() {
    let dir = std::env::temp_dir().join(format!("export-errors-{}", std::process::id()));
    let mut app = app();
    app.services.write = Some(Box::new(|path, bytes| std::fs::write(path, bytes).map_err(|e| e.to_string())));
    // exports run in the background with this one, as in the app
    app.services.write_shared = Some(std::sync::Arc::new(|path, bytes| std::fs::write(path, bytes).map_err(|e| e.to_string())));
    set_language(Locale::De);
    let ctx = egui::Context::default();
    // two photos: the failures are then listed photo by photo in the export's own message
    let ids: Vec<u64> = app.session.catalog.photos().take(2).map(|p| p.id.0).collect();
    app.run("app.export", json!({"ids": ids, "format": "jpeg", "limitKb": 1, "dir": dir.to_string_lossy(), "background": true})).unwrap();
    assert!(app.export.is_some(), "the export runs in the background");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while app.export.is_some() {
        crate::export_task::poll(&mut app, &ctx);
        assert!(std::time::Instant::now() < deadline, "export did not finish");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let toasts: Vec<String> = app.ui.toasts.iter().map(|t| t.text.clone()).collect();
    set_language(Locale::En);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(toasts.iter().any(|t| t.contains("passt nicht in 1 KB")), "{toasts:?}");
}

#[test]
fn the_activity_summary_translates_the_reason_and_not_the_name() {
    const RUNNING: &str = "an export is already running: wait for it to finish, or stop it (activity.cancel)";
    // (a file named like a message of the catalogs stays as it is)
    let name = crate::video_ui::NOT_FOR_VIDEO;
    let why = lcc_engine::said::message("{name}: {why}", &[("name", &name), ("why", &RUNNING)]);
    set_language(Locale::De);
    let summary = lcc_engine::activity::BatchSummary {
        id: 1,
        seq: 1,
        kind: "export",
        label: "Export".into(),
        done: 1,
        failed: 1,
        total: 1,
        cancelled: false,
        reasons: vec![why.clone()],
        seconds: 0.0,
        reported: false,
    };
    let shown = crate::panels::activity::summary_text(&summary);
    set_language(Locale::En);
    assert!(shown.ends_with(&format!("{name}: {}", Locale::De.tr(RUNNING))), "{shown}");
    assert_eq!(summary.reasons, [why], "what agents read stays English");
}

/// The German toasts after an export of one demo photo with `params`, which is refused.
fn refused_export(mut params: serde_json::Value) -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("export-refused-{}-{}", std::process::id(), params["format"].as_str().unwrap_or("")));
    let mut app = app();
    app.services.write = Some(Box::new(|path, bytes| std::fs::write(path, bytes).map_err(|e| e.to_string())));
    let id = app.session.catalog.photos().next().map(|p| p.id.0).unwrap();
    params["ids"] = json!([id]);
    params["dir"] = json!(dir.to_string_lossy());
    set_language(Locale::De);
    let message = app.run("app.export", params).unwrap_err();
    app.toast_error(&egui::Context::default(), message);
    let toasts = errors(&app);
    set_language(Locale::En);
    let _ = std::fs::remove_dir_all(&dir);
    toasts
}

#[test]
fn an_export_refused_for_one_photo_says_why_in_the_language() {
    let toasts = refused_export(json!({"format": "original"}));
    assert!(toasts.iter().any(|t| t.ends_with("ist ein erzeugtes Demofoto: es hat keine Originaldatei zum Exportieren")), "{toasts:?}");
}

#[test]
fn a_fixed_reason_about_a_photo_is_translated_after_its_name() {
    let toasts = refused_export(json!({"format": "jpeg", "subfolder": "a/b"}));
    assert!(toasts.iter().any(|t| t.contains(": der Unterordner muss ein einzelner Ordnername sein")), "{toasts:?}");
}

#[test]
fn a_reason_inside_a_wrapper_is_translated_with_it() {
    let toasts = refused_export(json!({"format": "png", "watermark": {"image": "/no/such/logo.png"}}));
    let wrapped = "ie Wasserzeichengrafik kann nicht verwendet werden (/no/such/logo.png kann nicht gelesen werden";
    assert!(toasts.iter().any(|t| t.contains(wrapped)), "{toasts:?}");
}

#[test]
fn a_refused_photo_import_says_why_in_the_language() {
    let mut app = app();
    let message = app.run("library.import", json!({"paths": ["/no/such/card"], "subfolder": "a/b"})).unwrap_err();
    assert!(message.ends_with("the subfolder is one folder name (for more levels, choose Folders ▸ Custom…)"), "{message}");
    set_language(Locale::De);
    app.toast_error(&egui::Context::default(), message);
    let toasts = errors(&app);
    set_language(Locale::En);
    assert!(toasts.iter().any(|t| t.starts_with("Der Unterordner ist ein einzelner Ordnername")), "{toasts:?}");
}

#[test]
fn a_launch_notice_about_a_refused_folder_names_it_and_says_why_in_the_language() {
    let why = "a whole drive";
    let notice = lcc_engine::said::message(
        "{path} was not imported: it is {why}. To import from it, choose a folder inside it with File ▸ Import Photos…",
        &[("path", &"/Volumes/CARD {why}"), ("why", &why)],
    );
    set_language(Locale::De);
    let shown = crate::command_error::in_language(&notice);
    set_language(Locale::En);
    assert!(shown.starts_with("/Volumes/CARD {why} wurde nicht importiert: Es ist ein ganzes Laufwerk. "), "{shown}");
}

#[test]
fn the_notice_window_shows_a_remembered_notice_in_the_language() {
    let mut h = Headless::new(app(), [1200.0, 800.0], 1.0);
    let notice = lcc_engine::said::message(
        "{dir} was not opened: {app} opens one catalog at a time. Open it with File ▸ Open Catalog…",
        &[("dir", &"/photos/second")],
    );
    h.app.ui.language = Locale::De;
    h.app.notices.push(notice);
    h.settle(std::time::Duration::from_secs(5));
    let text = h.painted_text().join("\n");
    set_language(Locale::En);
    assert!(text.contains("/photos/second wurde nicht"), "{text}");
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
