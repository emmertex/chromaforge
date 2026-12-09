//! Opening the Crop tool on a cropped photo: the picture on screen at that moment shows the cropped
//! photo, so it is drawn where the crop lies inside the whole photo until the uncropped render lands.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(120);

#[test]
fn the_first_crop_tool_frame_draws_the_cropped_picture_where_the_crop_lies() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let rect = [0.2, 0.1, 0.7, 0.9];
    let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": rect}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // one frame with the tool just opened: no render for it can have landed yet
    h.app.run("panel.crop", json!({})).expect("the Crop tool opens");
    h.step();
    let photo = h.app.image_rect.expect("the whole photo is laid out");
    let drawn = h.app.loupe_drawn.expect("the picture says where it went");
    let at = |x: f32, y: f32| egui::pos2(photo.left() + x * photo.width(), photo.top() + y * photo.height());
    let want = [at(0.2, 0.1), at(0.7, 0.1), at(0.7, 0.9), at(0.2, 0.9)];
    for (got, want) in drawn.quad.iter().zip(want) {
        assert!(got.distance(want) < 3.0, "the cropped picture lies at {:?}, the crop at {want:?} in {photo:?}", drawn.quad);
    }
    h.settle(SETTLE);
}
