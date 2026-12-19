use crate::json_ext::JsonExt as _;
use serde_json::json;

use crate::LccApp;

const BUSY_SECS: f64 = 0.25;

pub fn pump(app: &mut LccApp, ctx: &egui::Context) {
    crate::enhance_ui::poll(app, ctx);
    let Ok(v) = app.session.execute("enhance.pump", &json!({})) else { return };
    if v.field("active") == true {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BUSY_SECS));
    }
}
