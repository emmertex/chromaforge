//! Sending to a paid generative fill service: the person's press, and nothing else.
//!
//! Every Generate, Remove, Fill Edges and Retry plans first. A plan is sent either at once, for the
//! plain case the panel's line already described (one area, one request, a known price, a service
//! used before) and only when the press was a real pointer click, or from the Send dialog, whose
//! button shows after what goes out and arms a moment after it opens. Input from the control channel
//! or a script, and control requests, can do neither.

use std::time::Duration;

use egui::RichText;
use lcc_engine::genfill_send::{PlanView, Wanted, send_by_user};
use serde_json::Value;
use web_time::Instant;

use crate::LccApp;
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::{FollowFocus as _, register, text_button};

/// How long after the dialog opens, or after anything that was not the person, nothing can be sent.
pub(crate) const ARM: Duration = Duration::from_millis(500);

/// The press that may send without the dialog: what was asked and what was shown, as of the click.
pub(crate) struct Token {
    wanted: Wanted,
    requests: u64,
    usd: f64,
    key_hint: String,
    basis: u64,
    at: Instant,
}

/// Where sending stands in the interface. Not part of [`crate::state::UiState`], which scripts set.
#[derive(Default)]
pub(crate) struct SendUi {
    /// When something other than the person last acted.
    outside: Option<Instant>,
    token: Option<Token>,
    /// A plan waiting for its dialog (another dialog is open).
    to_show: Option<String>,
    /// The plan whose dialog is open.
    open: Option<String>,
    /// When the open dialog was first drawn.
    opened: Option<Instant>,
    pictures: Option<(String, Vec<(egui::TextureHandle, [usize; 2])>)>,
}

/// Something other than the person acted: a script's input, a control request, a control surface.
pub(crate) fn outside(app: &mut LccApp) {
    app.send_ui.outside = Some(Instant::now());
}

/// The token for a press on a panel button, if this press may send at once: a pointer click of the person's own, away
/// from any script's input, with one area, one request and a price shown beside the button (`plan`, as `genfill.plan`
/// answered it).
pub(crate) fn token(app: &LccApp, click: &egui::Response, wanted: &Wanted, plan: &Value, key_hint: &str) -> Option<Token> {
    let quiet = app.send_ui.outside.is_none_or(|t| t.elapsed() >= ARM);
    if !click.clicked_by(egui::PointerButton::Primary) || app.synthetic_frame || !quiet {
        return None;
    }
    let requests = plan.get("requests").and_then(Value::as_u64).filter(|n| *n == 1)?;
    plan.get("areas").and_then(Value::as_u64).filter(|n| *n == 1)?;
    let usd = plan.get("usdTotal").and_then(Value::as_f64)?;
    let basis = app.session.genfill_basis(wanted)?;
    Some(Token { wanted: wanted.clone(), requests, usd, key_hint: key_hint.to_string(), basis, at: Instant::now() })
}

impl Token {
    /// Whether the plan that arrived is what the click was for.
    fn holds(&self, app: &LccApp, view: &PlanView) -> bool {
        let t = &view.totals;
        !view.edges
            && view.photo == self.wanted.photo
            && view.provider == self.wanted.provider
            && view.variations == self.wanted.results()
            && (t.areas, u64::from(t.requests), t.left_out) == (1, self.requests, 0)
            && t.usd() == Some(self.usd)
            && view.key_hint == self.key_hint
            && view.open == 0
            && view.maybe_billed == 0
            && view.restorable.is_empty()
            && view.skipped.is_empty()
            && app.session.genfill.consented(&view.provider)
            && app.session.genfill_basis(&self.wanted) == Some(self.basis)
            && app.send_ui.outside.is_none_or(|o| o < self.at)
    }
}

/// Report a send that could not be planned or started, and keep it for the Remove panel.
fn failed(app: &mut LccApp, ctx: &egui::Context, e: String) {
    app.session.genfill.last = Some(Err(e.clone()));
    app.toast_error(ctx, crate::i18n::tr_format!("Generative Fill failed: {e}", e = e));
}

/// Plan `wanted`. With a `token` the plan is sent when it arrives, if it is what the click was for; else the dialog
/// opens. Nothing is sent by this.
pub(crate) fn plan(app: &mut LccApp, ctx: &egui::Context, wanted: Wanted, token: Option<Token>) {
    app.session.genfill.last = None;
    app.send_ui.token = None;
    app.send_ui.to_show = None;
    match app.session.genfill_plan_start(wanted) {
        Ok(()) if app.session.genfill_planning() => app.send_ui.token = token,
        // what was already made for these areas is being fetched instead: nothing to press, nothing sent
        Ok(()) => app.toast(ctx, crate::i18n::tr("Fetching results the service already has. Nothing is sent.")),
        Err(e) => failed(app, ctx, e),
    }
    ctx.request_repaint();
}

/// Stop planning.
pub(crate) fn stop_planning(app: &mut LccApp) {
    app.send_ui.token = None;
    app.send_ui.to_show = None;
    app.session.genfill_plan_drop();
}

/// Take a plan that arrived, and drop one whose dialog was closed. The app calls it every frame.
pub(crate) fn frame(app: &mut LccApp, ctx: &egui::Context) {
    if let Some(id) = app.send_ui.open.clone()
        && !matches!(&app.ui.dialog, Some(Dialog::GenfillSend { plan }) if *plan == id)
    {
        if app.session.genfill_plan_view().is_some_and(|v| v.id == id) {
            app.session.genfill_plan_drop();
        }
        app.send_ui.open = None;
        app.send_ui.opened = None;
        app.send_ui.pictures = None;
    }
    if app.session.genfill_planning() {
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    match app.session.genfill_plan_poll() {
        Some(Ok(())) => arrived(app, ctx),
        Some(Err(e)) => {
            app.send_ui.token = None;
            failed(app, ctx, e);
        }
        None => {}
    }
    if app.ui.dialog.is_none()
        && let Some(plan) = app.send_ui.to_show.take()
    {
        app.send_ui.open = Some(plan.clone());
        app.send_ui.opened = None;
        app.ui.dialog = Some(Dialog::GenfillSend { plan });
        ctx.request_repaint();
    }
}

fn arrived(app: &mut LccApp, ctx: &egui::Context) {
    let Some(view) = app.session.genfill_plan_view() else { return };
    let token = app.send_ui.token.take();
    if token.is_some_and(|t| t.holds(app, &view)) {
        if let Err(e) = send_by_user(&mut app.session, &view.id) {
            app.session.genfill_plan_drop();
            failed(app, ctx, e);
        }
    } else {
        app.send_ui.to_show = Some(view.id);
    }
    ctx.request_repaint();
}

fn pictures(app: &mut LccApp, ui: &mut egui::Ui, view: &PlanView) {
    if app.send_ui.pictures.as_ref().is_none_or(|(id, _)| *id != view.id) {
        let mut list = Vec::new();
        for i in 0..view.pictures {
            let Some((w, h, rgb, mask)) = app.session.genfill_plan_picture(i) else { continue };
            if w.checked_mul(h) != Some(mask.len()) || mask.len().checked_mul(3) != Some(rgb.len()) {
                continue;
            }
            // what will be filled is tinted blue; everything else is exactly what is sent
            let rgba: Vec<u8> = rgb
                .as_chunks::<3>()
                .0
                .iter()
                .zip(mask)
                .flat_map(|(c, m)| {
                    if *m > 0 {
                        let tint = |v: u8, to: u16| u8::try_from((u16::from(v) * 3 + to) / 4).unwrap_or(u8::MAX);
                        [tint(c[0], 60), tint(c[1], 140), tint(c[2], 255), 255]
                    } else {
                        [c[0], c[1], c[2], 255]
                    }
                })
                .collect();
            let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            list.push((ui.ctx().load_texture(format!("genfill-send-{i}"), img, egui::TextureOptions::LINEAR), [w, h]));
        }
        app.send_ui.pictures = Some((view.id.clone(), list));
    }
    let Some((_, list)) = &app.send_ui.pictures else { return };
    let max = if list.len() > 1 { egui::vec2(160.0, 120.0) } else { egui::vec2(ui.available_width().min(340.0), 200.0) };
    egui::ScrollArea::vertical().id_salt("genfill-send-pictures").max_height(250.0).show_following(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (i, (tex, [w, h])) in list.iter().enumerate() {
                let k = (max.x / (*w).max(1) as f32).min(max.y / (*h).max(1) as f32).min(1.0);
                let r = ui.add(egui::Image::new((tex.id(), egui::vec2(*w as f32 * k, *h as f32 * k))).corner_radius(3.0));
                register(ui.ctx(), format!("genfill:sendPicture-{i}"), r.rect);
            }
        });
    });
}

/// The price of a planned send, in words.
fn price_line(view: &PlanView, name: &str) -> String {
    match view.totals.usd() {
        Some(usd) if view.totals.up_to => {
            crate::i18n::tr_format!("Up to ${usd}, billed to your {name} account.", usd = format!("{usd:.2}"), name = name)
        }
        Some(usd) => crate::i18n::tr_format!("About ${usd}, billed to your {name} account.", usd = format!("{usd:.2}"), name = name),
        None => crate::i18n::tr_format!("Price unknown, billed to your {name} account.", name = name),
    }
}

/// A small line of the Send dialog.
fn line(ui: &mut egui::Ui, s: String) {
    let colour = Tokens::get(ui.ctx()).text_label;
    ui.add(egui::Label::new(RichText::new(s).size(11.0).color(colour)).wrap());
}

/// What is sent: in the open while the terms are being accepted, under Details afterwards.
fn sent_line() -> String {
    crate::i18n::tr(
        "Sent: the pictures above, the outline of what to fill and the prompt, never the photo's metadata. A small or tightly cropped photo, a large painted area or Fill Edges can send all of the visible photo.",
    )
    .to_string()
}

/// The Send dialog's foot, which stays in view however short the window is: while the terms are being accepted, what is
/// sent and that Send accepts them; then the price, and Send, which the dialog keeps apart from its own buttons.
pub(crate) fn footer(app: &mut LccApp, ui: &mut egui::Ui, plan: &str) {
    let Some(view) = app.session.genfill_plan_view().filter(|v| v.id == plan) else { return };
    // (a service that is no longer listed has nothing said about it above: nothing to send by)
    let list = super::genfill::providers(app);
    let Some(p) = list.iter().find(|p| p.get("id").and_then(Value::as_str) == Some(view.provider.as_str())) else { return };
    let name = super::genfill::short_name(p);
    if !app.session.genfill.consented(&view.provider) {
        line(ui, sent_line());
        line(ui, crate::i18n::tr("Pressing Send accepts the service's terms; withdraw it any time in Settings → Generative Fill.").to_string());
    }
    let colour = Tokens::get(ui.ctx()).text;
    let r = ui.add(egui::Label::new(RichText::new(price_line(&view, &name)).color(colour)).wrap());
    register(ui.ctx(), "genfill:sendPrice", r.rect);
    send_button(app, ui, &view);
    ui.add_space(4.0);
}

/// The Send dialog's body: what goes out, where, and what it costs. Its Send button is in [`footer`].
pub(crate) fn body(app: &mut LccApp, ui: &mut egui::Ui, plan: &str) {
    let t = Tokens::get(ui.ctx());
    let Some(view) = app.session.genfill_plan_view().filter(|v| v.id == plan) else {
        ui.label(RichText::new(crate::i18n::tr("This send is not waiting any more: choose it again.")).color(t.text));
        return;
    };
    let list = super::genfill::providers(app);
    let Some(p) = list.iter().find(|p| p.get("id").and_then(Value::as_str) == Some(view.provider.as_str())).cloned() else { return };
    let name = super::genfill::short_name(&p);
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let policy = p.get("policy").cloned().unwrap_or_default();
    pictures(app, ui, &view);
    let what = if view.edges {
        crate::i18n::tr_format!("Sends a reduced copy of the visible part of your photo to {name}.", name = name)
    } else {
        crate::i18n::tr_format!("Areas that will be sent from this photo to {name}: {areas}.", name = name, areas = view.totals.areas)
    };
    ui.label(RichText::new(what).color(t.text));
    ui.add(
        egui::Label::new(
            RichText::new(crate::i18n::tr(
                "Your retouching and crop are applied to what is sent. Tone, masks and local blur are not: something hidden only by darkening or blurring shows.",
            ))
            .size(11.0)
            .color(t.text_label),
        )
        .wrap(),
    );
    let prompt = match (view.erase, view.edges) {
        // (Fill Edges takes no prompt and erases nothing)
        (true, true) => None,
        (true, false) => Some(crate::i18n::tr("No prompt: the area is erased.").to_string()),
        (false, _) => Some(crate::i18n::tr_format!("Prompt: {p}", p = view.prompt)),
    };
    if let Some(prompt) = prompt {
        ui.add(egui::Label::new(RichText::new(prompt).color(t.text_label)).wrap());
    }
    line(ui, crate::i18n::tr_format!("Server: {host} · model: {models}", host = view.host, models = view.models.join(", ")));
    line(
        ui,
        if view.key_from_env {
            crate::i18n::tr_format!("Account: key ending {hint}, from the environment variable", hint = view.key_hint)
        } else {
            crate::i18n::tr_format!("Account: key ending {hint}, from Settings", hint = view.key_hint)
        },
    );
    ui.label(RichText::new(crate::i18n::tr_format!("Requests: {n}", n = view.totals.requests)).color(t.text_label));
    let caution = |ui: &mut egui::Ui, s: String| {
        ui.add(egui::Label::new(RichText::new(s).size(11.0).color(t.caution)).wrap());
    };
    if view.mock {
        caution(ui, crate::i18n::tr("It goes to a mock server set for testing, not to the service.").to_string());
    }
    if view.totals.left_out > 0 {
        caution(ui, crate::i18n::tr_format!("Too much for one send: areas left for another one: {n}.", n = view.totals.left_out));
    }
    for why in &view.skipped {
        caution(ui, crate::i18n::tr_format!("Left out: {why}", why = why));
    }
    if view.scale < 0.95 {
        caution(
            ui,
            crate::i18n::tr_format!(
                "The area is larger than {name} takes at full resolution: it will be softer than the rest of the photo ({}%).",
                format!("{:.0}", view.scale * 100.0),
                name = name
            ),
        );
    }
    if view.maybe_billed > 0 {
        caution(ui, crate::i18n::tr_format!("An earlier request got no result and may already have been billed: {n}.", n = view.maybe_billed));
    }
    if view.open > 0 {
        line(ui, crate::i18n::tr_format!("Fills of this photo still on record, listed in the Remove panel: {n}.", n = view.open));
    }
    if !view.restorable.is_empty() {
        line(ui, crate::i18n::tr("A fill made earlier for this area can be restored without paying:").to_string());
        for id in view.restorable.iter().take(4) {
            if text_button(ui, &format!("genfillSendRestore-{id}"), crate::i18n::tr("Restore"), false).clicked() {
                match app.run("spot.restoreGenerated", serde_json::json!({"id": id})) {
                    Ok(_) => app.close_dialog = true,
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
        }
    }
    // a service that may train, or does not say, has its caveat in the open; only a plain "no" puts it under Details
    let may_train = policy.get("trainsByDefault") != Some(&Value::Bool(false));
    let caveat = crate::i18n::tr(&text(&p, "caveat")).to_string();
    if may_train && !caveat.is_empty() {
        caution(ui, caveat.clone());
    }
    let accepting = !app.session.genfill.consented(&view.provider);
    egui::CollapsingHeader::new(crate::i18n::tr("Details")).id_salt("genfill-send-details").default_open(false).show(ui, |ui| {
        if !accepting {
            line(ui, sent_line());
        }
        line(ui, crate::i18n::tr(&text(&policy, "summary")).to_string());
        let provenance = text(&policy, "provenance");
        if !provenance.is_empty() {
            line(ui, crate::i18n::tr(&provenance).to_string());
        }
        line(
            ui,
            crate::i18n::tr(
                "{app} keeps only the pixels of the area you fill: provenance metadata such as C2PA does not reach your photo or its exports. A watermark hidden in the pixels may.",
            )
            .to_string(),
        );
        if !may_train && !caveat.is_empty() {
            line(ui, caveat.clone());
        }
        let r = ui.link(crate::i18n::tr_format!("Read {name}'s policy", name = name));
        register(ui.ctx(), "link:genfillPolicy", r.rect);
        if r.clicked() {
            let _ = crate::links::open(app, &text(&policy, "url"));
        }
    });
}

fn send_button(app: &mut LccApp, ui: &mut egui::Ui, view: &PlanView) {
    let now = Instant::now();
    let opened = *app.send_ui.opened.get_or_insert(now);
    let since = app.send_ui.outside.map_or(opened, |o| o.max(opened));
    let wait = ARM.saturating_sub(now.saturating_duration_since(since));
    let armed = wait.is_zero();
    ui.add_space(4.0);
    let r = ui.add_enabled_ui(armed, |ui| text_button(ui, "genfillSend", crate::i18n::tr("Send"), false)).inner;
    if !armed {
        // nothing a script tabbed to stays focused for the person's next key
        ui.ctx().memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        ui.ctx().request_repaint_after(wait);
        return;
    }
    if r.clicked() && !app.synthetic_frame {
        app.close_dialog = true;
        if let Err(e) = send_by_user(&mut app.session, &view.id) {
            app.session.genfill_plan_drop();
            failed(app, ui.ctx(), e);
        }
    }
}
