//! Grid on the Secondary Display and the primary window are one place: asking for it on one display takes it from the
//! other, which then shows what the asking display showed (as Lightroom Classic does). A mode asked for twice closes the
//! Secondary Display.

use serde_json::json;

use crate::module::{ModuleId, SecondMode};
use crate::state::ViewMode;
use crate::{LccApp, Services};

fn app() -> LccApp {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let ids: Vec<u64> = app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
    app.run("module.library", json!({})).unwrap();
    app
}

fn run(app: &mut LccApp, id: &str) {
    app.run(id, json!({})).unwrap_or_else(|e| panic!("{id}: {e}"));
}

/// The primary window in `view`, the Secondary Display open in `mode`, as a person gets there.
fn start(view: &str, mode: &str) -> LccApp {
    let mut app = app();
    run(&mut app, view);
    // a state with both displays in Grid can't be reached, so the Secondary is set first and the primary after it
    run(&mut app, mode);
    app
}

#[test]
fn the_secondary_asking_for_grid_takes_it_from_the_primary() {
    let mut app = start("view.photoGrid", "second.loupe");
    run(&mut app, "second.grid");
    assert_eq!(app.ui.second_mode, SecondMode::Grid, "the Secondary shows Grid");
    assert_eq!(app.ui.view, ViewMode::Detail, "the primary gave Grid up and shows the Secondary's old mode, the loupe");
}

#[test]
fn the_secondary_asking_for_grid_leaves_a_primary_that_is_not_in_grid() {
    let mut app = start("view.loupe", "second.loupe");
    run(&mut app, "second.grid");
    assert_eq!(app.ui.second_mode, SecondMode::Grid);
    assert_eq!(app.ui.view, ViewMode::Detail, "nothing to take from the primary");
}

#[test]
fn the_primary_asking_for_grid_takes_it_from_the_secondary() {
    let mut app = start("view.loupe", "second.grid");
    run(&mut app, "view.photoGrid");
    assert_eq!(app.ui.view, ViewMode::PhotoGrid, "the primary shows Grid");
    assert_eq!(app.ui.second_mode, SecondMode::Loupe, "the Secondary shows the primary's old mode, the loupe");
}

#[test]
fn the_display_giving_grid_up_takes_the_other_displays_old_mode_survey() {
    let mut app = start("view.survey", "second.grid");
    run(&mut app, "view.photoGrid");
    assert_eq!(app.ui.view, ViewMode::PhotoGrid);
    assert_eq!(app.ui.second_mode, SecondMode::Survey, "the primary was in Survey");
}

#[test]
fn a_secondary_in_compare_gives_the_primary_compare_when_it_asks_for_grid() {
    let mut app = start("view.photoGrid", "second.compare");
    run(&mut app, "second.grid");
    assert_eq!(app.ui.second_mode, SecondMode::Grid);
    assert_eq!(app.ui.view, ViewMode::Compare, "the Secondary was in Compare");
}

#[test]
fn the_square_grid_counts_as_grid() {
    let mut app = start("view.squareGrid", "second.loupe");
    run(&mut app, "second.grid");
    assert_eq!(app.ui.view, ViewMode::Detail);
    assert_eq!(app.ui.second_mode, SecondMode::Grid);
}

#[test]
fn a_secondary_in_grid_is_free_while_the_primary_is_in_develop() {
    let mut app = start("view.loupe", "second.loupe");
    run(&mut app, "module.develop");
    run(&mut app, "second.grid");
    assert_eq!(app.ui.module, ModuleId::Develop, "the primary stays in Develop");
    assert_eq!(app.ui.view, ViewMode::Detail);
    assert_eq!(app.ui.second_mode, SecondMode::Grid);
}

#[test]
fn going_to_develop_and_back_leaves_a_loupe_secondary_alone() {
    let mut app = start("view.photoGrid", "second.loupe");
    run(&mut app, "module.develop");
    run(&mut app, "module.library");
    assert_eq!(app.ui.view, ViewMode::PhotoGrid);
    assert_eq!(app.ui.second_mode, SecondMode::Loupe);
}

#[test]
fn the_secondarys_other_modes_never_touch_the_primary() {
    let mut app = start("view.photoGrid", "second.loupe");
    for mode in ["second.compare", "second.survey", "second.live", "second.locked", "second.loupe"] {
        run(&mut app, mode);
        assert_eq!(app.ui.view, ViewMode::PhotoGrid, "{mode}: the primary stays in Grid");
        assert_eq!(app.ui.module, ModuleId::Library, "{mode}: and in Library");
    }
}

#[test]
fn the_primary_changing_view_leaves_a_secondary_that_is_not_in_grid() {
    let mut app = start("view.photoGrid", "second.compare");
    for view in ["view.loupe", "view.survey", "view.photoGrid"] {
        run(&mut app, view);
        assert_eq!(app.ui.second_mode, SecondMode::Compare, "{view}: the Secondary stays in Compare");
    }
}

#[test]
fn a_mode_asked_for_twice_closes_the_secondary_and_a_third_time_opens_it() {
    for mode in ["second.grid", "second.loupe", "second.compare", "second.survey"] {
        let mut app = app();
        run(&mut app, "view.loupe");
        run(&mut app, mode);
        assert!(app.ui.second_window, "{mode}: opens");
        run(&mut app, mode);
        assert!(!app.ui.second_window, "{mode}: asked again, closes");
        run(&mut app, mode);
        assert!(app.ui.second_window, "{mode}: asked with it closed, opens in that mode");
        assert_eq!(app.ui.second_mode, SecondMode::parse(mode.trim_start_matches("second.")).unwrap(), "{mode}");
    }
}

#[test]
fn another_mode_switches_an_open_secondary_without_closing_it() {
    let mut app = app();
    run(&mut app, "second.grid");
    run(&mut app, "second.loupe");
    assert!(app.ui.second_window);
    assert_eq!(app.ui.second_mode, SecondMode::Loupe);
}

mod frame {
    use std::time::Duration;

    use super::*;
    use crate::headless::Headless;

    fn headless(app: LccApp) -> Headless {
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.settle(Duration::from_secs(120));
        h
    }

    #[test]
    fn grid_on_both_displays_in_saved_settings_stays_with_the_main_window() {
        let mut app = app();
        run(&mut app, "view.photoGrid");
        app.ui.second_window = true;
        app.ui.second_mode = SecondMode::Grid;
        let h = headless(app);
        assert!(h.app.ui.view.is_grid(), "the main window keeps Grid");
        assert_eq!(h.app.ui.second_mode, SecondMode::Loupe, "the Secondary gives it up");
    }

    #[test]
    fn a_view_the_interface_sets_without_a_command_still_takes_grid() {
        let app = start("view.loupe", "second.grid");
        let mut h = headless(app);
        assert_eq!(h.app.ui.second_mode, SecondMode::Grid);
        h.app.ui.view = ViewMode::PhotoGrid;
        h.step();
        assert_eq!(h.app.ui.second_mode, SecondMode::Loupe, "the primary asked for Grid directly, so the Secondary gave it up");
        assert!(h.app.ui.view.is_grid());
    }
}

#[test]
fn a_restored_secondary_in_grid_does_not_take_it_from_the_main_window() {
    let mut ui = crate::state::UiState { module: ModuleId::Library, view: ViewMode::PhotoGrid, ..Default::default() };
    crate::window_config::apply_catalog_record(&mut ui, &json!({"secondary": {"open": true, "view": "grid"}}));
    assert!(ui.second_window, "the Secondary opens");
    assert_eq!(ui.second_mode, SecondMode::Loupe, "without Grid, which the main window shows");
    assert_eq!(ui.view, ViewMode::PhotoGrid);
}
