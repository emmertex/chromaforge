//! What the footer toolbar shows, per layout, module and view.

use serde_json::json;

use crate::headless::Headless;
use crate::tests_classic::{T, run};
use crate::{LccApp, Services};

/// The ids of the controls inside the footer's panel, left to right.
fn footer(h: &Headless) -> Vec<String> {
    let panel = egui::containers::panel::PanelState::load(&h.view.ctx, egui::Id::new("bottom_bar")).map(|p| p.outer_rect);
    let Some(panel) = panel else { return vec!["<no footer>".into()] };
    let mut v: Vec<_> = h.app.widgets.iter().filter(|(_, r)| panel.contains_rect(*r)).collect();
    v.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
    v.into_iter().map(|(id, _)| id.clone()).collect()
}

pub(crate) fn open(compact: bool, module: &str, view: &str) -> Headless {
    open_sized(compact, module, view, [1600.0, 1000.0])
}

fn open_sized(compact: bool, module: &str, view: &str, size: [f32; 2]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    h.settle(std::time::Duration::from_secs(120));
    run(&mut h, "view.compactLayout", json!({"on": compact}));
    run(&mut h, &format!("module.{module}"), json!({}));
    let r = h.request("ui.set", json!({"view": view}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    h
}

/// The footer's view switches by id, left to right, as the footer draws them today (one entry for the zoom control,
/// whichever way it is drawn). The other footer controls (view modes, stars, flags, sort, rotate) are not the
/// table's business and are left out.
fn switches(h: &Headless) -> Vec<&'static str> {
    switches_of(&footer(h))
}

fn switches_of(ids: &[String]) -> Vec<&'static str> {
    ids.iter()
        .filter_map(|id| match id.as_str() {
            "icon:autoAdvance" => Some("autoAdvance"),
            "icon:beforeAfter" => Some("beforeAfter"),
            "icon:faceBoxes" => Some("faceBoxes"),
            "icon:filmstrip" => Some("filmstrip"),
            "slider:filmSize" => Some("filmSize"),
            "slider:thumbSize" => Some("thumbSize"),
            "toggle:autoSync" => Some("autoSync"),
            "icon:infoOverlay" => Some("infoOverlay"),
            "icon:showChanges" => Some("showChanges"),
            "icon:eyeFocus" => Some("eyeFocus"),
            "icon:clipping" => Some("clipping"),
            "icon:focusPoint" => Some("focusPoint"),
            id if id.starts_with("zoom:") || id == "dropdown:zoom" => Some("zoom"),
            _ => None,
        })
        .fold(Vec::new(), |mut v, s| {
            if !v.contains(&s) {
                v.push(s);
            }
            v
        })
}

/// The switches this change added; the pin below is of the ones the footer had before.
const OVERLAYS: [&str; 5] = ["infoOverlay", "showChanges", "eyeFocus", "clipping", "focusPoint"];

/// The switches in each footer, left to right (the five overlay switches left out: the table test pins which of them show). The
/// zoom control is leftmost, then the icon switches in the table's order, then the slider, then Auto Sync. (This order was made
/// on purpose: before, the photo-view switches sat right of the zoom control, apart from the overlays, and in Survey Auto
/// Advance sat right of the film slider.)
/// (new look, module, view, switches). In Develop with its sliders panel open (the default for Detail and Reference)
/// the panel carries the Auto Sync switch, so the footer has none there.
const TODAY: &[(bool, &str, &str, &[&str])] = &[
    (false, "library", "photoGrid", &["thumbSize"]),
    (false, "library", "squareGrid", &["thumbSize"]),
    (false, "library", "detail", &["zoom", "faceBoxes", "filmstrip", "beforeAfter"]),
    (false, "library", "compare", &["zoom", "filmstrip", "beforeAfter", "autoAdvance"]),
    (false, "library", "survey", &["autoAdvance", "filmSize"]),
    (false, "library", "reference", &["thumbSize"]),
    (false, "library", "people", &["thumbSize"]),
    (false, "develop", "photoGrid", &["thumbSize"]),
    (false, "develop", "squareGrid", &["thumbSize"]),
    (false, "develop", "detail", &["zoom", "faceBoxes", "filmstrip", "beforeAfter"]),
    (false, "develop", "compare", &["zoom", "filmstrip", "beforeAfter", "autoAdvance"]),
    (false, "develop", "survey", &["autoAdvance", "filmSize"]),
    (false, "develop", "reference", &["thumbSize"]),
    (false, "develop", "people", &["thumbSize"]),
    (true, "library", "photoGrid", &["thumbSize", "autoSync"]),
    (true, "library", "squareGrid", &["thumbSize", "autoSync"]),
    (true, "library", "detail", &["zoom", "faceBoxes", "filmstrip", "beforeAfter", "autoSync"]),
    (true, "library", "compare", &["zoom", "filmstrip", "beforeAfter", "autoAdvance", "autoSync"]),
    (true, "library", "survey", &["autoAdvance", "filmSize", "autoSync"]),
    (true, "library", "reference", &["thumbSize", "autoSync"]),
    (true, "library", "people", &["thumbSize", "autoSync"]),
    (true, "develop", "photoGrid", &["thumbSize", "autoSync"]),
    (true, "develop", "squareGrid", &["thumbSize", "autoSync"]),
    (true, "develop", "detail", &["zoom", "faceBoxes", "filmstrip", "beforeAfter"]),
    (true, "develop", "compare", &["zoom", "filmstrip", "beforeAfter", "autoAdvance", "autoSync"]),
    (true, "develop", "survey", &["autoAdvance", "filmSize", "autoSync"]),
    (true, "develop", "reference", &["thumbSize"]),
    (true, "develop", "people", &["thumbSize", "autoSync"]),
];

#[test]
fn the_footer_shows_each_switch_only_in_the_views_it_applies_to() {
    for (compact, module, view, expected) in TODAY {
        let h = open(*compact, module, view);
        let mut today = switches(&h);
        today.retain(|s| !OVERLAYS.contains(s));
        assert_eq!(today, *expected, "{} footer, {module}, {view} view: its switches, left to right", if *compact { "new look" } else { "Classic" });
    }
}

/// The name `switches` gives a table switch.
fn drawn_name(switch: crate::panels::footer_table::Switch) -> Option<&'static str> {
    use crate::panels::footer_table::Switch as S;
    Some(match switch {
        S::AutoAdvance => "autoAdvance",
        S::BeforeAfter => "beforeAfter",
        S::FaceBoxes => "faceBoxes",
        S::Filmstrip => "filmstrip",
        S::FilmSize => "filmSize",
        S::ThumbSize => "thumbSize",
        S::AutoSync => "autoSync",
        S::Zoom => "zoom",
        S::InfoOverlay => "infoOverlay",
        S::ShowChanges => "showChanges",
        S::EyeFocusStrip => "eyeFocus",
        S::Clipping => "clipping",
        S::FocusPoint => "focusPoint",
    })
}

/// The footer is drawn from the table: in every cell of the modules that draw it, it shows no switch the table does not
/// list, and every drawn switch the table lists (but for Auto Sync in Develop, which the sliders panel carries itself
/// while it is open).
#[test]
fn the_footer_shows_exactly_the_switches_the_table_lists() {
    use crate::panels::footer_table::switches_at;
    let views = [
        ("photoGrid", crate::state::ViewMode::PhotoGrid),
        ("squareGrid", crate::state::ViewMode::SquareGrid),
        ("detail", crate::state::ViewMode::Detail),
        ("compare", crate::state::ViewMode::Compare),
        ("survey", crate::state::ViewMode::Survey),
        ("reference", crate::state::ViewMode::Reference),
        ("people", crate::state::ViewMode::People),
    ];
    for compact in [false, true] {
        for (module, id) in [("library", crate::module::ModuleId::Library), ("develop", crate::module::ModuleId::Develop)] {
            for (name, view) in views {
                let h = open(compact, module, name);
                let shown = switches(&h);
                let listed: Vec<&str> = switches_at(id, view, compact).filter_map(|e| drawn_name(e.switch)).collect();
                let cell = format!("{} footer, {module}, {name}", if compact { "new look" } else { "Classic" });
                for s in &shown {
                    assert!(listed.contains(s), "{cell}: the footer draws {s}, which the table does not list for it");
                }
                for s in &listed {
                    let panel_carries_it = *s == "autoSync" && module == "develop";
                    assert!(shown.contains(s) || panel_carries_it, "{cell}: the table lists {s}, which the footer does not draw");
                }
            }
        }
    }
}

/// A tap (press and release in one frame, as a finger gives) on each overlay switch runs its command: the state it shows
/// changes, in both layouts, and the switch stays on the footer. Show changes and the others are the menu items' commands.
#[test]
fn each_icon_switch_on_the_footer_takes_a_tap_and_changes_what_it_shows() {
    type State = fn(&LccApp) -> String;
    let cases: [(&str, State); 8] = [
        ("icon:infoOverlay", |a| format!("{:?}", a.ui.info_overlay)),
        ("icon:showChanges", |a| crate::shortcuts::overlay_reports_changes(a).to_string()),
        ("icon:eyeFocus", |a| a.eye_focus_on().to_string()),
        ("icon:clipping", |a| a.ui.show_clipping.to_string()),
        ("icon:focusPoint", |a| a.ui.settings.focus_point.to_string()),
        ("icon:faceBoxes", |a| a.ui.face_boxes.to_string()),
        ("icon:filmstrip", |a| a.ui.filmstrip.to_string()),
        ("icon:beforeAfter", |a| a.ui.before_after.is_layout().to_string()),
    ];
    for (compact, module) in [(false, "library"), (true, "library"), (false, "develop"), (true, "develop")] {
        let mut h = open(compact, module, "detail");
        for (id, state) in cases {
            let layout = format!("{} ({module})", if compact { "new look" } else { "Classic" });
            let before = state(&h.app);
            let r = h.request("ui.clickWidget", json!({"id": id}), T);
            assert_eq!(r["ok"], true, "{layout}: {id}: {r}");
            h.step();
            h.step();
            assert_ne!(state(&h.app), before, "{layout}: a tap on {id} changes what it shows");
            assert!(footer(&h).contains(&id.to_string()), "{layout}: {id} is still on the footer after the tap");
        }
    }
}

/// In a narrow window the overlay switches that don't fit go into a menu at the footer's left of them, nothing overlaps or
/// leaves the window.
#[test]
fn in_a_narrow_window_the_overlay_switches_that_do_not_fit_go_into_a_menu() {
    let names = ["icon:infoOverlay", "icon:showChanges", "icon:eyeFocus", "icon:clipping", "icon:focusPoint"];
    for compact in [false, true] {
        let mut menus = 0;
        let mut all = 0;
        for width in (0..=26).map(|i| 1600.0 - 50.0 * i as f32) {
            let h = open_sized(compact, "library", "detail", [width, 800.0]);
            let layout = if compact { "new look" } else { "Classic" };
            let ids = footer(&h);
            let drawn = names.iter().filter(|n| ids.contains(&n.to_string())).count();
            let more = ids.contains(&"icon:moreSwitches".to_string());
            assert!(drawn == 5 || more || drawn == 0, "{layout} at {width}: {drawn} of 5 switches are drawn and there is no menu for the rest");
            all += usize::from(drawn == 5);
            menus += usize::from(more);
            let panel = egui::containers::panel::PanelState::load(&h.view.ctx, egui::Id::new("bottom_bar")).map(|p| p.outer_rect).unwrap();
            // (every control whose middle is on the footer, also one that spills out of its panel sideways)
            let rects: Vec<_> = h.app.widgets.iter().filter(|(_, r)| panel.contains(r.center())).collect();
            let ours = |id: &str| names.contains(&id) || id == "icon:moreSwitches";
            for (i, (id, r)) in rects.iter().enumerate() {
                if ours(id) {
                    assert!(
                        r.left() >= panel.left() - 0.5 && r.right() <= panel.right() + 0.5,
                        "{layout} at {width}: {id} spills out of the footer {panel:?}: {r:?}"
                    );
                }
                for (other, o) in rects.iter().skip(i + 1) {
                    // (the footer's other controls have their own checks)
                    if ours(id) || ours(other) {
                        assert!(!r.intersect(*o).is_positive(), "{layout} at {width}: {id} overlaps {other}");
                    }
                }
            }
        }
        assert!(all > 0, "all five fit in a wide window");
        assert!(menus > 0, "some width is too narrow for all five, so the menu appears");
    }
}

/// The same switches as `switches`, from every control drawn anywhere (the docked layout draws its footer inside the canvas
/// panel, so the footer's own panel is not the one to look in), in a fixed order.
fn switches_anywhere(h: &Headless) -> Vec<&'static str> {
    let mut v = switches_of(&h.app.widgets.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
    v.sort_unstable();
    v
}

#[test]
fn the_docked_layouts_footer_shows_the_same_switches_as_the_fixed_layouts() {
    for compact in [false, true] {
        for (module, view) in [("library", "detail"), ("library", "compare"), ("library", "survey"), ("develop", "detail")] {
            // wide, so that the docked canvas (narrower by its panels) has room for every switch too
            let fixed = switches_anywhere(&open_sized(compact, module, view, [2800.0, 1000.0]));
            assert!(fixed.contains(&"zoom") || view == "survey", "the fixed footer draws the table's switches ({fixed:?})");
            // a docked workspace is made by moving a panel; switch to the module and view afterwards
            let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
            app.ui.left_panel = true;
            let mut h = Headless::new(app, [2800.0, 1000.0], 1.0);
            h.settle(std::time::Duration::from_secs(120));
            run(&mut h, "view.compactLayout", json!({"on": compact}));
            let docked = h.app.run("ui.dock", json!({"operation": "move", "panel": "tools", "target": "library", "zone": "center"}));
            assert!(docked.is_ok(), "{docked:?}");
            run(&mut h, &format!("module.{module}"), json!({}));
            let r = h.request("ui.set", json!({"view": view}), T);
            assert_eq!(r["ok"], true, "{r}");
            for _ in 0..4 {
                h.step();
            }
            assert!(h.app.ui.docking.is_some(), "the docking workspace is on");
            assert_eq!(switches_anywhere(&h), fixed, "docked, compact {compact}, {module} {view}");
        }
    }
}

#[test]
fn the_zoom_control_is_left_of_all_the_icon_switches_and_the_menu_takes_the_leftmost_of_them_first() {
    let order = ["infoOverlay", "showChanges", "eyeFocus", "clipping", "focusPoint", "faceBoxes", "filmstrip", "beforeAfter"];
    for compact in [false, true] {
        let mut menu_seen = false;
        let mut width = 2200.0;
        while width >= 700.0 {
            let h = open_sized(compact, "library", "detail", [width, 1000.0]);
            let panel = egui::containers::panel::PanelState::load(&h.view.ctx, egui::Id::new("bottom_bar")).map(|p| p.outer_rect);
            let in_panel = |r: &egui::Rect| panel.is_none_or(|p| p.contains_rect(*r));
            let left_of = |id: &str| h.app.widgets.iter().find(|(w, r)| w == id && in_panel(r)).map(|(_, r)| r.left());
            let zoom = h
                .app
                .widgets
                .iter()
                .filter(|(w, r)| (w == "dropdown:zoom" || w.starts_with("zoom:")) && in_panel(r))
                .map(|(_, r)| r.left())
                .fold(None, |m: Option<f32>, x| Some(m.map_or(x, |m| m.min(x))));
            let kept: Vec<(&str, f32)> = order.iter().filter_map(|n| left_of(&format!("icon:{n}")).map(|x| (*n, x))).collect();
            let more = left_of("icon:moreSwitches");
            let cell = format!("compact {compact}, width {width}");
            // what stays is the tail of the table's order, left to right
            let names: Vec<&str> = kept.iter().map(|k| k.0).collect();
            assert_eq!(names, order[order.len() - names.len()..], "{cell}: the switches that stay are the last ones, in order");
            assert!(kept.windows(2).all(|w| w[0].1 < w[1].1), "{cell}: left to right {kept:?}");
            assert!(zoom.is_some(), "{cell}: the zoom control is drawn");
            if let (Some(z), Some((_, first))) = (zoom, kept.first()) {
                assert!(z < *first, "{cell}: the zoom control {z} is left of the switches {first}");
            }
            if let (Some(m), Some((_, first))) = (more, kept.first()) {
                assert!(m < *first, "{cell}: the menu is left of the switches that stay");
            }
            if let (Some(z), Some(m)) = (zoom, more) {
                assert!(z < m, "{cell}: the zoom control is left of the menu");
            }
            assert!(more.is_some() || kept.len() == order.len(), "{cell}: a switch that is not drawn is in the menu");
            menu_seen |= more.is_some();
            width -= 100.0;
        }
        assert!(menu_seen, "the sweep reached a window too narrow for every switch (compact {compact})");
    }
}

#[test]
fn auto_advance_takes_a_tap_in_compare_in_both_layouts() {
    for compact in [false, true] {
        let mut h = open(compact, "library", "compare");
        let before = h.app.ui.auto_advance;
        let r = h.request("ui.clickWidget", json!({"id": "icon:autoAdvance"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        assert_ne!(h.app.ui.auto_advance, before, "a tap on Auto Advance changes it (compact {compact})");
    }
}
