use crate::LccApp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Recorder,

    Modal,

    Popup,

    Widget,

    Window,
}

pub const PASS_THROUGH: &[&str] = &["app.quit"];

pub fn modal_open(app: &LccApp) -> bool {
    answer_waiting(app) || !app.ui.fullscreen && tool_window_open(app)
}

pub(crate) fn answer_waiting(app: &LccApp) -> bool {
    app.ui.dialog.is_some()
        || app.help.open
        // the quit questions and the settings-file notice
        || app.quit_prompt.is_some()
        || app.task_drain.is_some()
        || !app.notices.is_empty()
        || catalog_dialog_modal(app)
        || app.onboarding.wizard.is_some()
        || crate::torn_notice::open(app)
        || library_problem_modal(app)

        || app.modern_sheets.export.is_some()
        || crate::edit_in::modal_open()
        || app.custom_metadata_up
        || native_question_open(app)
}

#[cfg(not(target_arch = "wasm32"))]
fn native_question_open(app: &LccApp) -> bool {
    crate::panels::connections::resave_asked() || crate::panels::peer_sync::question_open(app) || crate::panels::tether_bar::settings_open()
}

#[cfg(target_arch = "wasm32")]
fn native_question_open(_: &LccApp) -> bool {
    false
}

fn tool_window_open(app: &LccApp) -> bool {
    app.ui.identity_plate.setup.is_some()
        || app.duplicates.as_ref().is_some_and(|f| f.open)
        || app.import_report.as_ref().is_some_and(|r| r.open)
        || crate::camera_roll::prompt_due(app)
        || native_window_open(app)
}

#[cfg(not(target_arch = "wasm32"))]
fn catalog_dialog_modal(app: &LccApp) -> bool {
    app.catalog_ui.dialog.as_ref().is_some_and(|d| !matches!(d, crate::catalog_ui::CatalogDialog::Welcome { .. }))
}

#[cfg(target_arch = "wasm32")]
fn catalog_dialog_modal(_: &LccApp) -> bool {
    false
}

fn library_problem_modal(app: &LccApp) -> bool {
    app.library_problem.as_ref().is_some_and(|p| p.opening || p.upgrading || (!p.dismissed && p.chooser.as_ref().is_some_and(|c| c.over.is_some())))
}

#[cfg(not(target_arch = "wasm32"))]
fn native_window_open(app: &LccApp) -> bool {
    app.review_comments.open || plugin_window_open(app)
}

#[cfg(target_arch = "wasm32")]
fn native_window_open(_: &LccApp) -> bool {
    false
}

/// Plug-in Manager (with Marketplace tab), a plug-in window ([`crate::panels::plugins::modal_open`]), or the
/// Marketplace signer question ([`crate::panels::marketplace::modal_open`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn plugin_window_open(app: &LccApp) -> bool {
    crate::panels::plugins::modal_open(app) || crate::panels::marketplace::modal_open()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn plugin_window_open(_: &LccApp) -> bool {
    false
}

pub(crate) fn close_tool_window(app: &mut LccApp) -> Option<&'static str> {
    if app.ui.fullscreen || answer_waiting(app) || plugin_window_open(app) || crate::camera_roll::prompt_due(app) {
        return None;
    }
    if app.ui.identity_plate.setup.is_some() && app.run("dialog.identityPlateSetup", serde_json::json!({"close": "cancel"})).is_ok() {
        return Some("identityPlate");
    }
    if let Some(r) = app.import_report.as_mut().filter(|r| r.open) {
        r.open = false;
        return Some("importWarnings");
    }
    #[cfg(not(target_arch = "wasm32"))]
    if app.review_comments.open {
        app.review_comments.open = false;
        return Some("reviewComments");
    }
    if let Some(f) = app.duplicates.as_mut().filter(|f| f.open) {
        f.open = false;

        app.renderer.forget_duplicates();
        return Some("findDuplicates");
    }
    None
}

pub fn owner(app: &LccApp, ctx: &egui::Context) -> Owner {
    if app.recording_shortcut.is_some() {
        Owner::Recorder
    } else if modal_open(app) {
        Owner::Modal
    } else if egui::Popup::is_any_open(ctx) {
        Owner::Popup
    } else if app.ui.name_edit.is_some() || crate::shortcuts::keyboard_owned(app, ctx) {
        Owner::Widget
    } else {
        Owner::Window
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuChoice {
    Run,

    Drop,

    TextField,
}

pub fn menu_choice(owner: Owner, command: &str, shortcut: Option<&str>, text_focus: bool) -> MenuChoice {
    if text_focus && shortcut.is_some_and(|sc| crate::menubar::TEXT_EDIT_SHORTCUTS.contains(&sc)) {
        return MenuChoice::TextField;
    }
    match owner {
        Owner::Recorder | Owner::Modal | Owner::Popup if !PASS_THROUGH.contains(&command) => MenuChoice::Drop,
        _ => MenuChoice::Run,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_modal_or_an_open_popup_drops_menu_shortcuts_but_quit_and_text_editing() {
        for owner in [Owner::Modal, Owner::Recorder, Owner::Popup] {
            let choice = |command: &str, sc: Option<&str>, focus: bool| menu_choice(owner, command, sc, focus);
            for (command, sc) in [
                ("view.zoomIn", "Cmd+="),
                ("view.zoomOut", "Cmd+-"),
                ("library.deleteRejected", "Cmd+Delete"),
                ("app.settings", "Cmd+,"),
                ("view.toggleLeft", "F7"),
                ("view.grid", "G"),
            ] {
                assert_eq!(choice(command, Some(sc), false), MenuChoice::Drop, "{owner:?} keeps {sc} from the photos behind it");
            }
            assert_eq!(choice("app.about", None, false), MenuChoice::Drop, "{owner:?}: an item without a shortcut (About) waits too");
            assert_eq!(choice("app.quit", Some("Cmd+Q"), false), MenuChoice::Run, "{owner:?}: Quit works over a modal");
            assert_eq!(choice("view.zoomIn", Some("Cmd+W"), false), MenuChoice::Drop, "{owner:?}: a command the user put on ⌘W waits too");
            assert_eq!(choice("edit.copy", Some("Cmd+C"), true), MenuChoice::TextField, "{owner:?}: ⌘C copies from the modal's text field");
            assert_eq!(choice("edit.copy", Some("Cmd+C"), false), MenuChoice::Drop, "{owner:?}: with no field focused, ⌘C waits");
            assert_eq!(choice("view.zoomIn", Some("Cmd+="), true), MenuChoice::Drop, "{owner:?}: a field doesn't let other shortcuts out");
        }
    }

    #[test]
    fn the_window_runs_menu_shortcuts_and_a_text_field_keeps_its_editing_keys() {
        for owner in [Owner::Window, Owner::Widget] {
            let choice = |command: &str, sc: Option<&str>, focus: bool| menu_choice(owner, command, sc, focus);
            for (command, sc) in [
                ("view.zoomIn", "Cmd+="),
                ("view.zoomOut", "Cmd+-"),
                ("library.deleteRejected", "Cmd+Delete"),
                ("app.settings", "Cmd+,"),
                ("app.quit", "Cmd+Q"),
                ("view.toggleLeft", "F7"),
                ("view.grid", "G"),
            ] {
                assert_eq!(choice(command, Some(sc), false), MenuChoice::Run, "{owner:?} runs {sc}");
                assert_eq!(choice(command, Some(sc), true), MenuChoice::Run, "{owner:?} runs {sc} while typing");
            }
            assert_eq!(choice("app.about", None, false), MenuChoice::Run, "{owner:?}: About opens");
            for sc in crate::menubar::TEXT_EDIT_SHORTCUTS {
                assert_eq!(choice("edit.copy", Some(sc), true), MenuChoice::TextField, "{owner:?}: {sc} edits the field");
                assert_eq!(choice("edit.copy", Some(sc), false), MenuChoice::Run, "{owner:?}: {sc} runs its command with no field focused");
            }
        }
    }
}
