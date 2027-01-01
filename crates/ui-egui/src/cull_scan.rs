//! Assisted Culling's background frame pumps (issue #1996): `photo.analyze` and `cull.stackBursts`
//! run thumbnail decoding and detection off the UI thread under Activity rows, commit once at the
//! end (`photo.analyzePump`, `cull.stackBurstsPump`), and report a summary toast the frame each
//! job finishes.

use serde_json::{Value, json};

use crate::LccApp;
use crate::json_ext::JsonExt as _;

/// Every frame: advances active Assisted Culling background jobs and keeps frames repainting while
/// either is still in flight.
pub(crate) fn pump(app: &mut LccApp, ctx: &egui::Context) {
    let mut keep_alive = false;
    if let Ok(v) = app.session.execute("photo.analyzePump", &json!({})) {
        if v.field("done") == true {
            if let Some(text) = analyze_summary_text(&v) {
                show_message_toast(app, text);
            }
        } else if v.field("active") == true {
            keep_alive = true;
        }
    }
    if let Ok(v) = app.session.execute("cull.stackBurstsPump", &json!({})) {
        if v.field("done") == true {
            if let Some(text) = stack_summary_text(&v) {
                show_message_toast(app, text);
            }
        } else if v.field("active") == true {
            keep_alive = true;
        }
    }
    if app.session.similar.is_some() {
        match app.session.execute("library.findSimilar", &json!({"pump":true})) {
            Ok(v) if v.field("active") == true => keep_alive = true,
            Ok(v) => similar_summary(app, ctx, &v),
            Err(e) => {
                app.command_failed("library.findSimilar", e.to_string());
                app.toast_error(ctx, e.to_string());
            }
        }
    }
    if keep_alive {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

pub(crate) fn similar_summary(app: &mut LccApp, ctx: &egui::Context, result: &Value) {
    let Some(photos) = result.field("photos").as_array() else { return };
    let n = photos.len();
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    app.toast(ctx, crate::i18n::tr_format!("{n} similar photo{} · View ▸ Clear Filters to see all", if n == 1 { "" } else { "s" }, n = n));
}

fn show_message_toast(app: &mut LccApp, text: String) {
    let now = app.tasks.repaint.as_ref().map(|ctx| ctx.input(|i| i.time)).unwrap_or(app.last_time);
    app.ui.show_toast(crate::Toast::new(crate::ToastKind::Message, text, now));
}

fn failed_count(v: &Value) -> u64 {
    v.field("failed").as_array().map_or(0, Vec::len) as u64
}

fn analyze_summary_text(v: &Value) -> Option<String> {
    if let Some(gap) = crate::panels::dialogs::cull_eyes_gap_text(v) {
        return Some(gap);
    }
    let measured = v.field("measured").as_u64().unwrap_or(0);
    let cached = v.field("cached").as_u64().unwrap_or(0);
    let failed = failed_count(v);
    let cancelled = v.field("cancelled") == true;
    if measured == 0 && cached == 0 && failed == 0 {
        return None;
    }
    let mut text = if cancelled {
        crate::i18n::tr_format!("Assisted Culling stopped: {n} photos scored", n = measured)
    } else {
        let counts = v.field("counts");
        crate::i18n::tr_format!(
            "Assisted Culling: {select} select, {review} review, {reject} reject",
            select = counts.field("select").as_u64().unwrap_or(0),
            review = counts.field("review").as_u64().unwrap_or(0),
            reject = counts.field("reject").as_u64().unwrap_or(0)
        )
    };
    if failed > 0 {
        text.push_str(&crate::i18n::tr_format!(" ({n} could not be read)", n = failed));
    }
    Some(text)
}

fn stack_summary_text(v: &Value) -> Option<String> {
    let stacks = v.field("stacks").as_u64().unwrap_or(0);
    let measured = v.field("measured").as_u64().unwrap_or(0);
    let failed = failed_count(v);
    let cancelled = v.field("cancelled") == true;
    if cancelled {
        if measured == 0 && failed == 0 {
            return None;
        }
        return Some(crate::i18n::tr_format!("Stacking bursts stopped: {n} signatures cached", n = measured));
    }
    let mut text = crate::i18n::tr_format!("Burst stacks updated: {n}", n = stacks);
    if failed > 0 {
        text.push_str(&crate::i18n::tr_format!(" ({n} could not be read)", n = failed));
    }
    Some(text)
}
