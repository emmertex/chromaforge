//! Ported from OneSlips 0c58de7ad (the user's standard): while any slider or dial adjusts the photo, the overlays and
//! tool graphics hide, even an overlay switched on with O; afterwards they are back as they were.

use std::time::Duration;

use lcc_pipeline::Overlay;
use serde_json::json;

use crate::headless::Headless;
use crate::panels::detail::{adjusting, view_overlay};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn detail(panel: &str) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, panel, json!({}));
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn overlay(h: &Headless) -> Overlay {
    let d = h.app.session.active().and_then(|id| h.app.session.develop_of(id)).unwrap_or_default();
    view_overlay(&h.app, &d, false)
}

#[test]
fn overlays_hide_while_any_slider_adjusts_and_come_back_as_they_were() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}));
    exec(&mut h, "view.maskOverlay", json!({"show": true}));
    h.step();
    assert!(matches!(overlay(&h), Overlay::Mask { .. }), "{:?}", overlay(&h));
    // a global slider held (it hid nothing before: only a mask slider did)
    h.app.ui.dragging_control = Some("light.exposure".into());
    assert!(adjusting(&h.app));
    assert_eq!(overlay(&h), Overlay::None, "the effect shows, not the overlay");
    // a slider that shapes the mask keeps it
    h.app.ui.dragging_control = Some("feather".into());
    assert!(!adjusting(&h.app));
    assert!(matches!(overlay(&h), Overlay::Mask { .. }));
    // released: the overlay switched on with O is back
    h.app.ui.dragging_control = None;
    assert!(h.app.ui.mask_overlay);
    assert!(matches!(overlay(&h), Overlay::Mask { .. }));
    // Remove: Visualize Spots hides too
    exec(&mut h, "panel.remove", json!({}));
    h.app.ui.visualize_spots = true;
    assert!(matches!(overlay(&h), Overlay::Spots(_)));
    h.app.ui.dragging_control = Some("light.exposure".into());
    assert_eq!(overlay(&h), Overlay::None);
    h.app.ui.dragging_control = Some("ui.removeSize".into());
    assert!(matches!(overlay(&h), Overlay::Spots(_)), "a spot's size keeps them");
    h.app.ui.dragging_control = None;
}

/// The tool graphics (a radial's outline and handles) are not drawn while a slider adjusts.
#[test]
fn the_tool_graphics_hide_while_a_slider_adjusts() {
    let mut h = detail("panel.masking");
    // (the selected mask's outline and handles follow Tool Overlay; Auto waits for the pointer on the photo)
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}));
    h.step();
    h.step();
    let shapes = |h: &Headless| h.view.painted_shapes().len();
    let shown = shapes(&h);
    h.app.ui.dragging_control = Some("light.exposure".into());
    h.step();
    let hidden = shapes(&h);
    h.app.ui.dragging_control = None;
    h.step();
    assert!(hidden < shown, "fewer shapes while adjusting: {hidden} vs {shown}");
    assert!(shapes(&h) > hidden, "back once the slider rests");
}

/// Visualize Spots is a view of the Remove tool in Develop, not a mode that stays: leaving the tool or the module
/// turns it off (the loupe in Library shows the photo), reopening Remove starts with it off, and A turns it off
/// wherever it is on.
#[test]
fn visualize_spots_goes_with_the_remove_tool_and_develop() {
    use crate::state::RightPanel;
    let mut h = detail("panel.remove");
    h.step();
    h.step();
    exec(&mut h, "view.visualizeSpots", json!({}));
    h.step();
    assert!(h.app.ui.visualize_spots && matches!(overlay(&h), Overlay::Spots(_)), "on in the Remove tool");
    // to Library: the loupe shows the photo
    exec(&mut h, "module.library", json!({}));
    h.step();
    h.step();
    assert_eq!(overlay(&h), Overlay::None, "Library's loupe draws the normal photo");
    assert!(!h.app.ui.visualize_spots, "the view went with the module");
    // back in Develop with Remove reopened: off
    exec(&mut h, "panel.remove", json!({}));
    h.step();
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    assert!(!h.app.ui.visualize_spots && overlay(&h) == Overlay::None, "Remove opens with the view off");
    // another Develop panel puts it away too
    exec(&mut h, "view.visualizeSpots", json!({}));
    h.step();
    assert!(h.app.ui.visualize_spots);
    exec(&mut h, "panel.edit", json!({}));
    h.step();
    h.step();
    assert!(!h.app.ui.visualize_spots, "the view went with the tool");
    // A with the view on anywhere turns it off and does not open the tool
    h.app.ui.visualize_spots = true;
    exec(&mut h, "view.visualizeSpots", json!({}));
    assert!(!h.app.ui.visualize_spots);
    assert_ne!(h.app.ui.right, RightPanel::Remove);
}

/// A drag whose end the window never saw (a lone Alt opened the window menu and took the pointer release, or the
/// window lost the focus) leaves the control "dragged" and its interaction open; with Alt down the black and white
/// threshold view then stays on the photo. The drag ends by itself once no pointer button is down.
#[test]
fn a_drag_the_window_never_saw_end_does_not_keep_the_threshold_view_on() {
    let mut h = detail("panel.edit");
    h.step();
    h.app.session.begin_interaction("Exposure").expect("an interaction");
    h.app.ui.dragging_control = Some("light.exposure".into());
    let d = h.app.session.active().and_then(|id| h.app.session.develop_of(id)).unwrap_or_default();
    assert_eq!(view_overlay(&h.app, &d, true), Overlay::Clipping(Some(false)), "Alt over a held exposure drag shows the threshold view");
    // the button goes down and up again and nothing ever reports the drag's end
    for kind in ["down", "up"] {
        let r = h.request("ui.pointer", serde_json::json!({"events": [{"kind": kind, "x": 0.5, "y": 0.5}]}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    }
    for _ in 0..6 {
        h.step();
    }
    assert!(h.app.ui.dragging_control.is_none(), "the drag is over");
    assert!(h.app.session.interaction.is_none(), "its interaction is closed");
    assert_eq!(view_overlay(&h.app, &d, true), Overlay::None, "and Alt no longer shows the threshold view");
}
