use crate::widgets::FollowFocus as _;
use egui::{Id, Rect, Ui};

pub const SCREEN_MARGIN: f32 = 32.0;

const MIN_BODY: f32 = 60.0;

const GUESS_CHROME: f32 = 64.0;
const GUESS_FOOTER: f32 = 44.0;

/// The least height left for windows under a title bar, on a screen with less than that and the bar.
const MIN_USABLE_H: f32 = 160.0;

fn title_bar_key(ctx: &egui::Context) -> Id {
    Id::new("title-bar-height").with(ctx.viewport_id())
}

/// Noted at the start of each frame: how tall the title bar is that this window's content lies under (macOS draws the
/// window buttons over the app's own top bar and moves the window by it), 0 where there is none.
pub fn note_title_bar(ctx: &egui::Context, height: f32) {
    // (the key asks the context for its viewport, so it is made before the memory is locked)
    let key = title_bar_key(ctx);
    ctx.data_mut(|d| d.insert_temp(key, height));
}

/// Where dialogs and other windows may be: the screen below the title bar. Under the bar a window's own title is
/// hard to drag, since the system can take the press.
pub fn usable_rect(ctx: &egui::Context) -> Rect {
    let (screen, key) = (ctx.content_rect(), title_bar_key(ctx));
    let bar = ctx.data(|d| d.get_temp::<f32>(key)).unwrap_or(0.0);
    below_title_bar(screen, bar)
}

fn below_title_bar(screen: Rect, bar: f32) -> Rect {
    let bar = if bar.is_finite() { bar.min(screen.height() - MIN_USABLE_H).max(0.0) } else { 0.0 };
    screen.with_min_y(screen.top() + bar)
}

pub fn max_window_height(ctx: &egui::Context) -> f32 {
    (usable_rect(ctx).height() - 2.0 * SCREEN_MARGIN).max(MIN_BODY * 2.0)
}

/// Notes whether the window `id` has a height of its own (the user's, or the one it opens at), which its [`ModalLayout`]
/// then fills, instead of being as tall as its content.
pub fn set_fills(ctx: &egui::Context, id: Id, on: bool) {
    ctx.data_mut(|d| d.insert_temp(id.with("dialog-fills"), on));
}

/// Whether the window `id` has a height its content fills ([`set_fills`]).
pub fn fills(ctx: &egui::Context, id: Id) -> bool {
    ctx.data(|d| d.get_temp::<bool>(id.with("dialog-fills"))).unwrap_or(false)
}

/// In a window with a height of its own: its body has `room` and needs `least`. The window is then never made shorter
/// than leaves it that ([`least_height`]).
pub fn note_body_room(ctx: &egui::Context, id: Id, room: f32, least: f32) {
    ctx.data_mut(|d| d.insert_temp(id.with("dialog-body-short"), least - room));
}

/// After the window `id` was drawn `height` tall: how short it can be, by what [`note_body_room`] said of its body.
pub(crate) fn note_least_height(ctx: &egui::Context, id: Id, height: f32) {
    let Some(short) = ctx.data(|d| d.get_temp::<f32>(id.with("dialog-body-short"))) else { return };
    remember(ctx, id.with("dialog-least-height"), (height + short).max(0.0));
}

/// The least height the window `id` was found to need, 0 when it isn't known.
pub(crate) fn least_height(ctx: &egui::Context, id: Id) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(id.with("dialog-least-height"))).unwrap_or(0.0)
}

fn filled_body_key() -> Id {
    Id::new("dialog-filled-body")
}

/// The height for the one list of a dialog's body when the window has a height of its own: what the rest of the body
/// leaves of it (as measured last frame), at least `least`. `None` in a window that is as tall as its content.
pub fn filled_list(ui: &Ui, preferred: f32, least: f32) -> Option<f32> {
    let (id, room) = ui.ctx().data(|d| d.get_temp::<Option<(Id, f32)>>(filled_body_key())).flatten()?;
    let key = id.with("dialog-filled-list");
    let (last, content) =
        ui.ctx().data(|d| (d.get_temp::<f32>(key).unwrap_or(preferred), d.get_temp::<f32>(id.with("dialog-body-height")).unwrap_or(room)));
    // (under a point is rounding)
    let spare = if (room - content).abs() > 1.0 { room - content } else { 0.0 };
    let h = (last + spare).min(room).max(least);
    remember(ui.ctx(), key, h);
    Some(h)
}

pub struct ModalLayout {
    id: Id,
    /// The window has a height of its own: the body takes what the header and the footer leave of it.
    fills: bool,
    /// The width of the window's content.
    width: f32,

    max_content: f32,
    top: f32,
    body_bottom: Option<f32>,
}

impl ModalLayout {
    pub fn begin(ui: &Ui, id: Id) -> Self {
        Self::begin_with_max(ui, id, max_window_height(ui.ctx()))
    }

    fn begin_with_max(ui: &Ui, id: Id, max_window: f32) -> Self {
        let (top, width) = (ui.cursor().top(), ui.available_width());
        if fills(ui.ctx(), id) {
            // (the body and the footer are a space apart)
            let max_content = ui.max_rect().bottom() - top - ui.spacing().item_spacing.y;
            return Self { id, fills: true, width, max_content, top, body_bottom: None };
        }
        let chrome = ui.ctx().data(|d| d.get_temp::<f32>(id.with("dialog-chrome"))).unwrap_or(GUESS_CHROME);
        let max_content = max_window - chrome.clamp(0.0, 400.0);
        Self { id, fills: false, width, max_content, top, body_bottom: None }
    }

    /// The most room there is for the body.
    pub fn body_max_height(&self, ui: &Ui) -> f32 {
        let footer = ui.ctx().data(|d| d.get_temp::<f32>(self.id.with("dialog-footer"))).unwrap_or(GUESS_FOOTER);
        let header = (ui.cursor().top() - self.top).max(0.0);
        let room = self.max_content - header - footer.clamp(0.0, 400.0);
        if self.fills {
            note_body_room(ui.ctx(), self.id, room, MIN_BODY);
        }
        room.max(MIN_BODY)
    }

    pub fn body<R>(&mut self, ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
        let max = self.body_max_height(ui);
        let key = self.id.with("dialog-body-height");
        let last = ui.ctx().data(|d| d.get_temp::<f32>(key));

        let content = egui::UiBuilder::new().id(self.id.with("dialog-body-content"));
        // (for a list in it that takes the height the rest leaves: `filled_list`)
        let room = self.fills.then_some((self.id, max));
        ui.ctx().data_mut(|d| d.insert_temp(filled_body_key(), room));
        let (out, height) = if self.fills || last.is_some_and(|h| h > max) {
            let out = egui::ScrollArea::vertical()
                .id_salt(self.id.with("dialog-body"))
                .max_height(max)
                .min_scrolled_height(max)
                .auto_shrink([false, false])
                .show_following(ui, |ui| ui.scope_builder(content, add).inner);
            (out.inner, out.content_size.y)
        } else {
            let top = ui.cursor().top();
            let out = ui.scope_builder(content, add).inner;
            (out, ui.min_rect().bottom() - top)
        };
        ui.ctx().data_mut(|d| d.insert_temp(filled_body_key(), None::<(Id, f32)>));
        self.body_bottom = Some(ui.cursor().top());
        remember(ui.ctx(), key, height);
        out
    }

    pub fn footer<R>(&mut self, ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
        let start = self.body_bottom.unwrap_or_else(|| ui.cursor().top());
        // (a body that is wider than the window doesn't push the keys out of it)
        let width = self.width.min(ui.available_width());
        let room = Rect::from_min_size(ui.cursor().min, vec2(width, ui.available_height()));
        let out = ui.scope_builder(egui::UiBuilder::new().max_rect(room), add).inner;
        let end = ui.min_rect().bottom();
        let (id, content) = (self.id, end - self.top);
        remember(ui.ctx(), id.with("dialog-footer"), (end - start).max(0.0));
        ui.ctx().data_mut(|d| d.insert_temp(id.with("dialog-content"), content.max(0.0)));
        out
    }

    pub fn finish(ctx: &egui::Context, id: Id, window: Option<Rect>) {
        let Some(rect) = window else { return };
        let Some(content) = ctx.data(|d| d.get_temp::<f32>(id.with("dialog-content"))) else { return };
        let chrome = (rect.height() - content).max(0.0);
        if chrome.is_finite() {
            remember(ctx, id.with("dialog-chrome"), chrome);
        }
    }
}

pub struct TwoColumns {
    pub left: Rect,
    right: Rect,
    id: Id,
}

impl TwoColumns {
    pub fn begin(ui: &mut Ui, window: Id, left_w: f32, gap: f32, min_h: f32, max_h: f32) -> Self {
        let id = window.with("export");
        let content = ui.ctx().data(|d| d.get_temp::<f32>(id.with("two-columns-content"))).unwrap_or(max_h);
        // (in a window with a height of its own the columns take all of it)
        let min_h = if fills(ui.ctx(), window) { max_h } else { min_h };
        let h = content.max(min_h).min(max_h).max(MIN_BODY);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
        let left_w = left_w.clamp(0.0, rect.width());
        let left = Rect::from_min_size(rect.min, vec2(left_w, h));
        let right = Rect::from_min_max(egui::pos2((left.right() + if left_w > 0.0 { gap } else { 0.0 }).min(rect.right()), rect.top()), rect.max);
        Self { left, right, id }
    }

    pub fn right<R>(&self, ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
        let out = ui.scope_builder(egui::UiBuilder::new().max_rect(self.right).layout(Layout::top_down(Align::Min)), |ui| {
            egui::ScrollArea::vertical()
                .id_salt(self.id.with("two-columns-scroll"))
                .max_height(self.right.height())
                .auto_shrink([false, false])
                .show_following(ui, add)
        });
        let out = out.inner;
        remember(ui.ctx(), self.id.with("two-columns-content"), out.content_size.y.ceil());
        out.inner
    }
}

fn remember(ctx: &egui::Context, key: Id, value: f32) {
    let value = (value * 2.0).round() / 2.0;
    if ctx.data(|d| d.get_temp::<f32>(key)) != Some(value) {
        ctx.data_mut(|d| d.insert_temp(key, value));
        ctx.request_discard("dialog layout measured");
    }
}

use crate::icons::Icon;
use crate::theme::Tokens;
use egui::{Align, Layout, RichText, Sense, Shape, StrokeKind, layers::ShapeIdx, vec2};

pub const LABEL_W: f32 = 150.0;

pub const LABEL_GAP: f32 = 10.0;

pub const GROUP_PAD: f32 = 10.0;

const ROW_H: f32 = 24.0;
/// A form row's height in the Compact layout's dense look.
const DENSE_ROW_H: f32 = 26.0;
/// How far a group's card reaches out past the rows at each side in the new look.
const DENSE_CARD_PAD: f32 = 6.0;
/// The longest line of help text in a [`plain_form`].
pub const HELP_MAX_W: f32 = 680.0;

fn row_h(ui: &Ui) -> f32 {
    if Tokens::get(ui.ctx()).dense { DENSE_ROW_H } else { ROW_H }
}

pub fn label_width(ui: &Ui) -> f32 {
    ui.ctx().data(|d| d.get_temp::<f32>(Id::new("dialog-form-label-w"))).unwrap_or(LABEL_W)
}

fn set_label_width(ui: &Ui, width: f32) {
    let width = if width.is_finite() { width.clamp(40.0, 400.0) } else { LABEL_W };
    ui.ctx().data_mut(|d| d.insert_temp(Id::new("dialog-form-label-w"), width));
}

pub fn control_indent(ui: &Ui) -> f32 {
    if stacked(ui) || plain(ui) {
        return 0.0;
    }
    label_width(ui) + LABEL_GAP
}

pub fn stacked(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(Id::new("dialog-form-stacked"))).unwrap_or(false)
}

pub fn finger_sized(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(Id::new("dialog-finger-sized"))).unwrap_or(false)
}

pub fn set_finger_sized(ctx: &egui::Context, on: bool) -> bool {
    let key = Id::new("dialog-finger-sized");
    let was = ctx.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    ctx.data_mut(|d| d.insert_temp(key, on));
    was
}

pub fn stacked_form<R>(ui: &mut Ui, label_w: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let key = Id::new("dialog-form-stacked");
    let outer = stacked(ui);
    ui.ctx().data_mut(|d| d.insert_temp(key, true));
    let out = form(ui, label_w, add);
    ui.ctx().data_mut(|d| d.insert_temp(key, outer));
    out
}

/// Rows drawn by `add` stack their label over the control and don't indent what stands on its own, as in
/// [`stacked_form`] but inside the form already open: for a column too narrow for a label column.
pub fn stacked_rows<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let key = Id::new("dialog-form-stacked");
    let outer = stacked(ui);
    ui.ctx().data_mut(|d| d.insert_temp(key, true));
    let out = add(ui);
    ui.ctx().data_mut(|d| d.insert_temp(key, outer));
    out
}

pub fn plain_form<R>(ui: &mut Ui, label_w: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let key = Id::new("dialog-form-plain");
    let outer = plain(ui);
    ui.ctx().data_mut(|d| d.insert_temp(key, true));
    let out = form(ui, label_w, add);
    ui.ctx().data_mut(|d| d.insert_temp(key, outer));
    out
}

pub fn plain(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(Id::new("dialog-form-plain"))).unwrap_or(false)
}

pub fn plain_label_width(label_w: f32, room: f32) -> f32 {
    let third = if room.is_finite() { (room * 0.32).floor() } else { label_w };
    label_w.min(third).max(90.0)
}

/// Rows, help text and checkboxes drawn from now on follow the new look's form (`panels::lib_form`: its
/// label column and 22 pt rows; the Import tab's settings in the Compact layout); returns the previous setting.
pub fn set_lib_form(ctx: &egui::Context, on: bool) -> bool {
    let key = Id::new("dialog-form-lib");
    let was = ctx.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    ctx.data_mut(|d| d.insert_temp(key, on));
    was
}

/// Rows drawn here follow the new look's form ([`set_lib_form`]).
pub fn lib_form(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(Id::new("dialog-form-lib"))).unwrap_or(false) && crate::look::dense(ui).is_some()
}

/// One form row: `label` right-aligned in the label column, then the control(s) `add` draws.
pub fn form_row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    if lib_form(ui) {
        let h = crate::look::style_of(ui).grid.control_h;
        return crate::panels::lib_form::row(ui, label, h, |ui, _| add(ui));
    }
    let w = label_width(ui);
    let t = Tokens::get(ui.ctx());
    if plain(ui) {
        let label_w = plain_label_width(w, ui.available_width());

        let h = row_h(ui);
        return ui
            .horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(label_w, h), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(label_w);
                    if !label.is_empty() {
                        ui.add_space(4.0 + (h - ROW_H) / 2.0);
                        ui.add(egui::Label::new(RichText::new(crate::i18n::tr(label)).color(t.text_label)).wrap());
                    }
                });

                let room = vec2(ui.available_width().max(1.0), h);
                ui.allocate_ui_with_layout(room, Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| {
                    ui.set_min_height(h);
                    add(ui)
                })
                .inner
            })
            .inner;
    }
    if stacked(ui) {
        return ui
            .vertical(|ui| {
                if !label.is_empty() {
                    ui.add(egui::Label::new(RichText::new(crate::i18n::tr(label)).color(t.text_label)).wrap());
                }
                let room = vec2(ui.available_width().max(40.0), row_h(ui));
                ui.allocate_ui_with_layout(room, Layout::left_to_right(Align::Center).with_main_wrap(true), add).inner
            })
            .inner;
    }
    ui.horizontal(|ui| {
        let gap = ui.spacing().item_spacing.x;
        ui.allocate_ui_with_layout(vec2(w, row_h(ui)), Layout::right_to_left(Align::Center), |ui| {
            ui.set_min_width(w);
            if !label.is_empty() {
                let name = crate::i18n::tr(label);
                let r = ui.add(egui::Label::new(RichText::new(name).color(t.text_label)).truncate());
                // (egui shows the whole of a shortened name, but not in a row that is greyed out)
                if !ui.is_enabled() && r.contains_pointer() {
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    if ui.painter().layout_no_wrap(name.to_string(), font, t.text).size().x > w {
                        r.on_disabled_hover_text(name);
                    }
                }
            }
        });
        ui.add_space((LABEL_GAP - gap).max(0.0));
        // a row of many choices wraps inside the control column instead of widening the dialog
        // (a card's right edge bounds the column: nothing in a row passes it)
        let mut room_w = ui.available_width().max(40.0);
        if let Some(right) = ui.ctx().data(|d| d.get_temp::<f32>(Id::new("settings-card-right"))) {
            room_w = room_w.min((right - ui.cursor().left()).max(40.0));
        }
        let room = vec2(room_w, row_h(ui));
        ui.allocate_ui_with_layout(room, Layout::left_to_right(Align::Center).with_main_wrap(true), add).inner
    })
    .inner
}

pub fn in_control_column<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    if !in_form(ui) || !ui.layout().main_dir().is_vertical() {
        return add(ui);
    }
    let indent = control_indent(ui);
    ui.horizontal_top(|ui| {
        ui.add_space(indent);
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width());
            add(ui)
        })
        .inner
    })
    .inner
}

pub fn help(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    if lib_form(ui) {
        let d = crate::look::Draw::of(ui);
        let dim = d.dim();
        let text = RichText::new(crate::i18n::tr(text)).size(dim.size).color(dim.color);
        crate::panels::lib_form::flow(ui, "", |ui| {
            ui.add(egui::Label::new(text).wrap());
        });
        return;
    }
    let text = RichText::new(crate::i18n::tr(text)).size(11.0).color(t.text_dim);
    let max = if plain(ui) { HELP_MAX_W } else { f32::INFINITY };
    in_control_column(ui, |ui| {
        ui.scope(|ui| {
            ui.set_max_width(ui.available_width().min(max));
            ui.add(egui::Label::new(text).wrap());
        });
    });
}

/// The new look's tick box with its name; a name too long for the room wraps under itself (the row
/// grows, the form does not).
fn dense_check(ui: &mut Ui, value: &mut bool, text: &str) -> egui::Response {
    use crate::look::{Draw, Is, parts::state_of};
    let s = crate::look::style_of(ui);
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width().max(40.0);
    let (side, gap) = (s.grid.tick, s.grid.pad);
    let galley = ui.painter().layout(text.to_string(), t.font(s.text.body), s.ink, (w - side - gap).max(20.0));
    // (the name's own measure, as the tick box draws it, must fit too: its hit area runs a little past the text)
    if galley.rows.len() <= 1 && side + gap + Draw::of(ui).wide(text) <= w {
        return crate::look::parts::check(ui, value, text);
    }
    let h = galley.size().y.max(s.grid.tick_row);
    let (row, mut resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, *value, text));
    if resp.clicked() {
        *value = !*value;
        resp.mark_changed();
    }
    let d = Draw::of(ui);
    let first = galley.rows.first().map_or(s.grid.tick_row, |r| r.height());
    let square = Rect::from_min_size(egui::pos2(row.left(), row.top() + (first - side) / 2.0), vec2(side, side));
    d.tick_box(square, (*value).then_some(Icon::Check), state_of(&resp, Is { selected: *value, enabled }));
    ui.painter().galley(egui::pos2(row.left() + side + gap, row.top()), galley, s.ink);
    resp
}
pub fn form_check(ui: &mut Ui, id: &str, value: &mut bool, label: &str) -> bool {
    let label = crate::i18n::tr(label).to_string();
    in_control_column(ui, |ui| {
        let r = if crate::look::active(ui.ctx()) { dense_check(ui, value, &label) } else { ui.checkbox(value, label) };
        crate::widgets::register(ui.ctx(), format!("check:{id}"), r.rect);
        r.changed()
    })
}

pub fn checkbox(ui: &mut Ui, value: &mut bool, text: impl Into<egui::WidgetText>) -> egui::Response {
    let text = text.into();
    if lib_form(ui) {
        let h = crate::look::style_of(ui).grid.control_h;
        let _ = h;
        // a name too long for the column wraps under itself
        return crate::panels::lib_form::flow(ui, "", |ui| dense_check(ui, value, text.text()));
    }
    in_control_column(ui, |ui| if crate::look::active(ui.ctx()) { dense_check(ui, value, text.text()) } else { ui.checkbox(value, text) })
}

pub fn note(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    in_control_column(ui, |ui| ui.label(text))
}

pub fn control_row<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    in_control_column(ui, |ui| ui.horizontal_wrapped(add).inner)
}

pub fn link(ui: &mut Ui, id: Option<&str>, text: &str) -> egui::Response {
    let text = crate::i18n::tr(text).to_string();
    in_control_column(ui, |ui| {
        let r = ui.link(text);
        if let Some(id) = id {
            crate::widgets::register(ui.ctx(), format!("link:{id}"), r.rect);
        }
        r
    })
}

#[derive(Clone, Copy)]
struct OpenGroup {
    shape: ShapeIdx,
    top: f32,
    left: f32,
    right: f32,
}

fn group_key(ui: &Ui) -> Id {
    Id::new("dialog-open-group").with(ui.layer_id())
}

pub fn group_begin(ui: &mut Ui, title: Option<&str>) {
    group_begin_help(ui, title, None);
}

pub fn group_begin_help(ui: &mut Ui, title: Option<&str>, help: Option<&str>) {
    group_end(ui);
    let t = Tokens::get(ui.ctx());
    if in_form(ui) && plain(ui) {
        let first = ui.cursor().top() - ui.max_rect().top() <= 2.0;
        match title.filter(|s| !s.is_empty()) {
            Some(title) => {
                if !first {
                    ui.add_space(10.0);
                }
                let r = ui.label(RichText::new(crate::i18n::tr(title)).font(t.semibold(12.5)).color(t.text));
                if let Some(topic) = help {
                    crate::help_link::beside(ui, r.rect, title, topic);
                }
                let y = ui.cursor().top() - ui.spacing().item_spacing.y / 2.0;
                ui.painter().hline(ui.available_rect_before_wrap().x_range(), y, egui::Stroke::new(1.0, t.divider));
                ui.add_space(2.0);
            }
            None if !first => ui.add_space(6.0),
            None => {}
        }
        return;
    }
    if !in_form(ui) {
        if let Some(title) = title.filter(|s| !s.is_empty()) {
            let r = ui.label(RichText::new(crate::i18n::tr(title)).font(t.semibold(12.0)).color(t.text));
            if let Some(topic) = help {
                crate::help_link::beside(ui, r.rect, title, topic);
            }
        }
        return;
    }
    if t.dense {
        // the new look: a sunken card (painted when the group ends) with its bold name inside
        let s = crate::look::style_of(ui);
        ui.add_space(s.grid.step);
        let shape = ui.painter().add(Shape::Noop);
        let rect = ui.max_rect();
        let top = ui.cursor().top();
        ui.add_space(s.grid.step);
        if let Some(title) = title.filter(|s| !s.is_empty()) {
            let r = ui.label(RichText::new(crate::i18n::tr(title)).font(t.semibold(s.text.body)).color(s.ink));
            if let Some(topic) = help {
                crate::help_link::beside(ui, r.rect, title, topic);
            }
            crate::widgets::register(
                ui.ctx(),
                format!("formBand:{title}"),
                Rect::from_min_size(egui::pos2(rect.left(), top), vec2(rect.width(), 18.0)),
            );
        }
        let open = OpenGroup { shape, top, left: rect.left() - DENSE_CARD_PAD, right: rect.right() + DENSE_CARD_PAD };
        ui.ctx().data_mut(|d| d.insert_temp(group_key(ui), open));
        return;
    } else {
        ui.add_space(6.0);
        if let Some(title) = title.filter(|s| !s.is_empty()) {
            let r = heading(ui, title);
            if let Some(topic) = help {
                crate::help_link::beside(ui, r, title, topic);
            }
        }
    }
    let shape = ui.painter().add(Shape::Noop);
    let rect = ui.max_rect();
    let open = OpenGroup { shape, top: ui.cursor().top(), left: rect.left() - GROUP_PAD, right: rect.right() + GROUP_PAD };
    ui.ctx().data_mut(|d| d.insert_temp(group_key(ui), open));
    ui.add_space(4.0);
}

pub fn card_frame(ctx: &egui::Context) -> egui::Frame {
    if crate::look::active(ctx) {
        return crate::dialog_look::card_look_frame(ctx);
    }
    egui::Frame::window(&ctx.global_style())
        .inner_margin(egui::Margin { left: 18, right: 18, top: 14, bottom: 14 })
        .corner_radius(Tokens::get(ctx).radius(16.0))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(26)))
        .shadow(egui::epaint::Shadow { offset: [0, 10], blur: 32, spread: 0, color: egui::Color32::from_black_alpha(110) })
}

/// A dialog's title: the window is dragged by it, so its text can't be selected (that would take the drag).
pub fn title_label(ui: &mut Ui, text: RichText) {
    let h = ui.add(egui::Label::new(text).selectable(false));
    crate::widgets::register(ui.ctx(), "dialog:title", h.rect);
}

pub fn card_header(ui: &mut Ui, title: &str, close: Option<&str>) -> bool {
    if crate::look::dense(ui).is_some() {
        return crate::dialog_look::card_bar(ui, title, close);
    }
    let t = Tokens::get(ui.ctx());
    let mut closed = false;
    let text = RichText::new(title).font(t.semibold(16.5)).color(t.text);
    ui.horizontal(|ui| match close {
        None => title_label(ui, text),
        Some(id) => {
            let row = ui.available_width();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let b = crate::button::Button::icon_only(crate::icons::Icon::Close, "Close").kind(crate::button::Kind::Ghost).widget(id);
                closed = b.show(ui).clicked();
                // (the title in the room the key leaves: a long one wraps, and doesn't run under the key)
                let room = vec2(ui.available_width().min(row), ui.available_height());
                ui.allocate_ui_with_layout(room, Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| title_label(ui, text));
            });
        }
    });
    ui.add_space(4.0);
    closed
}

/// [`esc_closes`] for the window whose egui id is `id`: Esc is its only when it is the top modal window (one Esc closes
/// only the top of several windows; [`crate::widgets::esc_for`]).
pub fn esc_closes_in(app_dialog_open: bool, text_focus: bool, ctx: &egui::Context, id: egui::Id) -> bool {
    // (by id: some windows, such as the camera-roll question, are in the foreground order)
    crate::widgets::top_modal(ctx).is_none_or(|top| top.id == id) && esc_closes(app_dialog_open, text_focus, ctx)
}

pub fn esc_closes(app_dialog_open: bool, text_focus: bool, ctx: &egui::Context) -> bool {
    !app_dialog_open
        && !crate::panels::export_metadata::window_up(ctx)
        && !text_focus
        && !egui::Popup::is_any_open(ctx)
        && !ctx.egui_wants_keyboard_input()
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

/// A group's heading: small spaced capitals in the dim text colour, above its card.
fn heading(ui: &mut Ui, title: &str) -> Rect {
    let t = Tokens::get(ui.ctx());
    let text = crate::i18n::tr(title).to_uppercase();
    let mut job = egui::text::LayoutJob::default();
    job.append(&text, 4.0, egui::TextFormat { font_id: t.semibold(10.5), color: t.text_dim, extra_letter_spacing: 1.0, ..Default::default() });
    ui.label(job).rect
}

pub fn group_end(ui: &mut Ui) {
    let key = group_key(ui);
    let Some(open) = ui.ctx().data(|d| d.get_temp::<OpenGroup>(key)) else { return };
    ui.ctx().data_mut(|d| d.remove::<OpenGroup>(key));

    if ui.cursor().top() <= open.top + 4.0 + ui.spacing().item_spacing.y + 0.5 {
        return;
    }
    ui.add_space(4.0);
    let t = Tokens::get(ui.ctx());
    let bottom = ui.cursor().top() - ui.spacing().item_spacing.y + 2.0;
    let rect = Rect::from_min_max(egui::pos2(open.left, open.top), egui::pos2(open.right, bottom.max(open.top)));
    if t.dense {
        // the new look: the card behind the rows
        let g = &crate::look::style_of(ui).grid;
        let d = crate::look::Draw::of(ui);
        let rect = Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.max.y + g.step));
        ui.painter().set(open.shape, crate::look::paint::face(d.p, rect, d.round(), &d.s.tray));
        ui.add_space(g.step);
        return;
    }

    let panel = egui::epaint::RectShape::new(rect, 12.0, t.inset, egui::Stroke::new(1.0, t.divider.gamma_multiply(0.7)), StrokeKind::Inside);
    ui.painter().set(open.shape, panel);
    ui.add_space(6.0);
}

pub fn fold_group(ui: &mut Ui, widget: &str, title: &str, summary: &str, open: &mut bool) -> bool {
    group_end(ui);
    let t = Tokens::get(ui.ctx());
    let title = crate::i18n::tr(title).to_string();
    let rect = ui.max_rect();
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h(ui) + 2.0), egui::Sense::hover());
    let bar = Rect::from_min_max(egui::pos2(rect.left() - GROUP_PAD, row.top()), egui::pos2(rect.right() + GROUP_PAD, row.bottom()));
    let resp = ui.interact(bar, ui.id().with(("fold-group", widget)), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, *open, &title));
    crate::widgets::register(ui.ctx(), format!("section:{widget}"), bar);
    let toggled = resp.clicked();
    if toggled {
        *open = !*open;
    }
    let p = ui.painter();
    let fill = if resp.hovered() { t.hover } else { t.inset };
    p.rect(bar, t.radius(4.0), fill, egui::Stroke::new(1.0, t.divider), StrokeKind::Inside);

    let c = egui::pos2(bar.left() + 14.0, bar.center().y);
    let pts = if *open {
        vec![c + vec2(-4.0, -2.5), c + vec2(4.0, -2.5), c + vec2(0.0, 3.0)]
    } else {
        vec![c + vec2(-2.5, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.5, 4.0)]
    };
    p.add(Shape::convex_polygon(pts, t.text_label, egui::Stroke::NONE));
    let title_g = p.layout_no_wrap(title, t.semibold(12.0), t.text);
    let title_x = bar.left() + 26.0;
    let title_w = title_g.size().x;
    p.galley(egui::pos2(title_x, bar.center().y - title_g.size().y / 2.0), title_g, t.text);

    let room = (bar.right() - 10.0 - (title_x + title_w + 16.0)).max(0.0);
    if !summary.is_empty() && room > 24.0 {
        let mut job = egui::text::LayoutJob::simple_singleline(summary.to_string(), egui::FontId::proportional(11.5), t.text_dim);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        let g = p.layout_job(job);
        if g.elided {
            resp.on_hover_text(summary);
        }
        p.galley(egui::pos2(bar.right() - 10.0 - g.size().x, bar.center().y - g.size().y / 2.0), g, t.text_dim);
    }
    if *open {
        let shape = ui.painter().add(Shape::Noop);
        let open_group = OpenGroup { shape, top: ui.cursor().top(), left: rect.left() - GROUP_PAD, right: rect.right() + GROUP_PAD };
        ui.ctx().data_mut(|d| d.insert_temp(group_key(ui), open_group));
        ui.add_space(4.0);
    } else {
        ui.add_space(2.0);
    }
    toggled
}

pub fn group<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    group_begin(ui, Some(title));
    let out = add(ui);
    group_end(ui);
    out
}

pub fn form<R>(ui: &mut Ui, label_w: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let outer_label_w = label_width(ui);
    set_label_width(ui, label_w);
    let active = Id::new("dialog-form-active");
    let outer = in_form(ui);
    ui.ctx().data_mut(|d| d.insert_temp(active, true));

    let pad = if plain(ui) { 0 } else { GROUP_PAD as i8 + 1 };
    egui::Frame::NONE
        .inner_margin(egui::Margin { left: pad, right: pad, top: 0, bottom: 0 })
        .show(ui, |ui| {
            let out = add(ui);
            group_end(ui);
            ui.ctx().data_mut(|d| d.insert_temp(active, outer));
            // (a form drawn inside another, as a window opened from its rows: the outer form's rows keep their column)
            if outer {
                set_label_width(ui, outer_label_w);
            }
            out
        })
        .inner
}

/// A [`form`] for one card of the new look's Settings pages: rows as in a dialog (label right-aligned in
/// its column, controls and help text in the control column) with no panel margin, since the card has
/// its own padding. `label_w` is this card's label column.
pub fn card_form<R>(ui: &mut Ui, label_w: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let flags = [Id::new("dialog-form-plain"), Id::new("dialog-form-stacked"), Id::new("dialog-form-active")];
    let before: Vec<bool> = flags.iter().map(|k| ui.ctx().data(|d| d.get_temp::<bool>(*k)).unwrap_or(false)).collect();
    let old_w = label_width(ui);
    set_label_width(ui, label_w);
    ui.ctx().data_mut(|d| {
        d.insert_temp(flags[0], false);
        d.insert_temp(flags[1], false);
        d.insert_temp(flags[2], true);
    });
    let out = add(ui);
    group_end(ui);
    ui.ctx().data_mut(|d| {
        for (k, v) in flags.iter().zip(&before) {
            d.insert_temp(*k, *v);
        }
    });
    set_label_width(ui, old_w);
    out
}

pub fn in_form(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(Id::new("dialog-form-active"))).unwrap_or(false)
}

pub fn sidebar(ui: &mut Ui, prefix: &str, items: &[(&str, &str)], selected: &mut String, width: f32) -> bool {
    let t = Tokens::get(ui.ctx());
    let mut changed = false;
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 1.0;
        for (id, label) in items {
            let label = crate::i18n::tr(label);
            let on = selected == id;
            let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, label));
            crate::widgets::register(ui.ctx(), format!("button:{prefix}-{id}"), rect);
            let fill = if on {
                t.pressed
            } else if resp.hovered() {
                t.hover
            } else {
                egui::Color32::TRANSPARENT
            };
            let p = ui.painter();
            p.rect_filled(rect, 4.0, fill);
            if on {
                let bar = Rect::from_min_size(rect.left_top() + vec2(0.0, 5.0), vec2(3.0, rect.height() - 10.0));
                p.rect_filled(bar, 1.5, t.accent);
            }
            let font = if on { t.semibold(12.5) } else { egui::FontId::proportional(12.5) };
            let galley = p.layout_no_wrap(label.to_string(), font, if on { t.text } else { t.text_label });
            let pos = egui::pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
            p.with_clip_rect(rect.intersect(p.clip_rect())).galley(pos, galley, t.text);
            if resp.clicked() && !on {
                *selected = id.to_string();
                changed = true;
            }
        }
    });
    changed
}

/// The width a key with this label takes in a row, with the space before it.
pub(crate) fn key_width(ui: &egui::Ui, label: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.painter().layout_no_wrap(crate::i18n::tr(label).to_string(), font, egui::Color32::WHITE).size().x;
    text + 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x
}

pub fn footer_rule(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width().max(ui.min_rect().width());
    let (rect, _) = ui.allocate_exact_size(vec2(w, 1.0), egui::Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.0, t.divider));
}

pub fn phone_sheet(ctx: &egui::Context, dialog: &crate::state::Dialog) -> bool {
    use crate::state::Dialog;
    let size = ctx.content_rect().size();
    let phone = size.x < 600.0 || (cfg!(target_os = "android") && size.x.min(size.y) < 600.0);
    phone && !matches!(dialog, Dialog::Settings { .. } | Dialog::Import { .. } | Dialog::Export { .. })
}

pub fn grab_handle(ui: &mut Ui) -> bool {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), egui::Sense::click_and_drag());
    crate::widgets::register(ui.ctx(), "dialog:grab", r);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, crate::i18n::tr("Close")));
    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(40.0, 5.0)), 2.5, t.text_dim.gamma_multiply(0.7));
    let pulled = resp.drag_stopped()
        && ui.input(|i| match (i.pointer.press_origin(), i.pointer.interact_pos()) {
            (Some(a), Some(b)) => b.y - a.y > 40.0,
            _ => false,
        });
    resp.clicked() || pulled
}

#[cfg(test)]
mod modal_body_tests {
    use super::*;

    fn frame(ctx: &egui::Context, events: Vec<egui::Event>, header: &mut Option<Rect>) -> f32 {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))), events, ..Default::default() };
        let mut openness = f32::NAN;
        let mut out = ctx.run_ui(input, |ui| {
            let mut layout = ModalLayout::begin(ui, Id::new("modal-body-test"));
            layout.body(ui, |ui| {
                let r = egui::CollapsingHeader::new("Section").id_salt("section").default_open(true).show(ui, |ui| {
                    ui.add_space(2000.0);
                });
                *header = Some(r.header_response.rect);
                openness = r.openness;
            });
        });

        out.textures_delta.clear();
        openness
    }

    fn body_height(ctx: &egui::Context) -> Option<f32> {
        ctx.data(|d| d.get_temp::<f32>(Id::new("modal-body-test").with("dialog-body-height")))
    }

    #[test]
    fn a_section_closed_across_the_scroll_threshold_stays_closed() {
        let ctx = egui::Context::default();
        let mut header = None;
        for _ in 0..10 {
            frame(&ctx, Vec::new(), &mut header);
        }
        assert!(body_height(&ctx).is_some_and(|h| h > 1000.0), "open, the body is taller than the room: {:?}", body_height(&ctx));
        let at = header.expect("the header was drawn").center();
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(&ctx, vec![egui::Event::PointerMoved(at), press(true)], &mut header);
        frame(&ctx, vec![press(false)], &mut header);
        let mut openness = f32::NAN;
        for _ in 0..120 {
            openness = frame(&ctx, Vec::new(), &mut header);
        }
        assert_eq!(openness, 0.0, "the section stays closed");
        let settled = body_height(&ctx);
        assert!(settled.is_some_and(|h| h < 100.0), "closed, the body is a header's height: {settled:?}");
        for _ in 0..5 {
            frame(&ctx, Vec::new(), &mut header);
            assert_eq!(body_height(&ctx), settled, "the layout settles instead of alternating");
        }
    }
}

#[cfg(test)]
mod usable_tests {
    use super::*;

    #[test]
    fn a_tiny_screen_still_gives_windows_a_place() {
        let at = egui::pos2;
        for size in [[0.0, 0.0], [1.0, 1.0], [200.0, 40.0], [900.0, 170.0], [900.0, 560.0], [1e6, 1e6], [-5.0, -5.0]] {
            let screen = Rect::from_min_size(at(0.0, 0.0), size.into());
            for bar in [0.0, 42.0, 1e9, -3.0, f32::NAN, f32::INFINITY] {
                let r = below_title_bar(screen, bar);
                assert!(r.top() >= screen.top() && r.height() >= screen.height().min(MIN_USABLE_H), "{size:?} {bar}: {r:?}");
                assert_eq!((r.left(), r.right(), r.bottom()), (screen.left(), screen.right(), screen.bottom()));
            }
        }
        let screen = Rect::from_min_size(at(0.0, 0.0), vec2(900.0, 560.0));
        assert_eq!(below_title_bar(screen, 42.0).top(), 42.0);
    }
}
