use crate::i18n::{tr, tr_format};
use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use egui::RichText;
use serde_json::{Value, json};

use super::settings::check;
use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

fn mb(bytes: Option<u64>) -> String {
    match bytes.filter(|b| *b > 0) {
        Some(b) => tr_format!("{n} MB", n = format!("{:.0}", b as f64 / 1_000_000.0)),
        None => String::new(),
    }
}

fn licence_line(m: &Value) -> String {
    let spdx = m.field("licence").field("spdx").as_str().unwrap_or("");
    let summary = m.field("licence").field("summary").as_str().unwrap_or("");
    match (spdx.is_empty(), summary.is_empty()) {
        (false, false) => format!("{} ({spdx}): {}", tr("Licence"), tr(summary)),
        (false, true) => format!("{}: {spdx}", tr("Licence")),
        (true, false) => tr(summary).into(),
        (true, true) => String::new(),
    }
}

const REFRESH_SECS: f64 = 1.0;

fn status_cache_id() -> egui::Id {
    egui::Id::new("ml-status-cache")
}

fn list_cache_id() -> egui::Id {
    egui::Id::new("ml-models-list-cache")
}

fn downloads_cache_id() -> egui::Id {
    egui::Id::new("ml-models-downloads-cache")
}

fn orientation_status_cache_id() -> egui::Id {
    egui::Id::new("ml-orientation-status-cache")
}

/// Clears the cached `ml.orientation.status` so the next frame reads the latest state from the engine.
pub fn invalidate_orientation_cache(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<(f64, Value)>(orientation_status_cache_id()));
}

fn invalidate_ml_caches(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove::<(f64, String, Value)>(status_cache_id());
        d.remove::<(f64, Value)>(list_cache_id());
        d.remove::<(f64, Vec<Value>)>(downloads_cache_id());
        d.remove::<(f64, Value)>(orientation_status_cache_id());
    });
}

pub fn cached_status(app: &mut LccApp, ctx: &egui::Context) -> Value {
    let now = ctx.input(|i| i.time);
    let dev = app.ui.settings.ml_device.clone();
    let backend = app.ui.settings.ml_onnx_backend.clone();
    if let Some((at, ref cached_choice, ref v)) = ctx.data(|d| d.get_temp::<(f64, String, Value)>(status_cache_id()))
        && *cached_choice == format!("{dev}|{backend}")
        && now - at < REFRESH_SECS
    {
        return v.clone();
    }
    let mut v = app.session.execute("ml.status", &json!({})).unwrap_or(Value::Null);
    if let (Some((devices, runtime)), Some(o)) = (app.example_machine.as_ref().and_then(|m| m.ml.as_ref()), v.as_object_mut()) {
        o.insert("availableDevices".into(), devices.clone());
        o.insert("onnxRuntime".into(), runtime.clone());
    }
    ctx.data_mut(|d| d.insert_temp(status_cache_id(), (now, format!("{dev}|{backend}"), v.clone())));
    v
}

fn cached_list(app: &mut LccApp, ctx: &egui::Context) -> Value {
    let now = ctx.input(|i| i.time);
    if let Some((at, v)) = ctx.data(|d| d.get_temp::<(f64, Value)>(list_cache_id()))
        && now - at < REFRESH_SECS
    {
        return v;
    }
    let v = app.session.execute("ml.models.list", &json!({})).unwrap_or(Value::Null);
    ctx.data_mut(|d| d.insert_temp(list_cache_id(), (now, v.clone())));
    v
}

fn cached_downloads(app: &mut LccApp, ctx: &egui::Context) -> Vec<Value> {
    let now = ctx.input(|i| i.time);
    if let Some((at, v)) = ctx.data(|d| d.get_temp::<(f64, Vec<Value>)>(downloads_cache_id())) {
        let running = v.iter().any(|dl| dl["state"].as_str() == Some("running"));
        let ttl = if running { 0.2 } else { REFRESH_SECS };
        if now - at < ttl {
            return v;
        }
    }
    let v = app
        .session
        .execute("ml.models.downloads", &json!({}))
        .map(|v| v.field("downloads").as_array().cloned().unwrap_or_default())
        .unwrap_or_default();
    ctx.data_mut(|d| d.insert_temp(downloads_cache_id(), (now, v.clone())));
    v
}

pub fn models_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let ctx = ui.ctx().clone();
    let list = cached_list(app, &ctx);
    let models: Vec<Value> = list.field("models").as_array().cloned().unwrap_or_default();
    if list.field("dir").is_null() || models.is_empty() {
        return;
    }
    let status = cached_status(app, &ctx);
    let downloads = cached_downloads(app, &ctx);
    crate::dialog_frame::group_begin_help(ui, Some("Semantic search"), Some("semanticSearch"));
    let r = ui.label(tr(
        "Searches the catalog by description (for example “moody studio portraits”) using image-text embeddings computed in the background.",
    ));
    register(ui.ctx(), "section:semanticSearch", r.rect);
    if app.ui.settings_section.as_deref() == Some("semanticSearch") {
        r.scroll_to_me(Some(egui::Align::TOP));
        app.ui.settings_section = None;
    }
    let mut enabled = status.field("enabled").as_bool() == Some(true);
    if check(ui, "mlEnable", &mut enabled, "Semantic search: search photos by description") {
        let _ = app.run("ml.enable", json!({"enabled": enabled}));
        invalidate_ml_caches(&ctx);
    }
    super::settings::hint(ui, t, "Off: photos are not indexed and the AI search button is hidden.");
    ml_device_selector(app, ui, t, &status);
    if enabled && list.field("selectedEmbedder").is_string() {
        let progress = app.session.execute("ml.indexStatus", &json!({})).unwrap_or(Value::Null);
        let indexer = super::index_controls::Indexer {
            key: "ml",
            pause: "ml.pause",
            resume: "ml.resume",
            clear: "ml.clearIndex",
            restart: "ml.restart",
            clear_question: "Delete the search index? Indexing stays paused until you resume it.",
            restart_question: "Delete the search index and index every photo again?",
        };
        if super::index_controls::show(app, ui, t, &indexer, &progress) {
            invalidate_ml_caches(&ctx);
            app.caches.ml_next_pump = 0.0;
        }
    }
    for m in &models {
        let dl = downloads.iter().find(|d| d["id"] == m["id"]);
        model_row(app, ui, t, m, dl);
    }
    crate::dialog_frame::group_end(ui);
}

fn cached_orientation_status(app: &mut LccApp, ctx: &egui::Context) -> Value {
    let now = ctx.input(|i| i.time);
    if let Some((at, v)) = ctx.data(|d| d.get_temp::<(f64, Value)>(orientation_status_cache_id())) {
        let fitting = !v.field("fitting").is_null();
        let ttl = if fitting { 0.15 } else { REFRESH_SECS };
        if now - at < ttl {
            return v;
        }
    }
    let v = app.session.execute("ml.orientation.status", &json!({})).unwrap_or(Value::Null);
    ctx.data_mut(|d| d.insert_temp(orientation_status_cache_id(), (now, v.clone())));
    v
}
pub fn orientation_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let ctx = ui.ctx().clone();
    let list = cached_list(app, &ctx);
    let models: Vec<Value> = list.field("models").as_array().cloned().unwrap_or_default();
    if list.field("dir").is_null() || models.is_empty() {
        return;
    }
    let status = cached_orientation_status(app, &ctx);
    let classifier = status.field("classifier");
    let available = classifier.field("available").as_bool() == Some(true);
    let model_installed = classifier.field("modelInstalled").as_bool() == Some(true) || list.field("selectedEmbedder").is_string();
    let origin = classifier.field("origin").as_str().unwrap_or("");
    let fitting = status.get("fitting").filter(|v| v.is_object());
    let orient_running = status.get("running").is_some_and(Value::is_object);
    crate::dialog_frame::group_begin_help(ui, Some("Orientation classifier"), Some("autoOrient"));
    let r = ui.label(tr(
        "Detects sideways or upside-down photos for Photo ▸ Rotate & Flip ▸ Auto Orient (AI) using the CLIP model above. Fit it once on a library whose photos stand upright; only the fitted numbers are kept.",
    ));
    register(ui.ctx(), "section:autoOrient", r.rect);
    if app.ui.settings_section.as_deref() == Some("autoOrient") {
        r.scroll_to_me(Some(egui::Align::TOP));
        app.ui.settings_section = None;
    }
    let ask_clear_id = egui::Id::new("orient-clear-confirm");
    let mut asking_clear: bool = ui.data(|d| d.get_temp(ask_clear_id)).unwrap_or(false);
    if let Some(fit) = fitting {
        asking_clear = false;
        let phase = fit.field("phase").as_str().unwrap_or("embedding");
        let checked = fit.field("checked").as_u64().unwrap_or(0);
        let total = fit.field("total").as_u64().unwrap_or(0);
        let state_line = if phase == "fitting" {
            tr("Fitting classifier…").to_string()
        } else if total > 0 {
            format!("{} · {}", tr("Fitting…"), tr_format!("Embedding · {done} of {total} photos", done = checked.min(total), total = total))
        } else {
            tr("Fitting…").to_string()
        };
        super::settings::row(ui, t, "Status", |ui| {
            let r = ui.label(RichText::new(&state_line).color(t.accent));
            register(ui.ctx(), "orient:status", r.rect);
        });
        let fraction = if phase == "fitting" {
            None
        } else if total > 0 {
            Some((checked.min(total) as f64 / total as f64) as f32)
        } else {
            None
        };
        crate::progress::Progress::new(fraction).widget("orient:progress").show(ui);
        crate::dialog_frame::control_row(ui, |ui| {
            if crate::button::Button::new("Cancel").small().widget("button:orientFitCancel").show(ui).clicked()
                && let Some(task) = app.session.activity.list().into_iter().find(|task| task.kind == "mlOrient")
            {
                let _ = app.run("activity.cancel", json!({"id": task.id}));
                invalidate_orientation_cache(&ctx);
                app.caches.ml_next_pump = 0.0;
            }
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    } else if available {
        let state_label = if origin == "builtIn" { tr("Built-in") } else { tr("Fitted") };
        super::settings::row(ui, t, "Status", |ui| {
            let r = ui.label(RichText::new(state_label).color(t.accent));
            register(ui.ctx(), "orient:status", r.rect);
        });
        if let Some(report) = classifier.get("report").filter(|v| v.is_object()) {
            let photos = report.field("photos").as_u64().unwrap_or(0);
            let acc = report.field("photoAccuracy").as_f64().filter(|v| v.is_finite());
            if photos > 0 {
                let details = match acc {
                    Some(a) => tr_format!("{n} photos · {pct}% accuracy", n = photos, pct = format!("{:.0}", a * 100.0)),
                    None => tr_format!("{n} photos", n = photos),
                };
                super::settings::row(ui, t, "Details", |ui| {
                    ui.label(RichText::new(details).color(t.text));
                });
            }
        }
        if let Some(date) = classifier.field("fittedAt").as_str().filter(|s| !s.is_empty()) {
            super::settings::row(ui, t, "Fitted", |ui| {
                ui.label(RichText::new(date).color(t.text_dim));
            });
        }
        if let Some(path) = classifier.field("path").as_str().filter(|s| !s.is_empty()) {
            super::settings::row(ui, t, "File", |ui| {
                ui.add(egui::Label::new(RichText::new(path).size(11.0).color(t.text_dim)).truncate()).on_hover_text(path);
            });
        }
        crate::dialog_frame::control_row(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if crate::button::Button::new("Re-fit from Open Library")
                .small()
                .enabled(model_installed && !orient_running)
                .widget("button:orientFit")
                .show(ui)
                .clicked()
            {
                asking_clear = false;
                match app.run("ml.orientation.fit", json!({"wait": false})) {
                    Ok(_) => {
                        invalidate_orientation_cache(&ctx);
                        app.caches.ml_next_pump = 0.0;
                    }
                    Err(e) => app.toast_error(&ctx, e),
                }
            }
            if origin == "fitted"
                && crate::button::Button::new("Clear…").small().enabled(!orient_running).widget("button:orientClear").show(ui).clicked()
            {
                asking_clear = true;
            }
        });
        if asking_clear {
            ui.add(
                egui::Label::new(
                    RichText::new(tr("Delete the fitted orientation classifier? Auto Orient (AI) will need a new fit before it can run."))
                        .font(t.font(11.5))
                        .color(t.caution),
                )
                .wrap(),
            );
            crate::dialog_frame::control_row(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if crate::button::Button::new("Clear").small().danger().widget("button:orientClearConfirm").show(ui).clicked() {
                    match app.run("ml.orientation.clear", json!({})) {
                        Ok(_) => invalidate_orientation_cache(&ctx),
                        Err(e) => app.toast_error(&ctx, e),
                    }
                    asking_clear = false;
                }
                if crate::button::Button::new("Cancel").small().widget("button:orientClearCancel").show(ui).clicked() {
                    asking_clear = false;
                }
            });
        }
    } else {
        asking_clear = false;
        super::settings::row(ui, t, "Status", |ui| {
            let r = ui.label(RichText::new(tr("Not fitted")).color(t.text_dim));
            register(ui.ctx(), "orient:status", r.rect);
        });
        if !model_installed {
            super::settings::hint(
                ui,
                t,
                "Download the CLIP model in Semantic search above first, then fit the orientation classifier on your open library.",
            );
        } else {
            super::settings::hint(
                ui,
                t,
                "Auto Orient (AI) needs an orientation classifier fitted on a library whose photos stand upright (at least 10 photos; several hundred works best).",
            );
        }
        if let Some(why) = status.field("lastFit").field("error").as_str().filter(|s| !s.is_empty()) {
            ui.add(egui::Label::new(RichText::new(why).font(t.font(11.5)).color(t.caution)).wrap());
        }
        crate::dialog_frame::control_row(ui, |ui| {
            let btn = crate::button::Button::new("Fit from Open Library")
                .small()
                .enabled(model_installed && !orient_running)
                .widget("button:orientFit")
                .show(ui);
            if btn.clicked() {
                match app.run("ml.orientation.fit", json!({"wait": false})) {
                    Ok(_) => {
                        invalidate_orientation_cache(&ctx);
                        app.caches.ml_next_pump = 0.0;
                    }
                    Err(e) => app.toast_error(&ctx, e),
                }
            }
        });
    }
    ui.data_mut(|d| d.insert_temp(ask_clear_id, asking_clear));
    crate::dialog_frame::group_end(ui);
}
fn aesthetic_status_cache_id() -> egui::Id {
    egui::Id::new("ml-aesthetic-status-cache")
}

/// Clears the cached `ml.aesthetic.status` so the next frame reads the latest state from the engine.
pub fn invalidate_aesthetic_cache(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<(f64, Value)>(aesthetic_status_cache_id()));
}

fn cached_aesthetic_status(app: &mut LccApp, ctx: &egui::Context) -> Value {
    let now = ctx.input(|i| i.time);
    if let Some((at, v)) = ctx.data(|d| d.get_temp::<(f64, Value)>(aesthetic_status_cache_id())) {
        let ttl = if v.field("fitting") == true { 0.15 } else { REFRESH_SECS };
        if now - at < ttl {
            return v;
        }
    }
    let v = app.session.execute("ml.aesthetic.status", &json!({})).unwrap_or(Value::Null);
    ctx.data_mut(|d| d.insert_temp(aesthetic_status_cache_id(), (now, v.clone())));
    v
}

/// Settings ▸ AI Models ▸ AI aesthetic score (#488): which head scores the photos, and fitting it to the user's ratings.
pub fn aesthetic_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let ctx = ui.ctx().clone();
    let list = cached_list(app, &ctx);
    let models: Vec<Value> = list.field("models").as_array().cloned().unwrap_or_default();
    if list.field("dir").is_null() || models.is_empty() {
        return;
    }
    let status = cached_aesthetic_status(app, &ctx);
    let head = status.field("head");
    let model_installed = status.field("modelInstalled") == true || list.field("selectedEmbedder").is_string();
    let fitting = status.field("fitting") == true;
    let fitted = head.field("origin").as_str() == Some("fitted");
    crate::dialog_frame::group_begin_help(ui, Some("AI aesthetic score"), Some("aiAesthetic"));
    let r = ui.label(tr(
        "Scores every indexed photo 1–10 for how good it looks, using the CLIP model above: sort by AI Aesthetic, or filter on AI Aesthetic Score in a smart collection. Fit it to your star ratings and rejects to follow your taste; only the fitted numbers are kept.",
    ));
    register(ui.ctx(), "section:aiAesthetic", r.rect);
    if app.ui.settings_section.as_deref() == Some("aiAesthetic") {
        r.scroll_to_me(Some(egui::Align::TOP));
        app.ui.settings_section = None;
    }
    if !model_installed {
        super::settings::hint(ui, t, "Download the CLIP model in Semantic search above first; photos are then scored as they are indexed.");
        crate::dialog_frame::group_end(ui);
        return;
    }
    let state_line = if fitting {
        tr("Fitting…")
    } else if fitted {
        tr("Fitted to your ratings")
    } else {
        tr("From captions")
    };
    super::settings::row(ui, t, "Status", |ui| {
        let r = ui.label(RichText::new(state_line).color(t.accent));
        register(ui.ctx(), "aesthetic:status", r.rect);
    });
    let scored = status.field("scoredPhotos").as_u64().unwrap_or(0);
    let rated = status.field("ratedPhotos").as_u64().unwrap_or(0);
    let need = status.field("minRatedPhotos").as_u64().unwrap_or(20);
    super::settings::row(ui, t, "Details", |ui| {
        ui.label(RichText::new(tr_format!("{n} photos scored", n = scored)).color(t.text));
    });
    if fitted
        && let Some(report) = head.get("report").filter(|v| v.is_object())
        && let (Some(fit_r), Some(prior_r)) = (report.field("holdoutSpearman").as_f64(), report.field("priorSpearman").as_f64())
    {
        let photos = report.field("photos").as_u64().unwrap_or(0) + report.field("holdoutPhotos").as_u64().unwrap_or(0);
        let line = tr_format!(
            "Fitted on {n} rated photos · agrees {fit} with your ratings (captions alone: {prior})",
            n = photos,
            fit = format!("{fit_r:.2}"),
            prior = format!("{prior_r:.2}")
        );
        ui.add(egui::Label::new(RichText::new(line).font(t.font(11.5)).color(t.text_dim)).wrap());
    }
    if fitting {
        crate::progress::Progress::new(None).widget("aesthetic:progress").show(ui);
        crate::dialog_frame::control_row(ui, |ui| {
            if crate::button::Button::new("Cancel").small().widget("button:aestheticFitCancel").show(ui).clicked()
                && let Some(task) = app.session.activity.list().into_iter().find(|task| task.kind == "mlAesthetic")
            {
                let _ = app.run("activity.cancel", json!({"id": task.id}));
                invalidate_aesthetic_cache(&ctx);
                app.caches.ml_next_pump = 0.0;
            }
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    } else {
        if rated < need {
            ui.add(
                egui::Label::new(
                    RichText::new(tr_format!(
                        "Rate at least {need} photos (stars, or reject the bad ones) to fit the score to your taste; {n} rated so far.",
                        need = need,
                        n = rated
                    ))
                    .font(t.font(11.5))
                    .color(t.text_dim),
                )
                .wrap(),
            );
        }
        if let Some(why) = status.field("lastFit").field("error").as_str().filter(|s| !s.is_empty()) {
            ui.add(egui::Label::new(RichText::new(why).font(t.font(11.5)).color(t.caution)).wrap());
        }
        crate::dialog_frame::control_row(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let label = if fitted { "Re-fit to My Ratings" } else { "Fit to My Ratings" };
            if crate::button::Button::new(label).small().enabled(rated >= need).widget("button:aestheticFit").show(ui).clicked() {
                match app.run("ml.aesthetic.fit", json!({"wait": false})) {
                    Ok(_) => {
                        invalidate_aesthetic_cache(&ctx);
                        app.caches.ml_next_pump = 0.0;
                    }
                    Err(e) => app.toast_error(&ctx, e),
                }
            }
            if fitted && crate::button::Button::new("Reset to Captions").small().widget("button:aestheticClear").show(ui).clicked() {
                match app.run("ml.aesthetic.clear", json!({})) {
                    Ok(_) => {
                        invalidate_aesthetic_cache(&ctx);
                        app.caches.ml_next_pump = 0.0;
                    }
                    Err(e) => app.toast_error(&ctx, e),
                }
            }
        });
    }
    crate::dialog_frame::group_end(ui);
}

/// Configure an optional, separately installed ONNX Runtime library without bundling it with the app.
///
/// The chosen path is always saved, even when ONNX Runtime is already loaded in this process (a shared library
/// cannot be swapped once it is loaded): the saved path then waits for the next start, and the row says so.
pub fn onnx_runtime_library_row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let mut choose_file = false;
    let mut choose_folder = false;
    let mut reset = false;
    let mut probe = false;
    let selected = app.ui.settings.onnx_runtime_library.clone();
    // what the engine knows about the runtime: the path it runs on, and whether the saved path waits for a restart
    let ml_status = cached_status(app, ui.ctx());
    let runtime_status = ml_status.get("onnxRuntime").cloned().unwrap_or(Value::Null);
    let active_library = runtime_status.get("library").and_then(Value::as_str).map(str::to_string);
    let restart_required = runtime_status.get("restartRequired").and_then(Value::as_bool).unwrap_or(false);
    super::settings::row(ui, t, tr("External ONNX Runtime library or bundle folder"), |ui| {
        let shown = if selected.is_empty() { tr("Automatic").to_string() } else { selected.clone() };
        ui.add(egui::Label::new(egui::RichText::new(shown).size(11.0).color(t.text_dim)).truncate());
        let open = ui.add_enabled(app.services.pick_files.is_some(), egui::Button::new(tr("Library…")));
        register(ui.ctx(), "button:settingsOnnxRuntime-open", open.rect);
        if open.clicked() {
            choose_file = true;
        }
        let folder = ui.add_enabled(app.services.pick_folder.is_some(), egui::Button::new(tr("Bundle folder…")));
        register(ui.ctx(), "button:settingsOnnxRuntime-folder", folder.rect);
        if folder.clicked() {
            choose_folder = true;
        }
        let check = ui.button(tr("Check Runtime & NVIDIA"));
        register(ui.ctx(), "button:settingsOnnxRuntime-check", check.rect);
        if check.clicked() {
            probe = true;
        }
        let clear = ui.add_enabled(!selected.is_empty(), egui::Button::new(tr("Reset")));
        register(ui.ctx(), "button:settingsOnnxRuntime-reset", clear.rect);
        if clear.clicked() {
            reset = true;
        }
    });
    // The path that is saved and the library this process runs on are told apart: the saved one is in force at the
    // next start, the loaded one is what the AI features use now (#2330).
    if !selected.is_empty() || active_library.is_some() {
        let saved_line = if selected.is_empty() {
            tr("Saved: Automatic (the library beside the app)").to_string()
        } else {
            tr_format!("Saved for the next start: {path}", path = selected.clone())
        };
        crate::dialog_frame::in_control_column(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(&saved_line).size(11.0).color(t.text_dim)).truncate()).on_hover_text(&saved_line);
        });
    }
    if let Some(library) = active_library.as_deref() {
        let loaded_line = tr_format!("In use now: {library}", library = library);
        crate::dialog_frame::in_control_column(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(&loaded_line).size(11.0).color(t.text_dim)).truncate()).on_hover_text(&loaded_line);
        });
    }
    if restart_required {
        // the path is saved, but the library in this process cannot be swapped: say what has to happen
        super::settings::hint(
            ui,
            t,
            tr("Saved. Restart {app} to load this ONNX Runtime library: the library in use cannot be replaced while the app runs."),
        );
    }
    super::settings::hint(
        ui,
        t,
        tr(
            "Select an ONNX Runtime library or a folder containing it and NVIDIA dependencies. Check Runtime & NVIDIA probes the runtime providers and detects NVIDIA adapters. Dependencies must be installed separately; folder search is subject to your operating system's dynamic-library rules.",
        ),
    );
    let nvidia_name = ml_status
        .get("availableDevices")
        .and_then(Value::as_array)
        .and_then(|devices| devices.iter().find(|device| device["nvidia"].as_bool() == Some(true)))
        .and_then(|device| device["name"].as_str())
        .map(str::to_string);
    let platform = match crate::computer::os(app) {
        "windows" => tr("Windows"),
        "linux" => tr("Linux"),
        _ => tr("Other platform"),
    };
    ui.horizontal_wrapped(|ui| {
        let hardware = match &nvidia_name {
            Some(name) => tr_format!("Detected NVIDIA adapter: {name} · {platform}", name = name, platform = platform),
            None => tr_format!("No NVIDIA adapter detected · {platform}", platform = platform),
        };
        ui.label(egui::RichText::new(hardware).small().color(t.text_dim));
        let cuda = ui.add_enabled(app.services.open_url.is_some(), egui::Button::new(tr("NVIDIA driver & CUDA downloads")));
        register(ui.ctx(), "button:settingsNvidia-cuda-downloads", cuda.rect);
        if cuda.clicked()
            && let Err(e) = crate::links::open(app, "https://developer.nvidia.com/cuda-downloads")
        {
            app.toast_error(ui.ctx(), e);
        }
        let trt_download = ui.add_enabled(app.services.open_url.is_some(), egui::Button::new(tr("TensorRT downloads")));
        register(ui.ctx(), "button:settingsNvidia-tensorrt-downloads", trt_download.rect);
        if trt_download.clicked()
            && let Err(e) = crate::links::open(app, "https://developer.nvidia.com/tensorrt/download")
        {
            app.toast_error(ui.ctx(), e);
        }
        let trt_matrix = ui.add_enabled(app.services.open_url.is_some(), egui::Button::new(tr("TensorRT compatibility matrix")));
        register(ui.ctx(), "button:settingsNvidia-tensorrt-matrix", trt_matrix.rect);
        if trt_matrix.clicked()
            && let Err(e) = crate::links::open(app, "https://docs.nvidia.com/deeplearning/tensorrt/support-matrix/index.html")
        {
            app.toast_error(ui.ctx(), e);
        }
    });
    // The path is saved whatever the runtime is doing; only the message differs.
    if choose_file || choose_folder {
        choose_runtime(app, ui.ctx(), choose_folder);
    }
    if reset {
        match app.run("ml.onnxRuntime.configure", json!({"path": ""})) {
            Ok(status) => {
                app.ui.settings.onnx_runtime_library.clear();
                app.onnx_runtime_library_applied = Some(String::new());
                invalidate_ml_caches(ui.ctx());
                if status.get("restartRequired").and_then(Value::as_bool).unwrap_or(false) {
                    app.toast(ui.ctx(), tr("Saved. Restart {app} to go back to the library beside the app."));
                }
            }
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    if probe {
        match app.run("ml.onnxRuntime.configure", json!({"path": selected, "probe": true})) {
            Ok(status) => {
                let tensor_rt_available = status.get("tensorRtAvailable").and_then(Value::as_bool).unwrap_or(false);
                let nvidia_gpu_detected = status.get("nvidiaGpuDetected").and_then(Value::as_bool).unwrap_or(false);
                let restart_required = status.get("restartRequired").and_then(Value::as_bool).unwrap_or(false);
                if let Some(error) = status.get("probeError").and_then(Value::as_str) {
                    app.toast_error(ui.ctx(), error);
                } else if tensor_rt_available && nvidia_gpu_detected {
                    app.toast(ui.ctx(), tr("TensorRT provider and NVIDIA adapter detected."));
                } else if tensor_rt_available {
                    app.toast(ui.ctx(), tr("TensorRT provider detected, but no NVIDIA adapter was found."));
                } else if nvidia_gpu_detected {
                    app.toast(ui.ctx(), tr("NVIDIA adapter detected, but this ONNX Runtime has no TensorRT provider."));
                } else {
                    app.toast(ui.ctx(), tr("No TensorRT provider or NVIDIA adapter was detected."));
                }
                if restart_required {
                    // the check ran against the library in use, which is not the one just chosen
                    app.toast(
                        ui.ctx(),
                        tr("The check above is about the library in use now; the one just saved is in use from the next start of {app}."),
                    );
                }
            }
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
}

/// The hardware device selector dropdown and active device readout for AI embeddings.
pub fn ml_device_selector(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, status: &Value) {
    let auto = tr("Automatic").to_string();
    let cpu = tr("CPU").to_string();
    let empty_vec = Vec::new();
    let dev_list = status.get("availableDevices").and_then(Value::as_array).unwrap_or(&empty_vec);
    let gpu_cards: Vec<&Value> = dev_list.iter().filter(|d| d["kind"].as_str() == Some("gpu")).collect();

    let name_of = |setting: &str| {
        if setting.is_empty() || setting.eq_ignore_ascii_case("auto") {
            Some(auto.clone())
        } else if setting.eq_ignore_ascii_case("cpu") {
            Some(cpu.clone())
        } else {
            gpu_cards.iter().find(|d| d["id"].as_str() == Some(setting)).and_then(|d| d["name"].as_str().map(str::to_string))
        }
    };
    let active_choice = status.get("deviceChoice").and_then(Value::as_str).unwrap_or("");
    let raw_setting = if app.ui.settings.ml_device.is_empty() && !active_choice.is_empty() && !active_choice.eq_ignore_ascii_case("auto") {
        active_choice
    } else {
        app.ui.settings.ml_device.as_str()
    };
    let normalized_before = if raw_setting.eq_ignore_ascii_case("auto") { String::new() } else { raw_setting.to_string() };
    let current = name_of(&normalized_before).unwrap_or_else(|| auto.clone());
    let mut selected = normalized_before.clone();
    super::settings::row(ui, t, crate::i18n::tr("AI embedding device"), |ui| {
        let combo = crate::widgets::combo_box("settingsMlDevice").selected_text(current).width(260.0).show_ui(ui, |ui| {
            let r = ui.pick_value(&mut selected, String::new(), auto.as_str());
            register(ui.ctx(), "button:settingsMlDevice-auto", r.rect);
            let r = ui.pick_value(&mut selected, "cpu".to_string(), cpu.as_str());
            register(ui.ctx(), "button:settingsMlDevice-cpu", r.rect);
            for (i, d) in gpu_cards.iter().enumerate() {
                let id = d["id"].as_str().unwrap_or("");
                let name = d["name"].as_str().unwrap_or(id);
                let usable = d["usable"].as_bool().unwrap_or(true);
                let why_not = d["whyNot"].as_str();
                let r = ui.add_enabled_ui(usable, |ui| ui.pick_value(&mut selected, id.to_string(), name)).inner;
                let r = match why_not {
                    Some(why) => r.on_disabled_hover_text(why),
                    None => r,
                };
                register(ui.ctx(), format!("button:settingsMlDevice-{i}"), r.rect);
            }
        });
        register(ui.ctx(), "combo:settingsMlDevice", combo.response.rect);
    });
    if selected != normalized_before {
        app.ui.settings.ml_device = selected.clone();
        let _ = app.run("ml.status", json!({"device": selected}));
        invalidate_ml_caches(ui.ctx());
    }

    let tensorrt_supported = cfg!(any(target_os = "windows", target_os = "linux"));
    let selected_backend = if tensorrt_supported && app.ui.settings.ml_onnx_backend.eq_ignore_ascii_case("tensorrt") { "tensorrt" } else { "auto" };
    let mut backend = selected_backend.to_string();
    let auto_backend = tr("Automatic").to_string();
    let tensorrt_backend = tr("Prefer TensorRT (NVIDIA)").to_string();
    super::settings::row(ui, t, tr("ONNX inference engine"), |ui| {
        let current = if backend == "tensorrt" { tensorrt_backend.as_str() } else { auto_backend.as_str() };
        let combo = crate::widgets::combo_box("settingsMlOnnxBackend").selected_text(current).width(260.0).show_ui(ui, |ui| {
            let r = ui.pick_value(&mut backend, "auto".to_string(), auto_backend.as_str());
            register(ui.ctx(), "button:settingsMlOnnxBackend-auto", r.rect);
            let r = ui.add_enabled_ui(tensorrt_supported, |ui| ui.pick_value(&mut backend, "tensorrt".to_string(), tensorrt_backend.as_str())).inner;
            register(ui.ctx(), "button:settingsMlOnnxBackend-tensorrt", r.rect);
        });
        register(ui.ctx(), "combo:settingsMlOnnxBackend", combo.response.rect);
    });
    super::settings::hint(
        ui,
        t,
        tr(
            "TensorRT needs a compatible ONNX Runtime build and NVIDIA CUDA/TensorRT libraries; unsupported models or build failures fall back automatically.",
        ),
    );
    if backend != selected_backend {
        app.ui.settings.ml_onnx_backend = if backend == "tensorrt" { backend.clone() } else { String::new() };
        let _ = app.run("ml.status", json!({"onnxBackend": backend}));
        invalidate_ml_caches(ui.ctx());
    }

    let readout = if let Some(dev) = status.get("device").filter(|d| !d.is_null()) {
        let kind = dev["kind"].as_str().unwrap_or("cpu");
        let name = dev["name"].as_str().unwrap_or("CPU");
        if kind == "gpu" {
            tr_format!("Active: {name} (GPU accelerated)", name = name)
        } else if let Some(why) = dev["whyCpu"].as_str().filter(|w| !w.is_empty()) {
            tr_format!("Active: CPU · {why}", why = why)
        } else {
            tr("Active: CPU").to_string()
        }
    } else {
        #[cfg(not(target_os = "macos"))]
        let note = tr("GPU acceleration for AI embeddings currently requires Metal on macOS; running on CPU (multithreaded)");
        #[cfg(target_os = "macos")]
        let note = tr("Selected device initializes on first search");
        tr_format!("Active: CPU · {why}", why = note)
    };
    crate::dialog_frame::in_control_column(ui, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(&readout).size(11.0).color(t.text_dim)).truncate()).on_hover_text(&readout);
    });
}

fn model_row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, m: &Value, dl: Option<&Value>) {
    let id = m["id"].as_str().unwrap_or("").to_string();
    let (installed, selected) = (m["installed"].as_bool() == Some(true), m["selected"].as_bool() == Some(true));
    let dl_state = if installed { None } else { dl.and_then(|d| d["state"].as_str()) };
    let host = m["downloadHost"].as_str().unwrap_or("").to_string();
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(m["name"].as_str().unwrap_or("")).color(t.text));
                    let size = mb(m["sizeBytes"].as_u64());
                    if !size.is_empty() {
                        ui.label(RichText::new(size).color(t.text_dim));
                    }
                    if selected {
                        ui.label(RichText::new(tr("in use")).color(t.accent));
                    } else if installed {
                        ui.label(RichText::new(tr("installed")).color(t.text_dim));
                    }
                });
                let lic = licence_line(m);
                if !lic.is_empty() {
                    ui.label(RichText::new(lic).font(t.font(11.5)).color(if m.field("licence").field("commercial") == "yes" {
                        t.text_dim
                    } else {
                        t.caution
                    }));
                }
                match (dl_state, dl) {
                    (Some("running"), Some(d)) => {
                        let (got, total) = (d["bytes"].as_u64().unwrap_or(0), d["total"].as_u64().unwrap_or(0));
                        let text = if total > 0 && got >= total {
                            tr("Checking…").to_string()
                        } else {
                            tr_format!("{} of {} from {host}", mb(Some(got)), mb(Some(total)), host = host)
                        };
                        crate::progress::Progress::new(crate::progress::fraction_of(got, total))
                            .label(text)
                            .width(crate::progress::ROW_WIDTH.min(ui.available_width()))
                            .widget(format!("ml:progress:{id}"))
                            .show(ui);
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    (Some("done" | "installing"), _) => {
                        ui.horizontal(|ui| {
                            crate::progress::spinner(ui, 12.0);
                            ui.label(RichText::new(tr("Downloaded and checked. Installing…")).font(t.font(11.5)).color(t.text_dim));
                        });
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                    }
                    (Some("failed"), Some(d)) => {
                        let why = d["error"].as_str().unwrap_or("The download failed");
                        ui.add(egui::Label::new(RichText::new(why).font(t.font(11.5)).color(t.caution)).wrap());
                    }
                    _ => {}
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if installed {
                    let r = ui.button(tr("Remove"));
                    register(ui.ctx(), format!("ml:remove:{id}"), r.rect);
                    if r.clicked() {
                        let _ = app.run("ml.models.remove", json!({"id": id}));
                        invalidate_ml_caches(ui.ctx());
                    }
                    if !selected {
                        let r = ui.button(tr("Use"));
                        register(ui.ctx(), format!("ml:use:{id}"), r.rect);
                        if r.clicked() {
                            let _ = app.run("ml.models.select", json!({"id": id}));
                            invalidate_ml_caches(ui.ctx());
                        }
                    }
                } else {
                    match dl_state {
                        Some("running") => {
                            let r = ui.button(tr("Cancel"));
                            register(ui.ctx(), format!("ml:cancelDownload:{id}"), r.rect);
                            if r.clicked() {
                                let _ = app.run("ml.models.downloadCancel", json!({"id": id}));
                                invalidate_ml_caches(ui.ctx());
                            }
                        }
                        Some("done" | "installing") => {}
                        _ if !host.is_empty() => {
                            let label = if dl_state == Some("failed") { "Try again" } else { "Download" };
                            let r = ui.button(tr(label));
                            register(ui.ctx(), format!("ml:download:{id}"), r.rect);
                            if r.clicked() {
                                match app.run("ml.models.download", json!({"id": id, "acceptLicence": true, "acknowledged": true})) {
                                    Ok(_) => invalidate_ml_caches(ui.ctx()),
                                    Err(e) => app.toast_error(ui.ctx(), e),
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });
        });
    });
}

/// ONNX Runtime's Choose File… / Choose Folder…: the library, or the folder holding it, comes back
/// as `ml.onnxRuntime.configure`.
pub(crate) fn choose_runtime(app: &mut LccApp, ctx: &egui::Context, folder: bool) {
    // the library (a file) or the folder holding it comes back once the chooser closes
    let answer: crate::pick::Answer = |app, ctx, id, p| {
        let path = p.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
        match app.run(id, p) {
            Ok(status) => {
                app.ui.settings.onnx_runtime_library = path.clone();
                app.onnx_runtime_library_applied = Some(path);
                invalidate_ml_caches(ctx);
                if status.get("restartRequired").and_then(Value::as_bool).unwrap_or(false) {
                    app.toast(ctx, tr("Saved. Restart {app} to load this ONNX Runtime library."));
                }
            }
            Err(e) => app.toast_error(ctx, e),
        }
    };
    if !folder {
        let req = crate::pick::PickRequest { kind: crate::pick::PickKind::File, ..crate::pick::PickRequest::folder(tr("Choose…")) };
        let now = |s: &mut crate::Services| s.pick_files.as_mut().map(|pick| pick().into_iter().take(1).collect());
        crate::pick::choose(app, ctx, "ml.onnxRuntime.configure", &json!({}), "path", req, now, Some(answer));
    } else {
        let req = crate::pick::PickRequest::folder(tr("Choose…"));
        crate::pick::choose(app, ctx, "ml.onnxRuntime.configure", &json!({}), "path", req, crate::pick::folder_now, Some(answer));
    }
}
