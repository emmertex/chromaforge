//! The Camera Profile row in Compact's Basic (LR-PROF-DROPDOWN) and the chart profile item in the menus.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::menubar::{MenuNode, menu_bar};
use crate::module::ModuleId;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn ok(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.settle(T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// Develop on `session`'s active photo, with Basic open.
fn develop(session: lcc_engine::Session, compact: bool) -> Headless {
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 1600.0], 1.0);
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    ok(&mut h, "view.compactLayout", json!({"on": compact}));
    h.app.ui.only_sections_open(&["light"]);
    h.settle(T);
    h
}

/// A raw DNG, imported and selected.
fn raw(tag: &str, compact: bool) -> (Headless, lcc_catalog::PhotoId, lcc_testkit::TempDir) {
    let dir = lcc_testkit::TempDir::new(&format!("lcc-ui-profile-row-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("IMG_1.dng");
    // a sensor raw: the merge module's synthetic DNGs hold rendered RGB, which takes no camera profile
    let corners = lcc_engine::chart_profiling::camprof::ChartCorners::from_rect(90.0, 60.0, 180.0, 120.0);
    std::fs::write(&path, lcc_engine::chart_profiling::demo_chart_dng_of_body(360, 240, &corners, "D55", true, Some("ABC71")).unwrap()).unwrap();
    let mut session = lcc_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    session.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
    (develop(session, compact), lcc_catalog::PhotoId(id), dir)
}

fn camera(h: &Headless, id: lcc_catalog::PhotoId) -> String {
    h.app.session.catalog.photo(id).unwrap().develop.profile.camera.clone()
}

#[test]
fn compact_shows_the_camera_profile_row_on_a_raw() {
    let (h, id, _dir) = raw("shown", true);
    assert!(!h.app.session.media.profile_facts(id).rendered_rgb, "the fixture takes a camera profile");
    let panel = rect(&h, "panel:right_panel").expect("the right panel");
    for id in ["dropdown:basicCameraProfile", "icon:chartProfile"] {
        let r = rect(&h, id).unwrap_or_else(|| panic!("{id}"));
        assert!(panel.contains_rect(r), "{id} {r:?} is inside {panel:?}");
    }

    // the label is drawn whole in the narrowest panel
    let mut h = h;
    h.app.ui.right_width = crate::state::RIGHT_WIDTH.min;
    h.step();
    h.step();
    let row = rect(&h, "dropdown:basicCameraProfile").expect("the row, narrow");
    let panel = rect(&h, "panel:right_panel").expect("the right panel, narrow");
    assert!((panel.width() - crate::state::RIGHT_WIDTH.min).abs() < 20.0, "narrow: {panel:?}");
    let drawn: Vec<bool> = h
        .view
        .painted_shapes()
        .iter()
        .filter_map(|shape| match shape {
            egui::Shape::Text(t) if t.galley.job.text == "Profile" && row.y_range().contains(t.pos.y + t.galley.size().y / 2.0) => {
                Some(t.galley.elided)
            }
            _ => None,
        })
        .collect();
    assert_eq!(drawn, [false], "one label, not cut");
}

#[test]
fn a_choice_in_the_row_sets_the_camera_profile() {
    let (mut h, id, _dir) = raw("choice", true);
    let before = camera(&h, id);
    assert_ne!(before, "lc");
    click(&mut h, "dropdown:basicCameraProfile");
    click(&mut h, "basicCameraProfile:lc");
    assert_eq!(camera(&h, id), "lc");
    ok(&mut h, "edit.undo", json!({}));
    assert_eq!(camera(&h, id), before);
}

#[test]
fn the_row_stays_away_from_jpegs_and_the_classic_layout() {
    let mut session = lcc_engine::Session::with_demo();
    let first = session.catalog.photos().find(|p| !p.develops_raw()).map(|p| p.id).unwrap();
    session.execute("library.select", &json!({"ids": [first.0], "active": first.0})).unwrap();
    let jpeg = develop(session, true);
    let (classic, _, _dir) = raw("classic", false);
    for h in [&jpeg, &classic] {
        assert!(rect(h, "section:light").is_some(), "Basic is drawn");
        assert!(rect(h, "dropdown:basicCameraProfile").is_none() && rect(h, "icon:chartProfile").is_none());
    }
}

#[test]
fn a_tool_profile_can_hide_the_row() {
    let (mut h, _, _dir) = raw("hidden", true);
    ok(&mut h, "view.toolProfileEdit", json!({"op": "new", "name": "Mine"}));
    assert!(rect(&h, "dropdown:basicCameraProfile").is_some());
    ok(&mut h, "view.toolProfileEdit", json!({"op": "item", "item": "option:cameraProfile", "on": false}));
    assert!(rect(&h, "dropdown:basicCameraProfile").is_none() && rect(&h, "icon:chartProfile").is_none());
    assert!(rect(&h, "slider:light.exposure").is_some(), "the rest of Basic stays");
}

#[test]
fn the_plus_key_opens_the_chart_profile_window() {
    let (mut h, _, _dir) = raw("plus", true);
    click(&mut h, "icon:chartProfile");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ChartProfile { .. })), "the chart profile window is open");
}

#[test]
fn develop_settings_is_the_same_submenu_in_library_and_develop() {
    fn walk(path: &str, nodes: &[MenuNode], out: &mut Vec<String>) {
        for n in nodes {
            match n {
                MenuNode::Submenu { label, children } => walk(&format!("{path} > {label}"), children, out),
                MenuNode::Item { id, .. } if path == "Photo > Develop Settings" => out.push(id.clone()),
                _ => {}
            }
        }
    }
    let mut session = lcc_engine::Session::with_demo();
    session.selection = lcc_engine::Selection::single(session.visible_cloned()[0]);
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut menus = Vec::new();
    for module in [ModuleId::Library, ModuleId::Develop] {
        app.ui.module = module;
        let mut ids = Vec::new();
        for (title, nodes) in menu_bar(&app) {
            walk(&title, &nodes, &mut ids);
        }
        let at = |want: &str| {
            let found: Vec<usize> = ids.iter().enumerate().filter(|(_, i)| *i == want).map(|(n, _)| n).collect();
            assert_eq!(found.len(), 1, "{module:?} {want}: {ids:?}");
            found[0]
        };
        let copy_all = at("develop.copy");
        assert!(at("dialog.cameraProfile") < copy_all && at("dialog.profileManager") < copy_all, "{module:?}: {ids:?}");
        menus.push(ids);
    }
    assert_eq!(menus[0], menus[1]);
}

#[test]
fn no_look_is_called_none() {
    assert!(lcc_engine::presets::PROFILES.iter().all(|p| p.name != "Craft Colour"));
    let (mut h, id, _dir) = raw("none", true);
    let photo = h.app.session.catalog.photo(id).unwrap().clone();
    let d = photo.develop.clone();
    assert_eq!(d.profile.id, "lc.color");
    let expected = match lcc_engine::camera_profiles::photo_profile(&photo) {
        Some(p) if d.keeps_camera_look() && p.has_look() => {
            if p.name.trim().is_empty() {
                p.model.clone()
            } else {
                p.name.clone()
            }
        }
        _ => "None".to_string(),
    };
    assert_eq!(crate::panels::edit::profile_row_names(&h.app, id, &d).0, expected);

    h.view.ctx.enable_accesskit();
    ok(&mut h, "panel.profiles", json!({}));
    h.step();
    h.step();
    let cell = rect(&h, "profileCell:lc.color").expect("the None cell in the browser");
    let update = h.view.access.as_ref().expect("an accessibility tree");
    let names: Vec<&str> = update
        .nodes
        .iter()
        .filter(|(_, n)| {
            n.bounds().is_some_and(|b| {
                cell.expand(1.0).contains_rect(egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
            })
        })
        .filter_map(|(_, n)| n.label())
        .collect();
    assert!(names.contains(&"None"), "{names:?}");
}
