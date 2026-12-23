//! The Export module's preview of several photos: one at a time, whole, through the full render.

use std::time::Duration;

use serde_json::json;

use crate::LccApp;
use crate::headless::Headless;
use crate::render::Slot;

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn run(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.settle(SETTLE);
    h.step();
}

fn rect(h: &Headless, key: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w.as_str() == key).map(|(_, r)| *r)
}

/// The demo library's Export module with four photos selected, a landscape and a portrait one
/// first, the second active.
fn module(size: [f32; 2]) -> (Headless, Vec<lcc_catalog::PhotoId>) {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
    app.ui.modern.enabled = false;
    let mut h = Headless::new(app, size, 1.0);
    h.settle(SETTLE);
    let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(4).collect();
    assert_eq!(ids.len(), 4);
    run(&mut h, "engine.execute", json!({"command": "photo.rotateRight", "params": {"ids": [ids[1].0]}}));
    let raw: Vec<u64> = ids.iter().map(|i| i.0).collect();
    run(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": ids[1].0}}));
    run(&mut h, "engine.execute", json!({"command": "module.export", "params": {}}));
    (h, ids)
}

/// The photo drawn, fitted inside the preview, and rendered for it (not the grid's thumbnail).
#[track_caller]
fn shows(h: &Headless, id: lcc_catalog::PhotoId) -> egui::Rect {
    let drawn: Vec<&str> = h.app.widgets.iter().map(|(w, _)| w.as_str()).filter(|w| w.starts_with("image:export:")).collect();
    assert_eq!(drawn, [format!("image:export:{}", id.0)], "one photo");
    let (image, area) = (rect(h, &format!("image:export:{}", id.0)).unwrap(), rect(h, "view:export:preview").unwrap());
    assert!(area.contains_rect(image), "whole photo in view: {image:?} in {area:?}");
    assert!(image.width() > area.width() * 0.9 - 40.0 || image.height() > area.height() * 0.9 - 90.0, "fitted: {image:?} in {area:?}");
    let main = h.app.renderer.textures.get(&Slot::Main).expect("the full render");
    assert_eq!(main.photo, id);
    image
}

#[test]
fn several_photos_show_one_at_a_time_without_changing_the_selection() {
    for size in [[1500.0, 950.0], [900.0, 640.0]] {
        let (mut h, ids) = module(size);
        let selected = h.app.session.selection.ids.clone();
        let portrait = shows(&h, ids[1]);
        assert!(portrait.height() > portrait.width(), "{size:?}: the active photo first, {portrait:?}");
        run(&mut h, "ui.clickWidget", json!({"id": "icon:exportNext"}));
        shows(&h, ids[2]);
        run(&mut h, "ui.clickWidget", json!({"id": "icon:exportPrevious"}));
        run(&mut h, "ui.clickWidget", json!({"id": "icon:exportPrevious"}));
        let landscape = shows(&h, ids[0]);
        assert!(landscape.width() > landscape.height(), "{size:?}: {landscape:?}");
        assert!(h.painted_text().iter().any(|t| t.contains("1 of 4")), "{size:?}");
        // round the end to the last
        run(&mut h, "ui.clickWidget", json!({"id": "icon:exportPrevious"}));
        shows(&h, ids[3]);
        assert_eq!(h.app.session.selection.ids, selected, "{size:?}: flipping selects nothing");
        assert_eq!(h.app.session.active(), Some(ids[1]));
        assert_eq!(crate::export_module::targets(&mut h.app).len(), 4, "{size:?}: all four still go out");
    }
}

#[test]
fn one_photo_has_no_arrows() {
    let (mut h, ids) = module([1500.0, 950.0]);
    run(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0]}}));
    shows(&h, ids[0]);
    assert!(rect(&h, "icon:exportNext").is_none() && rect(&h, "icon:exportPrevious").is_none());
}

/// Another photo in the middle of the selection, with the same count, first, last and active photo,
/// is another selection: the preview starts over at the active one.
#[test]
fn a_photo_swapped_in_the_middle_of_the_selection_starts_over() {
    let (mut h, _) = module([1500.0, 950.0]);
    let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(5).collect();
    assert_eq!(ids.len(), 5);
    let select = |h: &mut Headless, at: [usize; 4]| {
        let raw = at.map(|i| ids[i].0);
        run(h, "engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": ids[1].0}}));
    };
    select(&mut h, [0, 1, 2, 4]);
    run(&mut h, "ui.clickWidget", json!({"id": "icon:exportNext"}));
    shows(&h, ids[2]);
    select(&mut h, [0, 1, 3, 4]);
    shows(&h, ids[1]);
}
