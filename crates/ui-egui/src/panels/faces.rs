use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use egui::RichText;
use serde_json::{Value, json};

use super::settings::{check, heading, hint};
use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

pub(crate) fn face_boxes_shown(app: &LccApp) -> bool {
    app.ui.face_boxes || app.ui.draw_faces || app.ui.name_edit.is_some() || app.ui.person_from.is_some()
}

fn scan_pace(app: &LccApp, ctx: &egui::Context, now: f64) -> (&'static str, bool) {
    let (focused, minimized) = ctx.input(|i| (i.focused, i.raw.viewports.get(&i.raw.viewport_id).and_then(|v| v.minimized).unwrap_or(false)));
    let watching =
        matches!(&app.ui.dialog, Some(crate::state::Dialog::Settings { tab }) if tab == "faces") || app.ui.view == crate::state::ViewMode::People;
    (pace_for(focused, minimized, now - app.caches.last_input, now - app.caches.last_move, watching), focused && !minimized)
}

pub(crate) fn background_pace(app: &LccApp, ctx: &egui::Context, now: f64) -> &'static str {
    let (focused, minimized) = ctx.input(|i| (i.focused, i.raw.viewports.get(&i.raw.viewport_id).and_then(|v| v.minimized).unwrap_or(false)));
    pace_for(focused, minimized, now - app.caches.last_input, now - app.caches.last_move, false)
}

fn pace_for(focused: bool, minimized: bool, worked: f64, moved: f64, watching: bool) -> &'static str {
    if minimized {
        "light"
    } else if !focused {
        "normal"
    } else if worked < 0.4 {
        "pause"
    } else if moved < 3.0 {
        "light"
    } else if watching {
        "full"
    } else {
        "normal"
    }
}

const REFRESH_SECS: f64 = 1.5;

fn list_id() -> egui::Id {
    egui::Id::new("faces-model-list")
}

fn models(app: &mut LccApp, ctx: &egui::Context) -> Value {
    let now = ctx.input(|i| i.time);
    let epoch = app.caches.faces_epoch;
    if let Some((e, at, v)) = ctx.data(|d| d.get_temp::<(u64, f64, Value)>(list_id()))
        && e == epoch
        && now - at < REFRESH_SECS
    {
        return v;
    }
    let v = app.run("faces.models.list", json!({})).unwrap_or(Value::Null);
    ctx.data_mut(|d| d.insert_temp(list_id(), (epoch, now, v.clone())));
    v
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setup {
    Running,
    TurnOn,
    GetModel,
    Unavailable,
}

pub fn setup(app: &mut LccApp, ctx: &egui::Context) -> Setup {
    if app.caches.faces_active {
        return Setup::Running;
    }
    let list = models(app, ctx);
    if list.field("dir").is_null() || list.field("runtime").as_bool() != Some(true) {
        return Setup::Unavailable;
    }
    let chosen = list.field("embedder").as_str();
    let usable =
        chosen.is_some_and(|id| list.field("models").as_array().into_iter().flatten().any(|m| m.field("id") == id && m.field("installed") == true));
    match (usable, list.field("enabled").as_bool() == Some(true)) {
        (true, true) => Setup::Running,
        (true, false) => Setup::TurnOn,
        (false, _) => Setup::GetModel,
    }
}

impl Setup {
    pub fn prompt(self) -> Option<(&'static str, &'static str)> {
        match self {
            Setup::TurnOn => Some(("Face recognition is off. Turn it on to get name suggestions and see look-alike faces together.", "Turn on")),
            Setup::GetModel => {
                Some(("Face recognition needs a model to suggest names: a one-time download, in Settings.", "Set up face recognition"))
            }
            Setup::Running | Setup::Unavailable => None,
        }
    }

    pub fn short(self) -> Option<&'static str> {
        match self {
            Setup::TurnOn => Some("Turn on name suggestions"),
            Setup::GetModel => Some("Set up name suggestions…"),
            Setup::Running | Setup::Unavailable => None,
        }
    }
}

pub fn take_step(app: &mut LccApp, ctx: &egui::Context, step: Setup) {
    match step {
        Setup::TurnOn => {
            if app.run("faces.enable", json!({"enabled": true})).is_ok() {
                app.caches.faces_epoch += 1;
                app.ui.status = crate::i18n::tr("Face recognition is on").into();
                app.toast(ctx, crate::i18n::tr("Face recognition is on"));
            }
        }
        Setup::GetModel => {
            let _ = app.run("app.settings", json!({"tab": "faces"}));
        }
        Setup::Running | Setup::Unavailable => {}
    }
}

pub fn setup_banner(app: &mut LccApp, ui: &mut egui::Ui) {
    let step = setup(app, ui.ctx());
    let Some((message, button)) = step.prompt() else { return };
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(message).font(t.font(12.5)).color(t.text_dim));
            let r = ui.button(button);
            register(ui.ctx(), "faces:setup", r.rect);
            if r.clicked() {
                take_step(app, ui.ctx(), step);
            }
        });
    });
}

fn mirror_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, list: &Value) {
    heading(ui, t, "Detection sensitivity");
    let mut score = list["detectionScore"].as_f64().unwrap_or(0.75) as f32;
    let r = ui.add(egui::Slider::new(&mut score, 0.65..=0.95).text(crate::i18n::tr("Confidence required")));
    register(ui.ctx(), "slider:settings.facesDetectionScore", r.rect);
    if r.changed() {
        match app.run("faces.matching", json!({"detectionScore": score})) {
            Ok(_) => app.caches.faces_epoch += 1,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    hint(
        ui,
        t,
        "Higher confidence finds fewer false faces, but may miss real faces. Applies to future detections; rescan to update existing detections.",
    );
    heading(ui, t, "Matching");
    let mut on = list["mirrorAverage"].as_bool().unwrap_or(true);
    let r = crate::dialog_frame::in_control_column(ui, |ui| ui.checkbox(&mut on, crate::i18n::tr("Average each face with its mirror image")));
    register(ui.ctx(), "check:settings.facesMirrorAverage", r.rect);
    if r.changed() {
        match app.run("faces.matching", json!({"mirrorAverage": on})) {
            Ok(_) => app.caches.faces_epoch += 1,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    hint(ui, t, "Matches a little more often, but scanning takes twice as long. Changing it scans the faces again.");
    let mut skip = list["skipOdd"].as_bool().unwrap_or(false);
    let r = crate::dialog_frame::in_control_column(ui, |ui| {
        ui.checkbox(&mut skip, crate::i18n::tr("Ignore a person's odd faces (from behind, misnamed)"))
    });
    register(ui.ctx(), "check:settings.facesSkipOdd", r.rect);
    if r.changed() {
        match app.run("faces.matching", json!({"skipOdd": skip})) {
            Ok(_) => {
                app.caches.faces_epoch += 1;
                app.caches.person_page = None;
            }
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    hint(
        ui,
        t,
        "Improves suggestions by leaving out faces seen from behind or misnamed. Double-edged: it also leaves out some for photos that look very different (childhood, beard…). Best used for a while, if you have many photos.",
    );
}

fn gpu_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, gpu: &Value) {
    heading(ui, t, "Processor");

    let auto = crate::i18n::tr("Automatic").to_string();
    let cpu = crate::i18n::tr("CPU").to_string();
    let empty_vec = Vec::new();
    let dev_list = gpu.get("availableDevices").and_then(Value::as_array).unwrap_or(&empty_vec);
    let gpu_cards: Vec<&Value> = dev_list.iter().filter(|d| d["kind"].as_str() == Some("gpu")).collect();
    let raw_choice = gpu.get("deviceChoice").and_then(Value::as_str).unwrap_or("auto");
    let dev_before = if raw_choice.is_empty() || raw_choice.eq_ignore_ascii_case("auto") {
        "auto".to_string()
    } else if raw_choice.eq_ignore_ascii_case("cpu") {
        "cpu".to_string()
    } else {
        raw_choice.to_string()
    };
    let current_dev = if dev_before == "auto" {
        auto.clone()
    } else if dev_before == "cpu" {
        cpu.clone()
    } else {
        gpu_cards
            .iter()
            .find(|d| d["id"].as_str() == Some(dev_before.as_str()))
            .and_then(|d| d["name"].as_str().map(str::to_string))
            .unwrap_or_else(|| dev_before.clone())
    };
    let mut selected_dev = dev_before.clone();
    super::settings::row(ui, t, crate::i18n::tr("Face models device"), |ui| {
        let combo = crate::widgets::combo_box("settingsFacesDevice").selected_text(current_dev).width(260.0).show_ui(ui, |ui| {
            let r = ui.pick_value(&mut selected_dev, "auto".to_string(), auto.as_str());
            register(ui.ctx(), "button:settingsFacesDevice-auto", r.rect);
            let r = ui.pick_value(&mut selected_dev, "cpu".to_string(), cpu.as_str());
            register(ui.ctx(), "button:settingsFacesDevice-cpu", r.rect);
            for (i, d) in gpu_cards.iter().enumerate() {
                let id = d["id"].as_str().unwrap_or("");
                let name = d["name"].as_str().unwrap_or(id);
                let usable = d["usable"].as_bool().unwrap_or(true);
                let why_not = d["whyNot"].as_str();
                let r = ui.add_enabled_ui(usable, |ui| ui.pick_value(&mut selected_dev, id.to_string(), name)).inner;
                let r = match why_not {
                    Some(why) => r.on_disabled_hover_text(why),
                    None => r,
                };
                register(ui.ctx(), format!("button:settingsFacesDevice-{i}"), r.rect);
            }
        });
        register(ui.ctx(), "combo:settingsFacesDevice", combo.response.rect);
    });
    if selected_dev != dev_before {
        match app.run("faces.gpu", json!({"device": selected_dev})) {
            Ok(_) => app.caches.faces_epoch += 1,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }

    let prec_auto = crate::i18n::tr("Automatic (FP16 when supported)");
    let prec_fp16 = crate::i18n::tr("FP16 (half precision)");
    let prec_fp32 = crate::i18n::tr("FP32 (full precision)");
    let prec_before = match gpu.get("precisionChoice").and_then(Value::as_str) {
        Some("fp16") => "fp16".to_string(),
        Some("fp32") => "fp32".to_string(),
        _ => "auto".to_string(),
    };
    let current_prec = match prec_before.as_str() {
        "fp16" => prec_fp16,
        "fp32" => prec_fp32,
        _ => prec_auto,
    };
    let mut selected_prec = prec_before.clone();
    super::settings::row(ui, t, crate::i18n::tr("GPU precision"), |ui| {
        ui.add_enabled_ui(dev_before != "cpu", |ui| {
            let combo = crate::widgets::combo_box("settingsFacesPrecision").selected_text(current_prec).width(260.0).show_ui(ui, |ui| {
                let r = ui.pick_value(&mut selected_prec, "auto".to_string(), prec_auto);
                register(ui.ctx(), "button:settingsFacesPrecision-auto", r.rect);
                let r = ui.pick_value(&mut selected_prec, "fp16".to_string(), prec_fp16);
                register(ui.ctx(), "button:settingsFacesPrecision-fp16", r.rect);
                let r = ui.pick_value(&mut selected_prec, "fp32".to_string(), prec_fp32);
                register(ui.ctx(), "button:settingsFacesPrecision-fp32", r.rect);
            });
            register(ui.ctx(), "combo:settingsFacesPrecision", combo.response.rect);
        });
    });
    if selected_prec != prec_before {
        match app.run("faces.gpu", json!({"precision": selected_prec})) {
            Ok(_) => app.caches.faces_epoch += 1,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }

    let trt_supported = cfg!(any(target_os = "windows", target_os = "linux"));
    let backend_before = if gpu.get("onnxBackendChoice").and_then(Value::as_str) == Some("tensorrt") { "tensorrt" } else { "auto" };
    let mut backend = backend_before.to_string();
    let backend_auto = crate::i18n::tr("Automatic (verified Rust/GPU)");
    let backend_trt = crate::i18n::tr("TensorRT (NVIDIA)");
    super::settings::row(ui, t, crate::i18n::tr("Face recognition ONNX backend"), |ui| {
        let current = if backend == "tensorrt" { backend_trt } else { backend_auto };
        let combo = crate::widgets::combo_box("settingsFacesOnnxBackend").selected_text(current).width(260.0).show_ui(ui, |ui| {
            let r = ui.pick_value(&mut backend, "auto".to_string(), backend_auto);
            register(ui.ctx(), "button:settingsFacesOnnxBackend-auto", r.rect);
            let r = ui.add_enabled_ui(trt_supported, |ui| ui.pick_value(&mut backend, "tensorrt".to_string(), backend_trt)).inner;
            register(ui.ctx(), "button:settingsFacesOnnxBackend-tensorrt", r.rect);
        });
        register(ui.ctx(), "combo:settingsFacesOnnxBackend", combo.response.rect);
    });
    hint(
        ui,
        t,
        crate::i18n::tr("TensorRT applies to ONNX face recognition only. Face detection and FaceMesh use TFLite and keep their existing runner."),
    );
    if backend != backend_before {
        match app.run("faces.gpu", json!({"onnxBackend": backend})) {
            Ok(_) => app.caches.faces_epoch += 1,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }

    for (what, label) in [("detection", "Detection"), ("recognition", "Recognition")] {
        let st = &gpu[what];
        let (text, why) = if st.is_null() {
            (crate::i18n::tr("Not loaded yet").to_string(), None)
        } else if st["checking"] == true {
            (crate::i18n::tr("Checking the GPU…").to_string(), None)
        } else if let Some(device) = st["device"].as_str() {
            let formatted = match st["precision"].as_str() {
                Some(p) if !p.is_empty() => format!("{device} ({})", p.to_uppercase()),
                _ => device.to_string(),
            };
            (formatted, None)
        } else if st["why"].as_str().is_some_and(|w| w.contains("not installed")) {
            (crate::i18n::tr("Not installed").to_string(), st["why"].as_str())
        } else if st["why"].as_str().is_some_and(|w| w.contains("No recognition model")) {
            (crate::i18n::tr("Not chosen").to_string(), st["why"].as_str())
        } else {
            (crate::i18n::tr("CPU").to_string(), st["why"].as_str())
        };
        super::settings::row(ui, t, label, |ui| {
            if st["checking"] == true {
                crate::progress::spinner(ui, 12.0);
            }
            let r = ui.label(text);
            register(ui.ctx(), format!("faces:device:{what}"), r.rect);
            if let Some(why) = why {
                r.on_hover_text(sentence(why));
            }
        });
    }
    hint(ui, t, "Automatic prefers dedicated NVIDIA GPUs and half-precision (FP16) compute when supported.");
    hint(ui, t, "A face model uses the GPU only when a check shows it gives the same results faster.");
}

fn mb(bytes: Option<u64>) -> String {
    match bytes {
        Some(b) if b >= 10_000_000 => format!("{} MB", (b as f64 / 1e6).round() as u64),
        Some(b) if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        Some(b) => format!("{} KB", (b as f64 / 1e3).round().max(1.0) as u64),
        None => String::new(),
    }
}

fn sentence(s: &str) -> String {
    let s = s.trim();
    let mut out = crate::i18n::upper_first(s);
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

fn licence_line(m: &Value) -> String {
    let name = m.field("licence").field("name").as_str().filter(|s| !s.is_empty()).unwrap_or("Unknown licence");
    let terms = match m.field("licence").field("commercial").as_str() {
        Some("yes") => "commercial use allowed",
        Some("no") => "non-commercial use only",
        _ => "terms unclear",
    };
    format!("{name} · {terms}")
}

fn open_page(app: &mut LccApp, url: &str) {
    if let Some(f) = app.services.open_url.as_mut() {
        let _ = f(url);
    }
}

pub fn settings_tab(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let list = models(app, ui.ctx());
    super::settings::heading_help(ui, t, "Face recognition", "faces");
    if list.field("dir").is_null() {
        hint(ui, t, "This build has nowhere to keep face models, so the model list is not available. (The desktop app has.)");
        return;
    }
    let mut on = list.field("enabled").as_bool().unwrap_or(false);
    let runtime = list.field("runtime").as_bool() == Some(true);
    let usable = list
        .field("embedder")
        .as_str()
        .is_some_and(|id| list.field("models").as_array().into_iter().flatten().any(|m| m.field("id") == id && m.field("installed") == true));
    let r = crate::dialog_frame::in_control_column(ui, |ui| {
        ui.add_enabled(on || (runtime && usable), egui::Checkbox::new(&mut on, crate::i18n::tr("Recognise faces (experimental)")))
            .on_disabled_hover_text(crate::i18n::tr("Choose a model below (Use) to start."))
    });
    register(ui.ctx(), "check:settings.facesEnabled", r.rect);
    if r.changed() {
        match app.run("faces.enable", json!({"enabled": on})) {
            Ok(_) => app.caches.faces_epoch += 1,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    hint(ui, t, "Suggests who is in a photo from the faces you have named. Everything stays on your computer.");
    hint(ui, t, "Off until you switch it on: scanning a library for faces can take a long time.");
    if !runtime {
        hint(ui, t, "This build cannot run recognition models: they can be added and chosen, not used.");
    } else if !usable {
        hint(ui, t, "Choose a model below (Use) to start.");
    }
    if runtime {
        scan_section(app, ui, t);
    }
    gpu_section(app, ui, t, list.field("gpu"));
    mirror_section(app, ui, t, &list);
    hint(ui, t, "The face models are downloaded and chosen under Settings ▸ AI Models.");
    if crate::dialog_frame::link(ui, Some("faces:openAiModels"), "Open AI Models").clicked() {
        let _ = app.run("app.settings", json!({"tab": "ai"}));
    }
}

pub fn models_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let list = models(app, ui.ctx());
    if list.field("dir").is_null() {
        return;
    }
    let runtime = list.field("runtime").as_bool() == Some(true);
    let all: Vec<Value> = list.field("models").as_array().cloned().unwrap_or_default();
    let downloads = app
        .session
        .execute("faces.models.downloads", &json!({}))
        .map(|v| v.field("downloads").as_array().cloned().unwrap_or_default())
        .unwrap_or_default();
    heading(ui, t, "Face detector");
    let face_model = app.session.segmenter.open_model_installed("face");
    ui.horizontal(|ui| {
        ui.label(RichText::new("MediaPipe Face Landmarker").color(t.text));
        ui.label(RichText::new("Apache-2.0").color(t.text_dim));
        if face_model {
            ui.label(RichText::new(crate::i18n::tr("installed")).color(t.text_dim));
        } else if lcc_engine::segment::Segmenter::AVAILABLE {
            let r = ui.button(crate::i18n::tr("Download…"));
            register(ui.ctx(), "faces:downloadFaceModel", r.rect);
            if r.clicked() {
                offer_detector(app);
            }
        }
    });
    if !face_model {
        hint(ui, t, "Detect Faces (Photo menu), the face scan, Find Blemishes and Smooth Skin need it: a small one-time download.");
    }
    for m in all.iter().filter(|m| m["role"] == "detector" && m["installed"] == true) {
        model_row(app, ui, t, m, None, runtime);
        hint(ui, t, "No longer used: its training data (WIDER FACE) does not allow commercial use. You can remove it.");
    }
    heading(ui, t, "Recognition models");
    for m in all.iter().filter(|m| m["role"] == "embedder") {
        model_row(app, ui, t, m, downloads.iter().find(|d| d["id"] == m["id"]), runtime);
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let can = app.services.pick_model_file.is_some();
        let r = ui.add_enabled(can, egui::Button::new(crate::i18n::tr("Add a model file…")));
        register(ui.ctx(), "faces:addModel", r.rect);
        if r.clicked() {
            let _ = app.run("dialog.faceModel", json!({}));
        }
        ui.label(RichText::new(crate::i18n::tr("or drop a .onnx file on the window")).color(t.text_dim));
    });
    for e in list.field("catalog").field("errors").as_array().into_iter().flatten().filter_map(Value::as_str).take(3) {
        ui.add(egui::Label::new(RichText::new(format!("catalog.json: {e}")).font(t.font(11.5)).color(t.caution)).wrap());
    }
}

fn scan_section(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    super::settings::heading_help(ui, t, "Face scan", "faceScan");
    let status = app.session.execute("faces.status", &json!({})).unwrap_or(Value::Null);
    let scan = super::index_controls::Indexer {
        key: "faces",
        pause: "faces.pause",
        resume: "faces.resume",
        clear: "faces.clearIndex",
        restart: "faces.restart",
        clear_question: "Delete what the face scan has learned? Named faces stay. The scan stays paused until you resume it.",
        restart_question: "Delete what the face scan has learned and scan every photo again?",
    };
    if super::index_controls::show(app, ui, t, &scan, &status) {
        app.caches.faces_epoch += 1;
        app.caches.faces_next_pump = 0.0;
    }
    let faces = status.field("indexedFaces").as_u64().unwrap_or(app.caches.faces_indexed);
    if faces > 0 {
        hint(ui, t, &crate::i18n::tr_format!("{n} faces learned.", n = faces));
    }
    let maintenance = app.session.execute("faces.scanStatus", &json!({})).unwrap_or(Value::Null);
    let state = maintenance.field("state").as_str().unwrap_or("idle");
    if matches!(state, "scanning" | "cancelling") {
        let (done, total) = (maintenance.field("done").as_u64().unwrap_or(0), maintenance.field("total").as_u64().unwrap_or(0));
        ui.label(crate::i18n::tr(if state == "cancelling" { "Stopping…" } else { "Face scan" }));
        crate::progress::Progress::new(crate::progress::fraction_of(done, total))
            .label(format!("{done} / {total}"))
            .widget("faces:maintenanceProgress")
            .show(ui);
        if state == "scanning"
            && let Some(id) = maintenance.field("taskId").as_u64()
        {
            let r = ui.button(crate::i18n::tr("Cancel"));
            register(ui.ctx(), "button:facesMaintenanceCancel", r.rect);
            if r.clicked()
                && let Err(e) = app.session.activity.cancel(id)
            {
                app.toast_error(ui.ctx(), e);
            }
        }
    } else {
        if state == "complete"
            && let (Some(trained), Some(people)) = (maintenance.field("trainedFaces").as_u64(), maintenance.field("peopleUpdated").as_u64())
        {
            hint(
                ui,
                t,
                &crate::i18n::tr_format!("Trained prototypes from {faces} confirmed faces across {people} people.", faces = trained, people = people),
            );
        }
        let failed = maintenance.field("failed").as_u64().unwrap_or(0);
        if failed > 0 {
            ui.label(RichText::new(format!("{}: {failed}", crate::i18n::tr("Failed photos"))).color(t.caution));
        }
    }
}

fn model_row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, m: &Value, dl: Option<&Value>, can_run: bool) {
    let id = m["id"].as_str().unwrap_or("").to_string();
    let detector = m["role"] == "detector";
    let (installed, selected) = (m["installed"].as_bool() == Some(true), m["selected"].as_bool() == Some(true));
    let dl_state = if installed { None } else { dl.and_then(|d| d["state"].as_str()) };
    let host = if can_run { m["downloadHost"].as_str().unwrap_or("").to_string() } else { String::new() };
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
                        ui.label(RichText::new(crate::i18n::tr("in use")).color(t.accent));
                    } else if installed {
                        ui.label(RichText::new(crate::i18n::tr("installed")).color(t.text_dim));
                    }
                });
                ui.label(RichText::new(licence_line(m)).font(t.font(11.5)).color(if m.field("licence").field("commercial") == "yes" {
                    t.text_dim
                } else {
                    t.caution
                }));
                let speed = m["speedText"].as_str().filter(|s| !s.is_empty());
                let (line, ok) = match m.field("accepted").field("selfTest").as_object() {
                    Some(test) if test.get("ok").and_then(Value::as_bool) == Some(true) => {
                        (Some(speed.map_or("Works".to_string(), |s| format!("Works · {s}"))), true)
                    }
                    Some(_) => (Some("Failed its last test".to_string()), false),
                    None => (speed.map(str::to_string), true),
                };
                if let Some(line) = line {
                    ui.label(RichText::new(line).font(t.font(11.5)).color(if ok { t.text_dim } else { t.caution }));
                }
                match (dl_state, dl) {
                    (Some("running"), Some(d)) => {
                        let (got, total) = (d["bytes"].as_u64().unwrap_or(0), d["total"].as_u64().unwrap_or(0));
                        let text = if total > 0 && got >= total {
                            "Checking…".to_string()
                        } else {
                            format!("{} of {} from {host}", mb(Some(got)), mb(Some(total)))
                        };
                        crate::progress::Progress::new(crate::progress::fraction_of(got, total))
                            .label(text)
                            .width(crate::progress::ROW_WIDTH.min(ui.available_width()))
                            .widget(format!("faces:progress:{id}"))
                            .show(ui);
                    }
                    (Some("done"), _) => {
                        ui.horizontal(|ui| {
                            crate::progress::spinner(ui, 12.0);
                            ui.label(RichText::new(crate::i18n::tr("Downloaded and checked. Installing…")).font(t.font(11.5)).color(t.text_dim));
                        });
                    }
                    (Some("failed"), Some(d)) => {
                        let why = sentence(d["error"].as_str().unwrap_or("The download failed"));
                        ui.add(egui::Label::new(RichText::new(why).font(t.font(11.5)).color(t.caution)).wrap());
                    }
                    _ => {}
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if installed {
                    let r = ui.button(crate::i18n::tr("Remove"));
                    register(ui.ctx(), format!("faces:remove:{id}"), r.rect);
                    if r.clicked() {
                        let _ = app.run("faces.models.remove", json!({"id": id}));
                        app.caches.faces_epoch += 1;
                    }
                    if !selected && !detector {
                        let r = ui.button(crate::i18n::tr("Use"));
                        register(ui.ctx(), format!("faces:use:{id}"), r.rect);
                        if r.clicked() {
                            let _ = app.run("faces.models.select", json!({"id": id}));
                            app.caches.faces_epoch += 1;
                        }
                    }
                } else {
                    match dl_state {
                        Some("running") => {
                            let r = ui.button(crate::i18n::tr("Cancel"));
                            register(ui.ctx(), format!("faces:cancelDownload:{id}"), r.rect);
                            if r.clicked() {
                                let _ = app.run("faces.models.downloadCancel", json!({"id": id}));
                                app.caches.faces_dl_watch.retain(|w| w != &id);
                            }
                        }
                        Some("done") => {}
                        _ => {
                            if let Some(url) = m["source"].as_str() {
                                let r = ui.button(crate::i18n::tr("Open page")).on_hover_text(crate::i18n::tr(
                                    "Opens the model's own page in your browser, to read about it or get the file yourself.",
                                ));
                                register(ui.ctx(), format!("faces:get:{id}"), r.rect);
                                if r.clicked() {
                                    open_page(app, url);
                                }
                            }
                            if !host.is_empty() {
                                let label = if dl_state == Some("failed") { "Try again" } else { "Download" };
                                let tip = format!(
                                    "Shows the model's terms, then downloads {} from {host} and installs it{}. Nothing else is sent.",
                                    mb(m["sizeBytes"].as_u64()),
                                    if detector { "" } else { ", starts using it" }
                                );
                                let r = ui.button(label).on_hover_text(tip);
                                register(ui.ctx(), format!("faces:download:{id}"), r.rect);
                                if r.clicked() {
                                    open_download_dialog(app, m);
                                }
                            }
                        }
                    }
                }
            });
        });
    });
}

pub fn model_dialog(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, info: &Value, accepted: &mut bool) {
    let kind = info["kind"].as_str().unwrap_or("unsupported");
    let file = info["fileName"].as_str().unwrap_or("");
    if kind == "unsupported" {
        ui.label(RichText::new(crate::i18n::tr("This file cannot be used yet")).font(t.semibold(13.5)).color(t.caution));
        ui.add(
            egui::Label::new(
                RichText::new(sentence(crate::i18n::tr(info["reason"].as_str().unwrap_or("It is not a face recognition model {app} understands"))))
                    .color(t.text_label),
            )
            .wrap(),
        );
        ui.label(RichText::new(format!("{file} · {}", mb(info["sizeBytes"].as_u64()))).color(t.text_dim));
        return;
    }
    let m = &info["model"];
    ui.horizontal(|ui| {
        ui.label(RichText::new(m["name"].as_str().unwrap_or(file)).font(t.semibold(14.0)).color(t.text));
        ui.label(RichText::new(mb(info["sizeBytes"].as_u64())).color(t.text_dim));
    });
    if info["alreadyInstalled"] == true {
        ui.label(RichText::new(crate::i18n::tr("Already installed. Installing again is harmless.")).color(t.text_dim));
    }
    let download = info["download"].is_string();
    let detector = m["role"] == "detector";
    if download {
        let host = info["host"].as_str().unwrap_or("its own repository");
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "Downloads from {host}. Once it has arrived and checked out, {app} installs it{}.",
                    if detector { "" } else { ", starts using it and turns face recognition on" },
                    app = lcc_brand::DISPLAY_NAME
                ))
                .color(t.text_label),
            )
            .wrap(),
        );
    }
    let commercial = m.field("licence").field("commercial").as_str().unwrap_or("unknown");
    ui.label(RichText::new(licence_line(m)).font(t.semibold(12.5)).color(if commercial == "yes" { t.text } else { t.caution }));
    let notice = m.field("licence").field("notice").as_str().unwrap_or("");
    if !notice.is_empty() {
        ui.add(egui::Label::new(RichText::new(notice).color(t.text_label)).wrap());
    }
    let provenance = m["provenance"].as_str().unwrap_or("");
    if !provenance.is_empty() {
        ui.add(
            egui::Label::new(RichText::new(crate::i18n::tr_format!("Trained on: {provenance}", provenance = provenance)).color(t.text_dim)).wrap(),
        );
    }
    if kind == "draft" {
        ui.add_space(2.0);
        ui.label(RichText::new(crate::i18n::tr("{app} does not know this model, so it assumed:")).color(t.text_label));
        for a in info["assumptions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            ui.add(egui::Label::new(RichText::new(format!("•  {a}")).font(t.font(12.0)).color(t.text_dim)).wrap());
        }
    }
    if let Some(url) = m.field("source").as_str().or(m.field("licence").field("url").as_str()) {
        let r = ui.link("Open the model's page");
        register(ui.ctx(), "faceModel:page", r.rect);
        if r.clicked() {
            open_page(app, url);
        }
    }
    ui.add_space(4.0);
    check(ui, "faceModel.accept", accepted, "I have read these terms and accept them for my own use");
    let closing = if download {
        "Nothing is fetched until you accept. The model is kept on this computer only; {app} never uploads or shares it."
    } else {
        "The model is kept on this computer only. {app} never uploads or shares it."
    };
    ui.label(RichText::new(crate::i18n::tr(closing)).font(t.font(11.5)).color(t.text_dim));
}

pub fn open_download_dialog(app: &mut LccApp, m: &Value) {
    let info = json!({
        "kind": "known",
        "fileName": m["id"],
        "sizeBytes": m["sizeBytes"],
        "model": m,
        "alreadyInstalled": false,
        "download": m["id"],
        "host": m["downloadHost"],
        "assumptions": [],
        "reason": null,
    });
    app.ui.dialog = Some(crate::state::Dialog::FaceModel { path: String::new(), info, accepted: false });
}

pub fn offer_detector(app: &mut LccApp) {
    if lcc_engine::segment::Segmenter::AVAILABLE && !app.session.segmenter.open_model_installed("face") {
        app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "ai".into() });
    }
}

pub fn open_dialog(app: &mut LccApp, path: &str) -> Result<Value, String> {
    let info = app.run("faces.models.inspect", json!({"path": path}))?;
    app.ui.dialog = Some(crate::state::Dialog::FaceModel { path: path.to_string(), info, accepted: false });
    Ok(Value::Null)
}

pub fn install(app: &mut LccApp, path: &str, info: &Value, accepted: bool) -> Result<Value, String> {
    if !accepted {
        return Err("Tick the box to accept the model's terms first".into());
    }
    app.caches.faces_epoch += 1;
    let back_to_settings = |app: &mut LccApp| app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "ai".into() });
    if let Some(id) = info["download"].as_str() {
        let r = app.run("faces.models.download", json!({"id": id, "acknowledged": true}));
        if r.is_ok() {
            app.caches.faces_dl_watch.push(id.to_string());
            back_to_settings(app);
        }
        return r;
    }
    let r = app.run("faces.models.install", json!({"path": path, "acknowledged": true}));
    if let Ok(v) = &r {
        let name = v.field("installed").field("name").as_str().unwrap_or("The model");
        app.ui.status = if v.field("installed").field("role") == "detector" {
            format!("{name} is installed")
        } else {
            crate::i18n::tr_format!("{name} is installed and chosen: switch on Recognise faces to start", name = name)
        };
        back_to_settings(app);
    }
    r
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hint {
    pub suggestion: Option<(String, f32)>,
    pub candidates: Vec<(String, f32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hints {
    pub by_index: std::collections::HashMap<usize, Hint>,
}

pub fn hints_for(app: &mut LccApp, photo: u64) -> Option<std::sync::Arc<Hints>> {
    let (rev, indexed) = (app.session.catalog.revision, app.caches.faces_indexed);
    if let Some((p, r, i, h)) = &app.caches.face_hints
        && (*p, *r, *i) == (photo, rev, indexed)
    {
        return Some(h.clone());
    }
    let answer = app.session.execute("faces.suggest", &json!({"ids": [photo], "budgetMs": 0})).ok()?;
    let pair = |v: &Value| Some((v["name"].as_str()?.to_string(), v["score"].as_f64()? as f32));
    let mut hints = Hints::default();
    for f in answer.field("photos")[0].field("faces").as_array().into_iter().flatten() {
        let Some(index) = f["index"].as_u64().and_then(|i| usize::try_from(i).ok()) else { continue };
        hints.by_index.insert(
            index,
            Hint { suggestion: pair(&f["suggestion"]), candidates: f["candidates"].as_array().into_iter().flatten().filter_map(pair).collect() },
        );
    }
    let hints = std::sync::Arc::new(hints);
    app.caches.face_hints = Some((photo, rev, indexed, hints.clone()));
    Some(hints)
}

pub enum Editor {
    Open,
    Submit(String),
    Cancel,
    Setup,
}

pub fn name_editor(
    ctx: &egui::Context,
    at: egui::Pos2,
    edit: &mut crate::state::NameEdit,
    candidates: &[(String, f32)],
    people: &[String],
    setup: Setup,
) -> Editor {
    let t = Tokens::get(ctx);
    let mut outcome = Editor::Open;
    let opening = edit.fresh;
    let shown = egui::Area::new(egui::Id::new("face-name-editor")).order(egui::Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_min_width(230.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut edit.text).hint_text(crate::i18n::tr("Name")).desired_width(super::settings::combo_w(ui, 220.0)),
            );
            register(ui.ctx(), "field:faceName", r.rect);
            if edit.fresh {
                r.request_focus();
                edit.fresh = false;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                outcome = Editor::Submit(edit.text.trim().to_string());
            }
            let typed = edit.text.trim().to_lowercase();
            let mut offered: Vec<(String, Option<f32>)> = candidates.iter().take(3).map(|(n, s)| (n.clone(), Some(*s))).collect();
            if !typed.is_empty() {
                for p in people.iter().filter(|p| p.to_lowercase().starts_with(&typed)) {
                    if offered.len() >= 7 {
                        break;
                    }
                    if !offered.iter().any(|(n, _)| n.eq_ignore_ascii_case(p)) {
                        offered.push((p.clone(), None));
                    }
                }
            }
            for (name, score) in offered {
                let label = match score {
                    Some(s) => format!("{name}   {:.0}%", (s * 100.0).max(0.0)),
                    None => name.clone(),
                };
                let b = ui.add(egui::Button::new(RichText::new(label).color(t.text_label)).frame(false).min_size(egui::vec2(220.0, 0.0)));
                register(ui.ctx(), format!("faceName:pick:{name}"), b.rect);
                if b.clicked() {
                    outcome = Editor::Submit(name);
                }
            }
            if let Some(label) = setup.short() {
                let b = ui.add(egui::Button::new(RichText::new(label).font(t.font(12.0)).color(t.accent)).frame(false));
                register(ui.ctx(), "faces:setup", b.rect);
                if b.clicked() {
                    outcome = Editor::Setup;
                }
            }
            ui.label(RichText::new(crate::i18n::tr("Enter to confirm, Esc to cancel")).font(t.font(11.0)).color(t.text_dim));
        });
    });
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        outcome = Editor::Cancel;
    }
    let pressed_outside =
        ctx.input(|i| i.pointer.any_pressed()) && ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| !shown.response.rect.contains(p));
    if !opening && (pressed_outside || crate::popup_guard::ended_edit(ctx)) {
        outcome = Editor::Cancel;
    }
    outcome
}

pub fn pump(app: &mut LccApp, ctx: &egui::Context) {
    watch_downloads(app, ctx);
    let now = ctx.input(|i| i.time);
    let (working, moving) = ctx.input(|i| {
        let key_or_scroll = i.events.iter().any(|e| matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::MouseWheel { .. }));
        (i.pointer.any_down() || key_or_scroll, i.pointer.is_moving())
    });
    if working {
        app.caches.last_input = now;
    }
    if moving || working {
        app.caches.last_move = now;
    }
    if now < app.caches.faces_next_pump {
        return;
    }
    let (pace, in_front) = scan_pace(app, ctx, now);
    app.caches.faces_pace = pace;
    app.caches.faces_in_front = in_front;
    let Ok(v) = app.session.execute("faces.pump", &json!({"pace": pace})) else { return };
    app.caches.faces_active = v.field("active") == true;
    app.caches.faces_indexed = v.field("indexedFaces").as_u64().unwrap_or(0);
    app.caches.faces_pending = v.field("pendingPhotos").as_u64().unwrap_or(0);
    let maintenance = v.field("maintenance");
    if maintenance.field("state").as_str() == Some("complete")
        && let (Some(trained), Some(people)) = (maintenance.field("trainedFaces").as_u64(), maintenance.field("peopleUpdated").as_u64())
    {
        let task_id = maintenance.field("taskId").as_u64();
        if task_id != app.caches.faces_maintenance_notified {
            app.caches.faces_maintenance_notified = task_id;
            app.caches.faces_epoch = app.caches.faces_epoch.wrapping_add(1);
            app.caches.person_page = None;
            app.caches.unnamed = None;
            app.caches.face_hints = None;
            app.toast(
                ctx,
                crate::i18n::tr_format!("Trained prototypes from {faces} confirmed faces across {people} people.", faces = trained, people = people),
            );
        }
    }
    // training that wasn't done or saved is said once, in the engine's words
    if let Some(why) = maintenance.field("problem").as_str() {
        let task_id = maintenance.field("taskId").as_u64();
        if task_id != app.caches.faces_maintenance_notified {
            app.caches.faces_maintenance_notified = task_id;
            app.toast_error(ctx, why.to_string());
        }
    } else if maintenance.field("state").as_str() == Some("complete") && maintenance.field("trainedFaces").as_u64().is_none() {
        // a scan's summary, once (issue #2030): how many photos were scanned and how many were left out
        let task_id = maintenance.field("taskId").as_u64();
        if task_id.is_some() && task_id != app.caches.faces_maintenance_notified {
            app.caches.faces_maintenance_notified = task_id;
            app.toast(ctx, scan_summary(maintenance));
        }
    }
    app.caches.faces_peak = v.field("peak").as_u64().unwrap_or(0);
    let busy = app.caches.faces_active && (app.caches.faces_pending > 0 || v.field("inFlight").as_u64().unwrap_or(0) > 0);
    let wait = match (busy, app.caches.faces_active) {
        (true, _) => Some(0.05),
        (false, true) => Some(5.0),
        (false, false) => None,
    };
    app.caches.faces_next_pump = now
        + if busy {
            0.05
        } else if app.caches.faces_active {
            1.0
        } else {
            0.0
        };
    if let Some(secs) = wait {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(secs));
    }
}

/// What a finished Face Maintenance scan did: photos scanned, skipped as already scanned, and left out by the quick look.
pub(crate) fn scan_summary(status: &Value) -> String {
    let n = |key: &str| status.field(key).as_u64().unwrap_or(0);
    crate::i18n::tr_format!(
        "Face scan finished: {scanned} photos scanned, {skipped} skipped as already scanned, {unlikely} with no likely faces.",
        scanned = n("scanned"),
        skipped = n("skipped"),
        unlikely = n("unlikely")
    )
}

fn due(rows: &[Value], watched: Vec<String>) -> (Vec<String>, Vec<String>) {
    let (mut installed, mut keep) = (Vec::new(), Vec::new());
    for id in watched {
        match rows.iter().find(|r| r["id"] == id.as_str()).and_then(|r| r["state"].as_str()) {
            Some("running" | "done") => keep.push(id),
            Some("installed") => installed.push(id),
            _ => {}
        }
    }
    (installed, keep)
}

fn watch_downloads(app: &mut LccApp, ctx: &egui::Context) {
    if app.caches.faces_dl_watch.is_empty() {
        return;
    }
    let Ok(v) = app.session.execute("faces.models.downloads", &json!({})) else {
        app.caches.faces_dl_watch.clear();
        return;
    };
    let rows: Vec<Value> = v.field("downloads").as_array().cloned().unwrap_or_default();
    let (installed, keep) = due(&rows, std::mem::take(&mut app.caches.faces_dl_watch));
    app.caches.faces_dl_watch = keep;
    for id in installed {
        let name = app
            .session
            .execute("faces.models.list", &json!({}))
            .ok()
            .and_then(|l| {
                l.field("models")
                    .as_array()
                    .and_then(|a| a.iter().find(|m| m.field("id") == id.as_str()).and_then(|m| m.field("name").as_str().map(str::to_string)))
            })
            .unwrap_or_else(|| id.clone());
        let _ = app.session.execute("faces.models.downloadCancel", &json!({"id": id}));
        app.caches.faces_epoch += 1;
        let detector = app.session.execute("faces.models.list", &json!({})).ok().is_some_and(|l| {
            l.field("models").as_array().is_some_and(|a| a.iter().any(|m| m.field("id") == id.as_str() && m.field("role") == "detector"))
        });
        let text = if detector {
            format!("{name} is installed")
        } else {
            crate::i18n::tr_format!("{name} is installed and chosen: switch on Recognise faces to start", name = name)
        };
        app.ui.status = text.clone();
        app.toast(ctx, text);
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(120));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scan_works_hard_only_when_nobody_is_in_the_way() {
        assert_eq!(pace_for(true, false, 0.1, 0.1, true), "pause", "dragging a slider: nothing new, even if watching");
        assert_eq!(pace_for(true, false, 2.0, 0.2, false), "light", "the pointer is moving: one photo at a time");
        assert_eq!(pace_for(true, false, 5.0, 2.9, true), "light");
        assert_eq!(pace_for(true, false, 5.0, 4.0, false), "normal", "idle for a few seconds: half the machine");
        assert_eq!(pace_for(true, false, 60.0, 60.0, true), "full", "idle and looking at the progress: most of it");
        assert_eq!([pace_for(true, true, 0.0, 0.0, true), pace_for(false, true, 99.0, 99.0, true)], ["light", "light"]);
        assert_eq!([pace_for(false, false, 0.0, 0.0, true), pace_for(false, false, 99.0, 99.0, false)], ["normal", "normal"]);
    }

    fn row(id: &str, state: &str) -> Value {
        json!({"id": id, "state": state})
    }

    #[test]
    fn an_installed_download_is_announced_once_and_the_rest_are_followed() {
        let rows = vec![row("a", "running"), row("b", "done"), row("c", "installed"), row("d", "failed"), row("e", "cancelled")];
        let watched = ["a", "b", "c", "d", "e", "gone"].map(String::from).to_vec();
        let (installed, keep) = due(&rows, watched);
        assert_eq!(installed, ["c"]);
        assert_eq!(keep, ["a", "b"]);
        assert_eq!(due(&[], vec!["x".into()]), (vec![], vec![]));
    }
}
