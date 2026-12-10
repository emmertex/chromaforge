use serde_json::json;

use crate::state::{StartupView, UiState, ViewMode};
use crate::{LccApp, Services};

fn app() -> LccApp {
    LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

#[test]
fn the_grid_choice_survives_a_restart() {
    let mut a = app();
    assert_eq!(a.run("view.squareGrid", json!({})), Ok(serde_json::Value::Null));
    assert_eq!(a.ui.view, ViewMode::SquareGrid);
    assert_eq!(a.ui.grid_style, ViewMode::SquareGrid);

    a.ui.view = ViewMode::Detail;
    let saved = serde_json::to_string(&a.ui).unwrap();
    let back = serde_json::from_str::<UiState>(&saved).unwrap().sanitized();
    assert_eq!(back.settings.startup_view, StartupView::Last);
    assert_eq!(back.grid_style, ViewMode::SquareGrid, "the grid style is saved");
    assert_eq!(back.view, ViewMode::Detail, "StartupView::Last keeps the last view");

    let mut relaunched = app();
    relaunched.ui = back;
    assert_eq!(relaunched.run("view.gridToggle", json!({})), Ok(serde_json::Value::Null));
    assert_eq!(relaunched.ui.view, ViewMode::SquareGrid);

    let odd: UiState = serde_json::from_str(r#"{"view": "detail", "gridStyle": "people"}"#).unwrap();
    assert_eq!(odd.sanitized().grid_style, ViewMode::PhotoGrid);
}

#[test]
fn g_toggles_the_grids_and_comes_back_to_the_chosen_style() {
    let mut a = app();
    a.run("view.squareGrid", json!({})).unwrap();
    a.run("view.gridToggle", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::PhotoGrid, "G toggles between the two grids");
    a.run("view.gridToggle", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::SquareGrid);

    a.run("view.detail", json!({})).unwrap();
    a.run("view.gridToggle", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::SquareGrid);

    a.run("view.photoGrid", json!({})).unwrap();
    assert_eq!(a.ui.grid_style, ViewMode::PhotoGrid);
    a.run("view.detail", json!({})).unwrap();
    a.run("view.gridToggle", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::PhotoGrid);
}

#[test]
fn g_leaves_the_full_screen_preview_on_the_chosen_grid() {
    let mut a = app();
    let first = a.session.visible().first().map(|p| p.0).expect("the demo catalog has photos");
    a.run("library.select", json!({"ids": [first]})).unwrap();
    a.run("view.squareGrid", json!({})).unwrap();
    a.run("view.detail", json!({})).unwrap();
    a.run("view.fullScreenPreview", json!({})).unwrap();
    assert!(a.ui.fullscreen);
    a.run("view.gridToggle", json!({})).unwrap();
    assert!(!a.ui.fullscreen, "G leaves the full-screen preview");
    assert_eq!(a.ui.view, ViewMode::SquareGrid, "the grid the user chose, even over a grid view");
    assert_eq!(a.ui.grid_style, ViewMode::SquareGrid, "the choice is untouched");
}

#[test]
fn esc_from_a_photo_returns_to_the_chosen_grid_style() {
    let mut a = app();
    a.run("view.squareGrid", json!({})).unwrap();

    a.run("view.detail", json!({})).unwrap();
    if let Some(l) = a.ui.layouts.get_mut(&crate::module::ModuleId::Library) {
        l.view = Some(ViewMode::Detail);
    }
    a.run("view.back", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::SquareGrid, "the chosen grid style, not Photo Grid");
}

#[test]
fn grid_fallbacks_use_the_chosen_style() {
    let mut a = app();
    a.run("view.squareGrid", json!({})).unwrap();
    a.run("view.detail", json!({})).unwrap();
    a.run("view.filterBar", json!({})).unwrap();
    a.run("view.filterBar", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::SquareGrid, "the filter bar lands on the chosen grid");
}

#[test]
fn the_filter_bar_in_develop_keeps_the_photo() {
    let mut a = app();
    a.run("module.develop", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::Detail);
    let library_bar = a.ui.filter_bar;
    assert!(!a.ui.filter_bar_shown(), "Develop starts without its bar");
    a.run("view.filterBar", json!({})).unwrap();
    assert_eq!(a.ui.view, ViewMode::Detail, "still the photo");
    assert!(a.ui.filter_bar_shown());
    a.run("view.filterBar", json!({})).unwrap();
    assert!(!a.ui.filter_bar_shown());
    assert_eq!(a.ui.view, ViewMode::Detail);
    assert_eq!(a.ui.filter_bar, library_bar, "the Library's bar is its own");
}
