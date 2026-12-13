use crate::i18n::{tr, tr_format};
use crate::json_ext::JsonExt as _;
use serde_json::{Value, json};

use crate::LccApp;

const BUSY_SECS: f64 = 0.25;

pub fn pump(app: &mut LccApp, ctx: &egui::Context) {
    let now = ctx.input(|i| i.time);
    // (each pump lapped: a slow frame's log names the one that cost it)
    let mut lap = crate::now_ms();
    let pace = crate::panels::faces::background_pace(app, ctx, now);
    if now >= app.caches.focus_next_pump
        && let Ok(v) = app.session.execute("focus.pump", &json!({"pace": pace}))
        && v.field("active") == true
    {
        app.caches.focus_next_pump = now + BUSY_SECS;
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BUSY_SECS));
    }
    app.lap(&mut lap, "logic.focusPoints");
    if now >= app.caches.colour_next_pump
        && let Ok(v) = app.session.execute("sourceColour.pump", &json!({"pace": pace}))
        && v.field("active") == true
    {
        app.caches.colour_next_pump = now + BUSY_SECS;
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BUSY_SECS));
    }
    app.lap(&mut lap, "logic.sourceColours");
    if now >= app.caches.ml_next_pump
        && let Ok(v) = app.session.execute("ml.pump", &json!({"pace": pace}))
    {
        let busy = v.field("orientBusy") == true
            || v.field("keywordsBusy") == true
            || v.field("captionsBusy") == true
            || v.field("aestheticBusy") == true
            || (v.field("active") == true && (v.field("pendingPhotos").as_u64().unwrap_or(0) > 0 || v.field("inFlight").as_u64().unwrap_or(0) > 0));
        app.caches.ml_next_pump = now + if busy { 0.05 } else { 1.0 };
        if v.field("added").as_u64().unwrap_or(0) > 0
            || v.field("oriented").as_u64().unwrap_or(0) > 0
            || v.field("aestheticScored").as_u64().unwrap_or(0) > 0
        {
            ctx.request_repaint();
        }
        if let Some(fit_done) = v.get("aestheticFitDone").filter(|d| !d.is_null()) {
            crate::panels::ml_models::invalidate_aesthetic_cache(ctx);
            ctx.request_repaint();
            report_aesthetic_fit(app, ctx, fit_done);
        }
        if let Some(fit_done) = v.get("orientFitDone").filter(|d| !d.is_null()) {
            crate::panels::ml_models::invalidate_orientation_cache(ctx);
            ctx.request_repaint();
            report_orient_fit(app, ctx, fit_done);
        }
        if let Some(done) = v.get("keywordsDone").filter(|d| !d.is_null()) {
            match keywords_summary(done) {
                Ok(text) => app.toast(ctx, text),
                Err(text) => app.toast_error(ctx, text),
            }
            ctx.request_repaint();
        }
        if let Some(done) = v.get("captionsDone").filter(|d| !d.is_null()) {
            match captions_summary(done) {
                Ok(text) => app.toast(ctx, text),
                Err(text) => app.toast_error(ctx, text),
            }
            ctx.request_repaint();
        }
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }
    app.lap(&mut lap, "logic.searchIndex");
}

/// What a finished `photo.aiKeywords` run tells the user (`Err`: it failed).
fn keywords_summary(done: &Value) -> Result<String, String> {
    if done.field("cancelled").as_bool() == Some(true) {
        return Ok(tr("AI keywords stopped").to_string());
    }
    if let Some(why) = done.field("error").as_str().filter(|s| !s.is_empty()) {
        return Err(tr_format!("Could not add AI keywords: {why}", why = why));
    }
    Ok(match done.field("taggedCount").as_u64().unwrap_or(0) {
        0 => tr("No new AI keywords").to_string(),
        n => tr_format!("Added AI keywords to {n} photos", n = n),
    })
}

/// What a finished `photo.aiCaption` run tells the user (`Err`: it failed).
fn captions_summary(done: &Value) -> Result<String, String> {
    if done.field("cancelled").as_bool() == Some(true) {
        return Ok(tr("AI captions stopped").to_string());
    }
    if let Some(why) = done.field("error").as_str().filter(|s| !s.is_empty()) {
        return Err(tr_format!("Could not write AI captions: {why}", why = why));
    }
    Ok(match done.field("captionedCount").as_u64().unwrap_or(0) {
        0 => tr("No new AI captions").to_string(),
        n => tr_format!("Added AI captions to {n} photos", n = n),
    })
}

fn report_aesthetic_fit(app: &mut LccApp, ctx: &egui::Context, done: &Value) {
    if done.field("ok").as_bool() == Some(true) {
        let photos = done.field("photos").as_u64().unwrap_or(0);
        app.toast(ctx, tr_format!("AI aesthetic score fitted to {n} rated photos", n = photos));
    } else if done.field("cancelled").as_bool() == Some(true) {
        app.toast(ctx, tr("AI aesthetic score fit cancelled"));
    } else if let Some(why) = done.field("error").as_str().filter(|s| !s.is_empty()) {
        app.toast_error(ctx, tr_format!("Could not fit the AI aesthetic score: {why}", why = why));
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
