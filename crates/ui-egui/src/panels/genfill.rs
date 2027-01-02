use crate::json_ext::JsonExt as _;
use egui::RichText;
use serde_json::{Value, json};

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};
use lcc_engine::genfill_send::{OnRecord, Wanted, WantedJob, dismiss_by_user, set_key_by_user};

#[derive(Clone, Default)]
pub struct GenfillUi {
    pub prompt: String,
    /// The estimate shown, with the photo's settings it was worked out from: any edit (Feather, crop, another area)
    /// changes what is sent, so the estimate is made again.
    pub plan: Option<(u64, std::sync::Arc<lcc_develop::DevelopSettings>, Value)>,
    pub key_input: std::collections::BTreeMap<String, String>,
    pub providers: Option<(web_time::Instant, Vec<Value>)>,
    pub results: Option<(web_time::Instant, u64, Vec<Value>)>,
}

impl std::fmt::Debug for GenfillUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenfillUi").field("prompt", &self.prompt).finish_non_exhaustive()
    }
}

pub(super) fn providers(app: &mut LccApp) -> Vec<Value> {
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

pub(super) fn short_name(p: &Value) -> String {
    let name = crate::i18n::tr(p["name"].as_str().unwrap_or_default());
    // (Chinese and Japanese open the aside with a full-width bracket)
    name.split(['(', '（']).next().unwrap_or(name).trim_end().to_string()
}

/// The service to use: the chosen one, or the first set up where none was chosen yet. A chosen one that is not set up
/// any more is not stood in for by another.
fn current(app: &LccApp, configured: &[Value]) -> Option<Value> {
    let chosen = app.ui.genfill_provider.as_str();
    if chosen.is_empty() { configured.first().cloned() } else { configured.iter().find(|p| p["id"] == chosen).cloned() }
}

/// What to say when the chosen service is not among those set up.
fn gone_notice(app: &mut LccApp) -> String {
    if let Some(gone) = lcc_engine::genfill::retired(&app.ui.genfill_provider) {
        return crate::i18n::tr_format!(
            "{retired} is no longer offered. Set up another service to go on; photos filled with it are unchanged.",
            retired = gone.name
        );
    }
    let chosen = app.ui.genfill_provider.clone();
    let name = providers(app).iter().find(|p| p["id"] == chosen.as_str()).map(short_name).unwrap_or(chosen);
    crate::i18n::tr_format!("{name} is no longer set up: choose another service, or set it up again.", name = name)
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
        if !configured.is_empty() {
            // chosen, and no longer set up: the person chooses, nothing stands in for it
            let notice = gone_notice(app);
            let r = ui.add(egui::Label::new(RichText::new(notice).size(11.0).color(t.caution)).wrap());
            register(ui.ctx(), "genfill:gone", r.rect);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for p in &configured {
                    let id = p["id"].as_str().unwrap_or_default().to_string();
                    if text_button(ui, &format!("genfillProvider-{id}"), &short_name(p), false).clicked() {
                        app.ui.genfill_provider = id;
                        app.ui.genfill.plan = None;
                    }
                }
            });
            return;
        }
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
    // (more than one would be paid for the same picture: fal's removal takes no seed)
    if pid == "fal" && app.ui.genfill_variations > 1 {
        ui.label(RichText::new(crate::i18n::tr("With fal.ai, Remove without text makes one result.")).size(11.0).color(t.text_dim));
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
        error_box(app, ui, &t, true);
        on_record(app, ui, &t);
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
        // every area without a fill goes out with it: the count and cost are the whole send's
        let requests = plan.field("requests").as_u64().unwrap_or(1);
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
        if let Some(n) = plan.field("leftOut").as_u64().filter(|n| *n > 0) {
            ui.label(
                RichText::new(crate::i18n::tr_format!("Too much for one send: areas left for another one: {n}.", n = n)).size(11.0).color(t.caution),
            );
        }
    }
    let planning = app.session.genfill_planning();
    let running = app.session.genfill.running() || planning;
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
        if refused.is_none() {
            let r = lay.key(ui, a, "genfillRemove", crate::look::Mark::Text(crate::i18n::tr(remove)), crate::look::PLAIN);
            if r.clicked() {
                generate(app, ui.ctx(), index, &current, false, Some((&r, &plan)));
            }
        }
        let has_text = !app.ui.genfill.prompt.trim().is_empty();
        let label = if again { "Generate Again" } else { "Generate" };
        let is = crate::look::Is { selected: false, enabled: has_text };
        if refused.is_none() {
            let r = lay.key(ui, b, "genfillGenerate", crate::look::Mark::Text(crate::i18n::tr(label)), is);
            if r.clicked() && has_text {
                generate(app, ui.ctx(), index, &current, true, Some((&r, &plan)));
            }
        }
    } else {
        ui.horizontal(|ui| {
            if running {
                let st = app.session.execute("genfill.status", &json!({})).unwrap_or_default();
                ui.spinner();
                let total = st.field("total").as_u64().unwrap_or(0);
                let text = if planning {
                    crate::i18n::tr("Preparing what to send…").to_string()
                } else if total > 1 {
                    crate::i18n::tr_format!("Generating… {} of {}", st.field("done"), total)
                } else {
                    crate::i18n::tr("Generating…").to_string()
                };
                ui.label(RichText::new(text).color(t.text_label));
                if text_button(ui, "genfillCancel", crate::i18n::tr("Cancel"), false).clicked() {
                    if planning {
                        super::genfill_send::stop_planning(app);
                    } else {
                        let _ = app.run("genfill.cancel", json!({}));
                    }
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            } else {
                // the button decides what is asked, never the words in the box: Remove erases (no text) or follows the
                // text as an instruction; Generate invents what the text says (needs text)
                let again = sp.generated.is_some();
                if refused.is_none() {
                    let r = text_button(ui, "genfillRemove", crate::i18n::tr(if again { "Remove Again" } else { "Remove" }), false);
                    if r.clicked() {
                        generate(app, ui.ctx(), index, &current, false, Some((&r, &plan)));
                    }
                }
                let has_text = !app.ui.genfill.prompt.trim().is_empty();
                ui.add_enabled_ui(has_text, |ui| {
                    let r = text_button(ui, "genfillGenerate", crate::i18n::tr(if again { "Generate Again" } else { "Generate" }), false);
                    if refused.is_none() && r.clicked() {
                        generate(app, ui.ctx(), index, &current, true, Some((&r, &plan)));
                    }
                });
            }
        });
    }
    if !running {
        error_box(app, ui, &t, true);
        if !local && refused.is_none() && text_button(ui, "genfillShow", crate::i18n::tr("Show What Will Be Sent"), false).clicked() {
            let fill = app.ui.genfill_last_fill && !app.ui.genfill.prompt.trim().is_empty();
            let wanted = wanted(app, index, &pid, fill);
            if let Some(wanted) = wanted {
                super::genfill_send::plan(app, ui.ctx(), wanted, None);
            }
        }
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
    on_record(app, ui, &t);
    earlier_fills(app, ui, &t);
}

/// What [`on_record`] last read: the photo, when, whether a run was going, its records and how many other photos have
/// some.
type Recorded = (u64, f64, bool, Vec<OnRecord>, usize);

/// The active photo's fills with a request still on record: a result to fetch or apply for free, or one that may have
/// been billed. Read from disk at most once a second.
fn on_record(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let Some(photo) = app.session.active() else { return };
    let cache = egui::Id::new("genfill-on-record");
    let now = ui.input(|i| i.time);
    let running = app.session.genfill.running() || app.session.edge_fill.running();
    let kept = ui.data(|d| d.get_temp::<Recorded>(cache));
    let (list, others) = match kept {
        Some((of, at, ran, list, others)) if of == photo.0 && ran == running && now - at < 1.0 => (list, others),
        _ => {
            let (list, others) = (app.session.genfill_on_record(photo), app.session.genfill_other_on_record(photo));
            ui.data_mut(|d| d.insert_temp::<Recorded>(cache, (photo.0, now, running, list.clone(), others)));
            (list, others)
        }
    };
    // (the run's own requests are on record while it goes)
    if running {
        return;
    }
    if others > 0 {
        let more = crate::i18n::tr_format!("Other photos with requests on record: {n}.", n = others);
        let r = ui.add(egui::Label::new(RichText::new(more).size(11.0).color(t.text_dim)).wrap());
        register(ui.ctx(), "genfill:recordElsewhere", r.rect);
    }
    if list.is_empty() {
        return;
    }
    let asking = egui::Id::new("genfill-dismiss-asked");
    ui.label(RichText::new(crate::i18n::tr("Requests on record")).size(11.0).color(t.text_label));
    for (n, r) in list.iter().enumerate() {
        egui::Frame::new().stroke(egui::Stroke::new(1.0, t.caution)).corner_radius(4.0).inner_margin(6.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let name = providers(app).iter().find(|p| p["id"] == r.provider.as_str()).map_or_else(|| r.provider.clone(), short_name);
            let what = if r.ready {
                crate::i18n::tr_format!("{name}: a result is here, not yet on the photo.", name = name)
            } else if r.fetchable {
                crate::i18n::tr_format!("{name}: a result is waiting at the service. Fetching it costs nothing.", name = name)
            } else if r.maybe_billed {
                crate::i18n::tr_format!("{name}: a request got no result and may have been billed.", name = name)
            } else {
                crate::i18n::tr_format!("{name}: a result that can no longer be put on this photo.", name = name)
            };
            let line = ui.add(egui::Label::new(RichText::new(what).size(11.0).color(t.text)).wrap());
            register(ui.ctx(), format!("genfill:record-{n}"), line.rect);
            if let Some(why) = &r.failure {
                ui.add(egui::Label::new(RichText::new(why.as_str()).size(10.0).color(t.text_dim)).wrap());
            }
            if ui.data(|d| d.get_temp::<String>(asking)).is_some_and(|id| id == r.id) {
                ui.add(egui::Label::new(RichText::new(crate::i18n::tr("Throw it away? It cannot be got back.")).size(11.0).color(t.caution)).wrap());
                ui.horizontal(|ui| {
                    let yes = text_button(ui, &format!("genfillRecordThrow-{n}"), crate::i18n::tr("Throw Away"), false);
                    // only the person's own click: a paid result is lost by it
                    if yes.clicked_by(egui::PointerButton::Primary) && !app.synthetic_frame {
                        if let Err(e) = dismiss_by_user(&mut app.session, photo, &r.id) {
                            app.toast_error(ui.ctx(), e);
                        }
                        ui.data_mut(|d| {
                            d.remove::<String>(asking);
                            d.remove::<Recorded>(cache);
                        });
                    }
                    if text_button(ui, &format!("genfillRecordKeep-{n}"), crate::i18n::tr("Keep"), false).clicked() {
                        ui.data_mut(|d| d.remove::<String>(asking));
                    }
                });
                return;
            }
            ui.horizontal_wrapped(|ui| {
                let run = if r.ready {
                    text_button(ui, &format!("genfillRecordApply-{n}"), crate::i18n::tr("Apply"), false)
                        .clicked()
                        .then_some(("genfill.applyRecord", false))
                } else {
                    (r.fetchable && text_button(ui, &format!("genfillRecordFetch-{n}"), crate::i18n::tr("Fetch"), false).clicked())
                        .then_some(("genfill.fetch", false))
                };
                // (a picture of another size than was asked for waits for this)
                let resized = (r.ready && text_button(ui, &format!("genfillRecordResize-{n}"), crate::i18n::tr("Apply Resized"), false).clicked())
                    .then_some(("genfill.applyRecord", true));
                if let Some((command, resize)) = resized.or(run) {
                    app.session.genfill.last = None;
                    if let Err(e) = app.run(command, json!({"id": r.id, "resize": resize})) {
                        app.session.genfill.last = Some(Err(e.to_string()));
                    }
                    ui.data_mut(|d| d.remove::<Recorded>(cache));
                }
                if text_button(ui, &format!("genfillRecordDismiss-{n}"), crate::i18n::tr("Throw Away…"), false).clicked() {
                    ui.data_mut(|d| d.insert_temp(asking, r.id.clone()));
                }
            });
        });
    }
}

fn error_box(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, retry: bool) {
    let Some(e) = last_error(app) else { return };
    egui::Frame::new().stroke(egui::Stroke::new(1.0, t.caution)).corner_radius(4.0).inner_margin(6.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let r =
            ui.add(egui::Label::new(RichText::new(crate::i18n::tr_format!("Generative Fill failed: {e}", e = e)).size(11.0).color(t.caution)).wrap());
        register(ui.ctx(), "genfill:error", r.rect);
        ui.horizontal(|ui| {
            // the areas that failed or were not sent, whichever spot is selected now
            let again = app.session.genfill_retry().filter(|_| retry);
            if let Some(again) = again
                && text_button(ui, "genfillRetry", crate::i18n::tr("Retry"), false).clicked()
            {
                if again.provider == "local" {
                    app.session.genfill.last = None;
                    if let Err(e) = app.session.genfill_run_local(again) {
                        app.session.genfill.last = Some(Err(e));
                    }
                } else {
                    super::genfill_send::plan(app, ui.ctx(), again, None);
                }
            }
            if text_button(ui, "genfillDismiss", crate::i18n::tr("Dismiss"), false).clicked() {
                app.session.genfill.last = None;
            }
        });
    });
}

/// What Remove or Generate on spot `index` would send: it and every other area without a fill.
fn wanted(app: &LccApp, index: usize, provider: &str, fill: bool) -> Option<Wanted> {
    let photo = app.session.active()?;
    Some(Wanted {
        photo,
        job: WantedJob::Areas(app.session.genfill_areas(photo, index)),
        provider: provider.to_string(),
        prompt: app.ui.genfill.prompt.clone(),
        fill,
        variations: app.ui.genfill_variations.clamp(1, 4),
    })
}

/// Generate or Remove. The model on this computer runs at once. A service is planned first, and sent only by the
/// person: at once where this press (`click`, with the estimate shown beside it) is enough, else from the Send dialog.
fn generate(app: &mut LccApp, ctx: &egui::Context, index: usize, provider: &Value, fill: bool, click: Option<(&egui::Response, &Value)>) {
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
    // Remove: empty erases, text is an instruction edit (local fill = Content-Aware). Generate needs text.
    if fill && app.ui.genfill.prompt.trim().is_empty() {
        app.toast(ctx, crate::i18n::tr("Describe what to paint, or use Remove to erase."));
        return;
    }
    if provider["local"] == true {
        app.session.genfill.last = None;
        let mode = if fill { "fill" } else { "remove" };
        let params = json!({"index": index, "provider": pid, "prompt": app.ui.genfill.prompt, "mode": mode,
            "variations": app.ui.genfill_variations.clamp(1, 4), "all": true});
        if let Err(e) = app.run("spot.generate", params) {
            let e = e.to_string();
            app.session.genfill.last = Some(Err(e.clone()));
            app.toast_error(ctx, crate::i18n::tr_format!("Generative Fill failed: {e}", e = e));
        }
        return;
    }
    let Some(wanted) = wanted(app, index, &pid, fill) else { return };
    let hint = provider["keyHint"].as_str().unwrap_or_default();
    let token = click.and_then(|(r, shown)| super::genfill_send::token(app, r, &wanted, shown, hint));
    super::genfill_send::plan(app, ctx, wanted, token);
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
        // `null`: the service does not say
        crate::i18n::tr(match p.field("policy").field("trainsByDefault").as_bool() {
            Some(true) => "Yes, unless you opt out where the service allows it (see Data policy)",
            Some(false) => "No",
            None => "Not stated",
        })
        .to_string(),
    );
    if let Some(pv) = p.field("policy").field("provenance").as_str().filter(|v| !v.is_empty()) {
        row(ui, "Marks added:", crate::i18n::tr(pv).to_string());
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
        // a key is the person's to enter: a script's typing or click neither fills the box nor saves it
        if app.synthetic_frame {
            app.ui.genfill.key_input.remove(&id);
        } else if save {
            let key = app.ui.genfill.key_input.get(&id).cloned().unwrap_or_default();
            app.ui.genfill.providers = None;
            if !key.trim().is_empty() {
                match set_key_by_user(&mut app.session, &id, Some(&key)) {
                    Ok(()) => app.toast(ui.ctx(), crate::i18n::tr("API key saved")),
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
                app.ui.genfill.key_input.remove(&id);
            }
        }
        if p.field("keySource") == "settings"
            && text_button(ui, &format!("genfillForgetKey-{id}"), crate::i18n::tr("Remove Key"), false).clicked()
            && !app.synthetic_frame
        {
            if let Err(e) = set_key_by_user(&mut app.session, &id, None) {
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
        // (also one given to an earlier description of what is sent: it is still on record)
        if p.field("accepted") == true && text_button(ui, &format!("genfillWithdraw-{id}"), crate::i18n::tr("Withdraw Consent"), false).clicked() {
            let _ = app.run("genfill.consent", json!({"provider": id, "accept": false}));
            app.ui.genfill.providers = None;
        }
    });
    if p.field("policy").field("trainsByDefault") != false {
        super::settings::hint(ui, t, crate::i18n::tr(p.field("policy").field("summary").as_str().unwrap_or_default()));
    }
}

pub fn fill_edges(app: &mut LccApp, ctx: &egui::Context) {
    let list = providers(app);
    let configured: Vec<Value> = list.into_iter().filter(|p| p.field("configured") == true).collect();
    let retired = lcc_engine::genfill::retired(&app.ui.genfill_provider);
    let Some(provider) = current(app, &configured) else {
        let notice = match retired_notice(app, &configured) {
            Some(notice) => notice,
            None if configured.is_empty() => {
                crate::i18n::tr("Add a generative fill service and your API key in Settings → Generative Fill first.").to_string()
            }
            // A choice saved for a service that is no longer offered is not a choice of the one standing in for it: say
            // which that is, and use it on the next press.
            None if retired.is_some() => {
                let other = configured.first().cloned().unwrap_or_default();
                let name = retired.map(|g| g.name).unwrap_or_default();
                app.toast(
                    ctx,
                    crate::i18n::tr_format!(
                        "{retired} is no longer offered, so nothing was sent. Press again to fill the edges with {name}.",
                        retired = name,
                        name = short_name(&other)
                    ),
                );
                app.ui.genfill_provider = other.field("id").as_str().unwrap_or_default().to_string();
                return;
            }
            None => gone_notice(app),
        };
        app.toast(ctx, notice);
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "genfill".into() });
        return;
    };
    let pid = provider.field("id").as_str().unwrap_or("openai").to_string();
    if provider.field("local") == true {
        if let Err(e) = app.run("crop.fillEdges", json!({"mode": "generative", "provider": pid})) {
            app.toast_error(ctx, crate::i18n::tr_format!("Fill Edges failed: {e}", e = e));
        }
        return;
    }
    // a service: the Send dialog, always
    let Some(photo) = app.session.active() else { return };
    let wanted = Wanted { photo, job: WantedJob::Edges, provider: pid, prompt: String::new(), fill: false, variations: 1 };
    super::genfill_send::plan(app, ctx, wanted, None);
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
    let (spot, stroke) = job.area();
    let Some(sp) = d.spots.get(spot).filter(|s| s.stroke_key() == stroke) else { return };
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
