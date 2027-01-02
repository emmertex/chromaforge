//! Window regions and panels.

pub mod activity;
pub mod ai_models;
pub mod alternatives;
pub mod bottombar;
pub mod bottombar_dense;
pub mod cells;
pub mod chips;
pub mod classic;
pub mod collections;
pub mod compare;
#[cfg(not(target_arch = "wasm32"))]
pub mod connections;
pub mod controls;
pub mod crop_overlay;
pub mod denoise;
pub mod detail;
pub mod dialogs;
pub mod edit;
pub mod empty_library;
pub mod export_metadata;
pub mod face_preview;
pub mod faces;
pub mod film;
pub mod film_filter;
pub mod filterbar;
pub mod folders;
pub(crate) mod footer_table;
pub mod genfill;
pub(crate) mod genfill_send;
pub mod grid;
pub mod grid_look;
pub mod grid_zoom;
pub mod histogram;
pub mod index_controls;
pub mod keymap;
pub mod keyword_list;
pub mod keywording;
pub mod layout_overlay;
pub mod left;
pub mod lens_blur;
pub mod levels;
pub mod lib_form;
pub mod library_problem;
pub mod manager_table;
#[cfg(not(target_arch = "wasm32"))]
pub mod marketplace;
pub(crate) mod survey_ahead;
pub mod survey_zoom;

pub mod look_rows;
pub mod mask_effects;
pub mod mask_look;
pub mod mask_pickers;
pub mod mask_recolor;
pub mod masking;
pub mod metadata;
pub mod ml_models;
pub mod navigator;
pub mod notices;
pub mod notifications;
pub mod pane_size;
pub mod path_tool;
#[cfg(not(target_arch = "wasm32"))]
pub mod peer_sync;
pub mod people;
pub mod person;
pub mod plugin_filters;
#[cfg(not(target_arch = "wasm32"))]
pub mod plugin_icon;
#[cfg(not(target_arch = "wasm32"))]
pub mod plugins;
pub mod presets;
pub mod presets_manager;
pub mod profile_manager;
pub mod profiles;
#[cfg(not(target_arch = "wasm32"))]
pub mod publish;
pub mod quick_develop;
pub mod range_pick;
pub mod retouch;
pub mod right;
pub mod rules_editor;
pub mod rules_move;
pub mod second;
pub mod second_palette;
pub mod settings;
pub mod settings_cards;
pub mod settings_develop;
pub mod settings_external;
pub mod settings_folders;
pub mod settings_profiles;
pub mod strip;
pub mod suggested;
pub mod surface_osd;
#[cfg(not(target_arch = "wasm32"))]
pub mod sync_pill;
#[cfg(not(target_arch = "wasm32"))]
pub mod tether_bar;
pub mod topbar;
pub mod unnamed;
#[cfg(not(target_arch = "wasm32"))]
pub mod update;
pub mod witchcraft;
pub mod zoom_control;

use egui::{Align2, Rect, pos2, vec2};

use crate::LccApp;
use crate::theme::Tokens;

/// A drag of a side column's inner edge: the width it asks for (within the limits and leaving the photo area), and
/// whether Shift was held while the other column is shown too (then [`crate::UiState::set_side_width`] gives both
/// columns the width).
#[derive(Clone, Copy, Debug)]
pub struct SideDrag {
    pub width: f32,
    pub shift: bool,
    /// The other column is shown too, so a Shift-drag has one to mirror to.
    pub both: bool,
}

/// Show a side column of `width` (in [`crate::UiState`], which survives navigation and restarts) taking the `left` or
/// right edge of `ui`: the contents are `add`'s, in egui's panel (fixed size, no resize of its own), and the drag of its
/// inner edge is [`side_handle`]'s, drawn after the contents so a widget reaching the edge doesn't take the drag.
/// `pair` is the width both columns share when the other one is shown too ([`side_max`]). Returns the drag, if any.
pub fn side_column(
    ui: &mut egui::Ui,
    left: bool,
    id: &str,
    frame: egui::Frame,
    width: f32,
    limits: crate::state::PanelWidth,
    pair: Option<f32>,
    add: impl FnOnce(&mut egui::Ui),
) -> Option<SideDrag> {
    let mut area = ui.available_rect_before_wrap();
    let (col, max) = side_rect(&mut area, left, width, limits, pair);
    let pid = egui::Id::new(id);
    let panel = if left { egui::Panel::left(pid) } else { egui::Panel::right(pid) };
    // The contents get a child `Ui` of the panel's inner size, clipped to it: a widget row wider than the column
    // (a minimum width) is cut off at the edge, and doesn't stretch egui's frame, which would trim the excess from the
    // column's outer edge and slide it over the photo area.
    panel.frame(frame).resizable(false).exact_size(col.width()).show(ui, |ui| {
        let inner = ui.max_rect();
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
        content.set_clip_rect(inner.intersect(ui.clip_rect()));
        add(&mut content);
        ui.allocate_rect(inner, egui::Sense::hover());
    });
    side_handle(ui, col, left, id, limits, max, pair.is_some())
}

/// The widest a side column may be: with the other column shown too (`pair`: the width both share, the photo area
/// between them), the one maximum both have, whichever is cut off first: half the room the photo area's minimum
/// leaves, within `limits`. Alone, everything but the photo area's minimum, within `limits`.
pub fn side_max(room: f32, limits: crate::state::PanelWidth, pair: Option<f32>) -> f32 {
    match pair {
        Some(total) => ((total - crate::state::MIN_PHOTO_WIDTH).max(0.0) * 0.5).clamp(limits.min, limits.max),
        None => (room - crate::state::MIN_PHOTO_WIDTH).clamp(limits.min, limits.max).min(room * 0.5).max(0.0),
    }
}

/// Cut a side column of `width` (within `limits` and [`side_max`]) off `area` for a module that lays out its own sides
/// (Map, Book, Print, Web, the Import tab), taking the left or right edge. Returns the column and the widest it may be
/// dragged to ([`side_handle`]). `pair` is the width both columns share (`area`'s width before the first is cut off),
/// when the module shows the other one too: both then have the same maximum, so which is cut off first doesn't matter.
pub fn side_rect(area: &mut Rect, left: bool, width: f32, limits: crate::state::PanelWidth, pair: Option<f32>) -> (Rect, f32) {
    let max = side_max(area.width().max(0.0), limits, pair);
    let w = limits.clamp(width).min(max).min(area.width().max(0.0));
    let col = if left {
        Rect::from_min_max(area.min, pos2(area.left() + w, area.bottom()))
    } else {
        Rect::from_min_max(pos2(area.right() - w, area.top()), area.max)
    };
    if left {
        area.min.x = col.right();
    } else {
        area.max.x = col.left();
    }
    (col, max)
}

/// The drag of a side column's inner edge, `col` from [`side_rect`]: a module whose contents reach the column's inner
/// edge calls it after drawing them, so the handle is the later widget and takes the drag.
/// `both`: the module shows the other column too, so holding Shift while dragging sets both to the width.
pub fn side_handle(ui: &mut egui::Ui, col: Rect, left: bool, id: &str, limits: crate::state::PanelWidth, max: f32, both: bool) -> Option<SideDrag> {
    let edge_x = if left { col.right() } else { col.left() };
    let handle = Rect::from_min_max(pos2(edge_x - 3.0, col.top()), pos2(edge_x + 3.0, col.bottom()));
    let pid = egui::Id::new(id).with("__resize");
    let r = ui.interact(handle, pid, egui::Sense::drag());
    crate::widgets::register(ui.ctx(), format!("panel:{id}"), col);
    let name = if left { lcc_brand::msgid("Resize the left panel") } else { lcc_brand::msgid("Resize the right panel") };
    crate::widgets::screen_reader_name(ui.ctx(), pid, crate::i18n::tr(name));
    if r.hovered() || r.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        let t = Tokens::get(ui.ctx());
        ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, pid)).vline(edge_x, col.y_range(), egui::Stroke::new(2.0, t.accent));
    }
    let grow = if left { egui::Key::ArrowRight } else { egui::Key::ArrowLeft };
    if let Some((step, shift)) = crate::widgets::resize_keys(ui, &r, grow) {
        let width = (col.width() + step).clamp(limits.min, max.max(limits.min));
        return Some(SideDrag { width, shift, both });
    }
    if !r.dragged() {
        return None;
    }
    let x = ui.ctx().pointer_interact_pos()?;
    let outer = if left { x.x - col.left() } else { col.right() - x.x };
    outer.is_finite().then(|| SideDrag { width: outer.round().clamp(limits.min, max.max(limits.min)), shift: ui.input(|i| i.modifiers.shift), both })
}

/// The HUD toasts at the bottom centre of the canvas: the newest where a single toast always was, the older ones
/// stacked above it (below it during a slideshow, whose toasts sit at the top), each fading out at its own time.
pub fn toast(app: &mut LccApp, ctx: &egui::Context) {
    let now = ctx.input(|i| i.time);
    app.ui.expire_toasts(now);
    toast_action(app, ctx, now);
    if app.ui.toasts.is_empty() {
        return;
    }
    let Some(canvas) = app.canvas_rect else { return };
    let t = Tokens::get(ctx);
    let m = app.ui.settings.messages.clone();
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("toast")));
    // long messages (a save warning, the web build's notices) wrap within the canvas
    let wrap = (canvas.width() - 80.0).clamp(200.0, 720.0);
    let mut dismissed = None;
    // where each sits is the stack's to say (a slideshow's messages go to the top there, clear of its controls; the
    // pill and the message with a button share the window with them)
    let rects = crate::stack::layout(app, ctx).messages();
    let shown: Vec<_> = crate::screen_modes::messages(app, now).into_iter().cloned().collect();
    for (toast, r) in shown.iter().zip(rects) {
        let Some(r) = r else { continue };
        let fade = ((toast.until - now) / 0.25).clamp(0.0, 1.0) as f32;
        let look = crate::toast::look(&t, toast.kind, fade, &m).dense(ctx, fade);
        // a sticky message keeps room at its right for the button that dismisses it
        let button = if toast.key.is_some() { crate::toast::DISMISS_WIDTH * m.size.clamp(0.5, 2.0) as f32 } else { 0.0 };
        let galley = painter.layout(toast.text.clone(), t.font(look.font), look.text, wrap - button);
        look.paint(&painter, r);
        crate::widgets::register(ctx, format!("toast:{}", toast.kind.id()), r);
        painter.galley(pos2(r.left() + look.pad_x, r.center().y - galley.size().y / 2.0), galley, look.text);
        if let Some(key) = &toast.key {
            let b = Rect::from_center_size(pos2(r.right() - look.pad_x / 2.0 - button / 2.0, r.center().y), vec2(button, button));
            let click = egui::Area::new(egui::Id::new(("toast-dismiss", key))).order(egui::Order::Foreground).fixed_pos(b.min).show(ctx, |ui| {
                let r = ui.add_sized(b.size(), egui::Button::new(egui::RichText::new("✕").color(look.text)).frame(false));
                crate::widgets::register(ui.ctx(), format!("button:toastDismiss:{key}"), r.rect);
                r.clicked()
            });
            if click.inner {
                dismissed = Some(key.clone());
            }
        }
    }
    if let Some(key) = dismissed {
        app.ui.dismiss_toast(&key);
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(30));
}

/// The toast with a button ([`crate::state::ToastAction`]), in the toasts' look, at the bottom
/// centre of the canvas (top during a slideshow) with the others stacked past it. A click runs its
/// command once. Its height is kept for the stack (`UiState::toast_action_h`), which makes room for it.
fn toast_action(app: &mut LccApp, ctx: &egui::Context, now: f64) {
    let alone = crate::screen_modes::photo_alone(app);
    if let Some(a) = &mut app.ui.toast_action {
        // it waits for the end of the preview, however long that draws no frame, then has time to be read and pressed
        if alone {
            a.until = f64::INFINITY;
        } else if a.until.is_infinite() {
            a.until = now + crate::toast::stay_seconds(crate::ToastKind::Action, &a.text, app.ui.settings.messages.info_seconds());
        }
    }
    if alone {
        app.ui.toast_action_h = 0.0;
        return;
    }
    if app.ui.toast_action.as_ref().is_some_and(|a| a.until < now) {
        app.ui.toast_action = None;
    }
    let (Some(a), Some(canvas)) = (app.ui.toast_action.clone(), app.canvas_rect) else {
        app.ui.toast_action_h = 0.0;
        return;
    };
    let t = Tokens::get(ctx);
    let fade = ((a.until - now) / 0.25).clamp(0.0, 1.0) as f32;
    let m = app.ui.settings.messages.clone();
    let look = crate::toast::look(&t, crate::ToastKind::Action, fade, &m).dense(ctx, fade);
    let top = m.from_top(crate::slideshow_show::full_screen_playing(app));
    let gap = m.edge_gap();
    let (pivot, anchor) = if top {
        (egui::Align2::CENTER_TOP, pos2(canvas.center().x, canvas.top() + gap))
    } else {
        (egui::Align2::CENTER_BOTTOM, pos2(canvas.center().x, canvas.bottom() - gap))
    };
    let mut clicked = false;
    let shown = egui::Area::new(egui::Id::new("toast-action")).order(egui::Order::Foreground).pivot(pivot).fixed_pos(anchor).show(ctx, |ui| {
        look.frame().show(ui, |ui| {
            ui.set_max_width((canvas.width() - 80.0).clamp(200.0, 720.0));
            ui.set_min_height(look.min_height - 2.0 * look.pad_y);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&a.text).font(t.font(look.font)).color(look.text));
                ui.add_space(8.0);
                let b = match crate::look::dense(ui) {
                    Some(s) => crate::button::Button::new(&a.button)
                        .widget("button:toastAction")
                        .min_width(2.0 * s.grid.number_w)
                        .min_height(s.grid.control_h)
                        .show(ui),
                    None => {
                        let b = ui.button(egui::RichText::new(&a.button).font(t.semibold(13.0)));
                        crate::widgets::register(ui.ctx(), "button:toastAction", b.rect);
                        b
                    }
                };
                clicked = b.clicked();
            });
        })
    });
    crate::widgets::register(ctx, "toast:action", shown.response.rect);
    if clicked {
        app.ui.toast_action = None;
        // Go Back on the app's own update notice is the user's click, as the same button on the plug-in's page is. Any
        // other button, a script's `plugin.rollback` one included, runs its command (the web build has no plug-in page).
        let done = match a.command.as_str() {
            #[cfg(not(target_arch = "wasm32"))]
            "plugin.rollback" if a.users_go_back => plugins::go_back(app, &a.params),
            command => app.run(command, a.params.clone()).map(drop),
        };
        if let Err(e) = done {
            app.toast_error(ctx, e);
        }
        app.ui.toast_action_h = 0.0;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(30));
    app.ui.toast_action_h = shown.response.rect.height();
}

/// Paint a centred, dimmed message (empty states).
pub fn empty_message(ui: &egui::Ui, rect: Rect, title: &str, body: &str) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter();
    p.text(rect.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, crate::i18n::tr(title), t.semibold(18.0), t.text_label);
    p.text(rect.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, crate::i18n::tr(body), t.font(13.0), t.text_dim);
}

/// A button under an empty state's message: the command it runs, its label, and the id it is
/// registered under (`button:…`) for scripts and tests.
pub struct EmptyAction {
    pub command: &'static str,
    pub label: &'static str,
    pub widget: &'static str,
}

/// [`empty_message`] with the next step under it: a row of buttons (the first is the primary
/// one, filled with the accent) and an optional dimmed hint line below them. The block is
/// centred in `rect` as one. Returns the command of the button clicked this frame.
pub fn empty_state(ui: &mut egui::Ui, rect: Rect, title: &str, body: &str, actions: &[EmptyAction], hint: Option<&str>) -> Option<&'static str> {
    empty_state_sized(ui, rect, title, body, actions, hint, false)
}

/// [`empty_state`]; `touch` makes the buttons finger-sized and stacks them one per row, all of
/// one width (the Modern layout).
pub fn empty_state_sized(
    ui: &mut egui::Ui,
    rect: Rect,
    title: &str,
    body: &str,
    actions: &[EmptyAction],
    hint: Option<&str>,
    touch: bool,
) -> Option<&'static str> {
    let t = Tokens::get(ui.ctx());
    let wrap = (rect.width() - 48.0).max(80.0);
    let centred = |ui: &egui::Ui, text: &str, font: egui::FontId, color: egui::Color32| {
        let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, wrap);
        job.halign = egui::Align::Center;
        ui.painter().layout_job(job)
    };
    let title = centred(ui, crate::i18n::tr(title), t.semibold(18.0), t.text_label);
    let body = centred(ui, crate::i18n::tr(body), t.font(13.0), t.text_dim);
    let hint = hint.map(|h| centred(ui, h, t.font(12.0), t.text_dim));
    // the buttons' widths, and whether they fit side by side (else one above the other)
    let (button_h, gap, label_size, min_w): (f32, f32, f32, f32) = if touch { (52.0, 12.0, 16.0, 260.0) } else { (30.0, 8.0, 13.0, 0.0) };
    let widths: Vec<f32> = actions
        .iter()
        .map(|a| (ui.painter().layout_no_wrap(crate::i18n::tr(a.label).to_string(), t.semibold(label_size), t.text).size().x + 32.0).max(min_w))
        .collect();
    let row_w = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let side_by_side = !touch && row_w <= wrap;
    let buttons_h = match (actions.len(), side_by_side) {
        (0, _) => 0.0,
        (_, true) => button_h,
        (n, false) => n as f32 * button_h + (n - 1) as f32 * gap,
    };
    let gap_above_buttons = if actions.is_empty() { 0.0 } else { 20.0 };
    let hint_h = hint.as_ref().map_or(0.0, |g| 12.0 + g.size().y);
    let block = title.size().y + 6.0 + body.size().y + gap_above_buttons + buttons_h + hint_h;
    let top = rect.center().y - block / 2.0;
    let p = ui.painter().clone();
    let body_top = top + title.size().y + 6.0;
    let buttons_top = body_top + body.size().y + gap_above_buttons;
    p.galley(pos2(rect.center().x, top), title, t.text_label);
    p.galley(pos2(rect.center().x, body_top), body, t.text_dim);
    let mut clicked = None;
    let mut x = rect.center().x - row_w / 2.0;
    for (i, (a, w)) in actions.iter().zip(&widths).enumerate() {
        let r = if side_by_side {
            let r = Rect::from_min_size(pos2(x, buttons_top), vec2(*w, button_h));
            x += w + gap;
            r
        } else {
            let w = widths.iter().copied().fold(0.0, f32::max).min(wrap);
            Rect::from_min_size(pos2(rect.center().x - w / 2.0, buttons_top + i as f32 * (button_h + gap)), vec2(w, button_h))
        };
        let label = egui::RichText::new(crate::i18n::tr(a.label)).font(t.semibold(label_size));
        let button =
            if i == 0 { egui::Button::new(label.color(egui::Color32::WHITE)).fill(t.accent) } else { egui::Button::new(label.color(t.text)) };
        let resp = ui.put(r, button);
        crate::widgets::register(ui.ctx(), a.widget, resp.rect);
        if resp.clicked() {
            clicked = Some(a.command);
        }
    }
    if let Some(g) = hint {
        p.galley(pos2(rect.center().x, buttons_top + buttons_h + 12.0), g, t.text_dim);
    }
    clicked
}
