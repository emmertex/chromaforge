//! Settings ▸ Display: the monitor profile's row.

use std::sync::Arc;
use std::time::Duration;

use egui::Rect;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

fn rect(h: &Headless, id: &str) -> Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no {id}"))
}

/// A long profile name left the hint beside it a sliver, so that it ran down the window a letter
/// or two a line. The name wraps in its column and the hint has its own line under it.
#[test]
fn a_long_profile_name_leaves_the_screen_hint_readable() {
    let long = "A made-up monitor profile with a very long name, measured again after a warm up, gamma 2.2, 120 nits";
    let icc = lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::DisplayP3);
    for (size, compact) in [([1400.0, 900.0], false), ([720.0, 600.0], false), ([1400.0, 900.0], true), ([720.0, 600.0], true)] {
        let app = LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, size, 1.0);
        h.settle(Duration::from_secs(60));
        let r = h.request("engine.execute", json!({"command": "view.compactLayout", "params": {"on": compact}}), Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        let mut display = lcc_engine::display::Display::from_bytes(crate::SCREEN_PROFILE, &icc).unwrap();
        display.profile.description = long.to_string();
        h.app.renderer.set_display(Some(Arc::new(display)));
        let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "display"}}), Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..5 {
            h.step();
        }
        let (name, hint) = (rect(&h, "label:settingsDisplayProfile"), rect(&h, "label:settingsDisplayScreen"));
        eprintln!("{size:?} compact={compact}: name {name:?} hint {hint:?}");
        assert!((hint.left() - name.left()).abs() <= 0.5, "{size:?} compact={compact}: in the name's column: {name:?} {hint:?}");
        assert!(hint.top() >= name.bottom() - 0.5, "{size:?}: under the name: {name:?} {hint:?}");
        assert!(hint.height() < 40.0, "{size:?}: two lines at most: {hint:?}");
        assert!(name.right() <= size[0] && hint.right() <= size[0], "{size:?}: inside the window: {name:?} {hint:?}");
    }
}
