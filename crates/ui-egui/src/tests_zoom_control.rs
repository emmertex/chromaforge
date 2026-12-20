//! The zoom control, shown in the Navigator's header and on the footer toolbar, as Lightroom Classic's
//! one control: a Fit/Fill choice and a percentage choice that a click on the photo toggles between.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{UiState, Zoom, ZoomLabels};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn detail() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    h.request("engine.execute", json!({"command": command, "params": params}), T)
}

fn click_photo(h: &mut Headless) {
    h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5, "fy": 0.5}), T);
    h.settle(SETTLE);
}

fn has_widget(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn the_level_list_is_lightroom_s_twelve_levels_and_names_them_as_its_list_does() {
    use crate::state::{MAX_ZOOM, ZOOM_LEVELS, level_name, nearest_level, zoom_text};
    let names: Vec<_> = ZOOM_LEVELS.iter().map(|l| level_name(l.0, ZoomLabels::Percent)).collect();
    assert_eq!(names, ["6%", "12%", "25%", "33%", "50%", "66%", "100%", "200%", "300%", "400%", "800%", "1600%"]);
    let ratios: Vec<_> = ZOOM_LEVELS.iter().map(|l| level_name(l.0, ZoomLabels::Ratio)).collect();
    assert_eq!(ratios, ["1:16", "1:8", "1:4", "1:3", "1:2", "2:3", "1:1", "2:1", "3:1", "4:1", "8:1", "16:1"]);
    assert_eq!(MAX_ZOOM, 1600.0, "1600% is the deepest level");
    // beside the control the value is exact (Lightroom shows 66.7% where its list says 66%)
    assert_eq!(zoom_text(200.0 / 3.0, ZoomLabels::Percent), "66.7%");
    assert_eq!(zoom_text(200.0 / 3.0, ZoomLabels::Ratio), "2:3");
    assert_eq!(zoom_text(100.0, ZoomLabels::Percent), "100%");
    assert_eq!(zoom_text(100.0, ZoomLabels::Ratio), "1:1");
    assert_eq!(nearest_level(1100.0).0, "8:1", "an old 1100% is the nearest level");
    assert_eq!(nearest_level(f32::NAN).0, "1:1", "not a number is 100%");
}

#[test]
fn the_first_click_from_fit_zooms_to_100_percent_and_the_second_goes_back_to_fit() {
    let mut h = detail();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "100% on first run, not the 300% the list starts at");
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "a click on a zoomed photo goes back to the Fit/Fill choice");
}

#[test]
fn the_level_last_chosen_is_the_level_a_click_zooms_to() {
    let mut h = detail();
    assert_eq!(run(&mut h, "view.zoomLevel", json!({"level": "2:1"}))["ok"], true);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0));
    // Z toggles to the Fit/Fill choice and back to the level chosen
    run(&mut h, "view.zoomToggle", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    run(&mut h, "view.zoomToggle", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0));
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "a click zooms to the level last chosen");
}

#[test]
fn choosing_100_percent_leaves_the_levels_list_choice_alone() {
    let mut h = detail();
    run(&mut h, "view.zoomLevel", json!({"level": "4:1"}));
    run(&mut h, "view.zoomLevel", json!({"level": "1:1"}));
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    assert_eq!(h.app.ui.click_zoom, 100.0, "the 100% button is the percentage now");
    assert_eq!(h.app.ui.zoom_list, "4:1", "the list still remembers 4:1");
    run(&mut h, "view.zoomLevel", json!({"level": "fit"}));
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    // choosing the list's level again makes it the percentage again
    run(&mut h, "view.zoomLevel", json!({"level": "4:1"}));
    assert_eq!(h.app.ui.click_zoom, 400.0);
}

#[test]
fn a_click_toggles_between_the_fill_choice_and_the_percentage_not_fit() {
    let mut h = detail();
    run(&mut h, "view.zoomLevel", json!({"level": "fill"}));
    assert_eq!(h.app.ui.zoom, Zoom::Fill);
    assert!(h.app.ui.zoom_fill);
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "from Fill a click zooms to the percentage");
    click_photo(&mut h);
    assert_eq!(h.app.ui.zoom, Zoom::Fill, "and back to Fill, the Fit/Fill choice, not Fit");
    // the Fit command is the Fit choice again
    run(&mut h, "view.zoomFit", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert!(!h.app.ui.zoom_fill);
}

#[test]
fn view_click_zoom_sets_the_same_percentage_the_control_does() {
    let mut h = detail();
    let r = run(&mut h, "view.clickZoom", json!({"ratio": 8}));
    assert_eq!(r["result"]["ratio"], 8, "{r}");
    assert_eq!(h.app.ui.click_zoom, 800.0);
    assert_eq!(h.app.ui.zoom_list, "8:1", "the control's list shows what the command set");
    let r = run(&mut h, "view.clickZoom", json!({"ratio": 16}));
    assert_eq!(r["result"]["ratio"], 16, "{r}");
    let r = run(&mut h, "view.clickZoom", json!({"level": "1:2"}));
    assert_eq!(h.app.ui.click_zoom, 50.0, "{r}");
    for bad in
        [json!({"ratio": 11}), json!({"ratio": 5}), json!({"ratio": "x"}), json!({"level": "fit"}), json!({"level": "11:1"}), json!({"level": 3})]
    {
        let r = run(&mut h, "view.clickZoom", bad.clone());
        assert_ne!(r["ok"], true, "{bad}: {r}");
    }
    assert_eq!(h.app.ui.click_zoom, 50.0, "a refused request changes nothing");
}

#[test]
fn zoom_level_takes_the_new_levels_and_refuses_the_old_deepest_with_the_list() {
    let mut h = detail();
    for (level, percent) in [("1:16", 6.25), ("1:8", 12.5), ("2:3", 200.0 / 3.0), ("16:1", 1600.0)] {
        let r = run(&mut h, "view.zoomLevel", json!({"level": level}));
        assert_eq!(r["ok"], true, "{level}: {r}");
        assert_eq!(h.app.ui.zoom, Zoom::Percent(percent), "{level}");
    }
    let before = h.app.ui.zoom;
    for bad in [json!({"level": "11:1"}), json!({"level": ""}), json!({"level": 11}), json!({})] {
        let r = run(&mut h, "view.zoomLevel", bad.clone());
        assert_ne!(r["ok"], true, "{bad}: {r}");
        assert!(r.to_string().contains("16:1"), "the error lists the levels: {r}");
    }
    assert_eq!(h.app.ui.zoom, before, "a refused level changes nothing");
    let r = run(&mut h, "view.navigate", json!({"zoom": {"percent": 1700.0}}));
    assert_ne!(r["ok"], true, "{r}");
    assert!(r.to_string().contains("1600"), "{r}");
    assert_eq!(run(&mut h, "view.navigate", json!({"zoom": {"percent": 1600.0}}))["ok"], true);
}

#[test]
fn the_footer_has_the_zoom_control_and_no_click_menu() {
    let h = detail();
    for part in ["zoom:fitFill", "zoom:fitFillMenu", "zoom:1:1", "zoom:custom", "zoom:customMenu"] {
        assert!(has_widget(&h, part), "{part} is on the footer: {:?}", h.app.widgets.iter().map(|w| &w.0).collect::<Vec<_>>());
    }
    assert!(!has_widget(&h, "dropdown:clickZoom"), "the Click menu is gone");
    assert!(!has_widget(&h, "dropdown:zoom"), "the old zoom dropdown is gone");
}

#[test]
fn a_choice_on_the_footer_runs_the_command_so_it_glides_and_keeps_the_pan() {
    let mut h = detail();
    run(&mut h, "view.zoomLevel", json!({"level": "2:1"}));
    h.app.ui.pan = (0.2, 0.7);
    h.app.ui.zoom_anim = false;
    assert_eq!(h.request("ui.clickWidget", json!({"id": "zoom:1:1"}), T)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    assert!(h.app.ui.zoom_anim, "it animates, as the Navigator's does");
    assert_eq!(h.app.ui.pan, (0.2, 0.7), "and keeps the pan");
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "zoom:custom"}), T)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "the list's label zooms to the level it shows");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "zoom:fitFill"}), T)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
}

#[test]
fn the_navigator_and_the_footer_show_the_one_control() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(SETTLE);
    run(&mut h, "module.library", json!({}));
    h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "right": "none"}), T);
    h.settle(SETTLE);
    let id = h.app.session.visible_cloned()[0].0;
    run(&mut h, "library.select", json!({"ids": [id]}));
    h.request("ui.set", json!({"view": "detail"}), T);
    h.settle(SETTLE);
    for part in ["fitFill", "1:1", "custom"] {
        assert!(has_widget(&h, &format!("navigator:{part}")), "the Navigator has {part}");
        assert!(has_widget(&h, &format!("zoom:{part}")), "the footer has {part}");
    }
    // a choice in the Navigator is the footer's too: the one state
    run(&mut h, "view.zoomLevel", json!({"level": "8:1"}));
    assert_eq!(h.request("ui.clickWidget", json!({"id": "navigator:1:1"}), T)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    assert_eq!(h.app.ui.zoom_list, "8:1");
}

#[test]
fn the_labels_setting_reads_and_sets_percent_or_ratio_and_refuses_anything_else() {
    let mut h = detail();
    assert_eq!(run(&mut h, "view.zoomLabels", json!({}))["result"]["format"], "percent", "percentages by default");
    assert_eq!(run(&mut h, "view.zoomLabels", json!({"format": "ratio"}))["result"]["format"], "ratio");
    assert_eq!(h.app.ui.zoom_labels(), ZoomLabels::Ratio);
    for bad in [json!({"format": "pct"}), json!({"format": 3}), json!({"format": ""})] {
        let r = run(&mut h, "view.zoomLabels", bad.clone());
        assert_ne!(r["ok"], true, "{bad}: {r}");
    }
    assert_eq!(h.app.ui.zoom_labels(), ZoomLabels::Ratio, "a refused request changes nothing");
    assert_eq!(run(&mut h, "view.zoomLabels", json!({"format": "percent"}))["result"]["format"], "percent");
}

#[test]
fn the_choices_survive_a_restart_and_an_old_1100_percent_loads_as_a_level() {
    let mut ui = UiState { zoom_fill: true, ..UiState::default() };
    ui.choose_zoom_level("8:1");
    ui.settings.zoom_ratio_labels = true;
    let saved = serde_json::to_value(&ui).unwrap();
    // the version before this one read `clickZoom` as a whole number and set the whole file aside otherwise
    assert!(saved["clickZoom"].is_u64(), "clickZoom stays a whole number: {}", saved["clickZoom"]);
    assert_eq!(saved["clickZoom"], 800);
    ui.choose_zoom_level("2:3");
    assert!(serde_json::to_value(&ui).unwrap()["clickZoom"].is_u64(), "also for a level that is not whole");
    ui.choose_zoom_level("8:1");
    let back = serde_json::from_str::<UiState>(&serde_json::to_string(&ui).unwrap()).unwrap().sanitized();
    assert!(back.zoom_fill, "the Fit/Fill choice is saved, unlike Lightroom, which loses it");
    assert_eq!(back.click_zoom, 800.0);
    assert_eq!(back.zoom_list, "8:1");
    assert!(back.settings.zoom_ratio_labels);
    // a file written before 1600%: the click ratio 1100 becomes a level; the zoom 1100 is kept as it was
    let old = serde_json::from_value::<UiState>(json!({"clickZoom": 1100, "zoom": {"percent": 1100.0}})).unwrap().sanitized();
    assert!(crate::state::ZOOM_LEVELS.iter().any(|l| l.1 == old.click_zoom), "{}", old.click_zoom);
    assert_eq!(old.zoom, Zoom::Percent(1100.0));
    let older = serde_json::from_value::<UiState>(json!({"clickZoom": 300})).unwrap().sanitized();
    assert_eq!(older.click_zoom, 300.0, "a click ratio saved by the version before is kept");
    // hostile values never leave the control without a level
    let junk = serde_json::from_value::<UiState>(json!({"zoomList": "5:1", "clickPercent": -3.0})).unwrap().sanitized();
    assert_eq!(junk.zoom_list, crate::state::DEFAULT_LIST_LEVEL);
    assert!(crate::state::ZOOM_LEVELS.iter().any(|l| l.1 == junk.click_zoom));
}

#[test]
fn a_script_setting_the_click_percent_gets_a_level_and_the_whole_number_copy() {
    let (mut h, _) = library_grid();
    assert_eq!(h.request("ui.set", json!({"clickPercent": 123.0}), T)["ok"], true);
    assert!(crate::state::ZOOM_LEVELS.iter().any(|l| l.1 == h.app.ui.click_zoom), "{}", h.app.ui.click_zoom);
    assert_eq!(h.app.ui.click_zoom_whole, h.app.ui.click_zoom.round() as u32, "the copy an older version reads follows it");
}

#[test]
fn a_narrow_footer_leaves_the_zoom_control_to_the_overflow_menu() {
    for (width, drawn) in [(280.0, false), (600.0, true)] {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let mut app = LccApp::new(lcc_engine::Session::new(), Default::default());
        app.ui.view = crate::state::ViewMode::Detail;
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 100.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| crate::panels::bottombar::show(&mut app, ui));
        output.textures_delta.clear();
        let ids: Vec<_> = crate::widgets::take_registry(&ctx).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids.iter().any(|id| id == "zoom:fitFill"), drawn, "at {width}: {ids:?}");
        assert!(ids.iter().all(|id| id != "dropdown:clickZoom"), "no Click menu at {width}");
    }
}

fn library_grid() -> (Headless, u64) {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(SETTLE);
    run(&mut h, "module.library", json!({}));
    h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "right": "none"}), T);
    h.settle(SETTLE);
    let id = h.app.session.visible_cloned()[0].0;
    run(&mut h, "library.select", json!({"ids": [id]}));
    h.step();
    (h, id)
}

fn key(h: &mut Headless, k: &str) {
    assert_eq!(h.request("ui.key", json!({"key": k}), T)["ok"], true);
    h.step();
    h.step();
}

#[test]
fn z_in_a_grid_opens_the_loupe_at_the_zoom_last_used_and_the_next_z_goes_back() {
    use crate::state::ViewMode::{Detail, PhotoGrid, SquareGrid};
    let (mut h, _) = library_grid();
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "view.zoomLevel", json!({"level": "2:1"}));
    run(&mut h, "view.photoGrid", json!({}));
    key(&mut h, "z");
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (Detail, Zoom::Percent(200.0)), "opened at the zoom last used");
    key(&mut h, "z");
    assert_eq!(h.app.ui.view, PhotoGrid, "the next Z goes back to the grid");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "and leaves the zoom as it was");
    // the grid it came from is the one it goes back to
    run(&mut h, "view.squareGrid", json!({}));
    key(&mut h, "z");
    assert_eq!(h.app.ui.view, Detail);
    key(&mut h, "z");
    assert_eq!(h.app.ui.view, SquareGrid);
}

#[test]
fn space_in_a_grid_opens_the_loupe_at_fit_then_toggles_to_the_percentage_and_stays() {
    let (mut h, _) = library_grid();
    run(&mut h, "view.zoomLevel", json!({"level": "4:1"}));
    run(&mut h, "view.photoGrid", json!({}));
    key(&mut h, "Space");
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Fit), "Space opens at the Fit choice");
    key(&mut h, "Space");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(400.0), "the next Space toggles to the percentage");
    key(&mut h, "Space");
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Fit), "and stays in the loupe");
    // with Fill chosen, Space opens at Fill
    run(&mut h, "view.zoomLevel", json!({"level": "fill"}));
    run(&mut h, "view.photoGrid", json!({}));
    key(&mut h, "Space");
    assert_eq!(h.app.ui.zoom, Zoom::Fill);
}

#[test]
fn z_in_a_loupe_opened_any_other_way_toggles_the_zoom_and_does_not_leave() {
    let (mut h, _) = library_grid();
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "view.zoomLevel", json!({"level": "fit"}));
    key(&mut h, "z");
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Percent(100.0)));
    key(&mut h, "z");
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Fit));
    // Z in a grid with no photo to open changes nothing
    run(&mut h, "view.photoGrid", json!({}));
    run(&mut h, "library.selectNone", json!({}));
    h.app.session.selection.active = None;
    key(&mut h, "z");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
}

#[test]
fn a_loupe_left_another_way_does_not_keep_z_going_back_to_the_grid() {
    let (mut h, _) = library_grid();
    key(&mut h, "z");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    run(&mut h, "view.photoGrid", json!({}));
    h.step();
    run(&mut h, "view.detail", json!({}));
    h.step();
    key(&mut h, "z");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "this loupe was not opened by Z: Z toggles the zoom");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
}

#[test]
fn a_second_click_on_fit_in_the_navigator_goes_back_to_the_grid() {
    let (mut h, _) = library_grid();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "navigator:fitFill"}), T)["ok"], true);
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Fit), "the first click opens the loupe at Fit");
    // Fit is shown; a click on it again
    assert_eq!(h.request("ui.clickWidget", json!({"id": "navigator:fitFill"}), T)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid, "the second click goes back to the grid");
    // zoomed in, Fit is not shown: a click on it zooms to Fit and stays
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "view.zoomLevel", json!({"level": "2:1"}));
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "navigator:fitFill"}), T)["ok"], true);
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Fit));
}

#[test]
fn zoom_in_and_out_step_the_levels_and_set_the_percentage_choice() {
    let (mut h, _) = library_grid();
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "view.zoomLevel", json!({"level": "1:1"}));
    run(&mut h, "view.zoomIn", json!({}));
    assert_eq!(
        (h.app.ui.zoom, h.app.ui.click_zoom, h.app.ui.zoom_list.as_str()),
        (Zoom::Percent(200.0), 200.0, "2:1"),
        "the step is the percentage choice"
    );
    run(&mut h, "view.zoomIn", json!({}));
    assert_eq!((h.app.ui.zoom, h.app.ui.click_zoom), (Zoom::Percent(300.0), 300.0));
    // a toggle now goes to Fit and back to the level the key stopped at
    run(&mut h, "view.zoomToggle", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    run(&mut h, "view.zoomToggle", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Percent(300.0));
    // out: 200%, then 100% (the 100% button: the list's own choice stays), then 66%
    run(&mut h, "view.zoomOut", json!({}));
    run(&mut h, "view.zoomOut", json!({}));
    assert_eq!((h.app.ui.zoom, h.app.ui.click_zoom, h.app.ui.zoom_list.as_str()), (Zoom::Percent(100.0), 100.0, "2:1"));
    run(&mut h, "view.zoomOut", json!({}));
    assert_eq!(h.app.ui.zoom_list, "2:3");
    assert!((h.app.ui.click_zoom - 66.67).abs() < 0.1, "{}", h.app.ui.click_zoom);
}

#[test]
fn zoom_steps_from_fit_out_of_the_first_level_and_past_the_ends_keep_the_fill_choice() {
    let (mut h, _) = library_grid();
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "view.zoomLevel", json!({"level": "fill"}));
    run(&mut h, "view.zoomOut", json!({}));
    assert_eq!((h.app.ui.zoom, h.app.ui.zoom_fill), (Zoom::Fill, true), "out of Fill stays on the Fill choice");
    run(&mut h, "view.zoomIn", json!({}));
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "in from Fill reaches a level");
    run(&mut h, "view.zoomLevel", json!({"level": "1:16"}));
    run(&mut h, "view.zoomOut", json!({}));
    assert_eq!((h.app.ui.zoom, h.app.ui.zoom_fill), (Zoom::Fill, true), "out of the first level, the Fill choice is kept");
    run(&mut h, "view.zoomLevel", json!({"level": "16:1"}));
    run(&mut h, "view.zoomIn", json!({}));
    assert_eq!((h.app.ui.zoom, h.app.ui.click_zoom), (Zoom::Percent(1600.0), 1600.0), "1600% is the top");
    run(&mut h, "view.navigate", json!({"zoom": {"percent": 150.0}}));
    run(&mut h, "view.zoomIn", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0), "from between levels, the next level up");
}

#[test]
fn a_click_on_fit_in_a_loupe_opened_another_way_stays_in_the_loupe() {
    let (mut h, _) = library_grid();
    run(&mut h, "view.detail", json!({}));
    h.step();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "navigator:fitFill"}), T)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "only a loupe opened from the grid by Fit goes back");
}

#[test]
fn a_double_click_on_a_thumbnail_opens_the_loupe_at_the_zoom_last_used() {
    let (mut h, id) = library_grid();
    run(&mut h, "view.detail", json!({}));
    run(&mut h, "view.zoomLevel", json!({"level": "3:1"}));
    run(&mut h, "view.photoGrid", json!({}));
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": format!("thumb:{id}"), "count": 2}), T)["ok"], true);
    h.settle(SETTLE);
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Percent(300.0)), "not Fit");
}

#[test]
fn a_double_click_on_the_loupe_photo_returns_to_the_grid_with_the_zoom_as_it_was() {
    let (mut h, _) = library_grid();
    run(&mut h, "view.detail", json!({}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    let r = h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5, "fy": 0.5, "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid, "a double-click leaves the loupe");
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "its first click's zoom is undone");
    // a single click still zooms
    run(&mut h, "view.detail", json!({}));
    h.settle(SETTLE);
    click_photo(&mut h);
    assert_eq!((h.app.ui.view, h.app.ui.zoom), (crate::state::ViewMode::Detail, Zoom::Percent(100.0)));
}
