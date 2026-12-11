//! The Remove panel's Special section holds the removers made for one thing: the cable remover (Detect and Brush),
//! Remove Dust and Visualize Spots.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn remove_panel() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.remove", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    h
}

fn top(h: &Headless, id: &str) -> f32 {
    let found = h.app.widgets.iter().find(|(w, _)| w == id);
    found.unwrap_or_else(|| panic!("no widget {id}")).1.top()
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

#[test]
fn special_sits_below_the_tools_and_holds_cables_dust_and_visualize_spots() {
    let h = remove_panel();
    let order = ["button:removeNew", "button:cableRemover", "button:findDust", "checkbox:visualizeSpots", "checkbox:spotPins"];
    for pair in order.windows(2) {
        assert!(top(&h, pair[0]) < top(&h, pair[1]), "{} is above {}", pair[0], pair[1]);
    }
    assert!((top(&h, "button:cableRemover") - top(&h, "button:cableBrush")).abs() < 1.0, "Detect and Brush share a row");
}

#[test]
fn the_cable_brush_is_put_down_to_the_tool_that_was_in_hand() {
    let mut h = remove_panel();
    click(&mut h, "button:removeMode-fill");
    click(&mut h, "button:cableBrush");
    assert_eq!(h.app.ui.tool, "cable");
    click(&mut h, "button:cableBrush");
    assert_eq!(h.app.ui.tool, "fill");
}
