//! The module shell's steps of [`LccApp::ui`] and [`LccApp::raw_input_hook`], kept out of the
//! shared `lib.rs` (U.5): the window's edges (top bar, module bar, strip and right column, left
//! panel, toolbar) as the module asks for them, and Tab held back from focus navigation.

use crate::{LccApp, module, panels, state};

/// The edges, in order (earlier panels take the full edge); returns the module, which draws the
/// centre.
pub(crate) fn edges(app: &mut LccApp, ui: &mut egui::Ui, ctx: &egui::Context) -> &'static dyn module::Module {
    module::sync(app);
    // Visualize Spots is a view of the Remove tool in Develop: it goes with the tool or the module
    if app.ui.visualize_spots && !(app.ui.right == state::RightPanel::Remove && app.ui.module == module::ModuleId::Develop) {
        app.ui.visualize_spots = false;
    }
    module::auto_show(app, ctx);
    let m = module::get(app.ui.module);
    if app.ui.screen_mode != module::ScreenMode::FullScreen && app.ui.screen_mode != module::ScreenMode::FullScreenHidePanels {
        panels::topbar::show(app, ui);
    }
    if module::edge_visible(app, module::Edge::Top) {
        module::module_bar(app, ui);
    }
    panels::library_problem::banner(app, ui);
    if module::edge_visible(app, module::Edge::Right) && !m.own_sides() {
        // (the tool strip that stood at the far right is gone: its show/hide button is in the top
        // bar, Versions is in the left column and About in the Help menu)
        // Library's right column is its Classic panels, unless one of the strip's panels (Versions,
        // History & Activity) is open in its place. The presets are never here: they are a panel
        // of Develop's left column. (The top bar's button folding the side away is part of
        // `edge_visible`.)
        if app.ui.module == module::ModuleId::Library && app.ui.right == state::RightPanel::None {
            panels::classic::right_column(app, ui);
        } else if app.ui.right != state::RightPanel::None {
            right(app, ui);
        }
    }
    if module::edge_visible(app, module::Edge::Left) && !m.own_sides() {
        left(app, ui);
    }
    if app.ui.toolbar && app.ui.screen_mode != module::ScreenMode::FullScreenHidePanels {
        m.toolbar(ui, app);
    }
    m
}

/// The shared panels draw only their contents (upstream's docking hosts them); the Classic edges give
/// them their resizable sides.
fn right(app: &mut LccApp, ui: &mut egui::Ui) {
    // the left sidebar is laid out after this panel: leave it its room
    let reserve = if app.ui.left_panel { state::LEFT_WIDTH.min } else { 0.0 };
    let width = app.ui.right_width;
    let drag =
        panels::side_column(ui, false, "right_panel", egui::Frame::NONE, width, state::RIGHT_WIDTH, reserve, |ui| panels::right::show(app, ui));
    if let Some(d) = drag {
        app.ui.set_side_width(false, d);
    }
}

fn left(app: &mut LccApp, ui: &mut egui::Ui) {
    let width = app.ui.left_width;
    let drag = panels::side_column(ui, true, "left_panel", egui::Frame::NONE, width, state::LEFT_WIDTH, 0.0, |ui| panels::left::show(app, ui));
    if let Some(d) = drag {
        app.ui.set_side_width(true, d);
    }
}

/// Tab outside a text field toggles panels (Classic): keep it from moving egui's focus. A Tab
/// the keymap gives no command (the Alternative set's) moves the keyboard focus, as usual. With a
/// dialog or window over the app (`keyboard::modal_open`) Tab is the dialog's: it moves the focus,
/// and nothing is held back.
pub(crate) fn defer_tabs(app: &mut LccApp, raw: &mut egui::RawInput) {
    // a dialog or window over the app owns Tab: it moves the focus through that surface, and a
    // press held back here would wait in `deferred_tabs` and fold the side panels once it closes
    // (checked first: a Tab queued on the frame the dialog opened goes even while a field is edited)
    if crate::keyboard::modal_open(app) {
        app.deferred_tabs.clear();
        return;
    }
    if app.text_focus || app.recording_shortcut.is_some() {
        return;
    }
    crate::shortcuts::set_active(app.ui.settings.keymap_set);
    let keymap = &app.ui.settings.keymap;
    let deferred = &mut app.deferred_tabs;
    raw.events.retain(|e| match e {
        egui::Event::Key { key: egui::Key::Tab, pressed, modifiers, .. } if crate::shortcuts::tab_bound(keymap, *modifiers) => {
            if *pressed {
                deferred.push(*modifiers);
            }
            false
        }
        _ => true,
    });
}

#[cfg(test)]
mod tests {
    use crate::shortcuts::KeymapSet;
    use crate::{LccApp, Services};

    fn tab(shift: bool) -> egui::Event {
        let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        egui::Event::Key { key: egui::Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// The Classic set's Tab hides the side panels and does not move the focus; in the
    /// Alternative set, where no command has Tab, Tab moves the keyboard focus.
    #[test]
    fn only_a_tab_the_keymap_binds_is_held_back_from_focus_navigation() {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut raw = egui::RawInput { events: vec![tab(false), tab(true)], ..Default::default() };
        super::defer_tabs(&mut app, &mut raw);
        assert!(raw.events.is_empty() && app.deferred_tabs.len() == 2, "Classic: Tab and Shift+Tab are commands");
        app.deferred_tabs.clear();
        app.ui.settings.keymap_set = KeymapSet::Alternative;
        let mut raw = egui::RawInput { events: vec![tab(false), tab(true)], ..Default::default() };
        super::defer_tabs(&mut app, &mut raw);
        assert_eq!(raw.events.len(), 2, "Alternative: Tab moves the focus");
        assert!(app.deferred_tabs.is_empty());
        crate::shortcuts::set_active(KeymapSet::Classic);
        app.ui.settings.keymap_set = KeymapSet::Classic;
        app.ui.dialog = Some(crate::state::Dialog::NewSmartAlbum { name: String::new(), parent: None });
        let mut raw = egui::RawInput { events: vec![tab(false)], ..Default::default() };
        app.deferred_tabs.push(egui::Modifiers::NONE);
        app.text_focus = true;
        super::defer_tabs(&mut app, &mut raw);
        assert_eq!(raw.events.len(), 1, "a dialog is open: its Tab reaches egui's focus navigation");
        assert!(app.deferred_tabs.is_empty(), "and no Tab waits to toggle the panels after it closes");
        // the keymap editor recording a key inside a modal (Settings ▸ Shortcuts) still sees the Tab
        app.text_focus = false;
        app.recording_shortcut = Some(String::new());
        let mut raw = egui::RawInput { events: vec![tab(false)], ..Default::default() };
        super::defer_tabs(&mut app, &mut raw);
        assert_eq!(raw.events.len(), 1, "a Tab pressed while recording a shortcut is left for the recorder");
        crate::shortcuts::set_active(KeymapSet::Classic);
    }
}
