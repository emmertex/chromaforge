use serde_json::{Value, json};

use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::theme::Tokens;
use crate::widgets::register;

pub struct Indexer {
    pub key: &'static str,
    pub pause: &'static str,
    pub resume: &'static str,
    pub clear: &'static str,
    pub restart: &'static str,
    pub clear_question: &'static str,
    pub restart_question: &'static str,
}

pub fn state_text(state: &str) -> &'static str {
    match state {
        "off" => "Off",
        "paused" => "Paused",
        "indexing" => "Indexing",
        "complete" => "Complete",
        _ => "Not started",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asking {
    Clear,
    Restart,
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, ix: &Indexer, status: &Value) -> bool {
    let state = status["state"].as_str().unwrap_or("idle");
    let (done, total) = (status["done"].as_u64().unwrap_or(0), status["total"].as_u64().unwrap_or(0));
    let paused = status["paused"].as_bool() == Some(true);
    super::settings::row(ui, t, "Status", |ui| {
        // (with a problem said below, an idle index isn't "not started": only the count is shown)
        let stopped = status["problem"].is_string() && state == "idle";
        let mut text = if stopped { String::new() } else { tr(state_text(state)).to_string() };
        if total > 0 && state != "off" {
            if !text.is_empty() {
                text += " · ";
            }
            text += &tr_format!("{done} of {total} photos", done = done.min(total), total = total);
        }
        let r = ui.label(egui::RichText::new(text).color(t.text));
        register(ui.ctx(), format!("{}:status", ix.key), r.rect);
    });
    // (why the index can't hold the library, in the engine's words)
    if let Some(problem) = status["problem"].as_str() {
        let r = ui.add(egui::Label::new(egui::RichText::new(problem).font(t.font(11.5)).color(t.caution)).wrap());
        register(ui.ctx(), format!("{}:problem", ix.key), r.rect);
    }
    if total > 0 && matches!(state, "indexing" | "paused") {
        let fraction = (done.min(total) as f64 / total as f64) as f32;
        crate::progress::Progress::new(Some(fraction)).widget(format!("{}:progress", ix.key)).dimmed(paused).show(ui);
    }
    let ask_id = egui::Id::new(("index-controls-asking", ix.key));
    let mut asking: Option<Asking> = ui.data(|d| d.get_temp(ask_id)).flatten();
    let mut ran = false;
    let mut run = |app: &mut LccApp, ui: &egui::Ui, cmd: &str| {
        if let Err(e) = app.run(cmd, json!({})) {
            app.toast_error(ui.ctx(), e);
        }
        ran = true;
    };
    ui.horizontal_wrapped(|ui| {
        let off = state == "off";
        if paused {
            if crate::button::Button::new("Resume").small().enabled(!off).widget(format!("button:{}Resume", ix.key)).show(ui).clicked() {
                run(app, ui, ix.resume);
            }
        } else if crate::button::Button::new("Pause").small().enabled(!off).widget(format!("button:{}Pause", ix.key)).show(ui).clicked() {
            run(app, ui, ix.pause);
        }
        if crate::button::Button::new("Clear…").small().widget(format!("button:{}Clear", ix.key)).show(ui).clicked() {
            asking = Some(Asking::Clear);
        }
        if crate::button::Button::new("Restart…").small().enabled(!off).widget(format!("button:{}Restart", ix.key)).show(ui).clicked() {
            asking = Some(Asking::Restart);
        }
    });
    if let Some(what) = asking {
        let (question, button, cmd, id) = match what {
            Asking::Clear => (ix.clear_question, "Clear", ix.clear, "ClearConfirm"),
            Asking::Restart => (ix.restart_question, "Restart", ix.restart, "RestartConfirm"),
        };
        ui.add(egui::Label::new(egui::RichText::new(tr(question)).font(t.font(11.5)).color(t.caution)).wrap());
        ui.horizontal(|ui| {
            if crate::button::Button::new(button).small().danger().widget(format!("button:{}{id}", ix.key)).show(ui).clicked() {
                run(app, ui, cmd);
                asking = None;
            }
            if crate::button::Button::new("Cancel").small().widget(format!("button:{}ConfirmCancel", ix.key)).show(ui).clicked() {
                asking = None;
            }
        });
    }
    ui.data_mut(|d| d.insert_temp(ask_id, asking));
    ran
}
