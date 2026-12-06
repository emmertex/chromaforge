use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

#[test]
fn wb_selector_in_compare_opens_detail_like_w() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[0], vis[1]], "active": vis[0]}}), T);
    let r = h.request("engine.execute", json!({"command": "view.compare"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.view, ViewMode::Compare);
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "icon:wbPicker"), "Compare shows no Develop panel, so no selector button");
    let active = h.app.session.selection.active;
    let r = h.request("engine.execute", json!({"command": "tool.wbPicker", "params": {"toggle": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.view, ViewMode::Detail, "the command leaves Compare like W");
    assert_eq!(h.app.ui.tool, "wbPicker");
    assert_eq!(h.app.session.selection.active, active, "on the photo that was active in Compare");
    let r = h.request("engine.execute", json!({"command": "tool.wbPicker", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "a second request disarms it");
}

/// The White Balance Selector button in the Edit panel (Develop's) arms the selector, and a second
/// click disarms it.
#[test]
fn the_wb_selector_button_in_develop_arms_and_disarms_it() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id], "active": id}}), T);
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);

    if !h.app.widgets.iter().any(|(w, _)| w == "icon:wbPicker") {
        h.request("ui.clickWidget", json!({"id": "section:color"}), T);
        h.settle(SETTLE);
    }
    let r = h.request("ui.clickWidget", json!({"id": "icon:wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "wbPicker");
    let r = h.request("ui.clickWidget", json!({"id": "icon:wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "a second click disarms it");
}

#[test]
fn wb_selector_shows_a_loupe_picks_on_a_click_and_w_and_the_wheel_work_it() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    h.app.ui.view = ViewMode::Detail;
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "tool.wbPicker", "params": {"sample": 8}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.wb_sample, 9, "snapped to an offered size");
    h.settle(SETTLE);
    let img = h.app.image_rect.expect("photo on screen");
    let loupe = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "canvas:wbLoupe");
    assert!(!loupe(&h), "no loupe before the pointer is over the photo");
    let pos = img.center();
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.settle(SETTLE);
    assert!(loupe(&h), "the loupe follows the pointer over the photo");

    let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let (Some(box_), Some(band)) = (rect(&h, "canvas:wbLoupe"), rect(&h, "canvas:wbLoupeReadout")) else {
        panic!("a readout beside the loupe: {:?}", h.app.widgets.iter().map(|(w, _)| w).collect::<Vec<_>>());
    };
    assert!(band.top() >= box_.bottom() || band.bottom() <= box_.top(), "beside the loupe, not over it");
    assert!(h.painted_text().iter().any(|t| t.starts_with("R ") && t.contains(" G ") && t.ends_with('%')), "{:?}", h.painted_text());
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "one click picks and disarms");
    let wb = h.app.session.catalog.photo(id).map(|p| p.develop.wb.mode);
    assert_eq!(wb, Some(lcc_develop::WbMode::Custom));

    let temp_tint = |h: &Headless| h.app.session.catalog.photo(id).map(|p| (p.develop.wb.temp, p.develop.wb.tint));
    let before = temp_tint(&h);
    h.request("ui.key", json!({"key": "w"}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "wbPicker", "W arms the selector");
    h.request("ui.key", json!({"key": "w"}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "W again puts it away");
    assert_eq!(temp_tint(&h), before, "without sampling");
    h.request("ui.key", json!({"key": "w"}), T);
    h.settle(SETTLE);
    let img = h.app.image_rect.expect("photo on screen");
    h.app.synthetic.push(egui::Event::PointerMoved(img.center()));
    h.settle(SETTLE);
    let (size, zoom) = (h.app.ui.wb_sample, h.app.ui.zoom);
    h.app.synthetic.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, 1.0),
        phase: egui::TouchPhase::Move,
        modifiers: Default::default(),
    });
    h.settle(SETTLE);
    assert_ne!(h.app.ui.wb_sample, size, "the wheel changes the sample");
    assert_eq!(h.app.ui.zoom, zoom, "and doesn't zoom");
    assert_eq!(h.app.ui.tool, "wbPicker", "still armed");
}

/// Lightroom Classic's preview: while the selector hovers the photo, the Navigator shows it with the white balance
/// a click there would set. Nothing is committed until the click, which sets that same white.
#[test]
fn the_navigator_previews_the_white_balance_under_the_selector() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    h.app.ui.view = ViewMode::Detail;
    h.request("ui.set", json!({"leftPanel": true}), T);
    h.settle(SETTLE);
    let shown = |h: &Headless, w: &str| h.app.widgets.iter().any(|(id, _)| id == w);
    assert!(shown(&h, "navigator:image"), "the Navigator is on screen");
    let develop = h.app.session.catalog.photo(id).map(|p| p.develop.clone());
    let history = h.app.run("history.list", json!({})).ok();

    h.request("engine.execute", json!({"command": "tool.wbPicker", "params": {}}), T);
    h.settle(SETTLE);
    assert!(!shown(&h, "navigator:wbPreview"), "nothing to preview before the pointer is over the photo");
    let pos = h.app.image_rect.expect("photo on screen").center();
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.settle(SETTLE);
    let hover = h.app.wb_hover.expect("the selector reads the spot under it");
    let white = hover.white.expect("a readable spot");
    assert!(shown(&h, "navigator:wbPreview"), "the Navigator shows the preview");
    let tex = h.app.renderer.textures.get(&crate::render::Slot::NavHover).expect("its render");
    assert_eq!(tex.photo, id);
    assert_eq!(h.app.session.catalog.photo(id).map(|p| p.develop.clone()), develop, "nothing changes while hovering");
    assert_eq!(h.app.run("history.list", json!({})).ok(), history, "and no history step");

    // off the photo: the thumbnail again
    h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
    h.settle(SETTLE);
    assert!(h.app.wb_hover.is_none() && !shown(&h, "navigator:wbPreview"), "off the photo, no preview");

    // the click sets what was previewed
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.settle(SETTLE);
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
    assert_eq!(h.app.session.catalog.photo(id).map(|p| (p.develop.wb.temp, p.develop.wb.tint)), Some(white));
    assert!(!shown(&h, "navigator:wbPreview") && h.app.wb_hover.is_none(), "the selector put away, the preview goes");
}

/// The selector's loupe shows the new sample size live: it is drawn on every frame the pointer is over the photo,
/// including the frame a wheel notch changes the size (it used to vanish for that frame, so the grid flickered).
#[test]
fn the_loupe_is_drawn_on_every_frame_of_a_wheel_sizing() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    h.app.ui.view = ViewMode::Detail;
    h.settle(SETTLE);
    h.request("ui.key", json!({"key": "w"}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "wbPicker", "W arms the selector");
    let img = h.app.image_rect.expect("photo on screen");
    h.app.synthetic.push(egui::Event::PointerMoved(img.center()));
    h.settle(SETTLE);
    let loupe = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "canvas:wbLoupe");
    assert!(loupe(&h), "the loupe is up before the wheel");
    let start = h.app.ui.wb_sample;
    let mut sizes = vec![start];
    // (5 -> 9 -> 15: the size stops at the largest sample, so two notches each change it)
    for notch in 1..=2 {
        h.app.synthetic.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: Default::default(),
        });
        // the frame that takes the notch, and the ones after it
        for frame in 0..3 {
            h.step();
            assert!(loupe(&h), "notch {notch}, frame {frame}: the loupe is drawn");
        }
        sizes.push(h.app.ui.wb_sample);
    }
    assert!(sizes.windows(2).all(|w| w[0] != w[1]), "each notch changes the size: {sizes:?}");
    assert_eq!(h.app.ui.tool, "wbPicker", "still armed");
}

