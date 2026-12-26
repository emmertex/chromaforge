//! Settings ▸ Display: what the Profile row says while Windows manages an HDR monitor's colours.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const NONE: &str = "None (the display is treated as sRGB)";
const MANAGED: &str = "Managed by Windows (HDR)";

fn texts(services: Services) -> Vec<String> {
    let app = LccApp::new(lcc_engine::Session::new(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(Duration::from_secs(60));
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "display"}}), Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..5 {
        h.step();
    }
    h.painted_text()
}

fn has(texts: &[String], start: &str) -> bool {
    texts.iter().any(|t| t.starts_with(start))
}

/// Only the Windows host answers `screen_hdr`: the macOS, Linux and web builds leave it `None` and read as before.
#[test]
fn only_an_hdr_monitor_under_windows_is_called_managed() {
    for (screen_hdr, managed) in [(None, false), (Some(false), false), (Some(true), true)] {
        let services = Services { png: None, screen_hdr: screen_hdr.map(|on| Box::new(move || on) as crate::ScreenHdrFn), ..Default::default() };
        let texts = texts(services);
        assert_eq!(has(&texts, MANAGED), managed, "{screen_hdr:?}: {texts:?}");
        assert_eq!(has(&texts, NONE), !managed, "{screen_hdr:?}: {texts:?}");
        assert_eq!(has(&texts, "Windows manages this monitor's colours"), managed, "{screen_hdr:?}");
        assert_eq!(has(&texts, "Photos are shown through your monitor's ICC profile"), !managed, "{screen_hdr:?}");
    }
}
