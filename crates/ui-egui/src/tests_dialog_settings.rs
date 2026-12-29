use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn headless(session: lcc_engine::Session, size: [f32; 2]) -> Headless {
    let mut h = Headless::new(LccApp::new(session, Services::default()), size, 1.0);

    h.settle(T);
    h
}

fn demo(size: [f32; 2]) -> Headless {
    headless(lcc_engine::Session::with_demo(), size)
}

fn show(h: &mut Headless, tab: &str) {
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": tab}}), T);
    assert_eq!(r["ok"], true, "app.settings {tab}: {r}");
    h.settle(T);
    for _ in 0..4 {
        h.step();
    }
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

#[test]
fn settings_rows_keep_their_controls_in_line_and_a_short_path_has_no_tooltip() {
    let mut h = demo([1600.0, 1000.0]);

    {
        show(&mut h, "performance");

        let (short, long) = (rect(&h, "button:settingsPreview-0"), rect(&h, "button:settingsForgetLocal-0"));
        assert!((short.left() - long.left()).abs() < 0.5, "Preview size starts at {} and Forget unchanged photos at {}", short.left(), long.left());
    }

    {
        show(&mut h, "general");
        assert!(h.painted_text().iter().any(|text| text == "In memory (nothing is saved)"), "it is all there");
        let before = h.painted_text();
        // (a text painted now that wasn't before: the status line's message may go meanwhile, a refusal's after 5 s)
        let new_text = |h: &Headless| {
            let mut left = before.clone();
            h.painted_text().into_iter().filter(|t| left.iter().position(|b| b == t).map(|i| left.swap_remove(i)).is_none()).collect::<Vec<_>>()
        };

        assert_eq!(h.request("ui.hoverWidget", json!({"id": "text:settingsLocation"}), T)["ok"], true);
        let _ = h.step_until(Duration::from_secs(2), |h| !new_text(h).is_empty());

        assert_eq!(new_text(&h), Vec::<String>::new(), "no tooltip for a path that is all there");
    }
}
