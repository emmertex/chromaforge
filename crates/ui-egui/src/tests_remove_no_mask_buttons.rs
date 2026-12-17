//! The Remove panel acts only on what the user paints there: it offers no button that fills or generates
//! into a mask, since masks are shown and managed in the Masking panel.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

#[test]
fn remove_shows_no_mask_controls_and_fill_and_generate_use_only_painted_spots() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    assert!(h.app.session.active_mask.is_some(), "a mask is selected");
    exec(&mut h, "panel.remove", json!({}));
    for mode in ["fill", "generate"] {
        exec(&mut h, "spot.add", json!({"mode": mode, "points": [[0.2, 0.2], [0.25, 0.22]], "size": 0.02}));
        let n = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().spots.len();
        h.step();
        h.step();
        let ids: Vec<&String> = h.app.widgets.iter().map(|(id, _)| id).collect();
        assert!(ids.iter().all(|id| !id.contains("spotFromMask") && !id.contains("removeMaskPick")), "{mode}: {ids:?}");
        // the spots are the painted ones: none came from the selected mask
        let d = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
        assert_eq!(d.spots.len(), n, "{mode}");
        assert!(d.spots.iter().all(|sp| !sp.points.is_empty() && sp.points.len() <= 2), "{mode}: only painted strokes");
    }
}
