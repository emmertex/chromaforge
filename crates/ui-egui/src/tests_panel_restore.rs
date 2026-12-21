use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn detail() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str) {
    let r = h.request("engine.execute", json!({"command": command, "params": {}}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn first_slider(h: &Headless) -> (String, egui::Rect) {
    let panel = widget(h, "panel:right_panel").expect("the right panel");
    h.app
        .widgets
        .iter()
        .filter(|(w, r)| w.starts_with("slider:") && panel.contains_rect(*r))
        .min_by(|a, b| a.1.top().total_cmp(&b.1.top()))
        .map(|(w, r)| (w.clone(), *r))
        .expect("a slider in the Edit panel")
}

#[test]
fn the_panel_a_tool_replaced_comes_back_where_it_was_and_a_hidden_one_comes_back_as_the_sliders() {
    let mut h = detail();

    let panel = widget(&h, "panel:right_panel").expect("the right panel");
    h.request("ui.move", json!({"x": panel.center().x, "y": panel.center().y}), T);
    let r = h.request("ui.scroll", json!({"dy": -300.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..60 {
        h.step();
    }
    let (slider, at) = first_slider(&h);
    let photo = widget(&h, "canvas:image").expect("the photo");
    for tool in ["panel.masking", "panel.crop", "panel.remove"] {
        exec(&mut h, tool);
        assert!(h.app.ui.right.is_tool(), "{tool}: {:?}", h.app.ui.right);
        assert_eq!(widget(&h, "panel:right_panel"), Some(panel), "{tool}: the panel keeps its place and width");

        exec(&mut h, tool);
        assert_eq!(h.app.ui.right, RightPanel::Edit, "{tool}: the Edit panel comes back");
        assert_eq!(widget(&h, "panel:right_panel"), Some(panel), "{tool}: same place and width");
        assert_eq!(widget(&h, "canvas:image"), Some(photo), "{tool}: the photo didn't move");
        assert_eq!(widget(&h, &slider), Some(at), "{tool}: Edit kept its scroll position");
    }

    exec(&mut h, "panel.masking");
    exec(&mut h, "panel.crop");
    exec(&mut h, "panel.crop");
    assert_eq!(h.app.ui.right, RightPanel::Edit);

    exec(&mut h, "panel.masking");
    exec(&mut h, "tool.done");
    assert_eq!(h.app.ui.right, RightPanel::Edit);

    exec(&mut h, "panel.close");
    assert_eq!(h.app.ui.right, RightPanel::None);
    let photo = widget(&h, "canvas:image").expect("the photo");
    for tool in ["panel.masking", "panel.crop"] {
        exec(&mut h, tool);
        assert!(h.app.ui.right.is_tool(), "{tool} shows");
        exec(&mut h, tool);
        // only the sidebar's own shortcut hides it: leaving a tool shows the sliders panel
        assert_eq!(h.app.ui.right, RightPanel::Edit, "{tool}: the sliders panel shows");
        h.settle(SETTLE);
        assert!(widget(&h, "canvas:image").is_some(), "{tool}: the photo is shown");
        exec(&mut h, "panel.close");
    }
    let _ = photo;
    exec(&mut h, "panel.masking");
    exec(&mut h, "tool.done");
    assert_eq!(h.app.ui.right, RightPanel::Edit, "Done: the sliders panel");
    // a panel picked meanwhile is what comes back: Info → Masking → closed = Info
    exec(&mut h, "panel.info");
    exec(&mut h, "panel.masking");
    exec(&mut h, "panel.masking");
    assert_eq!(h.app.ui.right, RightPanel::Info);
}
