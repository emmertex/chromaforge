use crate::json_ext::JsonExt as _;
use egui::RichText;
use serde_json::{Value, json};

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

#[derive(Clone, Default)]
pub struct GenfillUi {
    pub prompt: String,
    /// The estimate shown, with the photo's settings it was worked out from: any edit (Feather, crop, another area)
    /// changes what is sent, so the estimate is made again.
    pub plan: Option<(u64, std::sync::Arc<lcc_develop::DevelopSettings>, Value)>,
    pub key_input: std::collections::BTreeMap<String, String>,
    pub preview: Option<(u64, egui::TextureHandle, [usize; 2])>,
    pub providers: Option<(web_time::Instant, Vec<Value>)>,
    pub results: Option<(web_time::Instant, u64, Vec<Value>)>,
}

impl std::fmt::Debug for GenfillUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenfillUi").field("prompt", &self.prompt).finish_non_exhaustive()
    }
}

fn providers(app: &mut LccApp) -> Vec<Value> {
    if let Some((at, list)) = &app.ui.genfill.providers
        && at.elapsed() < std::time::Duration::from_secs(1)
    {
        return list.clone();
    }
    let list: Vec<Value> =
        app.session.execute("genfill.providers", &json!({})).ok().and_then(|v| v.field("providers").as_array().cloned()).unwrap_or_default();
    app.ui.genfill.providers = Some((web_time::Instant::now(), list.clone()));
    list
}

pub fn generative_on(app: &LccApp) -> bool {
    app.ui.right == crate::state::RightPanel::Remove && app.ui.tool == "generate"
}

pub fn use_generative(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    if app.session.active().is_none() {
        return Err("remove.useGenerative: no photo".into());
    }
    let on = match p.get("on") {
        None | Some(Value::Null) => !generative_on(app),
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(format!("remove.useGenerative: `on` must be true or false, not {other}")),
    };
    if on && !providers(app).iter().any(|p| p["configured"] == true) {
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });
        return Ok(json!({"on": false, "setup": true}));
    }
    let tool = if on { "generate" } else { "remove" };
    app.ui.right = crate::state::RightPanel::Remove;
    app.ui.view = crate::state::ViewMode::Detail;
    app.ui.tool = tool.into();
    app.ui.remove_tool = tool.into();
    Ok(json!({"on": on, "setup": false}))
}

pub fn detect_objects_on(app: &LccApp) -> bool {
    app.ui.remove_detect_objects
}

pub fn detect_objects(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    if app.session.active().is_none() {
        return Err("remove.detectObjects: no photo".into());
    }
    let on = match p.get("on") {
        None | Some(Value::Null) => !app.ui.remove_detect_objects,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(format!("remove.detectObjects: `on` must be true or false, not {other}")),
    };
    app.ui.remove_detect_objects = on;
    if on {
        app.ui.right = crate::state::RightPanel::Remove;
        app.ui.view = crate::state::ViewMode::Detail;
        if !matches!(app.ui.tool.as_str(), "remove" | "generate") {
            app.ui.tool = "remove".into();
            app.ui.remove_tool = "remove".into();
        }
    }
    Ok(json!({"on": on}))
}

fn not_on_photo(app: &mut LccApp, photo: lcc_catalog::PhotoId) -> Vec<Value> {
    let fresh = |at: &web_time::Instant| at.elapsed() < std::time::Duration::from_secs(2);
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        photo.0.hash(&mut h);
        for sp in app.session.develop_of(photo).map(|d| d.spots.clone()).unwrap_or_default() {
            sp.generated.map(|g| g.generations().into_iter().map(|g| g.id).collect::<Vec<_>>()).hash(&mut h);
        }
        h.finish()
    };
    let list = match &app.ui.genfill.results {
        Some((at, k, list)) if *k == key && fresh(at) => list.clone(),
        _ => {
            let list: Vec<Value> =
                app.session.execute("genfill.results", &json!({})).ok().and_then(|v| v.field("results").as_array().cloned()).unwrap_or_default();
            app.ui.genfill.results = Some((web_time::Instant::now(), key, list.clone()));
            list
        }
    };
    list.into_iter().filter(|r| r["spot"].is_null()).collect()
}

fn ago(made: u64) -> String {
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let s = now.saturating_sub(made);
    match s {
        0..120 => crate::i18n::tr("just now").to_string(),
        120..7200 => format!("{} {}", s / 60, crate::i18n::tr("min ago")),
        7200..172_800 => format!("{} {}", s / 3600, crate::i18n::tr("h ago")),
        _ => format!("{} {}", s / 86_400, crate::i18n::tr("days ago")),
    }
}

fn earlier_fills(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let Some(photo) = app.session.active() else { return };
    let list = not_on_photo(app, photo);
    if list.is_empty() {
        return;
    }
    ui.add_space(4.0);
    ui.label(
        RichText::new(format!("{} {}", crate::i18n::tr("Fills made earlier for this photo, not on it now:"), list.len()))
            .size(11.0)
            .color(t.text_label),
    );
    for r in list.iter().take(6) {
        let id = r["id"].as_str().unwrap_or_default().to_string();
        let what = match r["prompt"].as_str().filter(|p| !p.is_empty()) {
            Some(p) => p.chars().take(28).collect::<String>(),
            None => crate::i18n::tr("Remove").to_string(),
        };
        let service = providers(app).iter().find(|p| p["id"] == r["provider"]).map(short_name).unwrap_or_default();
        let line = [ago(r["made"].as_u64().unwrap_or(0)), what, service].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        ui.horizontal(|ui| {
            if text_button(ui, &format!("genfillRestore-{id}"), crate::i18n::tr("Restore"), false).clicked() {
                match app.run("spot.restoreGenerated", json!({"id": id})) {
                    Ok(_) => app.ui.genfill.results = None,
                    Err(e) => app.toast_error(ui.ctx(), e.to_string()),
                }
            }
            ui.add(egui::Label::new(RichText::new(line).size(11.0).color(t.text_dim)).truncate());
        });
    }
}

fn short_name(p: &Value) -> String {
    let name = p["name"].as_str().unwrap_or_default();
    name.split(" (").next().unwrap_or(name).to_string()
}

fn current(app: &LccApp, configured: &[Value]) -> Option<Value> {
    configured.iter().find(|p| p["id"] == app.ui.genfill_provider.as_str()).or_else(|| configured.first()).cloned()
}

/// What to say where no service is set up and the one last used is no longer offered: that, rather than only that
/// there is none. (With another one set up, Fill Edges names the one it would use instead.)
fn retired_notice(app: &LccApp, configured: &[Value]) -> Option<String> {
    let gone = lcc_engine::genfill::retired(&app.ui.genfill_provider).filter(|_| configured.is_empty())?;
    Some(crate::i18n::tr_format!(
        "{retired} is no longer offered. Set up another service to go on; photos filled with it are unchanged.",
        retired = gone.name
    ))
}

fn last_error(app: &LccApp) -> Option<String> {
    match &app.session.genfill.last {
        Some(Err(e)) if e != "cancelled" => Some(e.clone()),
        _ => None,
    }
}

fn percent(v: &Value) -> String {
    format!("{:.0}", v.as_f64().unwrap_or(1.0) * 100.0)
}

/// The margin the Remove panel's frame leaves on each side of the Generative Fill section.
const FRAME_MARGIN: f32 = 12.0;

/// A row of the new look, widened to the card the section's frame sits in.
fn outer(row: egui::Rect) -> egui::Rect {
    row.expand2(egui::vec2(FRAME_MARGIN, 0.0))
}

/// The columns of the whole panel (the section is inset by [`FRAME_MARGIN`] a side), when the look is on.
fn dense_cols(ui: &egui::Ui) -> Option<super::look_rows::Lay> {
    let s = crate::look::dense(ui)?;
    Some(super::look_rows::Lay { s, cols: s.cols(ui.available_width() + 2.0 * FRAME_MARGIN) })
}

/// The Generative section of the Remove panel, for spot `index` (selected) or the next one painted.
pub fn remove_section(app: &mut LccApp, ui: &mut egui::Ui, spot: Option<(usize, lcc_develop::Spot)>) {
    let t = Tokens::get(ui.ctx());
    let configured: Vec<Value> = providers(app).into_iter().filter(|p| p["configured"] == true).collect();
    // (the new look names the card instead)
    if crate::look::dense(ui).is_none() {
        ui.label(RichText::new(crate::i18n::tr("Generative Fill")).font(t.semibold(12.5)).color(t.text));
    }
    let Some(current) = current(app, &configured) else {
        let notice = retired_notice(app, &configured).unwrap_or_else(|| {
            crate::i18n::tr("Replaces the painted area using an online image service, with your own account. No service is set up yet.").to_string()
        });
        ui.label(RichText::new(notice).size(11.0).color(t.text_dim));
        if text_button(ui, "genfillSetUp", crate::i18n::tr("Set Up a Service…"), false).clicked() {
            app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });
        }
        return;
    };
    let pid = current.field("id").as_str().unwrap_or("openai").to_string();
    let name = short_name(&current);
    // the new look: the card's rows are the panel's, and this section sits in a frame inset by the margin
    let lay = dense_cols(ui);
    if let (true, Some(lay)) = (configured.len() > 1, lay) {
        let line = lay.line(ui);
        let names: Vec<String> = configured.iter().map(short_name).collect();
        let ids: Vec<String> = configured.iter().map(|p| format!("genfillProvider-{}", p["id"].as_str().unwrap_or_default())).collect();
        let marks: Vec<crate::look::Mark<'_>> = names.iter().map(|n| crate::look::Mark::Text(n)).collect();
        let ids_ref: Vec<&str> = ids.iter().map(String::as_str).collect();
        let chosen = configured.iter().position(|p| p["id"].as_str() == Some(pid.as_str()));
        let resps = lay.keys(ui, lay.whole(outer(line)), &[&marks], &ids_ref, chosen, &|_| true);
        for (i, r) in resps.iter().enumerate() {
            if r.clicked()
                && let Some(p) = configured.get(i)
            {
                app.ui.genfill_provider = p["id"].as_str().unwrap_or_default().to_string();
                app.ui.genfill.plan = None;
            }
        }
    } else if configured.len() > 1 {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for p in &configured {
                let id = p["id"].as_str().unwrap_or_default().to_string();
                if text_button(ui, &format!("genfillProvider-{id}"), &short_name(p), id == pid).clicked() {
                    app.ui.genfill_provider = id;
                    app.ui.genfill.plan = None;
                }
            }
        });
    } else {
        ui.label(RichText::new(crate::i18n::tr_format!("Service: {name}", name = name)).size(11.0).color(t.text_label));
    }
    let r = crate::text_field::TextField::singleline("genfillPrompt", &mut app.ui.genfill.prompt)
        .hint(crate::i18n::tr("Remove: what to take out (empty: erase). Generate: what to add"))
        .label(crate::i18n::tr("Prompt"))
        .width(ui.available_width())
        .show(ui);
    if r.committed() {
        app.ui.genfill.plan = None;
    }
    ui.label(RichText::new(crate::i18n::tr("Leave empty to remove what's painted. Text describes what to paint in.")).size(11.0).color(t.text_dim));
    // each variation is a paid result: 1 unless the user asks for more (remembered)
    let usd_each = current.field("usdPerImage").as_f64();
    if let Some(lay) = lay {
        let line = outer(lay.line(ui));
        lay.label(ui, line, crate::i18n::tr("Variations"));
        let v = app.ui.genfill_variations.clamp(1, 4);
        let names = ["1", "2", "3", "4"];
        let marks: Vec<crate::look::Mark<'_>> = names.iter().map(|n| crate::look::Mark::Text(n)).collect();
        let ids = ["genfillVariations-1", "genfillVariations-2", "genfillVariations-3", "genfillVariations-4"];
        let ctl = lay.control(line);
        let keys = egui::Rect::from_min_size(ctl.min, egui::vec2(lay.cols.track_w, lay.s.grid.control_h));
        for (i, r) in lay.keys(ui, keys, &[&marks], &ids, Some(usize::try_from(v - 1).unwrap_or(0)), &|_| true).iter().enumerate() {
            if r.clicked() {
                app.ui.genfill_variations = u32::try_from(i + 1).unwrap_or(1);
                app.ui.genfill.plan = None;
            }
        }
    } else {
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Variations")).color(t.text_label));
            let v = app.ui.genfill_variations.clamp(1, 4);
            for n in 1..=4u32 {
                if text_button(ui, &format!("genfillVariations-{n}"), &n.to_string(), v == n).clicked() {
                    app.ui.genfill_variations = n;
                    app.ui.genfill.plan = None;
                }
            }
        });
    }
    let local = current.field("local") == true;
    let Some((index, sp)) = spot else {
        let how = match usd_each.filter(|_| !local) {
            Some(usd) if current.field("usdPerImageUpTo") == true => crate::i18n::tr_format!(
                "Select the area, then click Remove (erase, or follow your text) or Generate (add what your text says). Up to ${usd} per variation for a 1 MP area.",
                usd = format!("{usd:.2}")
            ),
            Some(usd) => crate::i18n::tr_format!(
                "Select the area, then click Remove (erase, or follow your text) or Generate (add what your text says). About ${usd} per variation for a 1 MP area.",
                usd = format!("{usd:.2}")
            ),
            None => {
                crate::i18n::tr("Select the area, then click Remove (erase, or follow your text) or Generate (add what your text says).").to_string()
            }
        };
        ui.label(RichText::new(how).size(11.0).color(t.text_dim));
        if local {
            ui.label(RichText::new(crate::i18n::tr("Runs on this computer: nothing is sent or paid for.")).size(11.0).color(t.text_label));
        }
        error_box(app, ui, &t, None);
        earlier_fills(app, ui, &t);
        return;
    };
    let Some(photo) = app.session.active() else { return };
    let n = app.ui.genfill_variations.clamp(1, 4);
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (photo.0, index, &pid, n, app.ui.genfill.prompt.trim().is_empty(), sp.stroke_key()).hash(&mut h);
        h.finish()
    };
    let Some(settings) = app.session.catalog.photo(photo).map(|p| p.develop.clone()) else { return };
    if app.ui.genfill.plan.as_ref().is_none_or(|(k, of, _)| *k != key || !std::sync::Arc::ptr_eq(of, &settings)) {
        let p = app
            .session
            .execute("genfill.plan", &json!({"index": index, "provider": pid, "variations": n, "prompt": app.ui.genfill.prompt}))
            .map_err(|e| match e {
                lcc_engine::EngineError::BadParams { msg, .. } => msg,
                e => e.to_string(),
            })
            .unwrap_or_else(|e| json!({"error": e}));
        app.ui.genfill.plan = Some((key, settings, p));
    }
    let plan = app.ui.genfill.plan.as_ref().map(|(_, _, p)| p.clone()).unwrap_or_default();
    let refused = plan.field("error").as_str().map(str::to_string);
    if let Some(e) = &refused {
        let r = ui.add(egui::Label::new(RichText::new(crate::i18n::tr(e)).size(11.0).color(t.caution)).wrap());
        register(ui.ctx(), "genfill:refused", r.rect);
    } else {
        // every area without a fill goes out with it: the count and cost are for all of them
        let areas = plan.field("areas").as_u64().unwrap_or(1).max(1);
        let requests = plan.field("requests").as_u64().unwrap_or(1) * areas;
        let line = if local {
            crate::i18n::tr("Runs on this computer: nothing is sent or paid for.").to_string()
        } else {
            match plan.field("usdTotal").as_f64() {
                Some(usd) if plan.field("upTo") == true => crate::i18n::tr_format!(
                    "Up to ${usd} · {requests} request(s), billed to your {name} account",
                    usd = format!("{usd:.2}"),
                    requests = requests,
                    name = name
                ),
                Some(usd) => crate::i18n::tr_format!(
                    "About ${usd} · {requests} request(s), billed to your {name} account",
                    usd = format!("{usd:.2}"),
                    requests = requests,
                    name = name
                ),
                None => {
                    crate::i18n::tr_format!("Price unknown · {requests} request(s), billed to your {name} account", requests = requests, name = name)
                }
            }
        };
        let r = ui.label(RichText::new(line).size(11.0).color(t.text_label));
        if !local && let Some(date) = plan.field("pricesChecked").as_str() {
            r.on_hover_text(crate::i18n::tr_format!("Prices as published on {date}.", date = date));
        }
        if plan.field("soft") == true && sp.generated.is_none() {
            ui.label(
                RichText::new(crate::i18n::tr_format!(
                    "Generated at {}% of the photo's resolution: softer than the rest.",
                    percent(plan.field("scale"))
                ))
                .size(11.0)
                .color(t.caution),
            );
        }
        if requests > u64::from(lcc_engine::genfill::MAX_REQUESTS) {
            ui.label(
                RichText::new(crate::i18n::tr("Too many requests: ask for fewer variations or paint a smaller area.")).size(11.0).color(t.caution),
            );
        }
    }
    let running = app.session.genfill.running();
    // Remove and Generate as keys of the new look (the running line keeps its own)
    if let (Some(lay), false) = (lay, running) {
        let line = outer(lay.line(ui));
        let half = ((lay.cols.track_w - lay.s.grid.step) / 2.0).floor();
        let ctl = lay.control(line);
        let h = lay.s.grid.control_h;
        let a = egui::Rect::from_min_size(ctl.min, egui::vec2(half, h));
        let b = egui::Rect::from_min_size(egui::pos2(ctl.left() + half + lay.s.grid.step, ctl.top()), egui::vec2(half, h));
        let again = sp.generated.is_some();
        // the button decides what is asked, never the words in the box: Remove erases (no text) or follows the
        // text as an instruction; Generate invents what the text says (needs text)
        let remove = if again { "Remove Again" } else { "Remove" };
        if refused.is_none() && lay.key(ui, a, "genfillRemove", crate::look::Mark::Text(crate::i18n::tr(remove)), crate::look::PLAIN).clicked() {
            generate(app, ui.ctx(), index, &current, false);
        }
        let has_text = !app.ui.genfill.prompt.trim().is_empty();
        let label = if again { "Generate Again" } else { "Generate" };
        let is = crate::look::Is { selected: false, enabled: has_text };
        if refused.is_none() && lay.key(ui, b, "genfillGenerate", crate::look::Mark::Text(crate::i18n::tr(label)), is).clicked() && has_text {
            generate(app, ui.ctx(), index, &current, true);
        }
    } else {
        ui.horizontal(|ui| {
            if running {
                let st = app.session.execute("genfill.status", &json!({})).unwrap_or_default();
                ui.spinner();
                let total = st.field("total").as_u64().unwrap_or(0);
                let text = if total > 1 {
                    crate::i18n::tr_format!("Generating… {} of {}", st.field("done"), total)
                } else {
                    crate::i18n::tr("Generating…").to_string()
                };
                ui.label(RichText::new(text).color(t.text_label));
                if text_button(ui, "genfillCancel", crate::i18n::tr("Cancel"), false).clicked() {
                    let _ = app.run("genfill.cancel", json!({}));
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            } else {
                // the button decides what is asked, never the words in the box: Remove erases (no text) or follows the
                // text as an instruction; Generate invents what the text says (needs text)
                let again = sp.generated.is_some();
                if refused.is_none()
                    && text_button(ui, "genfillRemove", crate::i18n::tr(if again { "Remove Again" } else { "Remove" }), false).clicked()
                {
                    generate(app, ui.ctx(), index, &current, false);
                }
                let has_text = !app.ui.genfill.prompt.trim().is_empty();
                ui.add_enabled_ui(has_text, |ui| {
                    let r = text_button(ui, "genfillGenerate", crate::i18n::tr(if again { "Generate Again" } else { "Generate" }), false);
                    if refused.is_none() && r.clicked() {
                        generate(app, ui.ctx(), index, &current, true);
                    }
                });
            }
        });
    }
    if !running {
        error_box(app, ui, &t, Some((index, &current)));
    }
    if sp.generated.is_none() && !running && last_error(app).is_none() && refused.is_none() {
        ui.label(
            RichText::new(crate::i18n::tr("Not generated yet: the area is only marked. Click Remove or Generate to send it."))
                .size(11.0)
                .color(t.text_dim),
        );
    }
    if let Some(g) = &sp.generated {
        let (results, result) = g.results();
        if results > 1 {
            ui.horizontal(|ui| {
                if text_button(ui, "genfillPrev", "‹", false).clicked() {
                    let _ = app.run("spot.variation", json!({"index": index, "delta": -1}));
                }
                ui.label(RichText::new(crate::i18n::tr_format!("Variation {} of {}", result + 1, results)).color(t.text_label));
                if text_button(ui, "genfillNext", "›", false).clicked() {
                    let _ = app.run("spot.variation", json!({"index": index, "delta": 1}));
                }
            });
        }
        if sp.shown_gen().is_none() {
            ui.label(
                RichText::new(crate::i18n::tr(
                    "The spot was moved or resized since it was generated, so its fill is hidden. Put Back shows it again.",
                ))
                .size(11.0)
                .color(t.caution),
            );
            if text_button(ui, "genfillPutBack", crate::i18n::tr("Put Back"), false).clicked()
                && let Err(e) = app.run("spot.putBack", json!({"index": index}))
            {
                app.toast_error(ui.ctx(), e.to_string());
            }
        } else if app.session.genfill_missing(photo, index) {
            ui.label(
                RichText::new(crate::i18n::tr(
                    "The generated pixels are missing from this catalog (moved or deleted): the photo shows through. Generate it again to restore it.",
                ))
                .size(11.0)
                .color(t.caution),
            );
        } else if g.scale < 0.95 {
            ui.label(
                RichText::new(crate::i18n::tr_format!(
                    "Generated at {}% of the photo's resolution: softer than the rest.",
                    format!("{:.0}", g.scale * 100.0)
                ))
                .size(11.0)
                .color(t.caution),
            );
        }
    }
    earlier_fills(app, ui, &t);
}

fn error_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, retry: Option<(usize, &Value)>) {
    let Some(e) = last_error(app) else { return };
    egui::Frame::new().stroke(egui::Stroke::new(1.0, t.caution)).corner_radius(4.0).inner_margin(6.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let r =
            ui.add(egui::Label::new(RichText::new(crate::i18n::tr_format!("Generative Fill failed: {e}", e = e)).size(11.0).color(t.caution)).wrap());
        register(ui.ctx(), "genfill:error", r.rect);
        ui.horizontal(|ui| {
            if let Some((index, provider)) = retry
                && text_button(ui, "genfillRetry", crate::i18n::tr("Retry"), false).clicked()
            {
                generate(app, ui.ctx(), index, provider, app.ui.genfill_last_fill);
            }
            if text_button(ui, "genfillDismiss", crate::i18n::tr("Dismiss"), false).clicked() {
                app.session.genfill.last = None;
            }
        });
    });
}

/// Generate: at once when the provider is set up and agreed to; else the consent dialog (shows what is sent) or a
/// pointer to Settings for the key.
fn generate(app: &mut LccApp, ctx: &egui::Context, index: usize, provider: &Value, fill: bool) {
    let pid = provider["id"].as_str().unwrap_or("openai").to_string();
    if provider["configured"] != true {
        app.toast(
            ctx,
            crate::i18n::tr_format!("Add your {} API key in Settings → Generative Fill first.", provider["name"].as_str().unwrap_or_default()),
        );
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });
        return;
    }
    app.ui.genfill_provider = pid.clone();
    app.ui.genfill_last_fill = fill;
    let (prompt, variations) = (app.ui.genfill.prompt.clone(), app.ui.genfill_variations.clamp(1, 4));
    // Remove: empty erases, text is an instruction edit (local fill = Content-Aware). Generate needs text.
    if fill && prompt.trim().is_empty() {
        app.toast(ctx, crate::i18n::tr("Describe what to paint, or use Remove to erase."));
        return;
    }
    if provider["consented"] != true {
        app.ui.genfill.preview = None;
        app.ui.dialog = Some(crate::state::Dialog::GenfillConsent { provider: pid, index, prompt, fill, variations });
        return;
    }
    start(app, ctx, &pid, index, &prompt, fill, variations);
}

/// Send the generation (consent and key in place). A refusal before sending (no key, one already running) shows like a
/// failed generation, with Retry.
pub fn start(app: &mut LccApp, ctx: &egui::Context, provider: &str, index: usize, prompt: &str, fill: bool, variations: u32) {
    if let Err(e) = send(app, provider, index, prompt, fill, variations) {
        app.toast_error(ctx, crate::i18n::tr_format!("Generative Fill failed: {e}", e = e));
    }
}

/// [`start`] without the toast (the consent dialog's Generate): the error is also kept for the Remove panel's Retry.
pub fn send(app: &mut LccApp, provider: &str, index: usize, prompt: &str, fill: bool, variations: u32) -> Result<Value, String> {
    app.session.genfill.last = None;
    let mode = if fill { "fill" } else { "remove" };
    app.run(
        "spot.generate",
        json!({"index": index, "provider": provider, "prompt": prompt, "mode": mode, "variations": variations, "confirm": true, "all": true}),
    )
    .map_err(|e| {
        let e = e.to_string();
        app.session.genfill.last = Some(Err(e.clone()));
        e
    })
}

/// Consent dialog body, short and calm: the crop sent, its size and the cost. The service's data policy and provenance
/// marks are behind Details.
pub fn consent_body(app: &mut LccApp, ui: &mut egui::Ui, provider: &str, index: usize, prompt: &str, fill: bool, variations: u32) {
    let t = Tokens::get(ui.ctx());
    let list = providers(app);
    let Some(p) = list.iter().find(|p| p["id"] == provider).cloned() else { return };
    let name = short_name(&p);
    let plan = app
        .session
        .execute(
            "genfill.plan",
            &json!({"index": index, "provider": provider, "variations": variations, "prompt": prompt, "mode": if fill { "fill" } else { "remove" }}),
        )
        .unwrap_or_else(|e| json!({"error": e.to_string()}));
    let key = (index as u64) << 32 ^ provider.len() as u64 ^ app.session.active().map_or(0, |i| i.0.rotate_left(7));
    if app.ui.genfill.preview.as_ref().is_none_or(|(k, ..)| *k != key)
        && let Some(id) = app.session.active()
        && let Ok((w, h, rgb, mask)) = app.session.genfill_preview_by_id(id, index, provider)
    {
        let rgba: Vec<u8> = rgb
            .as_chunks::<3>()
            .0
            .iter()
            .zip(&mask)
            .flat_map(|(c, m)| {
                if *m > 0 {
                    [((c[0] as u16 * 3 + 60) / 4) as u8, ((c[1] as u16 * 3 + 140) / 4) as u8, ((c[2] as u16 * 3 + 255) / 4) as u8, 255]
                } else {
                    [c[0], c[1], c[2], 255]
                }
            })
            .collect();
        let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
        let tex = ui.ctx().load_texture("genfill-consent-preview", img, egui::TextureOptions::LINEAR);
        app.ui.genfill.preview = Some((key, tex, [w, h]));
    }
    if let Some((_, tex, [w, h])) = &app.ui.genfill.preview {
        let max = egui::vec2(ui.available_width().min(340.0), 200.0);
        let k = (max.x / *w as f32).min(max.y / *h as f32).min(1.0);
        ui.vertical_centered(|ui| {
            let r = ui.add(egui::Image::new((tex.id(), egui::vec2(*w as f32 * k, *h as f32 * k))).corner_radius(3.0));
            register(ui.ctx(), "genfill:consentPreview", r.rect);
        });
    }
    let c = &plan.field("crop");
    if c.is_object() {
        ui.label(RichText::new(crate::i18n::tr_format!("Sends this {} × {} px area to {name}.", c["w"], c["h"], name = name)).color(t.text));
    } else if let Some(e) = plan.field("error").as_str() {
        ui.label(RichText::new(crate::i18n::tr(e)).color(t.caution));
    }
    // Generate sends this area and every other one without a fill, and the price below is for all of them
    if let Some(areas) = plan.field("areas").as_u64().filter(|n| *n > 1) {
        ui.label(
            RichText::new(crate::i18n::tr_format!("Areas that will be sent from this photo: {areas}. Each is paid for.", areas = areas))
                .color(t.text),
        );
    }
    // (the key is there once the area was planned; null: the price is not known)
    if let Some(total) = plan.get("usdTotal") {
        let line = match total.as_f64() {
            Some(usd) if plan.field("upTo") == true => {
                crate::i18n::tr_format!("Up to ${usd}, billed to your {name} account.", usd = format!("{usd:.2}"), name = name)
            }
            Some(usd) => crate::i18n::tr_format!("About ${usd}, billed to your {name} account.", usd = format!("{usd:.2}"), name = name),
            None => crate::i18n::tr_format!("Price unknown, billed to your {name} account.", name = name),
        };
        ui.label(RichText::new(line).color(t.text_label));
    }
    if plan.field("soft") == true {
        ui.label(
            RichText::new(crate::i18n::tr_format!(
                "The area is larger than {name} takes at full resolution: it will be softer than the rest of the photo ({}%).",
                percent(plan.field("scale")),
                name = name
            ))
            .size(11.0)
            .color(t.caution),
        );
    }
    if p.field("policy").field("trainsByDefault") == true
        && let Some(c) = p.field("caveat").as_str().filter(|c| !c.is_empty())
    {
        ui.label(RichText::new(c).size(11.0).color(t.caution));
    }
    ui.add_space(2.0);
    egui::CollapsingHeader::new(crate::i18n::tr("Details")).id_salt("genfill-consent-details").default_open(false).show(ui, |ui| {
        ui.label(
            RichText::new(crate::i18n::tr("Only this area and the outline of what to fill are sent: not the whole photo, not its metadata."))
                .size(11.0)
                .color(t.text_label),
        );
        ui.label(RichText::new(p.field("policy").field("summary").as_str().unwrap_or_default()).size(11.0).color(t.text_label));
        if let Some(date) = plan.field("pricesChecked").as_str() {
            ui.label(RichText::new(crate::i18n::tr_format!("Prices as published on {date}.", date = date)).size(11.0).color(t.text_dim));
        }
        if let Some(pv) = p.field("policy").field("provenance").as_str().filter(|v| !v.is_empty()) {
            ui.label(RichText::new(pv).size(11.0).color(t.text_label));
        }
        ui.label(
            RichText::new(crate::i18n::tr(
                "{app} keeps only the pixels of the area you fill: provenance metadata such as C2PA does not reach your photo or its exports. A watermark hidden in the pixels may.",
            ))
            .size(11.0)
            .color(t.text_dim),
        );
        if p.field("policy").field("trainsByDefault") != true
            && let Some(c) = p.field("caveat").as_str().filter(|c| !c.is_empty())
        {
            ui.label(RichText::new(c).size(11.0).color(t.text_label));
        }
        let url = p.field("policy").field("url").as_str().unwrap_or_default().to_string();
        let r = ui.link(crate::i18n::tr_format!("Read {name}'s policy", name = name));
        register(ui.ctx(), "link:genfillPolicy", r.rect);
        if r.clicked() {
            let _ = crate::links::open(app, &url);
        }
        ui.label(RichText::new(crate::i18n::tr("You are asked once per service. Withdraw it any time in Settings → Generative Fill.")).size(11.0).color(t.text_dim));
    });
}

fn strengths(id: &str) -> (&'static str, &'static str) {
    match id {
        "openai" => (
            "Following a written prompt: adding or changing something, and understanding the whole scene.",
            "Redraws the whole crop, so details can drift from the photo; large areas come out softer (at most 1536 px per request); slower (30 to 60 seconds).",
        ),
        "local" => (
            "Nothing leaves this computer, nothing to pay, no account. Follows a written prompt.",
            "Smaller and less exact than the online services; at most 1024 px per fill, so large areas come out softer. Quick only with a graphics card with about 8 GB of memory.",
        ),
        "bfl" => (
            "Photographic realism: re-creating textures, extending a scene. Up to 2048 px per request.",
            "Its terms let it train on uploads, with no opt-out. Not for photos of children.",
        ),
        "fal" => (
            "FLUX Fill and object removal through one pay-as-you-go account. Up to 2048 px per request.",
            "Does not say whether it trains on uploads. FLUX's terms apply: not for photos of children.",
        ),
        _ => ("", ""),
    }
}

fn provider_card(ui: &mut egui::Ui, t: &Tokens, p: &Value) {
    let (good, weak) = strengths(p["id"].as_str().unwrap_or_default());
    let row = |ui: &mut egui::Ui, label: &str, text: String| {
        if crate::look::active(ui.ctx()) {
            // the new look: the fact as a label and its text, in the two columns of the card
            let name = crate::i18n::tr(label).trim_end_matches(':').to_string();
            crate::dialog_frame::form_row(ui, &name, |ui| {
                ui.add(egui::Label::new(RichText::new(text).font(t.font(crate::look::style_of(ui).text.body)).color(t.text_label)).wrap());
            });
            return;
        }
        crate::dialog_frame::in_control_column(ui, |ui| {
            ui.set_max_width(ui.available_width().min(680.0));
            let mut job = egui::text::LayoutJob::default();
            job.append(
                &format!("{} ", crate::i18n::tr(label)),
                0.0,
                egui::TextFormat { font_id: t.semibold(11.0), color: t.text_label, ..Default::default() },
            );
            job.append(&text, 0.0, egui::TextFormat { font_id: egui::FontId::proportional(11.0), color: t.text_label, ..Default::default() });
            ui.add(egui::Label::new(job).wrap());
        });
    };
    if !good.is_empty() {
        row(ui, "Best at:", crate::i18n::tr(good).to_string());
        row(ui, "Weak spots:", crate::i18n::tr(weak).to_string());
    }
    if p.field("local") == true {
        return;
    }
    row(
        ui,
        "Size and price:",
        match p["usdPerImage"].as_f64() {
            Some(usd) if p.field("usdPerImageUpTo") == true => {
                crate::i18n::tr_format!("up to {} px at full resolution, up to ${usd} for a 1 MP area", p["maxSide"], usd = format!("{usd:.2}"))
            }
            Some(usd) => {
                crate::i18n::tr_format!("up to {} px at full resolution, about ${usd} for a 1 MP area", p["maxSide"], usd = format!("{usd:.2}"))
            }
            None => crate::i18n::tr_format!("up to {} px at full resolution, price unknown", p["maxSide"]),
        },
    );
    row(
        ui,
        "Trains on uploads:",
        crate::i18n::tr(if p.field("policy").field("trainsByDefault") == true {
            "Yes, unless you opt out where the service allows it (see Data policy)"
        } else {
            "No"
        })
        .to_string(),
    );
    if let Some(pv) = p.field("policy").field("provenance").as_str().filter(|v| !v.is_empty()) {
        row(ui, "Marks added:", pv.to_string());
    }
}

pub fn settings_tab(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let list = providers(app);
    let configured: Vec<Value> = list.iter().filter(|p| p.field("configured") == true).cloned().collect();
    // (Remove ▸ Generative and Fill Edges bring a person here with nothing set up)
    let notice = retired_notice(app, &configured);
    let mut cards = super::settings_cards::Cards::begin(ui);
    cards.card_help(ui, "Generative Fill", "genfill", |ui| {
        if let Some(notice) = &notice {
            super::settings::hint(ui, t, notice);
        }
        super::settings::hint(
            ui,
            t,
            crate::i18n::tr(
                "Generative Fill uses image services you pay for yourself. Create an API key in your account with the service and paste it here. Keys stay on this computer, in the app's settings folder: never in the catalog, XMP sidecars, exports or logs.",
            ),
        );
        super::settings::hint(
            ui,
            t,
            crate::i18n::tr(
                "Recommended for removing distractions from client photos: OpenAI (it does not train on what you send). For realistic textures: FLUX Fill, but its terms allow training on uploads.",
            ),
        );
    });
    for p in list {
        cards.card(ui, "", |ui| provider_section(app, ui, t, &p));
    }
    cards.end(ui);
}

/// One service: its facts, its key and its consent.
fn provider_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, p: &Value) {
    let id = p.field("id").as_str().unwrap_or_default().to_string();
    let name = p.field("name").as_str().unwrap_or_default().to_string();
    super::settings::heading(ui, t, &name);
    provider_card(ui, t, p);
    if p.field("local") == true {
        // this computer: no key or consent, only its model
        super::settings::hint(
            ui,
            t,
            crate::i18n::tr(
                "Generate on this computer with FLUX.2 klein: nothing is sent anywhere and nothing is paid for. Download the model (about 6.7 GB) in Settings ▸ AI Models.",
            ),
        );
        crate::dialog_frame::control_row(ui, |ui| {
            let installed = p.field("installed") == true;
            let mut enabled = p.field("consented") == true;
            if ui.add_enabled(installed && p.field("supported") == true, egui::Checkbox::new(&mut enabled, crate::i18n::tr("Enable"))).changed() {
                app.ui.genfill.providers = None;
                if let Err(e) = app.run("genfill.consent", json!({"provider":"local","accept":enabled})) {
                    app.ui.status = e;
                } else if enabled {
                    app.ui.genfill_provider = "local".into();
                }
            }
            ui.label(RichText::new(crate::i18n::tr(if installed { "Installed" } else { "Not installed" })).color(t.text_label));
            if text_button(ui, "genfillLocalModels", crate::i18n::tr("Open AI Models"), false).clicked() {
                let _ = app.run("app.settings", json!({"tab": "ai"}));
            }
        });
        return;
    }
    let status = match p.field("keySource").as_str() {
        Some("settings") => crate::i18n::tr_format!("Key saved (ends in {})", p.field("keyHint").as_str().unwrap_or_default()),
        Some("env") => crate::i18n::tr_format!("Key from the environment variable {}", p.field("keyEnv").as_str().unwrap_or_default()),
        _ => crate::i18n::tr("No key").to_string(),
    };
    crate::dialog_frame::form_row(ui, "API key", |ui| {
        // a key that is set up but can't be used says why, in place of where it came from
        let of = p.field("keyProblemName").as_str().unwrap_or_default();
        let problem = p.field("keyProblemKind").as_str().map(|kind| match kind {
            "env" => crate::i18n::tr_format!("{var} is set, but not to an API key: correct or unset it.", var = of),
            "saved" => crate::i18n::tr("The saved API key is damaged: enter it again.").to_string(),
            _ => crate::i18n::tr_format!("The keys file {path} can't be read: fix or delete it.", path = of),
        });
        match problem {
            Some(problem) => {
                let r = ui.add(egui::Label::new(RichText::new(problem).color(t.caution)).wrap());
                register(ui.ctx(), format!("genfillKeyProblem-{id}"), r.rect);
            }
            None => {
                ui.label(RichText::new(status).color(t.text_label));
            }
        }
    });
    crate::dialog_frame::control_row(ui, |ui| {
        let text = app.ui.genfill.key_input.entry(id.clone()).or_default();
        let r = crate::text_field::TextField::singleline(&format!("genfillKey-{id}"), text)
            .hint(crate::i18n::tr("Paste your API key"))
            .label(crate::i18n::tr_format!("{name} API key", name = name))
            .password(true)
            .width(super::settings::combo_w(ui, 240.0))
            .show(ui);
        let save = text_button(ui, &format!("genfillSaveKey-{id}"), crate::i18n::tr("Save Key"), false).clicked()
            || r.ending == Some(crate::text_field::Ending::Return);
        if save {
            let key = app.ui.genfill.key_input.get(&id).cloned().unwrap_or_default();
            app.ui.genfill.providers = None;
            if !key.trim().is_empty() {
                match app.run("genfill.setKey", json!({"provider": id, "key": key})) {
                    Ok(_) => app.toast(ui.ctx(), crate::i18n::tr("API key saved")),
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
                app.ui.genfill.key_input.remove(&id);
            }
        }
        if p.field("keySource") == "settings" && text_button(ui, &format!("genfillForgetKey-{id}"), crate::i18n::tr("Remove Key"), false).clicked() {
            if let Err(e) = app.run("genfill.setKey", json!({"provider": id, "key": null})) {
                app.toast_error(ui.ctx(), e);
            }
            app.ui.genfill.providers = None;
        }
    });
    crate::dialog_frame::control_row(ui, |ui| {
        let r = ui.link(crate::i18n::tr("Get an API key"));
        register(ui.ctx(), format!("link:genfillKeyUrl-{id}"), r.rect);
        if r.clicked() {
            let _ = crate::links::open(app, p.field("keyUrl").as_str().unwrap_or_default());
        }
        let r = ui.link(crate::i18n::tr("Data policy"));
        if r.clicked() {
            let _ = crate::links::open(app, p.field("policy").field("url").as_str().unwrap_or_default());
        }
        if p.field("consented") == true && text_button(ui, &format!("genfillWithdraw-{id}"), crate::i18n::tr("Withdraw Consent"), false).clicked() {
            let _ = app.run("genfill.consent", json!({"provider": id, "accept": false}));
            app.ui.genfill.providers = None;
        }
    });
    if p.field("policy").field("trainsByDefault") == true {
        super::settings::hint(ui, t, p.field("policy").field("summary").as_str().unwrap_or_default());
    }
}

pub fn fill_edges(app: &mut LccApp, ctx: &egui::Context) {
    let list = providers(app);
    let configured: Vec<Value> = list.into_iter().filter(|p| p.field("configured") == true).collect();
    let Some(provider) = current(app, &configured) else {
        let notice = retired_notice(app, &configured)
            .unwrap_or_else(|| crate::i18n::tr("Add a generative fill service and your API key in Settings → Generative Fill first.").to_string());
        app.toast(ctx, notice);
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });
        return;
    };
    // Never send a crop to a paid provider when a previously selected local model goes offline.
    if app.ui.genfill_provider == "local" && provider.field("local") != true {
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });
        return;
    }
    let pid = provider.field("id").as_str().unwrap_or("openai").to_string();
    if provider.field("consented") != true {
        app.toast(
            ctx,
            crate::i18n::tr_format!(
                "Accept {}'s terms first: generate a fill once with the Remove tool's Generative mode, which shows what is sent.",
                short_name(&provider)
            ),
        );
        return;
    }
    // A choice saved for a service that is no longer offered is not a choice of the one standing in for it: say which
    // that is, and send on the next press.
    if let Some(gone) = lcc_engine::genfill::retired(&app.ui.genfill_provider) {
        app.toast(
            ctx,
            crate::i18n::tr_format!(
                "{retired} is no longer offered, so nothing was sent. Press again to fill the edges with {name}.",
                retired = gone.name,
                name = short_name(&provider)
            ),
        );
        app.ui.genfill_provider = pid;
        return;
    }
    if let Err(e) = app.run("crop.fillEdges", json!({"mode": "generative", "provider": pid})) {
        app.toast_error(ctx, crate::i18n::tr_format!("Fill Edges failed: {e}", e = e));
    }
}

pub fn frame(app: &mut LccApp, ctx: &egui::Context) {
    if app.session.edge_fill.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    match app.session.edge_fill_poll() {
        Some(Ok(_)) => {
            app.toast(ctx, crate::i18n::tr("Edges filled"));
            ctx.request_repaint();
        }
        Some(Err(e)) if e == "cancelled" => app.toast(ctx, crate::i18n::tr("Fill Edges cancelled")),
        Some(Err(e)) => app.toast_error(ctx, crate::i18n::tr_format!("Fill Edges failed: {e}", e = e)),
        None => {}
    }
    if app.session.genfill.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    match app.session.genfill_poll() {
        Some(Ok(g)) => {
            let mut msg = if g.fill.variants > 1 {
                crate::i18n::tr_format!("Generated {} variations", g.fill.variants)
            } else {
                crate::i18n::tr("Generated").to_string()
            };
            if let Some(w) = g.warnings.first() {
                msg = format!("{msg}: {w}");
            }
            app.toast(ctx, msg);
            ctx.request_repaint();
        }
        Some(Err(e)) if e == "cancelled" => app.toast(ctx, crate::i18n::tr("Generative Fill cancelled")),
        Some(Err(e)) => app.toast_error(ctx, crate::i18n::tr_format!("Generative Fill failed: {e}", e = e)),
        None => {}
    }
}

pub fn canvas(
    app: &LccApp,
    ui: &egui::Ui,
    painter: &egui::Painter,
    screen: &dyn Fn(lcc_geom::Point) -> egui::Pos2,
    d: &lcc_develop::DevelopSettings,
) {
    let Some(job) = app.session.genfill.job.as_ref().filter(|_| app.session.genfill.running()) else { return };
    if app.session.active() != Some(job.photo) {
        return;
    }
    let Some(sp) = d.spots.get(job.spot).filter(|s| s.stroke_key() == job.stroke) else { return };
    let pts: Vec<egui::Pos2> = sp.points.iter().map(|p| screen(*p)).collect();
    let Some(first) = pts.first() else { return };
    let c = pts.iter().fold(egui::Rect::from_min_max(*first, *first), |r, p| r.union(egui::Rect::from_min_max(*p, *p))).center();
    let rad = 14.0;
    let turn = ui.input(|i| i.time) as f32 * 4.0;
    let arc: Vec<egui::Pos2> = (0..=24)
        .map(|i| {
            let a = turn + i as f32 / 24.0 * std::f32::consts::PI * 1.5;
            c + egui::vec2(a.cos(), a.sin()) * rad
        })
        .collect();
    painter.circle_filled(c, rad + 6.0, egui::Color32::from_black_alpha(140));
    painter.add(egui::Shape::line(arc, egui::Stroke::new(2.5, egui::Color32::WHITE)));
    let galley = painter.layout_no_wrap(crate::i18n::tr("Generating…").to_string(), egui::FontId::proportional(12.0), egui::Color32::WHITE);
    let at = egui::pos2(c.x - galley.size().x / 2.0, c.y + rad + 10.0);
    painter.rect_filled(egui::Rect::from_min_size(at, galley.size()).expand2(egui::vec2(6.0, 3.0)), 4.0, egui::Color32::from_black_alpha(150));
    painter.galley(at, galley, egui::Color32::WHITE);
    register(ui.ctx(), "genfill:canvasSpinner", egui::Rect::from_center_size(c, egui::vec2(rad * 2.0, rad * 2.0)));
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}
