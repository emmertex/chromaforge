//! The commands behind the footer's overlay switches and the eye focus strip's two buttons: Show changes, hiding the
//! strip (which points at the footer's Eye Focus switch), and zooming to an eye.

use serde_json::{Value, json};

use crate::LccApp;
use crate::menus::UiCommand;

pub const COMMANDS: &[UiCommand] = &[
    ("view.changeOverlay", "Show changes", None, "View>Loupe Info"),
    ("view.dismissEyeFocus", "Hide Eye Focus Strip", None, ""),
    ("view.zoomToEye", "Zoom to Eye", None, ""),
];

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r = match id {
        "view.changeOverlay" => {
            crate::surface::ensure_loaded(app);
            let on = match p.get("on") {
                None | Some(Value::Null) => !crate::shortcuts::overlay_reports_changes(app),
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => return Some(Err("view.changeOverlay: on is true or false".into())),
                },
            };
            let mode = if on { lcc_surface::settings::OsdMode::Always } else { lcc_surface::settings::OsdMode::Off };
            app.surface.runtime.settings_mut().osd.set_mode(mode);
            app.surface.changed();
            Ok(json!({"on": on}))
        }
        "view.dismissEyeFocus" => {
            app.set_eye_focus(false);
            // the footer's Eye Focus switch blinks, so the person sees where to turn the strip back on
            crate::panels::footer_table::flash(app, crate::panels::footer_table::Switch::EyeFocusStrip);
            Ok(json!({"on": false}))
        }
        "view.zoomToEye" => zoom_to_eye(app, p),
        _ => return None,
    };
    Some(r)
}

fn zoom_to_eye(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let index = match p.get("index") {
        None | Some(Value::Null) => 0,
        Some(v) => v.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or("view.zoomToEye: index is a whole number")?,
    };
    let report = app.eye_key.and_then(|k| app.eye_strip.report(k)).ok_or("view.zoomToEye: no eyes found on this photo yet")?;
    let eye = report.eyes.get(index).ok_or_else(|| format!("view.zoomToEye: this photo has {} eyes to show", report.eyes.len()))?;
    let center = eye.center;
    crate::eye_strip::zoom_to(app, center);
    Ok(json!({"index": index, "center": center}))
}
