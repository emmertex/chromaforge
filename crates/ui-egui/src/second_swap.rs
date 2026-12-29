//! Grid is in one place at a time: the primary window's Library Grid or the Secondary Display's Grid, never both
//! (Lightroom Classic 16.0, ticket observations 2026-12-16). The display that asks for Grid gets it; the other display
//! takes the mode the asking display had.
//!
//! The primary view has many writers, so this doesn't hook each one: [`reconcile`] compares the state with what was
//! shown before (the state before a command, or the last frame's) and settles a clash from there.

use serde_json::json;

use crate::LccApp;
use crate::module::{ModuleId, SecondMode};
use crate::state::ViewMode;

/// What the two displays showed at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The primary window shows a Library grid.
    primary_grid: bool,
    /// The primary window's view, for the mode the Secondary takes when it gives Grid up.
    primary_view: ViewMode,
    /// The Secondary Display is open and in Grid.
    second_grid: bool,
    /// The Secondary's mode, open or not, for the view the primary takes when it gives Grid up.
    second_mode: SecondMode,
}

impl Seen {
    pub fn of(app: &LccApp) -> Seen {
        Seen {
            primary_grid: app.ui.module == ModuleId::Library && app.ui.view.is_grid(),
            primary_view: app.ui.view,
            second_grid: app.ui.second_window && app.ui.second_mode == SecondMode::Grid,
            second_mode: app.ui.second_mode,
        }
    }
}

impl Seen {
    /// This moment as if both displays had been in Grid already: nobody just asked, so the main window keeps it.
    pub fn both_in_grid(self) -> Seen {
        Seen { primary_grid: true, second_grid: true, ..self }
    }
}

/// The mode the Secondary takes in place of Grid when the primary asks for it: what the primary showed, or the loupe
/// for a view the Secondary has no mode for (the grids, Reference, People).
fn second_mode_for(view: ViewMode) -> SecondMode {
    match view {
        ViewMode::Compare => SecondMode::Compare,
        ViewMode::Survey => SecondMode::Survey,
        _ => SecondMode::Loupe,
    }
}

/// The primary view command that shows what the Secondary showed; the loupe for a mode with no primary view.
fn view_command_for(mode: SecondMode) -> &'static str {
    match mode {
        SecondMode::Compare => "view.compare",
        SecondMode::Survey => "view.survey",
        _ => "view.loupe",
    }
}

/// Settle a clash of two Grids after something changed the displays from `before`: whoever just took Grid keeps it, and
/// the other display shows what the asking one showed.
pub fn reconcile(app: &mut LccApp, before: Seen) {
    let now = Seen::of(app);
    if app.swapping || !(now.primary_grid && now.second_grid) {
        return;
    }
    app.swapping = true;
    settle(app, before);
    app.swapping = false;
}

fn settle(app: &mut LccApp, before: Seen) {
    let secondary_asked = !before.second_grid;
    let primary_asked = !before.primary_grid;
    if secondary_asked && !primary_asked {
        // Compare and Survey need photos to show; the loupe doesn't
        let wanted = view_command_for(before.second_mode);
        if app.run(wanted, json!({})).is_err() {
            let _ = app.run("view.loupe", json!({}));
        }
    } else {
        // the primary asked (also when both did, as when settings are restored)
        app.ui.second_mode = second_mode_for(before.primary_view);
    }
}
