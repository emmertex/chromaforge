//! Leaving a mask or a tool goes back to the sliders panel: the right sidebar is never hidden by it. Only the
//! sidebar's own shortcut and menu item hide it.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn develop(dense: bool) -> Headless {
    let mut session = lcc_engine::Session::with_demo();
    session.selection = lcc_engine::Selection::single(session.visible_cloned()[0]);
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.app.ui.settings.compact_layout = dense;
    for (method, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.edit"}))] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    for _ in 0..4 {
        h.step();
    }
}

#[test]
fn leaving_a_tool_returns_to_the_sliders_panel_and_keeps_the_sidebar() {
    let mut bad = Vec::new();
    let opens: [(&str, serde_json::Value); 7] = [
        ("tool.brush", json!({"toggle": true})),
        ("tool.linear", json!({"toggle": true})),
        ("tool.radial", json!({"toggle": true})),
        ("panel.crop", json!({})),
        ("panel.remove", json!({})),
        ("panel.masking", json!({})),
        ("panel.redeye", json!({})),
    ];
    for dense in [true, false] {
        let mut h = develop(dense);
        for (open, params) in &opens {
            for leave in ["same", "Escape", "panel.edit", "tool.done"] {
                // the sliders panel on show, nothing armed
                run(&mut h, "panel.edit", json!({}));
                if h.app.ui.right != RightPanel::Edit {
                    run(&mut h, "panel.edit", json!({}));
                }
                assert_eq!(h.app.ui.right, RightPanel::Edit, "the sliders panel is the start");
                run(&mut h, open, params.clone());
                let opened = h.app.ui.right;
                match leave {
                    "same" => run(&mut h, open, params.clone()),
                    "Escape" => {
                        h.request("ui.key", json!({"key": "Escape"}), T);
                        for _ in 0..4 {
                            h.step();
                        }
                    }
                    other => run(&mut h, other, json!({})),
                }
                // (Esc with nothing armed goes back to the grid: coming back to Develop shows the panels again)
                if h.app.ui.module == crate::module::ModuleId::Library {
                    run(&mut h, "module.develop", json!({}));
                }
                let shown = h.app.ui.right;
                // Escape or the same key may leave a tool panel open (the mask put away); the sidebar stays either way
                if shown == RightPanel::None || !crate::docking::exposed(&h.app, crate::docking::Panel::Tools) {
                    bad.push(format!("dense={dense} open={open}({opened:?}) leave={leave}: sidebar hidden"));
                } else if shown != RightPanel::Edit && leave != "Escape" && leave != "same" {
                    bad.push(format!("dense={dense} open={open}({opened:?}) leave={leave}: shows {shown:?}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
