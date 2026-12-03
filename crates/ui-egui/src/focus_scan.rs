//! Keeps the engine's focus-point reader (`focus.pump`), source-colour reader (`sourceColour.pump`) and shared ML indexer (`ml.pump`, which also finishes Auto
//! Orient runs) going at the pace the face scan uses (nothing new while the user drags, types or scrolls). Their
//! progress is their rows in the activity stack.

use crate::i18n::{tr, tr_format};
use crate::json_ext::JsonExt as _;
use serde_json::{Value, json};

use crate::LccApp;

/// How often a running reader is asked for what it has read (its batches commit from here).
const BUSY_SECS: f64 = 0.25;

/// Called every frame. Idle, it costs a comparison and wakes nothing; reading, it asks again every [`BUSY_SECS`].
pub fn pump(app: &mut LccApp, ctx: &egui::Context) {
    let now = ctx.input(|i| i.time);
    let pace = crate::panels::faces::background_pace(app, ctx, now);
    if now >= app.caches.focus_next_pump
        && let Ok(v) = app.session.execute("focus.pump", &json!({"pace": pace}))
        && v.field("active") == true
    {
        app.caches.focus_next_pump = now + BUSY_SECS;
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BUSY_SECS));
    }
    if now >= app.caches.colour_next_pump
        && let Ok(v) = app.session.execute("sourceColour.pump", &json!({"pace": pace}))
        && v.field("active") == true
    {
        app.caches.colour_next_pump = now + BUSY_SECS;
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BUSY_SECS));
    }
    if now >= app.caches.ml_next_pump
        && let Ok(v) = app.session.execute("ml.pump", &json!({"pace": pace}))
    {
        // (an Auto Orient run turns its photos from here when the last answer is in)
        let busy = v.field("orientBusy") == true
            || (v.field("active") == true && (v.field("pendingPhotos").as_u64().unwrap_or(0) > 0 || v.field("inFlight").as_u64().unwrap_or(0) > 0));
        app.caches.ml_next_pump = now + if busy { 0.05 } else { 1.0 };
        if v.field("added").as_u64().unwrap_or(0) > 0 || v.field("oriented").as_u64().unwrap_or(0) > 0 {
            ctx.request_repaint();
        }
        if let Some(fit_done) = v.get("orientFitDone").filter(|d| !d.is_null()) {
            crate::panels::ml_models::invalidate_orientation_cache(ctx);
            ctx.request_repaint();
            report_orient_fit(app, ctx, fit_done);
        }
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }
}

fn report_orient_fit(app: &mut LccApp, ctx: &egui::Context, done: &Value) {
    if done.field("ok").as_bool() == Some(true) {
        let photos = done.field("photos").as_u64().unwrap_or(0);
        let acc = done.field("report").field("photoAccuracy").as_f64().filter(|v| v.is_finite());
        let msg = match acc {
            Some(a) => tr_format!("Orientation classifier fitted on {n} photos ({pct}% accuracy)", n = photos, pct = format!("{:.0}", a * 100.0)),
            None => tr_format!("Orientation classifier fitted on {n} photos", n = photos),
        };
        app.toast(ctx, msg);
    } else if done.field("cancelled").as_bool() == Some(true) {
        app.toast(ctx, tr("Orientation classifier fit cancelled"));
    } else if let Some(why) = done.field("error").as_str().filter(|s| !s.is_empty()) {
        app.toast_error(ctx, tr_format!("Could not fit orientation classifier: {why}", why = why));
    }
}
