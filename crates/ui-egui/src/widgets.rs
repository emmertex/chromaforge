use egui::scroll_area::{ScrollArea, ScrollAreaOutput};
use egui::{Align2, Color32, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use lcc_develop::{ControlSpec, Shade, Track};
use std::ops::Range;

use crate::icons::{Icon, paint};
use crate::theme::Tokens;

pub fn combo_box(id: impl egui::AsIdSalt) -> egui::ComboBox {
    egui::ComboBox::from_id_salt(id)
        .icon(|ui, rect, visuals, _| {
            let side = crate::look::dense(ui).map_or(16.0, |s| s.grid.tick);
            paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(side, side)), Icon::ChevronDown, visuals.fg_stroke.color);
        })
        .popup_style(list_style.into())
}

fn list_style(style: &mut egui::Style) {
    style.visuals.widgets.inactive.bg_stroke = Stroke::NONE;
}

pub fn arrow_button<'a>(ui: &mut Ui, text: impl egui::IntoAtoms<'a>, icon: Icon, leading: bool) -> Response {
    let id = ui.next_auto_id().with("arrow");
    let mut atoms = text.into_atoms();
    let arrow = egui::Atom::custom(id, vec2(16.0, 16.0));
    if leading {
        atoms.push_left(arrow);
    } else {
        atoms.push_right(arrow);
    }
    let r = egui::Button::new(atoms).atom_ui(ui);
    if let Some(rect) = r.rect(id) {
        paint(ui.painter(), rect, icon, ui.style().interact(&r.response).fg_stroke.color);
    }
    r.response
}

pub fn menu_button<'a, R>(ui: &mut Ui, atoms: impl egui::IntoAtoms<'a>, contents: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<Option<R>> {
    if !egui::containers::menu::is_in_menu(ui) {
        return ui.menu_button(atoms, contents);
    }
    let button = egui::Button::new(atoms.into_atoms()).right_text("    ");
    let (response, inner) = egui::containers::menu::SubMenuButton::from_button(button).ui(ui, contents);
    crate::popup_typeahead::register(ui, &response, false, true);
    // → and ← from the keyboard open and close the submenu (egui opens it for a click or hover only)
    if let Some(open) = crate::popup_typeahead::submenu_request(ui.ctx(), response.id) {
        let sub = egui::containers::menu::SubMenu::id_from_widget_id(response.id);
        if open {
            // (egui forgets an open submenu it hasn't seen shown: it is shown on the next pass)
            egui::containers::menu::MenuState::mark_shown(ui.ctx(), sub);
        }
        egui::containers::menu::MenuState::from_ui(ui, |state, _| state.open_item = open.then_some(sub));
        ui.ctx().request_repaint();
    }
    let center = pos2(response.rect.right() - ui.spacing().button_padding.x - 8.0, response.rect.center().y);
    paint(ui.painter(), Rect::from_center_size(center, vec2(16.0, 16.0)), Icon::ChevronRight, ui.style().interact(&response).fg_stroke.color);
    egui::InnerResponse::new(inner.map(|r| r.inner), response)
}

pub fn context_menu(response: &Response, add_contents: impl FnOnce(&mut Ui)) -> Option<egui::InnerResponse<()>> {
    let popup = egui::Popup::context_menu(response).close_behavior(context_menu_close(response, egui::PopupCloseBehavior::CloseOnClick));
    scrolling_menu(popup, &response.ctx, response.id, add_contents)
}

/// [`context_menu`] for the empty space of `rect`: it opens on a right-click there that no control took. Nothing is laid
/// over the space, so what is drawn in it takes its clicks as before.
pub fn empty_space_menu(ui: &Ui, rect: Rect, id: egui::Id, add_contents: impl FnOnce(&mut Ui)) {
    let ctx = ui.ctx();
    let at = ctx.input(|i| if i.pointer.secondary_clicked() { i.pointer.interact_pos() } else { None });
    let opened = at.is_some_and(|pos| rect.intersect(ui.clip_rect()).contains(pos) && ctx.layer_id_at(pos) == Some(ui.layer_id()))
        && ctx.interaction_snapshot(|s| s.clicked.is_none());
    // (the click that opens it is not one outside it)
    let close = if opened { egui::PopupCloseBehavior::IgnoreClicks } else { egui::PopupCloseBehavior::CloseOnClick };
    let popup = egui::Popup::new(id, ctx.clone(), egui::PopupAnchor::PointerFixed, ui.layer_id())
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .style(egui::containers::menu::menu_style)
        .open_memory(opened.then_some(egui::SetOpenCommand::Bool(true)))
        .close_behavior(close);
    scrolling_menu(popup, ctx, id, add_contents);
}

fn scrolling_menu(popup: egui::Popup<'_>, ctx: &egui::Context, id: egui::Id, add_contents: impl FnOnce(&mut Ui)) -> Option<egui::InnerResponse<()>> {
    let limit = (ctx.content_rect().height() - 24.0).max(120.0);
    // (judged from the pass before: the first pass of a tall menu is drawn whole)
    let tall_id = id.with("context-menu-tall");
    let tall = ctx.data(|d| d.get_temp::<bool>(tall_id)).unwrap_or(false);
    popup.show(|ui| {
        // (the items get new ids when the menu turns tall, which happens on its second pass, before any
        // key can have put the highlight on one; a scroll area around every menu changes how they size)
        let height = if tall {
            egui::ScrollArea::vertical()
                .max_height(limit)
                .auto_shrink([true, true])
                .show_following(ui, |ui| {
                    add_contents(ui);
                })
                .content_size
                .y
        } else {
            add_contents(ui);
            ui.min_rect().height()
        };
        ui.ctx().data_mut(|d| d.insert_temp(tall_id, height > limit));
    })
}

pub fn context_menu_close(response: &Response, default: egui::PopupCloseBehavior) -> egui::PopupCloseBehavior {
    if response.secondary_clicked() { egui::PopupCloseBehavior::IgnoreClicks } else { default }
}

#[derive(Clone, Default)]
pub struct Registry(pub Vec<(String, Rect)>);

pub fn register(ctx: &egui::Context, id: impl Into<String>, rect: Rect) {
    let id = id.into();
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Registry>(egui::Id::new("lc-registry")).0.push((id, rect)));
}

/// The switch for text codes (`lcc_layout::tokens`): a print, book, web gallery or slideshow saved before the codes
/// were made to agree keeps its old results until this is on. Returns whether it changed.
pub fn text_codes_checkbox(ui: &mut Ui, id: &str, codes: &mut lcc_layout::tokens::TextCodes) -> bool {
    let mut on = codes.is_current();
    let r = ui.checkbox(&mut on, crate::i18n::tr("Consistent text codes")).on_hover_text(crate::i18n::tr(
        "Fill text codes the same way in every module. While this is off, saved text reads as before; turning it on can change what it says.",
    ));
    register(ui.ctx(), id, r.rect);
    if r.changed() {
        *codes = lcc_layout::tokens::TextCodes::of(on);
    }
    r.changed()
}

/// The frames a scroll takes to show: until then the control is still drawn where it was.
const SCROLL_PASSES: u64 = 2;

/// The frames after the focus moves in which lists still follow it, enough for three lists inside one another.
const FOLLOW_PASSES: u64 = 4 * SCROLL_PASSES;

/// A list's word to the list around it: the focused control is in it, and whether a scroll of it has yet to show.
#[derive(Clone, Copy)]
struct Followed {
    layer: egui::LayerId,
    scrolling: bool,
}

/// Whether what cut `whole` down to `shown` is an edge outside `clip`. What a list holds is clipped by the list or by
/// something within it, so such a control is not in the list, even one that is wholly out of view.
fn cut_outside(whole: egui::Rect, shown: egui::Rect, clip: egui::Rect) -> bool {
    let outside = |edge: f32, a: f32, b: f32| edge < a.min(b) - 0.5 || edge > a.max(b) + 0.5;
    let (x, y) = (clip.x_range(), clip.y_range());
    (shown.min.x > whole.min.x + 0.5 && outside(shown.min.x, x.min, x.max))
        || (shown.max.x < whole.max.x - 0.5 && outside(shown.max.x, x.min, x.max))
        || (shown.min.y > whole.min.y + 0.5 && outside(shown.min.y, y.min, y.max))
        || (shown.max.y < whole.max.y - 0.5 && outside(shown.max.y, y.min, y.max))
}

/// Scroll the list `ui` is the contents of to the control the focus has just moved to, when that is in it. `inner` is
/// what a list inside this one said.
///
/// An inner list scrolls first, and the lists around it wait until the control is drawn at its new place. Each list
/// deals with each move of the focus once: what is scrolled afterwards stays where it is put.
fn follow_focus(ui: &Ui, inner: Option<Followed>) -> Option<Followed> {
    if ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released()) {
        return None;
    }
    let id = ui.memory(|m| m.focused())?;
    let r = ui.ctx().read_response(id)?;
    let pass = ui.ctx().cumulative_pass_nr();
    let gain_key = egui::Id::new("lc-focus-gained");
    if r.gained_focus() {
        ui.ctx().data_mut(|d| d.insert_temp(gain_key, (id, pass)));
    }
    let (gained, at) = ui.ctx().data(|d| d.get_temp::<(egui::Id, u64)>(gain_key))?;
    if gained != id || pass.saturating_sub(at) >= FOLLOW_PASSES {
        return None;
    }
    let layer = ui.layer_id();
    // (a list in a popup opened from here is not part of this one)
    let inner = inner.filter(|i| i.layer == layer);
    // A list's contents run on under the bars above and below it, so being within their bounds doesn't make a control
    // one of them. What is drawn in the list is clipped to it: a control that shows outside it belongs elsewhere.
    let shows_outside = r.interact_rect.is_positive() && !ui.clip_rect().expand(0.5).contains_rect(r.interact_rect);
    let elsewhere = shows_outside || cut_outside(r.rect, r.interact_rect, ui.clip_rect());
    if inner.is_none() && (elsewhere || r.layer_id != layer || !ui.min_rect().contains_rect(r.rect)) {
        return None;
    }
    // What this list did about this move of the focus: the pass it scrolled in, or `None` when the control was in view.
    let done_key = ui.unique_id().with("lc-focus-followed-here");
    let done = ui.ctx().data(|d| d.get_temp::<(u64, Option<u64>)>(done_key)).filter(|(gain, _)| *gain == at).map(|(_, scrolled)| scrolled);
    let waiting = inner.is_some_and(|i| i.scrolling);
    let scrolled = match done {
        Some(scrolled) => scrolled,
        None if waiting => None,
        None => {
            let out_of_view = !ui.clip_rect().contains_rect(r.rect);
            if out_of_view {
                r.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
            }
            let scrolled = out_of_view.then_some(pass);
            ui.ctx().data_mut(|d| d.insert_temp(done_key, (at, scrolled)));
            scrolled
        }
    };
    let scrolling = waiting || scrolled.is_some_and(|scrolled| pass.saturating_sub(scrolled) < SCROLL_PASSES);
    if scrolling {
        ui.ctx().request_repaint();
    }
    Some(Followed { layer, scrolling })
}

/// What the lists inside the one being drawn said. Each list takes what was there before its contents, so that only the
/// lists within it are heard, and never one beside it.
fn followed_key() -> egui::Id {
    egui::Id::new("lc-focus-followed")
}

fn take_followed(ctx: &egui::Context) -> Option<Followed> {
    ctx.data_mut(|d| {
        let said = d.get_temp::<Followed>(followed_key());
        d.remove::<Followed>(followed_key());
        said
    })
}

fn put_followed(ctx: &egui::Context, said: Option<Followed>) {
    if let Some(said) = said {
        ctx.data_mut(|d| d.insert_temp(followed_key(), said));
    }
}

/// `add`, and then the focus followed in the list that holds it.
fn following<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> (R, Option<Followed>) {
    let before = take_followed(ui.ctx());
    let out = add(ui);
    let inner = take_followed(ui.ctx());
    let said = follow_focus(ui, inner);
    put_followed(ui.ctx(), before);
    (out, said)
}

/// Pass what this list said to the one around it.
fn followed<R>(ui: &Ui, out: ScrollAreaOutput<(R, Option<Followed>)>) -> ScrollAreaOutput<R> {
    let ScrollAreaOutput { inner: (inner, said), id, state, content_size, inner_rect } = out;
    put_followed(ui.ctx(), said);
    ScrollAreaOutput { inner, id, state, content_size, inner_rect }
}

/// A scroll area that brings the control the keyboard moved to into view. `clippy.toml` refuses the
/// plain `show` methods, so no list is left out.
pub trait FollowFocus {
    fn show_following<R>(self, ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> ScrollAreaOutput<R>;
    fn show_viewport_following<R>(self, ui: &mut Ui, add: impl FnOnce(&mut Ui, Rect) -> R) -> ScrollAreaOutput<R>;
    fn show_rows_following<R>(self, ui: &mut Ui, row_height: f32, rows: usize, add: impl FnOnce(&mut Ui, Range<usize>) -> R) -> ScrollAreaOutput<R>;
}

#[allow(clippy::disallowed_methods)]
impl FollowFocus for ScrollArea {
    fn show_following<R>(self, ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> ScrollAreaOutput<R> {
        let out = self.show(ui, |ui| following(ui, add));
        followed(ui, out)
    }

    fn show_viewport_following<R>(self, ui: &mut Ui, add: impl FnOnce(&mut Ui, Rect) -> R) -> ScrollAreaOutput<R> {
        let out = self.show_viewport(ui, |ui, viewport| following(ui, |ui| add(ui, viewport)));
        followed(ui, out)
    }

    fn show_rows_following<R>(self, ui: &mut Ui, row_height: f32, rows: usize, add: impl FnOnce(&mut Ui, Range<usize>) -> R) -> ScrollAreaOutput<R> {
        let out = self.show_rows(ui, row_height, rows, |ui, range| following(ui, |ui| add(ui, range)));
        followed(ui, out)
    }
}

/// How far an arrow key moves a focused resize bar.
const RESIZE_STEP: f32 = 10.0;

/// The arrow keys on a focused resize bar: the step along `grow`'s direction (negative against it) and whether Shift
/// was held. The bar keeps the arrows, so they don't also move the focus.
pub fn resize_keys(ui: &Ui, bar: &Response, grow: egui::Key) -> Option<(f32, bool)> {
    use egui::{Key, Modifiers};
    if !bar.has_focus() {
        return None;
    }
    let (shrink, lock) = match grow {
        Key::ArrowUp | Key::ArrowDown => {
            (if grow == Key::ArrowUp { Key::ArrowDown } else { Key::ArrowUp }, egui::EventFilter { vertical_arrows: true, ..Default::default() })
        }
        _ => (
            if grow == Key::ArrowRight { Key::ArrowLeft } else { Key::ArrowRight },
            egui::EventFilter { horizontal_arrows: true, ..Default::default() },
        ),
    };
    ui.memory_mut(|m| m.set_focus_lock_filter(bar.id, lock));
    ui.input_mut(|i| {
        let shift = i.modifiers.shift;
        let held = if shift { Modifiers::SHIFT } else { Modifiers::NONE };
        let grown = i.consume_key(held, grow);
        let shrunk = i.consume_key(held, shrink);
        (grown != shrunk).then_some((if grown { RESIZE_STEP } else { -RESIZE_STEP }, shift))
    })
}

pub fn take_escape(ctx: &egui::Context) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("lc-escape-taken"), frame));
}

/// The modal window on top as the frame is drawn (egui fixes it at the start of each pass from the last one's: a window
/// drawn later in the frame takes the layer over only for the next). A window that closes on Esc asks [`esc_for`] with it, so one Esc closes only the top one.
pub fn top_modal(ctx: &egui::Context) -> Option<egui::LayerId> {
    ctx.memory(|m| m.top_modal_layer())
}

/// Whether Esc is this window's: nothing else was on top at the start of the frame, or it was this window.
pub fn esc_for(own: Option<egui::LayerId>, top_before: Option<egui::LayerId>) -> bool {
    top_before.is_none_or(|t| own == Some(t))
}

pub fn escape_taken(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<u64>(egui::Id::new("lc-escape-taken"))) == Some(ctx.cumulative_frame_nr())
}

pub fn take_registry(ctx: &egui::Context) -> Vec<(String, Rect)> {
    ctx.data_mut(|d| std::mem::take(&mut d.get_temp_mut_or_default::<Registry>(egui::Id::new("lc-registry")).0))
}

pub fn preview_only_variant(reason: &str) -> &str {
    reason.split(" (").next().unwrap_or(reason).trim()
}

pub fn preview_only_explanation(reason: &str) -> String {
    if reason.starts_with("Immich link only") {
        return crate::i18n::tr(
            "Linked from Immich: you see the server's preview until the original is downloaded (it is when the photo is opened in Develop).",
        )
        .to_string();
    }
    if reason.starts_with("Nikon High Efficiency NEF (") {
        return crate::i18n::tr(
            "Nikon High Efficiency NEF (HE / HE★) uses intoPIX TicoRAW compression. {app} does not currently have a license for this codec, so only the camera's embedded JPEG preview is available, not the raw sensor data. To edit raw data, shoot Lossless compressed NEF or convert existing HE files to DNG using a licensed converter.",
        )
        .to_string();
    }
    crate::i18n::tr_format!(
        "{app} can't decode this raw variant yet ({}). You're editing the camera's embedded JPEG preview, which already includes the camera's picture style (e.g. Monochrome) and white balance.",
        preview_only_variant(reason)
    )
}

/// Panel notice for a raw shown from its embedded preview (Edit, Info): amber info icon, "Preview only", explanation, and
/// Reload from Disk (`button:reloadPreviewOnly:{key}`: file a newer version can decode, offline when its library opened).
/// Registered as `notice:previewOnly:{key}`. `true` when the button was clicked.
pub fn preview_only_notice(ui: &mut Ui, key: &str, reason: &str) -> bool {
    let mut reload = false;
    let t = Tokens::get(ui.ctx());
    let r = egui::Frame::NONE
        .fill(t.canvas)
        .stroke(Stroke::new(1.0, t.caution.gamma_multiply(0.45)))
        .corner_radius(6.0)
        .inner_margin(egui::Margin { left: 10, right: 10, top: 8, bottom: 9 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                paint(ui.painter(), ir, Icon::Info, t.caution);
                ui.label(egui::RichText::new(crate::i18n::tr("Preview only")).font(t.semibold(12.5)).color(t.text));
            });
            ui.add_space(2.0);
            ui.label(egui::RichText::new(preview_only_explanation(reason)).size(11.5).color(t.text_label));
            ui.add_space(6.0);
            reload = text_button(ui, &format!("reloadPreviewOnly:{key}"), "Reload from Disk", false).clicked();
        })
        .response;
    let r = r.on_hover_text(crate::i18n::tr_format!("Decoder: {reason}", reason = reason));
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, crate::i18n::tr("Preview only: editing the camera's embedded JPEG")));
    register(ui.ctx(), format!("notice:previewOnly:{key}"), r.rect);
    reload
}

pub fn hex(s: &str) -> Color32 {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0x808080);
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

pub const BAND_COLORS: [&str; 8] = ["#aa0000", "#bb6600", "#aaaa00", "#009900", "#00aaaa", "#0044cc", "#7722aa", "#aa0077"];

fn band_color(i: usize) -> Color32 {
    hex(BAND_COLORS.get(i % BAND_COLORS.len()).copied().unwrap_or("#808080"))
}

fn track_stops(track: &Track) -> Option<Vec<Color32>> {
    Some(match track {
        Track::Plain | Track::Centered => return None,
        Track::Temp => ["#193961", "#47566a", "#60666d", "#70705b", "#737339", "#75742a"].iter().map(|h| hex(h)).collect(),
        Track::Tint => ["#246123", "#2c552c", "#394739", "#4a3d4c", "#6b336b", "#872c87"].iter().map(|h| hex(h)).collect(),
        Track::Gradient { from, to } => vec![hex(from), hex(to)],
        Track::Hue { band } => {
            let i = *band as usize;
            let prev = band_color(i + 7);
            let next = band_color(i + 1);
            let me = band_color(i);
            vec![
                prev.gamma_multiply(0.7),
                lerp(prev, me, 0.5).gamma_multiply(0.7),
                me.gamma_multiply(0.7),
                lerp(me, next, 0.5).gamma_multiply(0.7),
                next.gamma_multiply(0.7),
            ]
        }
        Track::Sat { band } => vec![hex("#454343"), lerp(hex("#454343"), band_color(*band as usize), 0.6), band_color(*band as usize)],
        Track::Lum { band } => {
            let c = band_color(*band as usize);
            vec![c.gamma_multiply(0.2), c.gamma_multiply(0.55), lerp(c, Color32::WHITE, 0.35), lerp(c, Color32::WHITE, 0.6)]
        }
        Track::Rainbow => ["#aa0000", "#aaaa00", "#009900", "#00aaaa", "#0044cc", "#aa0077", "#aa0000"].iter().map(|h| hex(h)).collect(),
    })
}

fn paint_track(ui: &Ui, rect: Rect, track: &Track, shade: Shade, t: &Tokens, thumb_x: f32, ring: f32) {
    let p = ui.painter();
    let y = rect.center().y;
    let h = 1.0;
    if shade != Shade::Plain && track_stops(track).is_none() {
        let hh = h + 0.5;
        let steps: u32 = 48;
        let mut mesh = egui::Mesh::default();
        for i in 0..=steps {
            let a = i as f32 / steps as f32;
            let x = rect.left() + rect.width() * a;
            let c = shade_color(shade, t, a);
            mesh.colored_vertex(pos2(x, y - hh), c);
            mesh.colored_vertex(pos2(x, y + hh), c);
            if i > 0 {
                let k = 2 * i;
                mesh.add_triangle(k - 2, k - 1, k);
                mesh.add_triangle(k - 1, k, k + 1);
            }
        }
        p.add(egui::Shape::mesh(mesh));
        if matches!(track, Track::Centered) {
            p.rect_filled(Rect::from_center_size(pos2(rect.center().x, y), vec2(1.0, 6.0)), 0.0, t.text_label);
        }
    } else if let Some(stops) = track_stops(track) {
        let n = stops.len().max(2) - 1;
        let steps = 48;
        for i in 0..steps {
            let (a, b) = (i as f32 / steps as f32, (i + 1) as f32 / steps as f32);
            let seg = (a * n as f32).floor() as usize;
            let local = a * n as f32 - seg as f32;

            let at = |k: usize| stops.get(k.min(stops.len().saturating_sub(1))).copied().unwrap_or(Color32::GRAY);
            let c = lerp(at(seg), at(seg + 1), local);
            let x0 = rect.left() + rect.width() * a;
            let x1 = rect.left() + rect.width() * b;
            p.rect_filled(Rect::from_min_max(pos2(x0, y - h - 0.5), pos2(x1 + 0.5, y + h + 0.5)), 0.0, c);
        }
    } else {
        p.rect_filled(Rect::from_min_max(pos2(rect.left(), y - h), pos2(rect.right(), y + h)), 1.0, t.track);
    }

    p.rect_filled(Rect::from_center_size(pos2(thumb_x, y), vec2(ring * 2.0 + 4.0, 6.0)), 0.0, t.chrome);
}

pub(crate) fn shade_color(shade: Shade, t: &Tokens, x: f32) -> Color32 {
    let x = if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.5 };
    let lum = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
    let (darkest, lightest) = if lum(t.chrome) < lum(t.text) { (t.chrome, t.text) } else { (t.text, t.chrome) };
    let dark = t.track.lerp_to_gamma(darkest, 0.4);
    let light = t.track.lerp_to_gamma(lightest, 0.3);
    match shade {
        Shade::Plain => t.track,
        Shade::Ramp => dark.lerp_to_gamma(light, x),
        Shade::ReverseRamp => light.lerp_to_gamma(dark, x),
        Shade::CentreLight => dark.lerp_to_gamma(light, 1.0 - (2.0 * x - 1.0).abs()),
        Shade::Tinted => dark.lerp_to_gamma(light.lerp_to_gamma(Color32::from_rgb(0xc8, 0x40, 0x40), 0.45), x),
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct SliderOut {
    pub value: Option<f64>,
    pub drag_started: bool,
    pub drag_stopped: bool,
    pub reset: bool,

    pub more: bool,
}

pub fn typed_value(spec: &ControlSpec, text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");

    let t = t.trim_end_matches(|c: char| c == '%' || c == 'K' || c == 'k' || c == '°' || c.is_whitespace());
    let v: f64 = t.parse().ok().filter(|v: &f64| v.is_finite())?;
    match typed_range(spec.id) {
        // on the control's steps, inside the wider range a typed value may take
        Some((lo, hi)) => {
            let step = spec.step.max(1e-9);
            Some(((v.clamp(lo, hi) / step).round() * step).clamp(lo, hi))
        }
        None => Some(spec.snap(v)),
    }
}

/// The range a typed value of control `id` may take when it is wider than the slider's drag range: the Export dialog's
/// options whose sliders span only the part a drag can use, while a preset or `app.export` accepts more (#1817). A
/// value typed there is kept as typed, up to what the export accepts.
pub(crate) fn typed_range(id: &str) -> Option<(f64, f64)> {
    use lcc_engine::export::{LIMIT_KB_RANGE, PPI_RANGE, RESIZE_VALUE_RANGE};
    Some(match id {
        "export.ppi" => (f64::from(PPI_RANGE.0), f64::from(PPI_RANGE.1)),
        "export.limitKb" => (f64::from(LIMIT_KB_RANGE.0), f64::from(LIMIT_KB_RANGE.1)),
        // (pixels: at least the slider's 16, as a drag gives; megapixels and percent keep their sliders' ranges)
        "export.sizePx" | "export.sizeW" | "export.sizeH" => (16.0_f64.max(RESIZE_VALUE_RANGE.0), RESIZE_VALUE_RANGE.1),
        _ => return None,
    })
}

pub(crate) fn shown_value(spec: &ControlSpec, v: f64) -> String {
    let shown = if spec.id == "wb.temp" { format!("{v:.0}") } else { spec.format(v).replace("+0.00", "0").replace("-0.00", "0") };
    if shown == "+0" || shown == "-0" { "0".to_string() } else { shown }
}

const SCRUB_START: f32 = 3.0;

/// thumb follows from the first frame (ported from OneSlips, NOTES-1028 note 15).
const DRAG_START: f32 = 1.0;

const THUMB_RING: f32 = 5.0;

const LABEL_FONT: f32 = 10.5;

fn slider_font(ui: &Ui) -> egui::FontId {
    match crate::theme::slider_text(ui.ctx()) {
        crate::theme::SliderText::Compact => Tokens::get(ui.ctx()).font(LABEL_FONT),
        crate::theme::SliderText::FullSize => egui::TextStyle::Body.resolve(ui.style()),
    }
}

fn text_scale(font: &egui::FontId) -> f32 {
    if font.size.is_finite() && font.size > 0.0 { (font.size / LABEL_FONT).max(1.0) } else { 1.0 }
}

fn label_width_key() -> egui::Id {
    egui::Id::new("look-slider-label-width")
}

/// Sets the width of the sliders' name column in the new look until [`end_label_width`].
pub(crate) fn begin_label_width(ctx: &egui::Context, width: f32) {
    ctx.data_mut(|d| d.insert_temp(label_width_key(), width));
}

/// Puts the sliders' name column back to the panel's own width.
pub(crate) fn end_label_width(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<f32>(label_width_key()));
}

pub fn slider(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label_override: Option<&str>) -> SliderOut {
    slider_laid_out(ui, spec, value, enabled, label_override, None)
}

pub fn form_slider(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool) -> SliderOut {
    let label_w = crate::dialog_frame::label_width(ui);
    slider_laid_out(ui, spec, value, enabled, None, Some(label_w))
}

fn slider_laid_out(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label_override: Option<&str>, form_label: Option<f32>) -> SliderOut {
    if form_label.is_none() && crate::theme::slider_layout(ui.ctx()) == crate::theme::SliderLayout::Pill {
        return pill_slider(ui, spec, value, enabled, label_override, false);
    }
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();

    let two_rows = form_label.is_none() && crate::theme::slider_layout(ui.ctx()) == crate::theme::SliderLayout::TwoRows;
    let font = slider_font(ui);
    let k = text_scale(&font);
    let compact = crate::theme::compact(ui.ctx());
    let row_h = if two_rows {
        t.slider_row_h + TWO_ROW_EXTRA + TWO_ROW_TEXT_H * (k - 1.0)
    } else if compact {
        crate::theme::COMPACT_SLIDER_ROW_H.max(font.size + 4.0)
    } else {
        t.slider_row_h
    };
    let (row, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());

    let label_str = crate::i18n::tr(label_override.unwrap_or(spec.label)).to_string();
    let geo = match form_label {
        // the new look: the track and the number of the kit in a form's control column
        Some(label_w) if compact => SliderGeometry::form_kit(ui, row, label_w),
        Some(label_w) => SliderGeometry::form(row, label_w),
        None if two_rows => SliderGeometry::two_rows(row, k),
        // Compact: the name column fitted to the longest name of its section or flyout
        None if compact => SliderGeometry::kit(ui, row),
        None => SliderGeometry::new(row, label_column(ui, w, &font, k), k),
    };
    let (label_rect, track_rect, value_rect) = (geo.label, geo.track, geo.value);
    let id = ui.id().with(spec.id);
    // the handle's half width: the Bold wheel in the new look, the small dot in Classic and Modern
    let ring = if compact { crate::look::style_of(ui).wheel[0] / 2.0 } else { THUMB_RING };
    let resp = ui.interact(track_rect.expand2(vec2(ring - 1.0, 0.0)), id, if enabled { Sense::click_and_drag() } else { Sense::hover() });
    // Keyboard focus survives leaving the row; vertical wheel edits need a fresh click or drag
    // in it (at most one slider is armed: `wheel_slider_key`).
    let wheel_id = id.with("wheel-rem");
    let mut wheel_armed = ui.data(|d| d.get_temp::<egui::Id>(wheel_slider_key())) == Some(id);
    let pointer_in_row = ui.rect_contains_pointer(row);

    let left_row = wheel_armed
        && ui.input(|i| {
            i.events.iter().any(|e| match e {
                egui::Event::PointerMoved(p) => !row.contains(*p),
                egui::Event::PointerGone => true,
                _ => false,
            })
        });

    if enabled && resp.gained_focus() {
        ui.data_mut(|d| d.insert_temp(focused_slider_key(), id));
    }
    let selected = enabled && (resp.clicked() || resp.drag_started());
    if selected {
        resp.request_focus();
        ui.data_mut(|d| d.insert_temp(focused_slider_key(), id));
    }

    if resp.has_focus() {
        let lock = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, lock));
    }

    if selected && pointer_in_row && !left_row {
        ui.data_mut(|d| {
            d.insert_temp(wheel_slider_key(), id);
            d.remove::<f32>(wheel_id);
        });
        wheel_armed = true;
    } else if wheel_armed && (!enabled || !resp.has_focus() || !pointer_in_row || left_row) {
        ui.data_mut(|d| {
            d.remove::<egui::Id>(wheel_slider_key());
            d.remove::<f32>(wheel_id);
        });
        wheel_armed = false;
    }

    let label_text = crate::i18n::tr(label_override.unwrap_or(spec.label)).to_string();
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, value, label_text.clone()));

    let shown = shown_value(spec, value);
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_min_numeric_value(spec.min);
        node.set_max_numeric_value(spec.max);
        node.set_numeric_value_step(spec.step);
        node.set_value(shown);
        if enabled {
            node.add_action(egui::accesskit::Action::Increment);
            node.add_action(egui::accesskit::Action::Decrement);
        }
    });

    let label_resp = ui.interact(label_rect, id.with("label"), if enabled { Sense::click() } else { Sense::hover() });

    let reset_hint = crate::i18n::tr_format!("{name}: double-click to reset it", name = label_text);
    let label_resp = if enabled { label_resp.on_hover_text(reset_hint.as_str()) } else { label_resp };
    crate::widgets::announce(&label_resp, crate::i18n::tr_format!("Reset {name}", name = label_text.clone()));
    register(ui.ctx(), format!("sliderLabel:{}", spec.id), label_rect);
    register(ui.ctx(), format!("slider:{}", spec.id), track_rect);

    let value_resp = ui.interact(value_rect, id.with("value"), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    crate::widgets::announce(&value_resp, format!("{label_text}: {}", crate::i18n::tr("Click to type a value, drag to change it")));
    register(ui.ctx(), format!("sliderValue:{}", spec.id), value_rect);

    let value_resp = if enabled { value_resp.on_hover_text(crate::i18n::tr("Click to type a value, drag to change it")) } else { value_resp };
    let typing_id = id.with("typing");

    let mut typing: Option<(String, u8, bool)> = ui.data(|m| m.get_temp(typing_id));

    let scrub_id = id.with("scrub-pos");
    let mut scrub: Option<f64> = if value_resp.dragged() || value_resp.drag_stopped() { ui.data(|m| m.get_temp(scrub_id)) } else { None };
    let mut scrub_started = false;
    if enabled
        && scrub.is_none()
        && value_resp.dragged()
        && let (Some(origin), Some(p)) = ui.input(|i| (i.pointer.press_origin(), i.pointer.interact_pos()))
        && (p.x - origin.x).abs() >= SCRUB_START
    {
        typing = None;
        ui.data_mut(|m| m.remove::<(String, u8, bool)>(typing_id));
        ui.memory_mut(|m| m.surrender_focus(crate::text_field::id(&format!("sliderField:{}", spec.id))));

        let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
        scrub = Some((spec.position(value) + f64::from((p.x - origin.x) / track_rect.width()) * fine).clamp(0.0, 1.0));
        scrub_started = true;
    }
    if scrub.is_none() {
        ui.data_mut(|m| m.remove::<f64>(scrub_id));
    }
    let value_pressed = value_resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));

    if enabled && typing.is_none() && (value_resp.clicked() || value_pressed) {
        typing = Some((shown_value(spec, value).trim_start_matches('+').to_string(), 0, value_pressed));
    }
    let value_released = ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary));

    let released_over_value = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| value_rect.contains(p));
    if value_released && !released_over_value && typing.as_ref().is_some_and(|(_, _, pressed)| *pressed) && !value_resp.clicked() {
        typing = None;
        ui.data_mut(|m| m.remove::<(String, u8, bool)>(typing_id));
        ui.memory_mut(|m| m.surrender_focus(crate::text_field::id(&format!("sliderField:{}", spec.id))));
    }
    let mut out = SliderOut::default();

    let to_x = |v: f64| track_rect.left() + spec.position(v) as f32 * track_rect.width();
    let from_x = |x: f32| spec.value_at(f64::from((x - track_rect.left()) / track_rect.width()));
    // the thumb: a click there doesn't move the value, and resting on it says how to reset (the rest
    // of the track, which is clicked and dragged, gets no tooltip)
    let on_thumb = |p: egui::Pos2| (p.x - to_x(value)).abs() <= ring + 1.0;
    if enabled && !resp.dragged() && resp.hover_pos().is_some_and(on_thumb) {
        resp.clone().on_hover_text(reset_hint.as_str());
    }
    let mut v = value;
    if let Some(mut pos) = scrub {
        if !scrub_started && value_resp.dragged() {
            let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
            let dx = ui.input(|i| i.pointer.delta().x);

            let gain = if fine == 1.0 && crate::theme::slider_control(ui.ctx()).on_number() { drag_gain(dx) } else { 1.0 };
            pos = (pos + f64::from(dx * gain / track_rect.width()) * fine).clamp(0.0, 1.0);
        }
        let nv = spec.snap(spec.value_at(pos));
        if (nv - value).abs() > 1e-12 {
            out.value = Some(nv);
            v = nv;
        }
        out.drag_started = scrub_started;
        if value_resp.drag_stopped() {
            out.drag_stopped = true;
            ui.data_mut(|m| m.remove::<f64>(scrub_id));
        } else {
            ui.data_mut(|m| m.insert_temp(scrub_id, pos));
        }
    } else if let Some((mut text, frames, pressed)) = typing.take() {
        let opening_release = pressed && value_released;
        if opening_release {
            ui.memory_mut(|m| m.request_focus(crate::text_field::id(&format!("sliderField:{}", spec.id))));
        }
        let pressed = pressed && !value_released;

        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(value_rect).layout(egui::Layout::right_to_left(egui::Align::Center)));

        let field = crate::text_field::TextField::singleline(&format!("sliderField:{}", spec.id), &mut text)
            .font(if form_label.is_some() { t.font(LABEL_FONT) } else { font.clone() })
            .horizontal_align(egui::Align::RIGHT)
            .width(value_rect.width())
            .margin(egui::Margin::ZERO)
            .select_on_focus(true)
            .begin_edit(frames == 0)
            .show(&mut child);
        if (frames < 2 || opening_release) && !matches!(field.ending, Some(crate::text_field::Ending::Return | crate::text_field::Ending::Escape)) {
            field.response.request_focus();
            let frames = frames.saturating_add(1);
            typing = Some((text.clone(), frames, pressed));
            ui.data_mut(|m| m.insert_temp(typing_id, (text, frames, pressed)));
        } else if field.ending.is_some() || !field.editing || !enabled {
            let cancelled = !enabled || field.cancelled();
            if let Some(nv) = typed_value(spec, &text).filter(|nv| !cancelled && (nv - value).abs() > 1e-12) {
                out.value = Some(nv);
                out.drag_started = true;
                out.drag_stopped = true;
                v = nv;
            }
            ui.data_mut(|m| m.remove::<(String, u8, bool)>(typing_id));
        } else {
            typing = Some((text.clone(), frames, pressed));
            ui.data_mut(|m| m.insert_temp(typing_id, (text, frames, pressed)));
        }
    } else if resp.double_clicked() || label_resp.double_clicked() {
        out.reset = true;
        out.value = Some(spec.default);
        v = spec.default;
    } else {
        // distance (6 points): a slow, careful drag moved nothing for a second or two (ported from OneSlips,

        let early_id = id.with("drag-early");
        let pressed = enabled && resp.is_pointer_button_down_on();
        let was: bool = ui.data(|m| m.get_temp(early_id)).unwrap_or(false);
        let moved = ui.input(|i| match (i.pointer.press_origin(), i.pointer.interact_pos()) {
            (Some(a), Some(b)) => a.distance(b) >= DRAG_START,
            _ => false,
        });
        let start_now = enabled && !was && (resp.drag_started() || (pressed && moved));
        let dragging = start_now || (was && (pressed || resp.dragged()));
        let ended = was && !dragging;
        ui.data_mut(|m| {
            if dragging {
                m.insert_temp(early_id, true);
            } else {
                m.remove::<bool>(early_id);
            }
        });
        if start_now {
            out.drag_started = true;
        }
        if dragging && let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
            let fine = ui.input(|i| i.modifiers.shift);
            let step = spec.step.max(1e-9);

            let grab_id = id.with("grab");
            let at = |x: f32, grab: f32| f64::from((x - grab - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0);
            let nv = if fine {
                let fine_id = id.with("fine-pos");
                let dx = ui.input(|i| i.pointer.delta().x);
                let kept = ui.data(|m| m.get_temp::<f64>(fine_id)).filter(|&p| (spec.snap(spec.value_at(p)) - value).abs() < step / 2.0);
                let pos = (kept.unwrap_or_else(|| spec.position(value)) + f64::from(dx / track_rect.width()) * 0.1).clamp(0.0, 1.0);
                ui.data_mut(|m| {
                    m.insert_temp(fine_id, pos);

                    m.insert_temp(grab_id, p.x - (track_rect.left() + pos as f32 * track_rect.width()));
                    m.insert_temp(id.with("accel-pos"), pos);
                });
                spec.value_at(pos)
            } else if start_now {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
                let grab = if on_thumb(origin) { origin.x - to_x(value) } else { 0.0 };
                let pos = at(p.x, grab);
                ui.data_mut(|m| {
                    m.insert_temp(grab_id, grab);
                    m.insert_temp(id.with("accel-pos"), pos);
                });
                spec.value_at(pos)
            } else if crate::theme::slider_control(ui.ctx()).on_slider() {
                let accel_id = id.with("accel-pos");
                let dx = ui.input(|i| i.pointer.delta().x);
                let pos = (ui.data(|m| m.get_temp::<f64>(accel_id)).unwrap_or_else(|| spec.position(value))
                    + f64::from(dx * drag_gain(dx) / track_rect.width()))
                .clamp(0.0, 1.0);
                ui.data_mut(|m| m.insert_temp(accel_id, pos));
                spec.value_at(pos)
            } else {
                let grab = ui.data(|m| m.get_temp::<f32>(grab_id)).unwrap_or(0.0);
                spec.value_at(at(p.x, grab))
            };
            let nv = spec.snap(nv);
            if (nv - value).abs() > 1e-12 {
                out.value = Some(nv);
                v = nv;
            }
        } else if !ended
            && resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
            && !on_thumb(p)
        {
            let nv = spec.snap(from_x(p.x));
            out.value = Some(nv);
            v = nv;
            out.drag_started = true;
            out.drag_stopped = true;
        }
        if ended || (!was && !dragging && resp.drag_stopped()) {
            out.drag_stopped = true;
        }

        let (inc, dec) = ui.input(|i| {
            i.events.iter().fold((false, false), |(inc, dec), e| match e {
                egui::Event::AccessKitActionRequest(r) if r.target_node == resp.id.accesskit_id() => {
                    (inc || r.action == egui::accesskit::Action::Increment, dec || r.action == egui::accesskit::Action::Decrement)
                }
                _ => (inc, dec),
            })
        });

        if enabled && out.value.is_none() && typing.is_none() && (pointer_in_row || resp.has_focus() || inc || dec) {
            crate::popup_typeahead::own_arrows(ui);
            let (up, down, shift) = ui.input_mut(|i| {
                let shift = i.modifiers.shift;
                let m = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
                (i.consume_key(m, egui::Key::ArrowUp), i.consume_key(m, egui::Key::ArrowDown), shift)
            });
            let (up, down) = (up || inc, down || dec);
            if up || down {
                let nv = nudged(spec, value, if up { 1.0 } else { -1.0 } * if shift { 5.0 } else { 1.0 });
                if (nv - value).abs() > 1e-12 {
                    out.value = Some(nv);
                    out.drag_started = true;
                    out.drag_stopped = true;
                    v = nv;
                }
            }
        }

        let side_id = id.with("side-rem");
        let (dx, dy) = ui.input(|i| (i.smooth_scroll_delta.x, i.smooth_scroll_delta.y));
        if !enabled || typing.is_some() || out.value.is_some() || !pointer_in_row || dx.abs() <= dy.abs() {
            ui.data_mut(|m| m.remove::<f32>(side_id));
        } else {
            ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            let mut remainder = ui.data(|m| m.get_temp::<f32>(side_id)).unwrap_or(0.0);
            let steps = wheel_nudges(&mut remainder, dx);
            ui.data_mut(|m| m.insert_temp(side_id, remainder));
            let nv = nudged(spec, value, steps);
            if steps != 0.0 && (nv - value).abs() > 1e-12 {
                out.value = Some(nv);
                out.drag_started = true;
                out.drag_stopped = true;
                v = nv;
            }
        }

        if wheel_armed && enabled && typing.is_none() && out.value.is_none() && pointer_in_row {
            let delta = ui.input_mut(|i| {
                let dy = i.smooth_scroll_delta.y;
                if dy != 0.0 {
                    i.smooth_scroll_delta.y = 0.0;
                }
                dy
            });
            if delta != 0.0 {
                let mut remainder = ui.data(|m| m.get_temp::<f32>(wheel_id)).unwrap_or(0.0);
                let steps = wheel_nudges(&mut remainder, delta);
                ui.data_mut(|m| m.insert_temp(wheel_id, remainder));
                if steps != 0.0 {
                    let nv = nudged(spec, value, steps);
                    if (nv - value).abs() > 1e-12 {
                        out.value = Some(nv);
                        out.drag_started = true;
                        out.drag_stopped = true;
                        v = nv;
                    }
                }
            }
        }
    }

    let hovered = resp.hovered() || resp.dragged();
    let text_c = match (compact, enabled) {
        (true, true) => crate::look::style_of(ui).ink,
        (true, false) => crate::look::style_of(ui).ink_off,
        (false, true) => t.text_label,
        (false, false) => t.text_disabled,
    };
    let kit_state = if !enabled {
        crate::look::State::Disabled
    } else if resp.dragged() || resp.is_pointer_button_down_on() {
        crate::look::State::Pressed
    } else if hovered || value_resp.hovered() {
        crate::look::State::Hover
    } else {
        crate::look::State::Normal
    };
    let p = ui.painter();

    let label_font = if form_label.is_some() { egui::TextStyle::Body.resolve(ui.style()) } else { font.clone() };
    let mut job = egui::text::LayoutJob::simple_singleline(label_str, label_font, text_c);
    job.wrap = egui::text::TextWrapping { max_width: label_rect.width(), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = ui.painter().layout_job(job);

    let gx = if two_rows { label_rect.left() } else { label_rect.right() - galley.size().x };
    let gpos = pos2(gx, label_rect.center().y - galley.size().y / 2.0);
    p.galley(gpos, galley, text_c);
    if typing.is_none() {
        if compact {
            crate::look::Draw::new(p, crate::look::style_of(ui)).number(value_rect, &shown_value(spec, v), kit_state);
        } else {
            p.text(
                value_rect.right_center(),
                Align2::RIGHT_CENTER,
                shown_value(spec, v),
                if form_label.is_some() { t.font(LABEL_FONT) } else { font.clone() },
                text_c,
            );
        }
        // the scrub pointer, as over Lightroom's values: a drag here changes the value
        if enabled && (value_resp.hovered() || scrub.is_some()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
    let tx = to_x(v);
    if compact {
        // the new look: the track with its trail from the control's default, and the Bold wheel
        let s = crate::look::style_of(ui);
        let [dark, mid, light] = s.track;
        let stops = track_stops(&spec.track).unwrap_or_else(|| if spec.shade == Shade::Plain { vec![mid, mid] } else { vec![dark, light] });
        let y = track_rect.top() + (track_rect.height() / 2.0).floor();
        let line = Rect::from_min_size(pos2(track_rect.left(), y - s.grid.track_h / 2.0), vec2(track_rect.width(), s.grid.track_h));
        crate::look::paint::track(ui.painter(), s, line, &stops, Some(spec.position(spec.default) as f32), spec.position(v) as f32, enabled);
        let grip = crate::look::paint::Grip { state: kit_state, moved: (v - spec.default).abs() > 1e-9 };
        crate::look::paint::thumb(ui.painter(), s, tx, y, grip);
    } else {
        // (Classic's tracks stay flat)
        paint_track(ui, track_rect, &spec.track, Shade::Plain, &t, tx, ring);
        let p = ui.painter();
        let ring_c = if !enabled {
            t.text_disabled
        } else if hovered {
            t.thumb_hover
        } else {
            t.thumb
        };
        p.circle_filled(pos2(tx, track_rect.center().y), ring, ring_c);
        p.circle_stroke(pos2(tx, track_rect.center().y), ring, Stroke::new(1.0, t.chrome));
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    out
}

pub(crate) const PILL_H: f32 = 40.0;

pub fn pill(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, more: bool) -> SliderOut {
    pill_slider(ui, spec, value, enabled, None, more)
}

const PILL_HOLD: f64 = 0.5;

fn pill_slider(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label_override: Option<&str>, more: bool) -> SliderOut {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let (row, _) = ui.allocate_exact_size(vec2(w, PILL_H + 4.0), Sense::hover());
    let pill = row.shrink2(vec2(0.0, 2.0));
    let radius = pill.height() / 2.0;
    let name = crate::i18n::tr(label_override.unwrap_or(spec.label)).to_string();

    let k = text_scale(&slider_font(ui));
    let font = t.semibold(13.0 * k);
    let value_font = t.font(13.0 * k);
    let id = ui.id().with(spec.id);
    let value_w = (72.0 * k).min(pill.width() * 0.4);
    let value_rect = Rect::from_min_max(pos2(pill.right() - radius * 0.6 - value_w, pill.top()), pos2(pill.right() - radius * 0.6, pill.bottom()));
    let label_rect =
        Rect::from_min_max(pos2(pill.left() + radius * 0.6, pill.top()), pos2((value_rect.left() - 6.0).max(pill.left()), pill.bottom()));
    let resp = ui.interact(pill, id, if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let value_resp = ui.interact(value_rect, id.with("value"), if enabled { Sense::click() } else { Sense::hover() });
    register(ui.ctx(), format!("slider:{}", spec.id), pill);
    register(ui.ctx(), format!("sliderLabel:{}", spec.id), label_rect);
    register(ui.ctx(), format!("sliderValue:{}", spec.id), value_rect);
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, value, name.clone()));
    let shown = shown_value(spec, value);
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_min_numeric_value(spec.min);
        node.set_max_numeric_value(spec.max);
        node.set_numeric_value_step(spec.step);
        node.set_value(shown);
        if enabled {
            node.add_action(egui::accesskit::Action::Increment);
            node.add_action(egui::accesskit::Action::Decrement);
        }
    });
    if enabled && (resp.clicked() || resp.drag_started()) {
        resp.request_focus();
    }

    if resp.has_focus() {
        let lock = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, lock));
    }
    let mut out = SliderOut::default();
    if more && enabled {
        let held_id = id.with("more-held");
        let held = ui.input(|i| i.pointer.press_start_time().map(|t| i.time - t).unwrap_or(0.0));
        let still = ui.input(|i| match (i.pointer.press_origin(), i.pointer.interact_pos()) {
            (Some(a), Some(b)) => a.distance(b) < 8.0,
            _ => true,
        });
        let fired: bool = ui.data(|m| m.get_temp(held_id)).unwrap_or(false);
        if resp.is_pointer_button_down_on() && !resp.dragged() {
            if !fired && held >= PILL_HOLD && still {
                out.more = true;
                ui.data_mut(|m| m.insert_temp(held_id, true));
            } else if !fired {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
        } else if fired && !resp.is_pointer_button_down_on() {
            ui.data_mut(|m| m.remove::<bool>(held_id));
        }
        if resp.secondary_clicked() {
            out.more = true;
        }
    }
    let snap = |v: f64| spec.snap(v);
    let mut v = value;

    let typing_id = id.with("typing");
    let field_id = format!("sliderField:{}", spec.id);
    let mut typing: Option<(String, u8)> = ui.data(|m| m.get_temp(typing_id));
    if enabled && typing.is_none() && value_resp.clicked() {
        typing = Some((shown_value(spec, value).trim_start_matches('+').to_string(), 0));
    }
    let pos_id = id.with("pill-pos");
    if let Some((mut text, frames)) = typing.take() {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(value_rect).layout(egui::Layout::right_to_left(egui::Align::Center)));
        let field = crate::text_field::TextField::singleline(&field_id, &mut text)
            .font(value_font.clone())
            .horizontal_align(egui::Align::RIGHT)
            .width(value_rect.width())
            .margin(egui::Margin::ZERO)
            .select_on_focus(true)
            .begin_edit(frames == 0)
            .show(&mut child);
        if frames < 2 && !matches!(field.ending, Some(crate::text_field::Ending::Return | crate::text_field::Ending::Escape)) {
            field.response.request_focus();
            typing = Some((text, frames.saturating_add(1)));
        } else if field.ending.is_some() || !field.editing || !enabled {
            let cancelled = !enabled || field.cancelled();
            if let Some(nv) = typed_value(spec, &text).filter(|nv| !cancelled && (nv - value).abs() > 1e-12) {
                out.value = Some(nv);
                out.drag_started = true;
                out.drag_stopped = true;
                v = nv;
            }
        } else {
            typing = Some((text, frames));
        }
        ui.data_mut(|m| match &typing {
            Some(t) => {
                m.insert_temp(typing_id, t.clone());
            }
            None => {
                m.remove::<(String, u8)>(typing_id);
            }
        });
    } else if resp.double_clicked() {
        out.reset = true;
        out.value = Some(spec.default);
        v = spec.default;
    } else {
        let early_id = id.with("drag-early");
        let pressed = enabled && resp.is_pointer_button_down_on();
        let was: bool = ui.data(|m| m.get_temp(early_id)).unwrap_or(false);
        let moved = ui.input(|i| match (i.pointer.press_origin(), i.pointer.interact_pos()) {
            (Some(a), Some(b)) => a.distance(b) >= DRAG_START,
            _ => false,
        });
        let start_now = enabled && !was && (resp.drag_started() || (pressed && moved));
        let dragging = start_now || (was && (pressed || resp.dragged()));
        let ended = was && !dragging;
        ui.data_mut(|m| {
            if dragging {
                m.insert_temp(early_id, true);
            } else {
                m.remove::<bool>(early_id);
            }
        });
        if start_now {
            out.drag_started = true;
            ui.data_mut(|m| m.insert_temp(pos_id, spec.position(value)));
        }
        if dragging {
            let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
            let dx = ui.input(|i| i.pointer.delta().x);
            let width = f64::from(pill.width().max(1.0));
            let start = ui.data(|m| m.get_temp::<f64>(pos_id)).unwrap_or_else(|| spec.position(value));
            let pos = (start + f64::from(dx) / width * fine).clamp(0.0, 1.0);
            ui.data_mut(|m| m.insert_temp(pos_id, pos));
            let nv = snap(spec.value_at(pos));
            if (nv - value).abs() > 1e-12 {
                out.value = Some(nv);
                v = nv;
            }
        }
        if ended || (!was && !dragging && resp.drag_stopped()) {
            out.drag_stopped = true;
            ui.data_mut(|m| m.remove::<f64>(pos_id));
        }

        let (inc, dec) = ui.input(|i| {
            i.events.iter().fold((false, false), |(inc, dec), e| match e {
                egui::Event::AccessKitActionRequest(r) if r.target_node == resp.id.accesskit_id() => {
                    (inc || r.action == egui::accesskit::Action::Increment, dec || r.action == egui::accesskit::Action::Decrement)
                }
                _ => (inc, dec),
            })
        });
        let pointer_in = ui.rect_contains_pointer(pill);
        if enabled && out.value.is_none() && (pointer_in || resp.has_focus() || inc || dec) {
            crate::popup_typeahead::own_arrows(ui);
            let (up, down, shift) = ui.input_mut(|i| {
                let shift = i.modifiers.shift;
                let m = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
                (i.consume_key(m, egui::Key::ArrowUp), i.consume_key(m, egui::Key::ArrowDown), shift)
            });
            let (up, down) = (up || inc, down || dec);
            if up || down {
                let nv = nudged(spec, value, if up { 1.0 } else { -1.0 } * if shift { 5.0 } else { 1.0 });
                if (nv - value).abs() > 1e-12 {
                    out.value = Some(nv);
                    out.drag_started = true;
                    out.drag_stopped = true;
                    v = nv;
                }
            }
        }

        let side_id = id.with("side-rem");
        let (dx, dy) = ui.input(|i| (i.smooth_scroll_delta.x, i.smooth_scroll_delta.y));
        if !enabled || out.value.is_some() || !pointer_in || dx.abs() <= dy.abs() {
            ui.data_mut(|m| m.remove::<f32>(side_id));
        } else {
            ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            let mut remainder = ui.data(|m| m.get_temp::<f32>(side_id)).unwrap_or(0.0);
            let steps = wheel_nudges(&mut remainder, dx);
            ui.data_mut(|m| m.insert_temp(side_id, remainder));
            let nv = nudged(spec, value, steps);
            if steps != 0.0 && (nv - value).abs() > 1e-12 {
                out.value = Some(nv);
                out.drag_started = true;
                out.drag_stopped = true;
                v = nv;
            }
        }
    }

    let p = ui.painter();
    let active = resp.dragged() || resp.has_focus();
    p.rect_filled(pill, radius, t.button);
    let to_x = |v: f64| pill.left() + spec.position(v) as f32 * pill.width();
    let (x0, x1) = (to_x(spec.default.clamp(spec.min, spec.max)), to_x(v));
    if (x1 - x0).abs() > 0.5 {
        let fill = Rect::from_x_y_ranges(x0.min(x1)..=x0.max(x1), pill.y_range());
        let c = if enabled { t.accent.gamma_multiply(if active { 0.75 } else { 0.55 }) } else { t.text_disabled.gamma_multiply(0.35) };
        p.with_clip_rect(fill.intersect(p.clip_rect())).rect_filled(pill, radius, c);
    }
    if let Some(stops) = track_stops(&spec.track) {
        let line = Rect::from_min_max(
            pos2(pill.left() + radius, pill.bottom() - 6.0),
            pos2((pill.right() - radius).max(pill.left() + radius), pill.bottom() - 4.0),
        );
        let n = stops.len().max(2) - 1;
        let segs = 32;
        let stop = |i: usize| stops.get(i.min(n)).copied().unwrap_or(t.track);
        for i in 0..segs {
            let (a, b) = (i as f32 / segs as f32, (i + 1) as f32 / segs as f32);
            let seg = (a * n as f32).floor() as usize;
            let c = lerp(stop(seg), stop(seg + 1), a * n as f32 - seg as f32);
            p.rect_filled(Rect::from_x_y_ranges(line.left() + line.width() * a..=line.left() + line.width() * b + 0.5, line.y_range()), 0.0, c);
        }
    }
    if spec.default > spec.min && spec.default < spec.max {
        p.vline(x0, pill.shrink(radius * 0.55).y_range(), Stroke::new(1.0, t.text_dim.gamma_multiply(0.5)));
    }
    if resp.hovered() && enabled && !active {
        p.rect_stroke(pill, radius, Stroke::new(1.0, t.accent.gamma_multiply(0.6)), StrokeKind::Inside);
    }
    let text_c = if enabled { t.text } else { t.text_disabled };
    let mut job = egui::text::LayoutJob::simple_singleline(name, font, text_c);
    job.wrap =
        egui::text::TextWrapping { max_width: label_rect.width().max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = p.layout_job(job);
    let gw = galley.size().x;
    p.galley(pos2(label_rect.left(), label_rect.center().y - galley.size().y / 2.0), galley, text_c);
    let mut after = label_rect.left() + gw;
    if (v - spec.default).abs() > 1e-9 && !spec.id.starts_with("wb.") {
        p.circle_filled(pos2(after + 7.0, label_rect.center().y), 2.5, t.pick);
        after += 10.0;
    }
    if more {
        let m = Rect::from_center_size(pos2(after + 12.0, label_rect.center().y), egui::Vec2::splat(12.0));
        crate::icons::paint(p, m, crate::icons::Icon::More, t.text_dim);
        register(ui.ctx(), format!("sliderMore:{}", spec.id), m);
    }
    if typing.is_none() {
        p.text(value_rect.right_center(), Align2::RIGHT_CENTER, shown_value(spec, v), value_font, text_c);
    }
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    out
}

struct SliderGeometry {
    label: Rect,
    track: Rect,
    value: Rect,
}

const PANEL_PAD_R: f32 = 16.0;

const TWO_ROW_EXTRA: f32 = 14.0;

const TWO_ROW_TEXT_H: f32 = 12.0;

const VALUE_W: f32 = 28.0;

/// Maximum width of the slider label column: room for names such as "Vignetting Midpoint" or
/// "Shadows Luminance" at [`LABEL_FONT`] (issue #346: names were cut off), while the track keeps
/// more than half the panel.
const MAX_LABEL_COL: f32 = 76.0;

impl SliderGeometry {
    fn new(row: Rect, label_col: f32, k: f32) -> Self {
        let (pad_l, pad_r, gap) = (12.0, PANEL_PAD_R, 8.0);
        let label = Rect::from_min_size(pos2(row.left() + pad_l, row.top()), vec2(label_col, row.height()));
        let value =
            Rect::from_min_max(pos2((row.right() - pad_r - VALUE_W * k).max(label.right()), row.top()), pos2(row.right() - pad_r, row.bottom()));
        let track_l = label.right() + gap;
        let track_r = (value.left() - gap).max(track_l + 1.0);
        let track = Rect::from_min_max(pos2(track_l, row.top()), pos2(track_r, row.bottom()));
        Self { label, track, value }
    }

    /// The new look's row: the label column, the track and the number from the kit's fluid columns
    /// ([`crate::look::Style::cols`]); the track takes what the label and the number leave.
    fn kit(ui: &Ui, row: Rect) -> Self {
        let s = crate::look::style_of(ui);
        // a card narrower than the panel (the mask brush's two halves) keeps shorter names in a narrower column
        let cols = match ui.ctx().data(|d| d.get_temp::<f32>(label_width_key())) {
            Some(label_w) => s.cols_with(row.width(), label_w),
            None => s.cols(row.width()),
        };
        let g = crate::look::Draw::of(ui).slider_geometry(&cols, row);
        let label = Rect::from_min_size(pos2(row.left() + cols.margin, row.top()), vec2(cols.label_w, row.height()));
        let track = Rect::from_min_max(pos2(g.track.left(), row.top()), pos2(g.track.right(), row.bottom()));
        Self { label, track, value: g.number }
    }

    fn two_rows(row: Rect, k: f32) -> Self {
        let (pad_l, pad_r) = (12.0, PANEL_PAD_R);

        let split = (row.bottom() - 14.0).max(row.top());
        let text_top = (split - TWO_ROW_TEXT_H * k).max(row.top());
        let value = Rect::from_min_max(pos2((row.right() - pad_r - VALUE_W * k).max(row.left() + pad_l), text_top), pos2(row.right() - pad_r, split));
        let label = Rect::from_min_max(pos2(row.left() + pad_l, text_top), pos2((value.left() - 8.0).max(row.left() + pad_l), split));
        let track_l = row.left() + pad_l + THUMB_RING;
        let track_r = (row.right() - pad_r - THUMB_RING).max(track_l + 1.0);
        let track = Rect::from_min_max(pos2(track_l, split), pos2(track_r, row.bottom()));
        Self { label, track, value }
    }

    /// A form row: the name in the label column (`label_w`), the track from the control column
    /// (the thumb at its minimum just inside it), the value at the right.
    fn form_kit(ui: &Ui, row: Rect, label_w: f32) -> Self {
        let s = crate::look::style_of(ui);
        let g = &s.grid;
        let label = Rect::from_min_size(row.left_top(), vec2(label_w.min(row.width()), row.height()));
        let value = Rect::from_min_max(pos2((row.right() - g.number_w).max(label.right()), row.top()), pos2(row.right(), row.bottom()));
        let ring = s.wheel[0] / 2.0;
        let track_l = label.right() + g.gutter + ring;
        let track_r = (value.left() - g.gutter - ring).max(track_l + 1.0);
        Self { label, track: Rect::from_min_max(pos2(track_l, row.top()), pos2(track_r, row.bottom())), value }
    }

    fn form(row: Rect, label_w: f32) -> Self {
        let pad_r = 8.0;
        let label = Rect::from_min_size(row.left_top(), vec2(label_w.min(row.width()), row.height()));
        let value = Rect::from_min_max(pos2((row.right() - pad_r - VALUE_W).max(label.right()), row.top()), pos2(row.right() - pad_r, row.bottom()));
        let track_l = label.right() + crate::dialog_frame::LABEL_GAP + THUMB_RING;
        let track_r = (value.left() - 12.0).max(track_l + 1.0);
        let track = Rect::from_min_max(pos2(track_l, row.top()), pos2(track_r, row.bottom()));
        Self { label, track, value }
    }
}

fn label_column(ui: &Ui, row_w: f32, font: &egui::FontId, k: f32) -> f32 {
    let key = egui::Id::new("slider-label-column");
    let lang = format!("{:?}/{}", crate::i18n::language(), font.size);
    let widest = match ui.data(|d| d.get_temp::<(String, f32)>(key)) {
        Some((l, w)) if l == lang => w,
        _ => {
            let t = Tokens::get(ui.ctx());
            let w = lcc_develop::controls::CONTROLS
                .iter()
                .chain(lcc_develop::controls::INDEXED)
                .map(|c| ui.painter().layout_no_wrap(crate::i18n::tr(c.label).to_string(), font.clone(), t.text_label).size().x)
                .fold(0.0_f32, f32::max)
                .ceil();
            ui.data_mut(|d| d.insert_temp(key, (lang, w)));
            w
        }
    };
    let max_col = max_label_col(row_w, k);
    widest.clamp(24.0_f32.min(max_col), max_col)
}

fn max_label_col(row_w: f32, k: f32) -> f32 {
    ((row_w - 48.0) * (0.34 * k).min(0.42)).clamp(24.0, MAX_LABEL_COL * k)
}

fn group_slot(layer: egui::LayerId) -> egui::Id {
    egui::Id::new(("slider-group", layer))
}

pub(crate) fn begin_slider_group(ui: &Ui, id: &str) {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|d| d.insert_temp(group_slot(ui.layer_id()), (egui::Id::new(("slider-names", id)), pass)));
}

pub(crate) fn slider_group<R>(ui: &mut Ui, id: &str, body: impl FnOnce(&mut Ui) -> R) -> R {
    let slot = group_slot(ui.layer_id());
    let outer = ui.data(|d| d.get_temp::<(egui::Id, u64)>(slot));
    begin_slider_group(ui, id);
    let out = body(ui);
    ui.data_mut(|d| match outer {
        Some(g) => {
            d.insert_temp(slot, g);
        }
        None => d.remove::<(egui::Id, u64)>(slot),
    });
    out
}

/// How far a slider moves per point of pointer travel in a frame that moved it `dx`, with
/// acceleration: 30 % for slow movement (up to 2 points a frame), rising to one for quick movement
/// (8 points or more).
fn drag_gain(dx: f32) -> f32 {
    const SLOW: f32 = 2.0;
    const FAST: f32 = 8.0;

    const MIN_GAIN: f32 = 0.3;
    let t = ((dx.abs() - SLOW) / (FAST - SLOW)).clamp(0.0, 1.0);
    MIN_GAIN + (1.0 - MIN_GAIN) * t
}

fn wheel_nudges(remainder: &mut f32, delta: f32) -> f64 {
    const POINTS_PER_STEP: f32 = crate::theme::WHEEL_LINE_POINTS;
    let total = (*remainder + delta).clamp(-10.0 * POINTS_PER_STEP, 10.0 * POINTS_PER_STEP);
    let steps = (total / POINTS_PER_STEP).trunc();
    *remainder = total - steps * POINTS_PER_STEP;
    f64::from(steps)
}

pub fn nudged(spec: &ControlSpec, value: f64, steps: f64) -> f64 {
    let step = spec.step.max(1e-9);
    let unit = if spec.id == "wb.temp" { 50.0 } else { (((spec.max - spec.min) / 200.0 / step).round().max(1.0)) * step };
    spec.snap(value + unit * steps)
}

/// The header of a Develop panel: it can be dragged, which moves the panel (`panels::classic::drag_to_reorder`), and in
/// the Classic layout it is the side panels' one header (`panels::classic::paint_header`) at the right-hand side.
pub fn section_header_draggable(
    ui: &mut Ui,
    id: &str,
    title: &str,
    open: bool,
    enabled: Option<bool>,
    badge: Option<&str>,
) -> (Response, Option<bool>) {
    use crate::panels::classic::{head, paint_header};
    if crate::theme::compact(ui.ctx()) {
        return dense_section_header(ui, id, title, open, enabled, badge, Sense::click_and_drag());
    }
    let title = crate::i18n::tr(title);
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), head::HEIGHT), Sense::click_and_drag());
    begin_slider_group(ui, id);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("section:{id}"), r);
    // from the inner edge: the eye, the badge, then the title beside the triangle
    let eye_room = if enabled.is_some() { 2.0 * head::BUTTON } else { head::MARGIN };
    let badge_room = badge.map_or(0.0, |b| BADGE_GAP + badge_galley(ui.painter(), b, &t).size().x + 2.0 * BADGE_PAD);
    let hovered = ui.rect_contains_pointer(r);
    let placed = paint_header(ui, r, crate::module::Edge::Right, title, open, hovered, eye_room + badge_room);
    if let Some(b) = badge {
        section_badge(ui, id, pos2(placed.title_end - badge_room, r.center().y), b, &t);
    }
    let mut toggled = None;
    if let Some(on) = enabled
        && (hovered || !on)
    {
        let left = ui.clip_rect().left().max(r.left());
        let eye = Rect::from_center_size(pos2(left + head::BUTTON, r.center().y), vec2(18.0, 18.0));
        toggled = section_eye(ui, id, eye, on);
    }
    let resp = if placed.elided { resp.on_hover_text(title) } else { resp };
    (resp, toggled)
}

/// The header of a fold inside a panel (a mask's Lens Blur).
pub fn section_header(ui: &mut Ui, id: &str, title: &str, open: bool, enabled: Option<bool>, badge: Option<&str>) -> (Response, Option<bool>) {
    if crate::theme::compact(ui.ctx()) {
        return dense_section_header(ui, id, title, open, enabled, badge, Sense::click());
    }
    let title = crate::i18n::tr(title);
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());

    begin_slider_group(ui, id);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("section:{id}"), r);
    let p = ui.painter();
    if ui.rect_contains_pointer(r) {
        p.rect_filled(r, 0.0, t.chrome.gamma_multiply(1.06));
    }
    let chev = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(16.0, 16.0));
    paint(p, chev, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.text_label);
    let galley = p.layout_no_wrap(title.to_string(), t.semibold(14.0), t.text);
    p.galley(pos2(r.left() + 32.0, r.center().y - galley.size().y / 2.0), galley.clone(), t.text);
    if let Some(b) = badge {
        section_badge(ui, id, pos2(r.left() + 32.0 + galley.size().x + 8.0, r.center().y), b, &t);
    }
    let mut toggled = None;

    if let Some(on) = enabled
        && (ui.rect_contains_pointer(r) || !on)
    {
        let eye = Rect::from_center_size(pos2(r.right() - 34.0, r.center().y), vec2(18.0, 18.0));
        toggled = section_eye(ui, id, eye, on);
    }
    (resp, toggled)
}

/// Between a header's title and its badge, and inside the badge on each side of its text.
const BADGE_GAP: f32 = 8.0;
const BADGE_PAD: f32 = 7.0;

fn badge_galley(p: &egui::Painter, text: &str, t: &Tokens) -> std::sync::Arc<egui::Galley> {
    p.layout_no_wrap(crate::i18n::tr(text).to_string(), t.font(9.5), t.accent)
}

fn section_badge(ui: &Ui, id: &str, at: Pos2, text: &str, t: &Tokens) {
    let p = ui.painter();
    let galley = badge_galley(p, text, t);
    let (h, pad) = (15.0, BADGE_PAD);
    let r = Rect::from_min_size(pos2(at.x, at.y - h / 2.0), vec2(galley.size().x + 2.0 * pad, h));
    p.rect(r, h / 2.0, t.accent.gamma_multiply(0.13), Stroke::new(1.0, t.accent.gamma_multiply(0.55)), egui::StrokeKind::Inside);
    p.galley(pos2(r.left() + pad, r.center().y - galley.size().y / 2.0), galley, t.accent);
    register(ui.ctx(), format!("sectionBadge:{id}"), r);
}

fn section_eye(ui: &mut Ui, id: &str, eye: Rect, on: bool) -> Option<bool> {
    let t = Tokens::get(ui.ctx());
    let er = ui.interact(eye, ui.id().with(("eye", id)), Sense::click());
    crate::widgets::announce_selected(&er, crate::i18n::tr("Show / hide"), on);
    register(ui.ctx(), format!("sectionEye:{id}"), eye);
    paint(ui.painter(), eye, Icon::Eye, if on { t.icon } else { t.text_disabled });
    if !on {
        ui.painter().line_segment([eye.left_bottom(), eye.right_top()], Stroke::new(1.5, t.text_disabled));
    }
    er.clicked().then_some(!on)
}

/// checkboxes line up on them (LAYOUT-DENSE, ported from OneSlips).
pub const PAD_L: f32 = 12.0;
pub const PAD_R: f32 = 12.0;

pub fn row_margin(ui: &Ui, classic: egui::Margin, top: i8, bottom: i8) -> egui::Margin {
    if let Some(s) = crate::look::dense(ui) {
        // the new look: the grid's margin on both sides
        egui::Margin { left: s.grid.margin as i8, right: s.grid.margin as i8, top, bottom }
    } else if crate::theme::compact(ui.ctx()) {
        egui::Margin { left: PAD_L as i8, right: PAD_R as i8, top, bottom }
    } else {
        classic
    }
}

pub fn row_caption(ui: &mut Ui, id: &str, text: &str) -> Response {
    let r = if crate::theme::compact(ui.ctx()) {
        let t = Tokens::get(ui.ctx());
        ui.label(egui::RichText::new(crate::i18n::tr(text)).font(t.font(11.0)).color(t.text_dim))
    } else {
        ui.label(crate::i18n::tr(text))
    };
    register(ui.ctx(), format!("label:{id}"), r.rect);
    r
}

/// Title size of a Compact sub-tool row (Defringe, SDR Rendition…): smaller and regular weight, so
/// it reads as part of its section.
pub(crate) const SUB_TITLE: f32 = 12.0;

pub(crate) fn section_fill(t: &Tokens, hovered: bool) -> Color32 {
    if hovered { t.section_band.lerp_to_gamma(t.text, 0.06) } else { t.section_band }
}

pub(crate) fn flyout_fill(t: &Tokens, hovered: bool) -> Option<Color32> {
    hovered.then(|| t.chrome.lerp_to_gamma(t.hover, 0.6))
}

pub(crate) fn paint_section_band(p: &egui::Painter, r: Rect, t: &Tokens, hovered: bool) {
    p.rect_filled(r, 0.0, section_fill(t, hovered));
    p.rect_filled(Rect::from_min_max(r.left_top(), pos2(r.right(), r.top() + 1.0)), 0.0, t.divider);
}

fn dense_section_header(
    ui: &mut Ui,
    id: &str,
    title: &str,
    open: bool,
    enabled: Option<bool>,
    badge: Option<&str>,
    sense: Sense,
) -> (Response, Option<bool>) {
    let title = crate::i18n::tr(title);
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, crate::theme::COMPACT_SECTION_H), sense);
    begin_slider_group(ui, id);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("section:{id}"), r);
    // the new look's raised bar with its seam, chevron and title
    let s = crate::look::style_of(ui);
    let state = if resp.has_focus() {
        crate::look::State::Focused
    } else if ui.rect_contains_pointer(r) {
        crate::look::State::Hover
    } else {
        crate::look::State::Normal
    };
    crate::look::Draw::of(ui).header(r, title, open, state);
    if let Some(b) = badge {
        let tw = ui.painter().layout_no_wrap(title.to_string(), t.font(s.text.title), t.text).size().x;
        let x = r.left() + s.grid.margin + s.grid.tick + s.grid.pad + tw + 7.0;
        // the kit's quiet badge (as a file type's), readable on the bar
        let d = crate::look::Draw::of(ui);
        let text = crate::i18n::tr(b);
        let _ = id;
        if ui.visuals().dark_mode {
            d.badge(x - 4.0 + d.badge_w(text), r.center().y, text);
        } else {
            // on the light bar the dark plate takes white text, so it reads in Silver and Paper
            let g = &s.grid;
            let w = d.badge_w(text);
            let plate = Rect::from_min_size(pos2(x - 4.0, r.center().y - g.badge_h / 2.0), vec2(w, g.badge_h));
            ui.painter().rect_filled(plate, 2.0, Color32::from_gray(0x4a));
            ui.painter().text(plate.center(), Align2::CENTER_CENTER, text, egui::FontId::proportional(s.text.body), Color32::WHITE);
        }
    }
    let mut toggled = None;
    if let Some(on) = enabled
        && (ui.rect_contains_pointer(r) || !on)
    {
        let eye = Rect::from_center_size(pos2(r.right() - PAD_R - 8.0, r.center().y), vec2(15.0, 15.0));
        toggled = section_eye(ui, id, eye, on);
    }
    (resp, toggled)
}

fn section_folds_id() -> egui::Id {
    egui::Id::new("persisted-section-folds")
}

pub fn sync_section_folds(ctx: &egui::Context, saved: &mut std::collections::BTreeMap<String, bool>) {
    let changed: Option<(bool, std::collections::BTreeMap<String, bool>)> = ctx.data(|d| d.get_temp(section_folds_id()));
    if let Some((true, folds)) = changed {
        *saved = folds;
    }
    ctx.data_mut(|d| d.insert_temp(section_folds_id(), (false, saved.clone())));
}

pub fn folding_section<R>(
    ui: &mut Ui,
    key: &str,
    title: impl Into<egui::WidgetText>,
    default_open: bool,
    body: impl FnOnce(&mut Ui) -> R,
) -> egui::CollapsingResponse<R> {
    let id = section_folds_id();
    let open = ui
        .ctx()
        .data(|d| d.get_temp::<(bool, std::collections::BTreeMap<String, bool>)>(id))
        .and_then(|(_, m)| m.get(key).copied())
        .unwrap_or(default_open);
    let title = title.into();
    // the new look: the section bar of the panels, the body under it inset by one gutter
    if let Some(s) = crate::look::dense(ui) {
        let name = title.text().to_string();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), s.grid.header_h), Sense::hover());
        let header_response = crate::look::parts::header(ui, rect, ("folding-section", key), &name, open, crate::look::PLAIN);
        register(ui.ctx(), format!("section:{key}"), rect);
        let mut returned = None;
        let mut body_response = None;
        if open {
            let g = s.grid;
            let framed = egui::Frame::new().inner_margin(egui::Margin::symmetric(g.margin as i8, g.step as i8)).show(ui, |ui| body(ui));
            body_response = Some(framed.response);
            returned = Some(framed.inner);
        }
        if header_response.clicked() {
            ui.ctx().data_mut(|d| {
                let (dirty, folds) = d.get_temp_mut_or_default::<(bool, std::collections::BTreeMap<String, bool>)>(id);
                *dirty = true;
                folds.insert(key.to_string(), !open);
            });
        }
        return egui::CollapsingResponse { header_response, body_response, body_returned: returned, openness: if open { 1.0 } else { 0.0 } };
    }
    let r = egui::CollapsingHeader::new(title).id_salt(("folding-section", key)).open(Some(open)).show(ui, body);
    if r.header_response.clicked() {
        ui.ctx().data_mut(|d| {
            let (dirty, folds) = d.get_temp_mut_or_default::<(bool, std::collections::BTreeMap<String, bool>)>(id);
            *dirty = true;
            folds.insert(key.to_string(), !open);
        });
    }
    r
}

pub(crate) fn name_columns(ui: &Ui) -> Option<(f32, f32, f32, egui::FontId)> {
    if crate::theme::slider_layout(ui.ctx()) == crate::theme::SliderLayout::TwoRows {
        return None;
    }
    let font = slider_font(ui);
    let k = text_scale(&font);
    let w = ui.available_width();
    let col = label_column(ui, w, &font, k);
    if crate::theme::compact(ui.ctx()) {
        let cols = crate::look::style_of(ui).cols(w);
        return Some((cols.margin, cols.label_w, cols.gutter, font));
    }
    Some((12.0, col, 8.0, font))
}

pub fn divider(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    if let Some(s) = crate::look::dense(ui) {
        // cut in: a dark line and the light line under it
        let (r, _) = ui.allocate_exact_size(vec2(w, 2.0 * s.grid.line), Sense::hover());
        crate::look::paint::rule(ui.painter(), s, r.left(), r.right(), r.top());
        return;
    }
    let (r, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, t.divider);
}

pub fn flyout_row(ui: &mut Ui, id: &str, title: &str, icon: Icon, open: bool) -> Response {
    if crate::theme::compact(ui.ctx()) {
        return dense_flyout_row(ui, id, title, icon, open);
    }
    let title = crate::i18n::tr(title);
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let (outer, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
    let r = Rect::from_min_max(pos2(outer.left() + 16.0, outer.top() + 4.0), pos2(outer.right() - 16.0, outer.bottom() - 4.0));
    let resp = ui.interact(r, ui.id().with(("flyout", id)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("flyout:{id}"), r);
    let p = ui.painter();
    p.rect_filled(r, 4.0, if resp.hovered() { t.hover.gamma_multiply(0.8) } else { t.inset });
    let tile = Rect::from_min_size(pos2(r.left() + 4.0, r.top() + 4.0), vec2(r.height() - 8.0, r.height() - 8.0));
    p.rect_filled(tile, 3.0, t.chrome.gamma_multiply(1.15));
    paint(p, tile.shrink(3.0), icon, t.text_label);
    p.text(pos2(tile.right() + 10.0, r.center().y), Align2::LEFT_CENTER, title, t.semibold(13.0), t.text_label);
    paint(
        p,
        Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(16.0, 16.0)),
        if open { Icon::ChevronDown } else { Icon::ChevronLeft },
        t.text_label,
    );
    resp
}

pub const DENSE_ROW_H: f32 = 22.0;

/// above it (LAYOUT-DENSE, ported from OneSlips).
fn dense_flyout_row(ui: &mut Ui, id: &str, title: &str, icon: Icon, open: bool) -> Response {
    let title = crate::i18n::tr(title);
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let (outer, _) = ui.allocate_exact_size(vec2(w, DENSE_ROW_H), Sense::hover());
    let r = Rect::from_min_max(pos2(outer.left() + PAD_L - 4.0, outer.top() + 1.0), pos2(outer.right() - PAD_R + 4.0, outer.bottom() - 1.0));
    let resp = ui.interact(r, ui.id().with(("flyout", id)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("flyout:{id}"), r);
    let p = ui.painter();
    if let Some(fill) = flyout_fill(&t, resp.hovered()) {
        p.rect_filled(r, t.radius(crate::theme::DENSE_RADIUS), fill);
    }

    let tile = Rect::from_center_size(pos2(r.left() + 4.0 + 16.0 - 5.0, r.center().y), vec2(13.0, 13.0));
    paint(p, tile, icon, t.text_dim);
    p.text(pos2(tile.right() + 6.0, r.center().y), Align2::LEFT_CENTER, title, t.font(SUB_TITLE), t.text_label);
    paint(
        p,
        Rect::from_center_size(pos2(r.right() - 4.0 - 6.0, r.center().y), vec2(12.0, 12.0)),
        if open { Icon::ChevronDown } else { Icon::ChevronLeft },
        t.text_dim,
    );
    resp
}

pub fn text_button(ui: &mut Ui, id: &str, label: &str, active: bool) -> Response {
    text_button_sized(ui, id, label, active, None)
}

pub fn text_button_wide(ui: &mut Ui, id: &str, label: &str, active: bool, width: f32) -> Response {
    text_button_sized(ui, id, label, active, Some(width))
}

/// The width [`text_button`] takes for `label`, already translated: what a row leaves for a button that follows.
pub fn text_button_width(ui: &Ui, label: &str) -> f32 {
    text_button_metrics(ui, label, None).1.x
}

/// A text button's label, laid out, and its size.
fn text_button_metrics(ui: &Ui, label: &str, width: Option<f32>) -> (std::sync::Arc<egui::Galley>, egui::Vec2) {
    let t = Tokens::get(ui.ctx());
    let finger = crate::dialog_frame::finger_sized(ui);
    let dense = t.dense && !finger;
    let font = t.semibold(if finger {
        14.0
    } else if dense {
        11.0
    } else {
        11.5
    });
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, t.text);
    let w = width.filter(|w| w.is_finite()).unwrap_or(galley.size().x + if finger { 28.0 } else { 18.0 });
    let size = vec2(
        w.max(if finger {
            56.0
        } else if dense {
            34.0
        } else {
            37.0
        }),
        if finger {
            40.0
        } else if dense {
            DENSE_ROW_H - 2.0
        } else {
            24.0
        },
    );
    (galley, size)
}

fn text_button_sized(ui: &mut Ui, id: &str, label: &str, active: bool, width: Option<f32>) -> Response {
    let label = if id.starts_with("labelSet-") { label } else { crate::i18n::tr(label) };
    let t = Tokens::get(ui.ctx());
    let finger = crate::dialog_frame::finger_sized(ui);
    let dense = t.dense && !finger;
    let (galley, size) = text_button_metrics(ui, label, width);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, label));
    register(ui.ctx(), format!("button:{id}"), r);
    if dense && let Some(s) = crate::look::dense(ui) {
        let is = crate::look::Is { selected: active, enabled: ui.is_enabled() };
        let elided = crate::look::Draw::new(ui.painter(), s).key(r, crate::look::Mark::Text(label), crate::look::parts::state_of(&resp, is));
        return if elided { resp.on_hover_text(label) } else { resp };
    }
    let resp = if galley.size().x > r.width() { resp.on_hover_text(label) } else { resp };
    let fill = if active {
        t.pressed
    } else if resp.hovered() {
        t.hover
    } else {
        t.button
    };
    let p = ui.painter();

    let edge = if active { t.text_dim } else { t.button_border };
    p.rect(r, t.radius(if finger { 10.0 } else { 6.0 }), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    p.with_clip_rect(r.intersect(p.clip_rect())).galley(r.center() - galley.size() / 2.0, galley, t.text);
    resp
}

fn segment_metrics(ui: &Ui, labels: &[&str]) -> (egui::FontId, f32, f32, Vec<f32>) {
    let t = Tokens::get(ui.ctx());
    let finger = crate::dialog_frame::finger_sized(ui);
    let font = t.semibold(if finger { 13.5 } else { 11.5 });

    let (h, pad) = if finger {
        (34.0, 3.0)
    } else if t.dense {
        (crate::look::style_ctx(ui.ctx()).grid.control_h, 0.0)
    } else {
        (24.0, 2.0)
    };
    let widths: Vec<f32> = labels
        .iter()
        .map(|l| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), font.clone(), t.text).size().x + if finger { 26.0 } else { 16.0 })
        .collect();
    // the new look's joined keys share their row equally
    let widths = if t.dense && !finger {
        let widest = widths.iter().copied().fold(0.0, f32::max);
        vec![widest; widths.len()]
    } else {
        widths
    };
    (font, h, pad, widths)
}

pub fn segments_width(ui: &Ui, labels: &[&str]) -> f32 {
    let (_, _, pad, widths) = segment_metrics(ui, labels);
    widths.iter().sum::<f32>() + 2.0 * pad
}

pub fn segments(ui: &mut Ui, id: &str, labels: &[&str], chosen: Option<usize>) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let (font, h, pad, widths) = segment_metrics(ui, labels);
    let total = widths.iter().sum::<f32>() + 2.0 * pad;
    let mut clicked = None;
    let one_row = total <= ui.available_width();
    let draw = |ui: &mut Ui, range: std::ops::Range<usize>, clicked: &mut Option<usize>| {
        let w = range.clone().map(|i| widths.get(i).copied().unwrap_or(0.0)).sum::<f32>() + 2.0 * pad;
        let (track, _) = ui.allocate_exact_size(vec2(w, h + 2.0 * pad), Sense::hover());
        if t.dense && !crate::dialog_frame::finger_sized(ui) {
            let n = range.len();
            let d = crate::look::Draw::of(ui);
            let joints = d.joined(track, &[n]);
            let on_k = chosen.and_then(|c| c.checked_sub(range.start)).filter(|k| *k < n);
            for k in (0..n).filter(|k| Some(*k) != on_k).chain(on_k) {
                let (i, Some(j)) = (range.start + k, joints.get(k)) else { continue };
                let label = crate::i18n::tr(labels.get(i).copied().unwrap_or(""));
                let on = chosen == Some(i);
                let resp = ui.interact(j.content, ui.id().with((id, i)), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, label));
                register(ui.ctx(), format!("button:{id}-{i}"), j.content);
                let is = crate::look::Is { selected: on, enabled: ui.is_enabled() };
                d.joint(j, crate::look::Mark::Text(label), crate::look::parts::state_of(&resp, is));
                if resp.clicked() {
                    *clicked = Some(i);
                }
            }
            return;
        }
        ui.painter().rect_filled(track, t.radius((h + 2.0 * pad) / 2.0), t.button);
        let mut x = track.left() + pad;
        for i in range {
            let cw = widths.get(i).copied().unwrap_or(0.0);
            let cell = Rect::from_min_size(pos2(x, track.top() + pad), vec2(cw, h));
            x += cw;
            let label = crate::i18n::tr(labels.get(i).copied().unwrap_or(""));
            let resp = ui.interact(cell, ui.id().with((id, i)), Sense::click());
            let on = chosen == Some(i);
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, label));
            register(ui.ctx(), format!("button:{id}-{i}"), cell);
            if on {
                ui.painter().rect(cell, t.radius(h / 2.0), t.pressed, Stroke::new(1.0, t.text_dim.gamma_multiply(0.5)), StrokeKind::Inside);
            } else if resp.hovered() {
                ui.painter().rect_filled(cell, t.radius(h / 2.0), t.hover);
            }
            ui.painter().text(cell.center(), Align2::CENTER_CENTER, label, font.clone(), if on { t.text } else { t.text_label });
            if resp.clicked() {
                *clicked = Some(i);
            }
        }
    };
    if one_row {
        draw(ui, 0..labels.len(), &mut clicked);
    } else {
        ui.horizontal_wrapped(|ui| {
            for i in 0..labels.len() {
                draw(ui, i..i + 1, &mut clicked);
            }
        });
    }
    clicked
}

pub fn shared_width(room: f32, n: usize, gap: f32) -> f32 {
    let n = n.max(1) as f32;
    ((room - gap * (n - 1.0)) / n).floor().max(0.0)
}

pub fn segmented(ui: &mut Ui, id: &str, items: &[(&str, &str)], active: Option<usize>, per_row: usize) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let finger = crate::dialog_frame::finger_sized(ui);
    if crate::theme::compact(ui.ctx()) && !finger {
        return dense_segmented(ui, id, items, active, per_row);
    }
    let per_row = per_row.max(1);
    let (seg_h, font) = if finger { (44.0, t.semibold(14.0)) } else { (24.0, t.semibold(11.5)) };
    let gap = 4.0;
    let w = ui.available_width();
    let seg_w = ((w - gap * (per_row as f32 - 1.0)) / per_row as f32).max(24.0);
    let mut clicked = None;
    let rows = items.chunks(per_row).count();
    let outer_y = ui.spacing().item_spacing.y;
    for (row_i, row) in items.chunks(per_row).enumerate() {
        ui.spacing_mut().item_spacing.y = if row_i + 1 < rows { gap } else { outer_y };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (j, (label, key)) in row.iter().enumerate() {
                let label = crate::i18n::tr(label);
                let i = row_i * per_row + j;
                let (r, resp) = ui.allocate_exact_size(vec2(seg_w, seg_h), Sense::click());
                crate::widgets::announce_selected(&resp, label.to_string(), active == Some(i));
                register(ui.ctx(), format!("button:{id}-{key}"), r);
                let fill = if active == Some(i) {
                    t.pressed
                } else if resp.hovered() {
                    t.hover
                } else {
                    t.button
                };
                let p = ui.painter();
                p.rect(r, t.radius(4.0), fill, Stroke::new(1.0, t.button_border), StrokeKind::Inside);
                p.text(r.center(), Align2::CENTER_CENTER, label, font.clone(), t.text);
                if resp.clicked() {
                    clicked = Some(i);
                }
            }
        });
    }
    clicked
}

fn dense_segmented(ui: &mut Ui, id: &str, items: &[(&str, &str)], active: Option<usize>, per_row: usize) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let font = t.font(11.0);
    let w = ui.available_width().max(1.0);
    let widest =
        items.iter().map(|(l, _)| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), font.clone(), t.text).size().x).fold(0.0_f32, f32::max);
    let n = items.len().max(1);
    let per_row = if widest + 8.0 <= w / n as f32 { n } else { per_row.clamp(1, n) };
    let h = crate::look::style_of(ui).grid.control_h;
    let mut clicked = None;
    for (row_i, row) in items.chunks(per_row).enumerate() {
        let (track, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        // each row's keys fill it, as the kit's joined keys do
        let n = row.len();
        let d = crate::look::Draw::of(ui);
        let joints = d.joined(track.with_max_x(track.left() + track.width() * n as f32 / per_row as f32), &[n]);
        let on_k = active.and_then(|a| a.checked_sub(row_i * per_row)).filter(|k| *k < n);
        for j in (0..n).filter(|k| Some(*k) != on_k).chain(on_k) {
            let (Some((label, key)), Some(joint)) = (row.get(j), joints.get(j)) else { continue };
            let label = crate::i18n::tr(label);
            let i = row_i * per_row + j;
            let resp = ui.interact(joint.content, ui.id().with((id, i)), Sense::click());
            crate::widgets::announce_selected(&resp, label.to_string(), active == Some(i));
            register(ui.ctx(), format!("button:{id}-{key}"), joint.content);
            let is = crate::look::Is { selected: active == Some(i), enabled: ui.is_enabled() };
            let elided = d.joint(joint, crate::look::Mark::Text(label), crate::look::parts::state_of(&resp, is));
            let resp = if elided { resp.on_hover_text(label) } else { resp };
            if resp.clicked() {
                clicked = Some(i);
            }
        }
        // (in a row this space would go beside the keys, past the width they were given)
        if ui.layout().main_dir().is_vertical() {
            ui.add_space(2.0);
        }
    }
    clicked
}

/// [`segmented`] with icons: one row of equal icon segments, each with its label as hover text and
/// accessible name, addressable as `button:{id}-{key}`. Returns the clicked index.
pub fn icon_segmented(ui: &mut Ui, id: &str, items: &[(Icon, &str, &str)], active: Option<usize>) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let gap = 4.0;
    let n = items.len().max(1) as f32;
    let seg_w = ((ui.available_width() - gap * (n - 1.0)) / n).clamp(24.0, 40.0);
    let mut clicked = None;
    if let Some(s) = crate::look::dense(ui) {
        // the new look: icon keys joined into one strip
        let (track, _) = ui.allocate_exact_size(vec2(seg_w * n, s.grid.control_h), Sense::hover());
        let d = crate::look::Draw::of(ui);
        let joints = d.joined(track, &[items.len()]);
        for (i, (icon, label, key)) in
            items.iter().enumerate().filter(|(i, _)| active != Some(*i)).chain(items.iter().enumerate().filter(|(i, _)| active == Some(*i)))
        {
            let Some(joint) = joints.get(i) else { continue };
            let label = crate::i18n::tr(label);
            let on = active == Some(i);
            let resp = ui.interact(joint.content, ui.id().with((id, i)), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, label));
            register(ui.ctx(), format!("button:{id}-{key}"), joint.content);
            let is = crate::look::Is { selected: on, enabled: ui.is_enabled() };
            d.joint(joint, crate::look::Mark::Icon(*icon, label), crate::look::parts::state_of(&resp, is));
            if resp.on_hover_text(label).clicked() {
                clicked = Some(i);
            }
        }
        return clicked;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (i, (icon, label, key)) in items.iter().enumerate() {
            let label = crate::i18n::tr(label);
            let on = active == Some(i);
            let (r, resp) = ui.allocate_exact_size(vec2(seg_w, 24.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, label));
            register(ui.ctx(), format!("button:{id}-{key}"), r);
            let fill = if on {
                t.pressed
            } else if resp.hovered() {
                t.hover
            } else {
                t.button
            };
            let p = ui.painter();
            p.rect(r, t.radius(4.0), fill, Stroke::new(1.0, t.button_border), StrokeKind::Inside);
            let c = if on {
                t.pick
            } else if resp.hovered() {
                t.text
            } else {
                t.icon
            };
            paint(p, Rect::from_center_size(r.center(), vec2(18.0, 18.0)), *icon, c);
            if resp.on_hover_text(label).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

pub fn icon_button(ui: &mut Ui, id: &str, icon: Icon, size: egui::Vec2, active: bool, enabled: bool, tooltip: &str) -> Response {
    let tooltip = crate::i18n::tr(tooltip);
    icon_button_named(ui, id, icon, size, active, enabled, tooltip, tooltip)
}

pub fn command_tooltip(ui: &Ui, label: &str, shortcut: Option<&str>) -> String {
    command_tooltip_for(ui.ctx().os() == egui::os::OperatingSystem::Mac, label, shortcut)
}

/// [`command_tooltip`] for a caller that has no `Ui`: `label (shortcut)`, the shortcut written for `mac` or not.
pub fn command_tooltip_for(mac: bool, label: &str, shortcut: Option<&str>) -> String {
    let label = crate::i18n::tr(label);
    match shortcut {
        Some(sc) => format!("{label} ({})", crate::menubar::shortcut_text(sc, mac)),
        None => label.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn icon_button_named(ui: &mut Ui, id: &str, icon: Icon, size: egui::Vec2, active: bool, enabled: bool, name: &str, tooltip: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, active, name));
    register(ui.ctx(), format!("icon:{id}"), r);
    if let Some(s) = crate::look::dense(ui) {
        // the new look: an icon key
        let side = s.grid.control_h.min(size.x).min(size.y);
        let is = crate::look::Is { selected: active, enabled };
        crate::look::Draw::new(ui.painter(), s).key(
            Rect::from_center_size(r.center(), vec2(side, side)),
            crate::look::Mark::Icon(icon, name),
            crate::look::parts::state_of(&resp, is),
        );
        return if !tooltip.is_empty() { resp.on_hover_text(tooltip) } else { resp };
    }
    let p = ui.painter();
    let sq = Rect::from_center_size(r.center(), vec2(32.0f32.min(size.x), 32.0f32.min(size.y)));
    if active {
        p.rect_filled(sq, 4.0, t.tool_active);
    } else if resp.is_pointer_button_down_on() && enabled {
        p.rect_filled(sq, 4.0, t.pressed);
    } else if resp.hovered() && enabled {
        p.rect_filled(sq, 4.0, t.hover);
    }
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let c = if !enabled {
        t.text_disabled
    } else if active {
        t.pick
    } else if resp.hovered() {
        t.text
    } else {
        t.icon
    };
    let glyph = (size.x.min(size.y) * 0.62).min(22.0);
    paint(p, Rect::from_center_size(r.center(), vec2(glyph, glyph)), icon, c);
    if !tooltip.is_empty() { resp.on_hover_text(tooltip) } else { resp }
}

pub fn dropdown(ui: &mut Ui, id: &str, text: &str, font: egui::FontId, color: Color32) -> Response {
    dropdown_within(ui, id, text, font, color, f32::INFINITY)
}

pub fn dropdown_within(ui: &mut Ui, id: &str, text: &str, font: egui::FontId, color: Color32, max: f32) -> Response {
    if let Some(s) = crate::look::dense(ui) {
        // the new look: the sunken drop-down (field face, chevron at its end), as wide as its words
        let g = s.grid;
        let d = crate::look::Draw::of(ui);
        let want = d.wide(text) + 3.0 * g.pad + g.tick;
        let (r, _) = ui.allocate_exact_size(vec2(want.min(max).max(g.number_w), g.control_h), Sense::hover());
        register(ui.ctx(), format!("dropdown:{id}"), r);
        return crate::look::parts::dropdown(ui, r, ("dropdown", id), text, crate::look::parts::PLAIN);
    }
    let t = Tokens::get(ui.ctx());
    let galley = one_line(ui.painter(), text, font, color, max - 20.0);
    let elided = galley.elided;
    let size = vec2(galley.size().x + 20.0, galley.size().y.max(20.0));
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, text));
    register(ui.ctx(), format!("dropdown:{id}"), r);
    let c = if resp.hovered() { t.text } else { color };
    ui.painter().galley(pos2(r.left(), r.center().y - galley.size().y / 2.0), galley, c);
    paint(ui.painter(), Rect::from_center_size(pos2(r.right() - 10.0, r.center().y), vec2(16.0, 16.0)), Icon::ChevronDown, c);
    if elided { resp.on_hover_text(text) } else { resp }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_slider_drags_move_less_than_the_pointer_and_quick_ones_keep_up() {
        assert!(drag_gain(0.5) < 1.0 && drag_gain(0.5) > 0.0);
        assert!(drag_gain(-1.0) <= drag_gain(5.0));
        assert!((drag_gain(40.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn nudges_are_a_sensible_step() {
        let spec = |id, min, max, step| ControlSpec {
            id,
            label: "",
            section: lcc_develop::controls::Section::Light,
            min,
            max,
            default: 0.0,
            step,
            decimals: 2,
            track: Track::Plain,
            shade: lcc_develop::Shade::Plain,
        };
        assert!((nudged(&spec("light.exposure", -5.0, 5.0, 0.01), 0.0, 1.0) - 0.05).abs() < 1e-9);
        assert_eq!(nudged(&spec("light.contrast", -100.0, 100.0, 1.0), 10.0, -5.0), 5.0);
        assert_eq!(nudged(&spec("wb.temp", 2000.0, 50000.0, 1.0), 6500.0, 1.0), 6550.0);
        assert_eq!(nudged(&spec("light.contrast", -100.0, 100.0, 1.0), 99.0, 5.0), 100.0, "clamped");
    }

    #[test]
    fn wheel_steps_accumulate_small_movements_and_preserve_direction() {
        let notch = crate::theme::WHEEL_LINE_POINTS;
        let mut remainder = 0.0;
        assert_eq!(wheel_nudges(&mut remainder, notch * 0.375), 0.0);
        assert_eq!(wheel_nudges(&mut remainder, notch * 0.625), 1.0);
        assert_eq!(remainder, 0.0);
        assert_eq!(wheel_nudges(&mut remainder, -notch * 2.5), -2.0);
        assert_eq!(wheel_nudges(&mut remainder, -notch * 0.5), -1.0);
        assert_eq!(remainder, 0.0);
        assert_eq!(wheel_nudges(&mut remainder, notch), 1.0, "a single notch is a single nudge");
        assert_eq!(remainder, 0.0);
        assert_eq!(wheel_nudges(&mut remainder, notch * 50.0), 10.0, "a single huge event is capped");
    }

    #[test]
    fn a_slow_shift_drag_adds_up() {
        let ctx = egui::Context::default();
        let temp = lcc_develop::controls::find("wb.temp").unwrap();
        let mut value = 7000.0;
        let frame = |time: f64, events: Vec<egui::Event>, value: f64| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 120.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = SliderOut::default();
            ctx.run_ui(input, |ui| out = slider(ui, temp, value, true, None)).textures_delta.clear();
            let track = take_registry(&ctx).into_iter().find(|(id, _)| id == "slider:wb.temp").unwrap().1;
            (out, track)
        };

        let (_, track) = frame(0.0, vec![egui::Event::ModifiersChanged(egui::Modifiers::SHIFT)], value);
        let mut at = pos2(track.left() + temp.position(value) as f32 * track.width(), track.center().y);
        let press =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::SHIFT };
        frame(0.1, vec![egui::Event::PointerMoved(at), press(at, true)], value);
        let moves = 60;
        for i in 0..moves {
            at.x += 1.0;
            let (out, _) = frame(0.2 + f64::from(i) * 0.02, vec![egui::Event::PointerMoved(at)], value);
            value = out.value.unwrap_or(value);
        }
        frame(2.0, vec![press(at, false)], value);

        let lo = temp.value_at(temp.position(7000.0) + f64::from(moves - 10) / f64::from(track.width()) * 0.1);
        let hi = temp.value_at(temp.position(7000.0) + f64::from(moves) / f64::from(track.width()) * 0.1);
        assert!(value >= lo - 50.0 && value <= hi + 50.0 && value > 7000.0, "{value} K, expected {lo:.0}–{hi:.0} K");
    }

    #[test]
    fn typed_values_are_stepped_and_clamped() {
        let exposure = lcc_develop::controls::find("light.exposure").unwrap();
        let contrast = lcc_develop::controls::find("light.contrast").unwrap();
        let temp = lcc_develop::controls::find("wb.temp").unwrap();
        assert_eq!(typed_value(exposure, "1.5"), Some(1.5));
        assert_eq!(typed_value(exposure, " +0,25 "), Some(0.25));
        assert_eq!(typed_value(exposure, "-12"), Some(exposure.min), "clamped");
        assert_eq!(typed_value(contrast, "33.4"), Some(33.0), "on the control's steps");
        assert_eq!(typed_value(contrast, "-20 %"), Some(-20.0));
        assert_eq!(typed_value(temp, "5600 K"), Some(5600.0));
        for bad in ["", "abc", "1.2.3", "NaN", "inf", "--1"] {
            assert_eq!(typed_value(contrast, bad), None, "{bad:?}");
        }
    }

    /// A typed value and a keyboard nudge land where [`ControlSpec::snap`] puts the same number, for every control and
    /// for values inside, at the ends of and far outside its range (one snap rule: a slider path re-inlining its own
    /// rounding would show here). One deliberate difference: a non-finite typed number is refused (`None`, the slider
    /// keeps its value) where `snap` gives the default; a nudge from a non-number gives the default, as `snap` does (on
    /// its steps).
    #[test]
    fn typed_values_and_nudges_land_where_snap_does() {
        for spec in lcc_develop::controls::CONTROLS {
            let span = spec.max - spec.min;
            let probes = [
                spec.min - 1e6,
                spec.min - span,
                spec.min,
                spec.min + 0.499 * spec.step,
                spec.min + 0.5 * spec.step,
                spec.min + 0.501 * spec.step,
                spec.default,
                spec.min + span / 3.0,
                spec.max - 0.5 * spec.step,
                spec.max,
                spec.max + span,
                spec.max + 1e6,
                1e300,
                -1e300,
            ];
            for v in probes {
                assert_eq!(typed_value(spec, &format!("{v}")), Some(spec.snap(v)), "{} typed {v}", spec.id);
                assert_eq!(nudged(spec, v, 0.0), spec.snap(v), "{} nudged {v}", spec.id);
            }
            assert_eq!(typed_value(spec, "NaN"), None, "{}", spec.id);
            // (the default as `snap` puts it on the steps: a step like 0.01 leaves one ulp of float noise)
            assert_eq!(nudged(spec, f64::NAN, 1.0), spec.snap(spec.default), "{}", spec.id);
        }
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    #[test]
    fn custom_widgets_describe_themselves() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        ctx.enable_accesskit();
        let spec = lcc_develop::controls::find("light.exposure").unwrap();
        let mut found = Vec::new();
        let mut ranges = Vec::new();
        for _ in 0..3 {
            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = slider(ui, spec, 0.5, true, None);
                let _ = text_button(ui, "auto", "Auto", false);
                let _ = icon_button(ui, "trash", Icon::Trash, vec2(24.0, 24.0), false, true, "Delete mask");
                let _ = icon_button_named(ui, "rotl", Icon::RotateLeft, vec2(28.0, 24.0), false, true, "Rotate Left", "Rotate Left (Ctrl+[)");
                let _ = icon_segmented(ui, "ov", &[(Icon::OverlayThirds, "Thirds", "thirds"), (Icon::OverlayNone, "None", "none")], Some(0));
            });
            let mut out = out;
            out.textures_delta.clear();
            if let Some(update) = out.platform_output.accesskit_update.take() {
                ranges = update
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.role() == egui::accesskit::Role::Slider)
                    .map(|(_, n)| (n.min_numeric_value(), n.max_numeric_value()))
                    .collect();
                found = update
                    .nodes
                    .iter()
                    .map(|(_, n)| (format!("{:?}", n.role()), n.label().unwrap_or_default().to_string(), n.numeric_value()))
                    .collect();
            }
        }
        let has = |role: &str, label: &str| found.iter().any(|(r, l, _)| r == role && l == label);
        assert!(has("Slider", "Exposure"), "{found:?}");
        assert!(found.iter().any(|(r, l, v)| r == "Slider" && l == "Exposure" && *v == Some(0.5)), "the slider's value: {found:?}");
        assert!(ranges.contains(&(Some(spec.min), Some(spec.max))), "the slider's range: {ranges:?}");
        assert!(has("Button", "Auto"), "{found:?}");
        assert!(has("Button", "Delete mask"), "{found:?}");
        assert!(has("Button", "Rotate Left"), "an icon button is named by its label, not its hover text: {found:?}");
        assert!(has("Button", "Thirds") && has("Button", "None"), "icon segments are named: {found:?}");
    }
}

pub(crate) fn screen_reader_name(ctx: &egui::Context, id: egui::Id, name: &str) {
    ctx.accesskit_node_builder(id, |node| node.set_label(name.to_string()));
}

pub(crate) fn announce(resp: &egui::Response, name: impl Into<String>) {
    let name = name.into();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, resp.enabled(), name.clone()));
}

pub(crate) fn announce_selected(resp: &egui::Response, name: impl Into<String>, selected: bool) {
    let name = name.into();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, resp.enabled(), selected, name.clone()));
}

pub(crate) fn named(r: egui::Response, name: &str) -> egui::Response {
    screen_reader_name(&r.ctx, r.id, name);
    r
}

pub(crate) fn one_line(painter: &egui::Painter, text: &str, font: egui::FontId, color: Color32, max: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max.max(1.0));
    painter.layout_job(job)
}

pub(crate) fn elide_head(text: &str, max: f32, width: impl Fn(&str) -> f32) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let mut rest = text;
    while let Some(i) = rest.find('/') {
        rest = rest.get(i + 1..).unwrap_or("");
        let cand = format!("…/{rest}");
        if width(&cand) <= max {
            return cand;
        }
    }
    let n = rest.chars().count();
    for keep in (1..n).rev() {
        let cand: String = rest.chars().take(keep).chain(std::iter::once('…')).collect();
        if width(&cand) <= max {
            return cand;
        }
    }
    "…".to_string()
}

#[cfg(test)]
#[path = "widgets/tests_numeric_entry.rs"]
mod numeric_entry_tests;

pub fn arrows_go_to_a_slider(ctx: &egui::Context, widgets: &[(String, egui::Rect)]) -> bool {
    let pointer = ctx.input(|i| i.pointer.hover_pos());

    let over = pointer.is_some_and(|p| {
        widgets.iter().any(|(id, r)| {
            id.starts_with("slider:") && Rect::from_min_max(pos2(r.left() - 24.0, r.top() - 22.0), pos2(r.right() + 22.0, r.bottom())).contains(p)
        })
    });
    let focused = ctx.data(|d| d.get_temp::<egui::Id>(focused_slider_key())).is_some_and(|id| ctx.memory(|m| m.has_focus(id)));
    over || focused
}
#[cfg(test)]
#[path = "widgets/tests_slider_reset.rs"]
mod slider_reset_tests;

fn focused_slider_key() -> egui::Id {
    egui::Id::new("app-focused-slider")
}

fn wheel_slider_key() -> egui::Id {
    egui::Id::new("app-wheel-slider")
}

pub fn slider_has_focus(ctx: &egui::Context) -> bool {
    let focused = ctx.memory(|m| m.focused());
    focused.is_some() && focused == ctx.data(|d| d.get_temp::<egui::Id>(focused_slider_key()))
}
