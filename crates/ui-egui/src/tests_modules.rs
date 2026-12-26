use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::module::{Edge, LightsOut, ModuleId, ScreenMode};
use crate::state::{RightPanel, ViewMode};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut session = lcc_engine::Session::with_demo();

    session.execute("library.sort", &json!({"ascending": false})).unwrap();
    session.selection = lcc_engine::Selection::single(session.visible_cloned()[0]);
    let app = LccApp::new(session, services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(SETTLE);
    run(&mut h, "module.library", json!({}));
    h
}

fn run(h: &mut Headless, id: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    r["result"].clone()
}

fn has_widget(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn switching_modules_keeps_selection_and_filmstrip() {
    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    run(&mut h, "library.select", json!({"ids": ids}));
    let film = h.app.ui.filmstrip;
    assert_eq!(h.app.ui.module, ModuleId::Library);
    for m in ["develop", "map", "book", "slideshow", "print", "web", "library", "develop"] {
        run(&mut h, "module.switch", json!({"module": m}));
        assert_eq!(h.app.ui.module.key(), m);
        let sel: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
        assert_eq!(sel.len(), 2, "{m}: the selection stays");
        assert_eq!(h.app.ui.filmstrip, film, "{m}: the filmstrip stays");
        assert!(has_widget(&h, &format!("module:{m}")), "{m} is in the picker");
    }

    assert_eq!((h.app.ui.view, h.app.ui.right), (ViewMode::Detail, RightPanel::Edit));

    run(&mut h, "module.previous", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Library);
    assert!(!h.app.ui.right.is_edit_tool());

    run(&mut h, "module.map", json!({}));
    assert!(has_widget(&h, "view:module:map"));

    run(&mut h, "view.photoGrid", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Library);

    run(&mut h, "panel.crop", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Develop);

    let r = h.request("engine.execute", json!({"command": "module.switch", "params": {"module": "darkroom"}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

#[test]
fn a_grid_view_from_develop_shows_library_panels() {
    let mut h = demo();
    run(&mut h, "module.develop", json!({}));
    run(&mut h, "module.library", json!({}));
    run(&mut h, "module.develop", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    run(&mut h, "view.photoGrid", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Library);
    assert!(!h.app.ui.right.is_edit_tool(), "{:?}", h.app.ui.right);

    let mut h = demo();
    h.app.ui.layouts.clear();
    h.app.ui.module = ModuleId::Develop;
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Edit;
    h.step();
    run(&mut h, "view.photoGrid", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Library);
    assert!(!h.app.ui.right.is_edit_tool(), "{:?}", h.app.ui.right);
}

#[test]
fn library_returns_to_its_own_view_after_develop() {
    let mut h = demo();
    run(&mut h, "view.photoGrid", json!({}));
    run(&mut h, "module.develop", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    run(&mut h, "module.library", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.view), (ModuleId::Library, ViewMode::PhotoGrid));

    run(&mut h, "view.loupe", json!({}));
    run(&mut h, "module.develop", json!({}));
    run(&mut h, "module.library", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Detail);

    run(&mut h, "view.photoGrid", json!({}));
    run(&mut h, "module.develop", json!({}));
    let saved = serde_json::to_string(&h.app.ui).unwrap();
    let back = serde_json::from_str::<crate::UiState>(&saved).unwrap().sanitized();
    assert_eq!(back.layouts.get(&ModuleId::Library).and_then(|l| l.view), Some(ViewMode::PhotoGrid));
    run(&mut h, "module.library", json!({}));

    assert!(!has_widget(&h, "icon:back"));
    assert!(!has_widget(&h, "icon:forward"));

    run(&mut h, "view.squareGrid", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::SquareGrid);
    run(&mut h, "module.develop", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    run(&mut h, "module.library", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.view), (ModuleId::Library, ViewMode::SquareGrid));

    run(&mut h, "module.develop", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    run(&mut h, "view.back", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.view), (ModuleId::Library, ViewMode::SquareGrid));

    run(&mut h, "view.compare", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Compare);
    run(&mut h, "module.develop", json!({}));
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    run(&mut h, "module.library", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.view), (ModuleId::Library, ViewMode::Compare));
}

#[test]
fn panel_state_is_per_module_and_persists() {
    let mut h = demo();
    run(&mut h, "panel.left", json!({"show": true}));
    run(&mut h, "panel.order", json!({"order": ["keywordList", "quickDevelop"]}));
    run(&mut h, "module.develop", json!({}));

    run(&mut h, "panel.sides", json!({"show": false}));
    run(&mut h, "panel.toolbar", json!({}));
    run(&mut h, "panel.autoShow", json!({"edge": "left", "on": true}));
    assert!(!h.app.ui.left_panel && !h.app.ui.right_edge && !h.app.ui.toolbar);
    assert!(!has_widget(&h, "panel:left_panel"));
    run(&mut h, "module.library", json!({}));
    assert!(h.app.ui.left_panel && h.app.ui.right_edge && h.app.ui.toolbar, "Library keeps its own panels");
    assert_eq!(crate::module::right_group(&h.app).first(), Some(&crate::module::PanelId::KeywordList), "panel order is the user's");
    run(&mut h, "module.develop", json!({}));
    assert!(!h.app.ui.left_panel && !h.app.ui.right_edge && h.app.ui.auto_show.left);

    let saved = serde_json::to_string(&h.app.ui).unwrap();
    let back = serde_json::from_str::<crate::UiState>(&saved).unwrap().sanitized();
    assert_eq!(back.module, ModuleId::Develop);
    assert_eq!(back.layouts.get(&ModuleId::Library).map(|l| (l.shown.left, l.toolbar)), Some((true, true)));
    assert!(!back.left_panel && back.auto_show.left);

    h.request("ui.move", json!({"x": 1.0, "y": 450.0}), T);
    h.step();
    h.step();
    assert!(h.app.ui.peek.get(Edge::Left), "peeking");
    assert!(has_widget(&h, "panel:left_panel"));
    h.request("ui.move", json!({"x": 900.0, "y": 450.0}), T);
    h.step();
    h.step();
    assert!(!h.app.ui.peek.get(Edge::Left) && !has_widget(&h, "panel:left_panel"));
}

#[test]
fn every_module_has_its_bar_the_picker_hides_modules_and_the_identity_plate_is_checked() {
    let mut h = demo();
    for m in ModuleId::ALL {
        run(&mut h, m.command(), json!({}));
        h.settle(SETTLE);
        assert!(has_widget(&h, "region:moduleBar") && has_widget(&h, "region:identityPlate"), "{m:?}");
        if m.is_placeholder() {
            assert!(has_widget(&h, &format!("view:module:{}", m.key())));
        }
    }
    run(&mut h, "module.library", json!({}));
    run(&mut h, "module.setVisible", json!({"module": "web", "visible": false}));
    assert!(!has_widget(&h, "module:web"));

    let r = h.request("engine.execute", json!({"command": "module.setVisible", "params": {"module": "library", "visible": false}}), T);
    assert_eq!(r["ok"], false, "{r}");
    run(&mut h, "module.setVisible", json!({"module": "web"}));
    assert!(has_widget(&h, "module:web"));

    run(&mut h, "view.identityPlate", json!({"text": "x".repeat(500), "mark": false}));
    assert_eq!(h.app.ui.identity_plate.text.chars().count(), 80);

    let r = run(&mut h, "view.identityPlate", json!({"size": 100, "color": "#ff8000", "bold": true}));
    assert_eq!((r["size"].as_f64(), r["color"].clone(), r["bold"].clone()), (Some(32.0), json!([255, 128, 0]), json!(true)));
    for bad in [json!({"color": "orange"}), json!({"color": 3}), json!({"size": "big"}), json!({"image": "/no/such/plate.svg"})] {
        let r = h.request("engine.execute", json!({"command": "view.identityPlate", "params": bad}), T);
        assert_eq!(r["ok"], false, "{r}");
    }

    let svg = lcc_testkit::TempFile::new("plate", "plate.svg");
    std::fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="30"><circle cx="15" cy="15" r="14" fill="teal"/></svg>"#)
        .unwrap();
    run(&mut h, "view.identityPlate", json!({"image": svg.to_string_lossy()}));
    h.step();
    h.step();
    assert!(has_widget(&h, "region:identityPlate"));
    run(&mut h, "view.identityPlate", json!({"image": ""}));
    assert!(h.app.ui.identity_plate.image.is_empty());
    let _ = std::fs::remove_file(&svg);

    run(&mut h, "panel.top", json!({}));
    assert!(!has_widget(&h, "region:moduleBar"));

    run(&mut h, "view.identityPlate", json!({"color": "#ff8000"}));
    assert_eq!(h.app.ui.identity_plate.color, Some([255, 128, 0]));

    for bad in ["#+f+f+f", "+12345", "#-0-0-0", "##ffffff", "#ff80", "#ff80000", "#ff80g0"] {
        let r = h.request("engine.execute", json!({"command": "view.identityPlate", "params": {"color": bad}}), T);
        assert_eq!(r["ok"], false, "{bad} should be refused: {r}");
        assert!(r["error"].as_str().is_some_and(|e| e.contains("#rrggbb")), "the error for {bad} should name #rrggbb: {r}");
        assert_eq!(h.app.ui.identity_plate.color, Some([255, 128, 0]), "{bad} should leave the colour as it was");
    }
    run(&mut h, "view.identityPlate", json!({"color": "00ff7f"}));
    assert_eq!(h.app.ui.identity_plate.color, Some([0, 255, 127]), "the `#` is optional");
    run(&mut h, "view.identityPlate", json!({"color": ""}));
    assert_eq!(h.app.ui.identity_plate.color, None, "\"\" clears the colour");
    run(&mut h, "view.identityPlate", json!({"color": "#ff8000"}));
    run(&mut h, "view.identityPlate", json!({"color": null}));
    assert_eq!(h.app.ui.identity_plate.color, None, "null clears the colour");
}

#[test]
fn screen_modes_and_lights_out() {
    let mut h = demo();
    let r = run(&mut h, "view.screenMode", json!({}));
    assert_eq!(r["screenMode"], "fullScreenMenu");
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreenMenu);
    run(&mut h, "view.screenMode", json!({"mode": "fullScreenHidePanels"}));
    assert!(!has_widget(&h, "region:moduleBar") && !has_widget(&h, "panel:left_panel"));
    run(&mut h, "view.screenModeNormal", json!({}));
    assert_eq!(h.app.ui.screen_mode, ScreenMode::Normal);
    let r = h.request("engine.execute", json!({"command": "view.screenMode", "params": {"mode": "cinema"}}), T);
    assert_eq!(r["ok"], false);
    for want in [LightsOut::Dim, LightsOut::Black, LightsOut::Off] {
        run(&mut h, "view.lightsOut", json!({}));
        assert_eq!(h.app.ui.lights_out, want);
    }
    run(&mut h, "view.lightsOut", json!({"mode": "black"}));
    let img = h.snapshot(T);

    assert_eq!(img.pixels.first().map(|c| (c.r(), c.g(), c.b())), Some((0, 0, 0)));
}

/// The Secondary Display's own controls (here in egui's embedded window, as on the web): the mode
/// switcher and the filmstrip under the loupe; clicks select photos. It has no filter of its own.
#[test]
fn secondary_window_has_its_own_switcher_and_filmstrip() {
    let mut h = demo();

    let id = h.app.session.visible_cloned()[1];
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    let r = run(&mut h, "second.locked", json!({}));
    assert_eq!(r["locked"], id.0);
    assert!(h.app.ui.second_window);
    for m in ["second.grid", "second.loupe", "second.live", "second.compare", "second.survey", "second.slideshow"] {
        run(&mut h, m, json!({}));
        h.step();
        assert!(has_widget(&h, "view:secondWindow"), "{m}");
        assert!(
            !h.app
                .widgets
                .iter()
                .any(|(w, _)| w.starts_with("field:secondFilter") || w.starts_with("secondFilterRating:") || w.starts_with("check:secondFilter")),
            "the Secondary Display has no filter bar of its own ({m})"
        );
    }

    run(&mut h, "second.grid", json!({}));
    h.step();
    for m in ["grid", "loupe", "live", "locked", "compare", "survey", "slideshow"] {
        assert!(has_widget(&h, &format!("secondMode:{m}")), "{m}");
    }
    // a tile click selects; the switcher's Normal button goes to the loupe with a filmstrip
    let pick = h.app.session.visible_cloned()[2];
    let r = h.request("ui.clickWidget", json!({"id": format!("secondTile:{}", pick.0)}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.session.active(), Some(pick));
    let r = h.request("ui.clickWidget", json!({"id": "secondMode:loupe"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.second_mode, crate::module::SecondMode::Loupe);
    assert!(has_widget(&h, &format!("secondFilm:{}", pick.0)));
    run(&mut h, "second.filmstrip", json!({"show": false}));
    assert!(!has_widget(&h, &format!("secondFilm:{}", pick.0)));
    // the old filter command is gone: an error, not a panic
    let r = h.request("engine.execute", json!({"command": "second.filter", "params": {"rating": 3}}), T);
    assert_eq!(r["ok"], false, "second.filter should be an unknown command: {r}");
    h.step();
    assert!(has_widget(&h, "view:secondWindow"), "the window survives the bad command");
}

/// The tiles the secondary Grid draws, in order.
fn second_tiles(h: &Headless) -> Vec<String> {
    h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("secondTile:").map(str::to_string)).collect()
}

/// The secondary Grid shows the photos the main window's filter passes, whichever module set it,
/// and a module switch on its own changes nothing in it (Lightroom Classic's Secondary Display has
/// no filters of its own).
#[test]
fn secondary_grid_follows_the_main_windows_filter_in_every_module() {
    let mut h = demo();
    run(&mut h, "second.grid", json!({}));
    h.step();
    let everything = second_tiles(&h);
    assert!(everything.len() > 2, "the demo library fills the secondary grid: {everything:?}");
    // the main window's rating filter narrows the secondary grid to what the main window shows
    let star = h.app.session.visible_cloned()[2];
    run(&mut h, "photo.rate", json!({"ids": [star.0], "rating": 5}));
    run(&mut h, "library.filter", json!({"rating": 5}));
    h.step();
    let shown: Vec<String> = h.app.session.visible_cloned().iter().map(|p| p.0.to_string()).collect();
    assert!(shown.contains(&star.0.to_string()) && shown.len() < everything.len(), "the filter narrows the main window: {shown:?}");
    assert_eq!(second_tiles(&h), shown, "the secondary grid follows the main window's filter");
    // a module switch alone changes nothing in the Secondary Display
    for m in ["module.develop", "module.map", "module.book", "module.slideshow", "module.print", "module.web", "module.library"] {
        run(&mut h, m, json!({}));
        h.step();
        assert_eq!(second_tiles(&h), shown, "after {m}, the secondary grid is unchanged");
    }
    // a filter change made outside Library shows there too
    run(&mut h, "module.develop", json!({}));
    run(&mut h, "library.clearFilter", json!({}));
    h.step();
    assert_eq!(second_tiles(&h), everything, "clearing the filter in Develop brings every photo back");
    // nothing passes the main window's filter: the secondary grid is empty
    run(&mut h, "library.filter", json!({"text": "no-such-photo-anywhere"}));
    h.step();
    assert!(second_tiles(&h).is_empty(), "nothing passes the main window's filter");
    assert!(has_widget(&h, "view:secondWindow"));
}

/// A `ui.json` written before the Secondary Display lost its filter still loads: the old
/// `secondFilter` value is dropped and every other setting kept.
#[test]
fn an_old_secondary_filter_in_saved_settings_is_dropped_on_load() {
    let mut v = serde_json::to_value(crate::UiState::default()).unwrap();
    assert!(v.get("secondFilter").is_none(), "the secondary filter is no longer saved");
    v["secondFilter"] = json!({"text": "IMG", "rating": 3, "picks": true});
    v["secondFilmstrip"] = json!(false);
    v["secondMode"] = serde_json::to_value(crate::module::SecondMode::Survey).unwrap();
    let back: crate::UiState = serde_json::from_value(v).unwrap();
    assert!(!back.second_filmstrip, "the other secondary settings survive");
    assert_eq!(back.second_mode, crate::module::SecondMode::Survey);
}

#[test]
fn develops_tools_close_to_the_edit_panel_stay_in_develop_and_are_its_own() {
    let mut h = demo();
    run(&mut h, "module.develop", json!({}));
    h.step();
    for (cmd, icon, panel) in
        [("panel.crop", "crop", RightPanel::Crop), ("panel.masking", "masking", RightPanel::Masking), ("panel.remove", "remove", RightPanel::Remove)]
    {
        if h.app.ui.right != panel {
            run(&mut h, cmd, json!({}));
        }
        assert_eq!(h.app.ui.right, panel, "{cmd} is the tool in use");
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": format!("icon:{icon}")}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::Edit), "clicking the {icon} tool in use closes its drawer");
    }

    let r = h.request("ui.clickWidget", json!({"id": "icon:crop"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::Crop));
    run(&mut h, "panel.crop", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::Edit), "the command closes the drawer too");

    for (cmd, panel) in [
        ("panel.edit", RightPanel::Edit),
        ("panel.crop", RightPanel::Crop),
        ("panel.masking", RightPanel::Masking),
        ("panel.remove", RightPanel::Remove),
        ("panel.redeye", RightPanel::RedEye),
    ] {
        if h.app.ui.right != panel {
            run(&mut h, cmd, json!({}));
        }
        assert_eq!(h.app.ui.right, panel, "{cmd} is the tool in use");
        run(&mut h, cmd, json!({}));

        let closed = if panel == RightPanel::Edit { RightPanel::None } else { RightPanel::Edit };
        assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, closed), "{cmd} closes {panel:?} without leaving Develop");
        run(&mut h, cmd, json!({}));
        assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, panel), "{cmd} opens {panel:?} again");
    }

    if h.app.ui.right != RightPanel::Edit {
        run(&mut h, "panel.edit", json!({}));
    }
    // close the column, not back to the tool Edit was opened from
    h.app.ui.toggle_return = None;
    run(&mut h, "panel.edit", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::None));

    run(&mut h, "view.photoGrid", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Library);

    run(&mut h, "module.develop", json!({}));
    if h.app.ui.right != RightPanel::Edit {
        run(&mut h, "panel.edit", json!({}));
    }
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::Edit));
    h.step();
    for id in ["crop", "remove", "masking", "redeye"] {
        assert!(has_widget(&h, &format!("icon:{id}")), "Develop's tool row has {id}");
    }
    for id in ["versions", "activity", "keywords", "info", "presets", "more"] {
        assert!(!has_widget(&h, &format!("icon:{id}")), "Develop shows no {id} button");
    }
    run(&mut h, "panel.info", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::Info, "Info still opens by command");
    run(&mut h, "module.library", json!({}));
    h.step();
    for id in ["versions", "activity", "more", "presets", "edit", "crop", "remove", "masking", "redeye", "keywords", "info"] {
        assert!(!has_widget(&h, &format!("icon:{id}")), "Library shows no {id} button");
    }

    let before = h.app.ui.right;
    run(&mut h, "panel.activity", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::Activity, "History & Activity opens over the column");
    run(&mut h, "panel.activity", json!({}));
    assert_eq!(h.app.ui.right, before, "again: Library's column comes back as it was");
}

#[test]
fn identity_plate_setup_edits_the_plate_and_cancel_restores_it() {
    let mut h = demo();

    let bar = crate::menubar::menu_bar(&h.app);
    let edit = &bar.iter().find(|(t, _)| t == "Edit").unwrap().1;
    assert!(format!("{edit:?}").contains("dialog.identityPlateSetup"), "{edit:?}");
    let r = run(&mut h, "dialog.identityPlateSetup", json!({}));
    assert_eq!((r["open"].clone(), r["personalized"].clone()), (json!(true), json!(false)));
    h.step();
    assert!(has_widget(&h, "combo:identityPlateKind"));

    run(&mut h, "dialog.identityPlateSetup", json!({"personalized": true}));
    h.step();
    assert!(has_widget(&h, "field:identityPlateText") && has_widget(&h, "region:identityPlatePreview"));
    run(&mut h, "view.identityPlate", json!({"text": "Studio North", "bold": true, "showStatus": false}));
    assert_eq!(h.app.ui.identity_plate.text, "Studio North");

    let r = h.request("ui.clickWidget", json!({"id": "button:identityPlateCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.identity_plate.setup.is_none() && h.app.ui.identity_plate.is_default(), "{:?}", h.app.ui.identity_plate);

    run(&mut h, "dialog.identityPlateSetup", json!({}));
    run(&mut h, "dialog.identityPlateSetup", json!({"personalized": true}));
    run(&mut h, "view.identityPlate", json!({"text": "Studio North", "kind": "graphic"}));
    h.step();
    assert!(has_widget(&h, "button:identityPlateLocate") && !has_widget(&h, "field:identityPlateText"));
    run(&mut h, "view.identityPlate", json!({"kind": "text"}));
    run(&mut h, "dialog.identityPlateSetup", json!({"close": "ok"}));
    h.step();
    assert!(!has_widget(&h, "combo:identityPlateKind"));
    let saved: crate::UiState = serde_json::from_str(&serde_json::to_string(&h.app.ui).unwrap()).unwrap();
    assert_eq!(saved.identity_plate.text, "Studio North");
    assert!(saved.identity_plate.setup.is_none());

    run(&mut h, "dialog.identityPlateSetup", json!({}));
    run(&mut h, "dialog.identityPlateSetup", json!({"personalized": false}));
    assert!(h.app.ui.identity_plate.is_default());

    for bad in [json!({"close": "maybe"}), json!({"close": 1}), json!({"personalized": "yes"})] {
        let r = h.request("engine.execute", json!({"command": "dialog.identityPlateSetup", "params": bad}), T);
        assert_eq!(r["ok"], false, "{r}");
    }
    let r = h.request("engine.execute", json!({"command": "view.identityPlate", "params": {"kind": "banner"}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

#[test]
fn export_module_previews_and_resizes() {
    let mut h = demo();
    run(&mut h, "library.selectAll", json!({}));
    run(&mut h, "module.export", json!({}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Export);
    assert!(h.app.ui.dialog.is_none(), "the desktop layout shows the module, not the dialog");
    for id in ["module:export", "view:export:preview", "panel:export:settings", "button:export:start"] {
        assert!(has_widget(&h, id), "{id}");
    }
    let width = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w == "panel:export:settings").map(|(_, r)| r.width()).unwrap();
    let before = width(&h);
    let handle = h.app.widgets.iter().find(|(w, _)| w == "handle:export:column").map(|(_, r)| r.center()).unwrap();
    let r = h.request("ui.drag", json!({"x": handle.x, "y": handle.y, "toX": handle.x + 80.0, "toY": handle.y, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(width(&h) < before, "dragging the edge right narrows the column");
}

/// Export leaves you where you were. From Develop with four photos selected, Ctrl+Shift+E opens the
/// Export dialog over Develop, and cancelling or exporting keeps the module, all four photos and the
/// same one on screen. The Export and Print modules keep the selection too.
#[test]
fn export_from_develop_keeps_the_module_and_the_selection() {
    crate::shortcuts::set_active(crate::shortcuts::KeymapSet::Classic);
    let mut h = demo();
    let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let w = written.clone();
    h.app.services.write_shared = Some(std::sync::Arc::new(move |p: &str, _: &[u8]| {
        w.lock().unwrap().push(p.to_string());
        Ok(())
    }));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(4).map(|p| p.0).collect();
    run(&mut h, "module.develop", json!({}));
    run(&mut h, "library.select", json!({"ids": ids, "active": ids[1]}));
    let selection = |h: &Headless| (h.app.session.selection.ids.clone(), h.app.session.selection.active);
    let before = selection(&h);
    assert_eq!((before.0.len(), before.1.map(|p| p.0)), (4, Some(ids[1])));
    let in_develop = |h: &Headless, after: &str| {
        assert_eq!((h.app.ui.module, h.app.ui.view), (ModuleId::Develop, ViewMode::Detail), "{after}");
    };
    let press = |h: &mut Headless, params: serde_json::Value| {
        let r = h.request("ui.key", params, T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    };
    let export_chord = json!({"key": "E", "cmd": true, "shift": true});
    let export_open = |h: &Headless| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Export { .. }));
    let finish_export = |h: &mut Headless| {
        let t0 = std::time::Instant::now();
        while h.app.export.is_some() && t0.elapsed() < SETTLE {
            h.step();
        }
        assert!(h.app.export.is_none(), "the export finished");
    };

    // Ctrl+Shift+E, then Esc
    press(&mut h, export_chord.clone());
    assert!(export_open(&h), "Ctrl+Shift+E opens the Export dialog: {:?}", h.app.ui.dialog);
    in_develop(&h, "opening Export");
    assert_eq!(selection(&h), before, "opening Export");
    press(&mut h, json!({"key": "Escape"}));
    assert!(h.app.ui.dialog.is_none(), "Esc closes the dialog");
    in_develop(&h, "cancelling Export");
    assert_eq!(selection(&h), before, "cancelling Export");

    // Ctrl+Shift+E, then export: all four are written
    press(&mut h, export_chord);
    if let Some(crate::state::Dialog::Export { opts, full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *full_size = false;
        *resize = lcc_engine::export::Resize::long_edge(64);
        *dir = "/lc-keep-selection".into();
    }
    h.step();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish_export(&mut h);
    assert_eq!(written.lock().unwrap().len(), 4, "every selected photo exports");
    in_develop(&h, "a finished export");
    assert_eq!(selection(&h), before, "a finished export");

    // the other ways out of Develop that act on the selection
    h.app.run("app.exportPrevious", json!({})).unwrap();
    finish_export(&mut h);
    in_develop(&h, "Export with Previous");
    assert_eq!(selection(&h), before, "Export with Previous");
    press(&mut h, json!({"key": "F2"}));
    assert!(h.app.ui.dialog.is_some(), "F2 opens Rename");
    in_develop(&h, "opening Rename");
    assert_eq!(selection(&h), before, "opening Rename");
    press(&mut h, json!({"key": "Escape"}));
    in_develop(&h, "closing Rename");
    assert_eq!(selection(&h), before, "closing Rename");
    for module in ["module.export", "module.print"] {
        run(&mut h, module, json!({}));
        assert_eq!(selection(&h), before, "{module}");
        run(&mut h, "module.develop", json!({}));
        assert_eq!(selection(&h), before, "back from {module}");
    }
}

#[test]
fn test_square_grid_view_state_persists_across_restart() {
    let ui = crate::UiState::default();

    let services = Services { png: None, ..Default::default() };
    let session = lcc_engine::Session::with_demo();
    let mut app = LccApp::new(session, services);
    app.ui = ui;
    crate::panels::empty_library::open_on_empty_library(&mut app);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.step();

    h.app.run("view.squareGrid", serde_json::json!({})).unwrap();
    h.step();
    assert_eq!(h.app.ui.view, ViewMode::SquareGrid);

    h.app.run("view.detail", serde_json::json!({})).unwrap();
    h.step();
    assert_eq!(h.app.ui.view, ViewMode::Detail);

    let saved_bytes = serde_json::to_vec_pretty(&h.app.ui).unwrap();

    let (loaded_ui, _recovered) = match serde_json::from_slice::<crate::UiState>(&saved_bytes) {
        Ok(u) => (u.sanitized(), false),
        Err(e) => panic!("failed to decode: {e}"),
    };
    assert_eq!(loaded_ui.view, ViewMode::Detail);

    let mut app2 = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app2.ui = loaded_ui;
    crate::panels::empty_library::open_on_empty_library(&mut app2);
    let mut h2 = Headless::new(app2, [1400.0, 900.0], 1.0);
    h2.step();

    h2.app.run("view.gridToggle", serde_json::json!({})).unwrap();
    h2.step();
    assert_eq!(h2.app.ui.view, ViewMode::SquareGrid, "G returns to SquareGrid");

    h2.app.run("view.gridToggle", serde_json::json!({})).unwrap();
    h2.step();
    assert_eq!(h2.app.ui.view, ViewMode::PhotoGrid, "G toggles to PhotoGrid");

    h2.app.run("view.gridToggle", serde_json::json!({})).unwrap();
    h2.step();
    assert_eq!(h2.app.ui.view, ViewMode::SquareGrid, "G toggles back to SquareGrid");

    h2.app.run("view.detail", serde_json::json!({})).unwrap();
    h2.step();
    assert_eq!(h2.app.ui.view, ViewMode::Detail);
    h2.app.run("view.back", serde_json::json!({})).unwrap();
    h2.step();
    assert_eq!(h2.app.ui.view, ViewMode::SquareGrid, "Esc returns to SquareGrid");

    let mut ui_square = h2.app.ui.clone();
    ui_square.settings.startup_view = crate::state::StartupView::SquareGrid;
    ui_square.view = ViewMode::Detail;
    let sanitized_square = ui_square.sanitized();
    assert_eq!(sanitized_square.view, ViewMode::SquareGrid, "StartupView::SquareGrid opens in SquareGrid");
}

#[test]
fn export_module_single_photo_preview_renders_full_quality() {
    let mut h = demo();
    let id = h.app.session.visible_cloned()[0];
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    run(&mut h, "module.export", json!({}));
    assert!(h.settle(SETTLE));
    let main = h.app.renderer.textures.get(&crate::render::Slot::Main);
    assert!(main.is_some_and(|t| t.photo == id && t.quick.is_none()), "the preview has the loupe's render of the photo");
    let long = main.map(|t| t.size[0].max(t.size[1])).unwrap_or(0);
    assert!(long > 512, "the render is bigger than the thumbnail ladder's 512 px cap (got {long})");
}

/// Every way into Export opens the popup over Library and over Develop: the chord, File > Export,
/// the commands and the Export button. Esc closes it.
#[test]
fn every_way_into_export_opens_the_popup_in_library_and_develop() {
    crate::shortcuts::set_active(crate::shortcuts::KeymapSet::Classic);
    let mut h = demo();
    h.app.ui.settings.compact_layout = true;
    let open = |h: &Headless| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Export { .. }));
    for module in ["module.library", "module.develop"] {
        run(&mut h, module, json!({}));
        let shown = h.app.ui.module;
        let ways: [(&str, serde_json::Value); 6] = [
            ("chord", json!({"key": "E", "cmd": true, "shift": true})),
            ("file.export", json!({"command": "file.export"})),
            ("module.export", json!({"command": "module.export"})),
            ("dialog.export", json!({"command": "dialog.export"})),
            ("menu", json!({"menu": "file.export"})),
            ("button", json!({"widget": "button:leftBar-export"})),
        ];
        for (name, how) in ways {
            if name == "button" && module == "module.develop" {
                continue;
            }
            if let Some(cmd) = how.get("command").and_then(|c| c.as_str()) {
                run(&mut h, cmd, json!({}));
            } else if let Some(id) = how.get("menu").and_then(|c| c.as_str()) {
                let r = h.request("ui.menu.invoke", json!({"id": id}), T);
                assert_eq!(r["ok"], true, "{name}: {r}");
            } else if let Some(w) = how.get("widget").and_then(|c| c.as_str()) {
                let r = h.request("ui.set", json!({"leftPanel": true}), T);
                assert_eq!(r["ok"], true, "{r}");
                for _ in 0..4 {
                    h.step();
                }
                let r = h.request("ui.clickWidget", json!({"id": w}), T);
                assert_eq!(r["ok"], true, "{name} ({module}): {r}");
            } else {
                let r = h.request("ui.key", how, T);
                assert_eq!(r["ok"], true, "{r}");
            }
            h.step();
            assert!(open(&h), "{name} opens Export from {module}: {:?}", h.app.ui.dialog);
            assert_eq!(h.app.ui.module, shown, "{name} leaves the module");
            let r = h.request("ui.key", json!({"key": "Escape"}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.step();
            assert!(h.app.ui.dialog.is_none(), "Esc closes it after {name}");
        }
    }
}

/// Compact Develop > Masking with no mask: no "Overlay on" chip over the photo (the overlay shows only when asked), and
/// the empty note sits inside the Masks card.
#[test]
fn compact_masking_with_no_mask_shows_no_overlay_chip() {
    crate::shortcuts::set_active(crate::shortcuts::KeymapSet::Classic);
    let mut h = demo();
    h.app.ui.settings.compact_layout = true;
    run(&mut h, "module.develop", json!({}));
    h.app.ui.right = RightPanel::Masking;
    for _ in 0..6 {
        h.step();
    }
    assert_eq!(h.app.ui.right, RightPanel::Masking);
    assert!(!h.app.ui.mask_overlay_pinned, "the overlay starts unpinned");
    assert!(h.app.widgets.iter().all(|(w, _)| w != "canvas:overlayOn"), "no chip with no mask");
    run(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}));
    for _ in 0..6 {
        h.step();
    }
    assert!(h.app.widgets.iter().all(|(w, _)| w != "canvas:overlayOn"), "no chip until O pins the overlay");
    h.app.choose_overlay_on();
    for _ in 0..6 {
        h.step();
    }
    assert!(h.app.widgets.iter().any(|(w, _)| w == "canvas:overlayOn"), "the chip shows once the overlay is pinned");
}

/// Classic and Modern keep the Export module: `module.export` switches to it (no popup), and it
/// stays listed under Window > Modules.
#[test]
fn classic_and_modern_keep_the_export_module() {
    let mut h = demo();
    assert!(!h.app.compact(), "the default layout is not Compact");
    run(&mut h, "module.export", json!({}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Export, "module.export switches to the Export module");
    assert!(h.app.ui.dialog.is_none(), "no popup opens over it");
    assert!(
        crate::module::SHELL_COMMANDS.iter().any(|(id, _, _, menu)| *id == "module.export" && *menu == "Window>Modules"),
        "module.export is in the Window > Modules menu"
    );
}
