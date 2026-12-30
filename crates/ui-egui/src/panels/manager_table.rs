use crate::widgets::FollowFocus as _;
use egui::{Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};

use crate::i18n::tr;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{icon_button, register};

/// A row's height: the new look's list row (taller than its text, 22), else [`ROW_H`].
pub fn row_h(ctx: &egui::Context) -> f32 {
    if crate::look::active(ctx) { crate::look::style_ctx(ctx).grid.control_h } else { ROW_H }
}

/// The size of a row's text: the new look's body size, else `classic`.
pub fn text_size(ctx: &egui::Context, classic: f32) -> f32 {
    if crate::look::active(ctx) { crate::look::style_ctx(ctx).text.body } else { classic }
}

pub const ROW_H: f32 = 30.0;
pub const CONFIRM_H: f32 = 84.0;
const ICON_W: f32 = 28.0;
const GROUP_W: f32 = 74.0;
const INDENT: f32 = 26.0;
/// Where a preset group's indent guide runs (line down the left of its rows).
const GUIDE_X: f32 = INDENT - 12.0;
/// Where the hairline under a preset row starts (clear of the guide).
const SEPARATOR_LEFT: f32 = INDENT - 6.0;
/// Where a preset's name starts.
pub const ITEM_NAME_LEFT: f32 = INDENT + 26.0;
pub const GROUP_NAME_LEFT: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    ForImport,
    Rename,
    Group,
    Hide,
    Delete,
}

#[derive(Clone, Copy, Debug)]
pub struct Columns {
    pub info_w: f32,
}

impl Columns {
    fn cols(&self) -> [(Col, f32); 5] {
        [(Col::ForImport, ICON_W), (Col::Rename, ICON_W), (Col::Group, GROUP_W), (Col::Hide, ICON_W), (Col::Delete, ICON_W)]
    }

    pub fn actions_w(&self) -> f32 {
        self.cols().iter().map(|(_, w)| w).sum::<f32>() + 6.0
    }
}

pub struct RowRects {
    pub rect: Rect,
    pub id: egui::Id,
    pub name: Rect,
    pub info: Rect,
    cols: [(Col, Rect); 5],
}

impl RowRects {
    pub fn new(rect: Rect, id: egui::Id, c: &Columns, name_left: f32) -> RowRects {
        let mut x = rect.right() - 6.0;
        let spec = c.cols();
        // columns from the right edge in; each takes its width off `x`
        let mut cols = spec.map(|(col, _)| (col, Rect::NOTHING));
        for (slot, (col, w)) in cols.iter_mut().zip(spec).rev() {
            *slot = (col, Rect::from_min_max(pos2(x - w, rect.top()), pos2(x, rect.bottom())));
            x -= w;
        }
        let info = Rect::from_min_max(
            pos2((x - c.info_w - 8.0).max(rect.left() + name_left), rect.top()),
            pos2((x - 8.0).max(rect.left() + name_left), rect.bottom()),
        );
        let name =
            Rect::from_min_max(pos2(rect.left() + name_left, rect.top()), pos2((info.left() - 8.0).max(rect.left() + name_left), rect.bottom()));
        RowRects { rect, id, name, info, cols }
    }

    pub fn col(&self, col: Col) -> Rect {
        self.cols.iter().find(|(c, _)| *c == col).map_or(Rect::from_min_size(self.rect.right_top(), vec2(0.0, 0.0)), |(_, r)| *r)
    }

    pub fn in_col<R>(&self, ui: &mut Ui, col: Col, f: impl FnOnce(&mut Ui) -> R) -> R {
        let r = self.col(col);
        let b = UiBuilder::new().id_salt((self.id, col as u8)).max_rect(r).layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight));
        ui.scope_builder(b, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            f(ui)
        })
        .inner
    }

    pub fn in_name<R>(&self, ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
        let b = UiBuilder::new().id_salt((self.id, "name")).max_rect(self.name).layout(egui::Layout::left_to_right(egui::Align::Center));
        ui.scope_builder(b, f).inner
    }

    pub fn in_lead<R>(&self, ui: &mut Ui, r: Rect, f: impl FnOnce(&mut Ui) -> R) -> R {
        ui.scope_builder(UiBuilder::new().id_salt((self.id, "lead")).max_rect(r), f).inner
    }
}

pub fn row(ui: &mut Ui, h: f32, key: impl std::hash::Hash + std::fmt::Debug) -> (Rect, egui::Response, egui::Id) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width().max(0.0), h));
    let id = egui::Id::new(("managerRow", key));
    (rect, ui.interact(rect, id, Sense::click_and_drag()), id)
}

pub fn select_click(selected: &mut Vec<String>, anchor: &mut Option<String>, id: &str, order: &[String], m: egui::Modifiers) {
    if m.shift
        && let Some(a) = anchor.as_ref()
        && let (Some(i), Some(j)) = (order.iter().position(|x| x == a), order.iter().position(|x| x == id))
    {
        let (lo, hi) = if i <= j { (i, j) } else { (j, i) };
        *selected = order.get(lo..=hi).map(<[String]>::to_vec).unwrap_or_default();
        return;
    }
    if m.command || m.ctrl {
        if let Some(k) = selected.iter().position(|x| x == id) {
            selected.remove(k);
        } else {
            selected.push(id.to_string());
        }
    } else {
        *selected = vec![id.to_string()];
    }
    *anchor = Some(id.to_string());
}

pub fn paint_selected(ui: &Ui, t: &Tokens, rect: Rect) {
    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 3.0, t.accent.gamma_multiply(0.22));
}

#[derive(Clone, Debug, PartialEq)]
pub enum Dragged {
    Items(Vec<String>),
    Group(String),
}

fn drag_id(key: &str) -> egui::Id {
    egui::Id::new(("managerDrag", key))
}

pub fn drag_start(ctx: &egui::Context, key: &str, d: Dragged) {
    ctx.data_mut(|m| {
        m.insert_temp(drag_id(key), Some(d));
        m.insert_temp(any_drag_id(), true);
    });
}

fn any_drag_id() -> egui::Id {
    egui::Id::new("managerDragAny")
}

/// Something is being dragged in a manager list (they scroll meanwhile).
pub fn dragging_any(ctx: &egui::Context) -> bool {
    ctx.data(|m| m.get_temp::<bool>(any_drag_id())).unwrap_or(false) && ctx.input(|i| i.pointer.any_down())
}

/// Scroll this frame while something is dragged over a list: the wheel (egui's own scrolling stops during a drag)
/// plus a glide near the top/bottom edge, faster the closer. Positive: down.
pub fn drag_scroll(view: Rect, pointer: Option<egui::Pos2>, wheel_y: f32, dt: f32) -> f32 {
    /// The band at each edge that scrolls, and the fastest it goes (points a second).
    const EDGE: f32 = 40.0;
    const FAST: f32 = 900.0;
    let mut d = -wheel_y;
    if let Some(p) = pointer.filter(|p| p.x >= view.left() && p.x <= view.right()) {
        let dt = if dt.is_finite() { dt.clamp(0.0, 0.1) } else { 0.0 };
        let top = view.top() + EDGE - p.y;
        let bottom = p.y - (view.bottom() - EDGE);
        if top > 0.0 {
            d -= FAST * (top / EDGE).min(1.5) * dt;
        } else if bottom > 0.0 {
            d += FAST * (bottom / EDGE).min(1.5) * dt;
        }
    }
    if d.is_finite() { d } else { 0.0 }
}

pub fn dragged(ctx: &egui::Context, key: &str) -> Option<Dragged> {
    ctx.data(|m| m.get_temp::<Option<Dragged>>(drag_id(key))).flatten()
}

pub fn drop_target(ui: &Ui, t: &Tokens, key: &str, rect: Rect) -> Option<(Dragged, bool)> {
    let (d, _, released) = hover_drop(ui, key, rect)?;
    ui.painter().rect_stroke(rect.shrink(1.0), 3.0, egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
    Some((d, released))
}

/// What is dragged in list `key` while the pointer is over row `rect` (in view): it, the pointer position, and whether
/// the button was released this frame.
fn hover_drop(ui: &Ui, key: &str, rect: Rect) -> Option<(Dragged, egui::Pos2, bool)> {
    let d = dragged(ui.ctx(), key)?;
    let pos = ui.input(|i| i.pointer.latest_pos())?;
    if !rect.contains(pos) || !ui.clip_rect().contains(pos) {
        return None;
    }
    let released = ui.input(|i| i.pointer.any_released());
    Some((d, pos, released))
}

pub fn place_target(ui: &Ui, t: &Tokens, key: &str, rect: Rect) -> Option<(Dragged, bool, bool)> {
    let (d, pos, released) = hover_drop(ui, key, rect)?;
    let after = pos.y > rect.center().y;
    let y = if after { rect.bottom() - 1.0 } else { rect.top() + 1.0 };
    ui.painter().line_segment([pos2(rect.left() + 4.0, y), pos2(rect.right() - 4.0, y)], egui::Stroke::new(3.0, t.accent));
    ui.painter().circle_filled(pos2(rect.left() + 5.0, y), 4.0, t.accent);
    Some((d, released, after))
}
/// Where the label of a dragged row stands: the new look starts it at the pointer and keeps it inside the
/// column the list gave (`managerDragMaxX`), so it never covers the list beside.
fn drag_label_pos(ctx: &egui::Context, pos: egui::Pos2) -> egui::Pos2 {
    if !crate::look::active(ctx) {
        return pos + vec2(14.0, 10.0);
    }
    let max_x = ctx.data(|d| d.get_temp::<f32>(egui::Id::new("managerDragMaxX")));
    let x = max_x.map_or(pos.x - 8.0, |m| (pos.x - 8.0).min(m - 160.0));
    pos2(x, pos.y - 10.0)
}

pub fn drag_tick(ctx: &egui::Context, t: &Tokens, key: &str, label: impl FnOnce(&Dragged) -> String) {
    let Some(d) = dragged(ctx, key) else { return };
    let (released, down, pos) = ctx.input(|i| (i.pointer.any_released(), i.pointer.any_down(), i.pointer.latest_pos()));
    if released || !down {
        ctx.data_mut(|m| {
            m.insert_temp::<Option<Dragged>>(drag_id(key), None);
            m.insert_temp(any_drag_id(), false);
        });
        return;
    }
    let Some(pos) = pos else { return };
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    let text = label(&d);
    egui::Area::new(egui::Id::new(("managerDragLabel", key)))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(drag_label_pos(ctx, pos))
        .show(ctx, |ui| {
            if crate::look::active(ctx) {
                // the new look: the row itself, lifted by a shadow
                let s = crate::look::style_ctx(ctx);
                egui::Frame::NONE
                    .fill(s.row[2].gamma_multiply(1.0).to_opaque())
                    .corner_radius(3.0)
                    .inner_margin(egui::Margin::symmetric(10, 2))
                    .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 12, spread: 0, color: egui::Color32::from_black_alpha(140) })
                    .show(ui, |ui| {
                        ui.set_min_width(150.0);
                        let label = ui.add(egui::Label::new(RichText::new(text).color(s.ink).font(t.font(s.text.body))).extend());
                        register(ui.ctx(), format!("drag:{key}"), label.rect);
                    });
                return;
            }
            egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
                let label = ui.add(egui::Label::new(RichText::new(text).color(egui::Color32::WHITE).font(t.semibold(12.0))).extend());
                register(ui.ctx(), format!("drag:{key}"), label.rect);
            });
        });
}

pub fn paint_group(ui: &Ui, t: &Tokens, rect: Rect, hovered: bool) {
    let fill = if hovered { t.hover } else { t.inset };
    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 3.0, fill);
}

pub fn paint_item(ui: &Ui, t: &Tokens, rect: Rect, n: usize, hovered: bool) {
    if hovered {
        ui.painter().rect_filled(rect, 2.0, t.hover.gamma_multiply(0.8));
    } else if n % 2 == 1 {
        ui.painter().rect_filled(rect, 0.0, t.inset.gamma_multiply(0.45));
    }
    let x = rect.left() + GUIDE_X;
    ui.painter().line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], egui::Stroke::new(1.0, t.divider));
    ui.painter().line_segment(
        [pos2(rect.left() + SEPARATOR_LEFT, rect.bottom()), pos2(rect.right(), rect.bottom())],
        egui::Stroke::new(0.5, t.divider.gamma_multiply(0.5)),
    );
}

pub fn text_in(ui: &Ui, r: Rect, text: &str, font: egui::FontId, color: egui::Color32) {
    let g = crate::widgets::one_line(ui.painter(), text, font, color, (r.width() - 2.0).max(8.0));
    whole_in(ui, r, &g, text);
    ui.painter().with_clip_rect(r.intersect(ui.clip_rect())).galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, color);
}

/// The whole of a text shortened to `r`, under the pointer (it only hovers: the row still answers a press).
fn whole_in(ui: &Ui, r: Rect, shown: &egui::Galley, text: &str) {
    if shown.elided {
        ui.interact(r, ui.id().with(("whole", r.min.x as i32, r.min.y as i32)), Sense::hover()).on_hover_text(text);
    }
}

pub fn info_in(ui: &Ui, t: &Tokens, r: Rect, text: &str) {
    let g = crate::widgets::one_line(ui.painter(), text, t.font(11.0), t.text_dim, (r.width() - 2.0).max(8.0));
    whole_in(ui, r, &g, text);
    ui.painter().with_clip_rect(r.intersect(ui.clip_rect())).galley(pos2(r.right() - g.size().x, r.center().y - g.size().y / 2.0), g, t.text_dim);
}

/// Automation id of header part `part` (`Fold`, `Rename`, `Hide`, `Delete`, `Head`; `""` = the row):
/// `{key}Group{part}:{name}`. Tests and agents key on these.
fn group_widget(key: &str, part: &str, name: &str) -> String {
    format!("{key}Group{part}:{name}")
}

/// A group's header row as drawn.
pub struct GroupHead<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub shown: String,
    pub count: usize,
    pub open: bool,
    pub all_hidden: bool,
    pub deletable: bool,
    pub renamable: bool,
    /// Rename edits the whole path (`Parent/Group`); a group dropped on the header goes before/after it (reorder)
    /// instead of inside.
    pub paths: bool,
}

pub enum GroupAction {
    Fold(bool),
    Hide(bool),
    Rename(String),
    Delete,
    DropItems(Vec<String>),
    DropGroup(String),
    /// Group `group` dropped on this header of a reordering list ([`GroupHead::paths`]): before it, or after
    /// (`after`: lower half of the row).
    PlaceGroup {
        group: String,
        after: bool,
    },
}

/// Whether `moved` dropped on `target`'s header goes inside it: not onto itself or its own subtree (`{moved}/…`).
/// The reorder ([`GroupAction::PlaceGroup`]) leaves the same question to `preset_order::drop_place`.
fn can_drop_group(moved: &str, target: &str) -> bool {
    moved != target && !target.starts_with(&format!("{moved}/"))
}

/// Group header row: shaded band with fold arrow, name, count; Rename, Hide/Show, Delete in their columns. Click
/// folds; double-click on the name renames; drag moves the group.
pub fn group_header(ui: &mut Ui, t: &Tokens, c: &Columns, h: &GroupHead, renaming: &mut Option<(String, String)>) -> Option<GroupAction> {
    let mut out = None;
    let sz = vec2(24.0, 24.0);
    let (rect, resp, id) = row(ui, row_h(ui.ctx()), (h.key, "group", h.name));
    register(ui.ctx(), group_widget(h.key, "", h.name), rect);
    paint_group(ui, t, rect, resp.contains_pointer());
    let renaming_this = renaming.as_ref().is_some_and(|(rg, _)| rg == h.name);
    if resp.drag_started() && renaming.is_none() {
        drag_start(ui.ctx(), h.key, Dragged::Group(h.name.to_string()));
    }
    if h.paths && matches!(dragged(ui.ctx(), h.key), Some(Dragged::Group(_))) {
        // reorder: a line where the group would go, above/below this row
        if let Some((Dragged::Group(g), true, after)) = place_target(ui, t, h.key, rect)
            && g != h.name
        {
            out = Some(GroupAction::PlaceGroup { group: g, after });
        }
    } else if let Some((d, true)) = drop_target(ui, t, h.key, rect) {
        out = match d {
            Dragged::Items(ids) => Some(GroupAction::DropItems(ids)),
            Dragged::Group(g) if can_drop_group(&g, h.name) => Some(GroupAction::DropGroup(g)),
            Dragged::Group(_) => None,
        };
    }
    let rr = RowRects::new(rect, id, c, GROUP_NAME_LEFT);
    let fold = Rect::from_min_size(pos2(rect.left() + 3.0, rect.center().y - 12.0), sz);
    let fold_r = rr.in_lead(ui, fold, |ui| {
        icon_button(
            ui,
            &group_widget(h.key, "Fold", h.name),
            if h.open { Icon::ChevronDown } else { Icon::ChevronRight },
            sz,
            false,
            true,
            if h.open { "Collapse" } else { "Expand" },
        )
    });
    let rename_text = if h.paths { h.name } else { crate::preset_order::leaf(h.name) };
    if h.renamable && resp.double_clicked() && rr.name.contains(resp.interact_pointer_pos().unwrap_or_default()) {
        *renaming = Some((h.name.to_string(), rename_text.to_string()));
        // the double-click's first click folded/unfolded the group (egui reports it as a click before the second makes
        // it a double): put it back
        if !renaming_this {
            out = out.or(Some(GroupAction::Fold(!h.open)));
        }
    } else if fold_r.clicked() || (resp.clicked() && !renaming_this) {
        out = out.or(Some(GroupAction::Fold(!h.open)));
    }
    let mut done = None;
    if let Some((rg, text)) = renaming.as_mut().filter(|(rg, _)| rg == h.name) {
        rr.in_name(ui, |ui| {
            let field = format!("field:{}", group_widget(h.key, "Rename", rg));
            let r = crate::text_field::TextField::singleline(&field, text)
                .width(rr.name.width().clamp(40.0, if h.paths { 520.0 } else { 300.0 }))
                .select_on_focus(true)
                .show(ui);
            // text the edit starts from, as first shown: the owner may seed something other than `GroupHead::name`
            // (an identity, e.g. "look:Landscapes"); committing it unchanged is no rename
            let base_id = egui::Id::new(("managerRenameBase", &field));
            if !r.editing && r.ending.is_none() {
                r.response.request_focus();
                ui.ctx().data_mut(|d| d.insert_temp(base_id, text.clone()));
            }
            if r.committed() || r.cancelled() {
                let base = ui.ctx().data(|d| d.get_temp::<String>(base_id)).unwrap_or_else(|| rename_text.to_string());
                ui.ctx().data_mut(|d| d.remove::<String>(base_id));
                done = Some(Some(text.trim().to_string()).filter(|n| r.committed() && !n.is_empty() && *n != base));
            }
        });
    } else {
        let color = if h.all_hidden { t.text_disabled } else { t.text_label };
        text_in(ui, rr.name, &h.shown, t.semibold(text_size(ui.ctx(), 13.0)), color);
        register(ui.ctx(), group_widget(h.key, "Head", h.name), rr.name);
        let count = crate::panels::grid::group_digits(h.count);
        let count = if h.all_hidden { format!("{} · {count}", tr("Hidden")) } else { count };
        info_in(ui, t, rr.info, &count);
    }
    if let Some(name) = done {
        *renaming = None;
        if let Some(n) = name {
            out = Some(GroupAction::Rename(n));
        }
    }
    if rr
        .in_col(ui, Col::Rename, |ui| icon_button(ui, &group_widget(h.key, "Rename", h.name), Icon::Pencil, sz, false, h.renamable, "Rename Group"))
        .clicked()
    {
        *renaming = Some((h.name.to_string(), rename_text.to_string()));
    }
    let (icon, tip) = if h.all_hidden {
        (Icon::EyeOff, lcc_brand::msgid("Show the group in the Presets panel"))
    } else {
        (Icon::Eye, lcc_brand::msgid("Hide the group from the Presets panel"))
    };
    if rr.in_col(ui, Col::Hide, |ui| icon_button(ui, &group_widget(h.key, "Hide", h.name), icon, sz, h.all_hidden, h.count > 0, tip)).clicked() {
        out = Some(GroupAction::Hide(!h.all_hidden));
    }
    let tip = if h.deletable { "Delete Group" } else { lcc_brand::msgid("Groups with built-in presets can be hidden, not deleted") };
    if rr.in_col(ui, Col::Delete, |ui| icon_button(ui, &group_widget(h.key, "Delete", h.name), Icon::Trash, sz, false, h.deletable, tip)).clicked() {
        out = Some(GroupAction::Delete);
    }
    out
}

fn confirm_h_id() -> egui::Id {
    egui::Id::new("managerTableConfirmH")
}

pub fn note_confirm_h(ctx: &egui::Context, h: f32) {
    if h.is_finite() {
        ctx.data_mut(|d| d.insert_temp(confirm_h_id(), h));
    }
}

pub fn confirm_h(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(confirm_h_id())).filter(|h| h.is_finite() && *h > 20.0).unwrap_or(CONFIRM_H).min(400.0)
}

pub fn confirm_item(ui: &mut Ui, t: &Tokens, c: &Columns, key: &str, question: &str) -> Option<bool> {
    let (rect, _, _) = row(ui, row_h(ui.ctx()), (key, "confirm"));
    ui.painter().rect_filled(rect, 3.0, t.inset);
    ui.painter().rect_stroke(rect.shrink(0.5), 3.0, egui::Stroke::new(1.0, t.caution.gamma_multiply(0.7)), egui::StrokeKind::Inside);
    let actions = Rect::from_min_max(pos2((rect.right() - c.actions_w().max(180.0)).max(rect.left()), rect.top()), rect.right_bottom());
    let text = Rect::from_min_max(pos2(rect.left() + INDENT, rect.top()), pos2((actions.left() - 8.0).max(rect.left() + INDENT), rect.bottom()));
    text_in(ui, text, question, t.font(text_size(ui.ctx(), 13.0)), t.text);
    let mut out = None;
    ui.scope_builder(
        UiBuilder::new()
            .id_salt((key, "confirmButtons"))
            .max_rect(actions.shrink2(vec2(4.0, 2.0)))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
        |ui| {
            let r = ui.button(tr("Cancel"));
            register(ui.ctx(), format!("button:{key}DeleteCancel"), r.rect);
            if r.clicked() {
                out = Some(false);
            }
            let r = ui.button(tr("Delete"));
            register(ui.ctx(), format!("button:{key}DeleteConfirm"), r.rect);
            if r.clicked() {
                out = Some(true);
            }
        },
    );
    out
}

pub fn item_star(rect: Rect) -> Rect {
    Rect::from_min_size(pos2(rect.left() + INDENT - 4.0, rect.center().y - 12.0), vec2(24.0, 24.0))
}

pub fn rows_in_view(tops: &[f32], y0: f32, y1: f32) -> (usize, usize) {
    let n = tops.len().saturating_sub(1);
    let first = tops.partition_point(|t| *t <= y0).saturating_sub(1).min(n);
    let end = tops.partition_point(|t| *t < y1).min(n).max(first);
    (first, end)
}

pub fn virtual_list(ui: &mut Ui, id: &str, heights: &[f32], height: f32, mut draw: impl FnMut(&mut Ui, usize)) -> std::ops::Range<usize> {
    // each row's slot: one rule for the offsets below and the row drawn in it (a row is as tall as its slot)
    let slots: Vec<f32> = heights.iter().map(|h| h.max(1.0)).collect();
    let mut tops = Vec::with_capacity(slots.len() + 1);
    let mut y = 0.0;
    for h in &slots {
        tops.push(y);
        y += h;
    }
    tops.push(y);
    let total = y;
    let mut drawn = 0..0;
    let mut area = egui::ScrollArea::vertical().id_salt(id).max_height(height).min_scrolled_height(height).auto_shrink([false, false]);
    // egui's own scrolling stops during a row drag: the wheel and edges scroll the list here
    let last_id = egui::Id::new(("virtualListLast", id));
    if dragging_any(ui.ctx())
        && let Some((view, offset)) = ui.ctx().data(|d| d.get_temp::<(Rect, f32)>(last_id))
    {
        let (pointer, wheel, dt) = ui.input(|i| (i.pointer.latest_pos(), i.smooth_scroll_delta.y, i.stable_dt));
        let d = drag_scroll(view, pointer, wheel, dt);
        if d != 0.0 {
            let max = (total - view.height()).max(0.0);
            area = area.vertical_scroll_offset((offset + d).clamp(0.0, max));
        }
        ui.ctx().request_repaint();
    }
    let out = area.show_viewport_following(ui, |ui, view| {
        ui.set_height(total);
        let (first, end) = rows_in_view(&tops, view.top(), view.bottom());
        drawn = first..end;
        let origin = ui.min_rect().top();
        let width = ui.available_width().max(0.0);
        for i in first..end {
            let (Some(top), Some(h)) = (tops.get(i), slots.get(i)) else { continue };
            let r = Rect::from_min_size(pos2(ui.min_rect().left(), origin + top), vec2(width, *h));
            ui.scope_builder(UiBuilder::new().id_salt(("virtualRow", i)).max_rect(r).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                draw(ui, i);
            });
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(last_id, (out.inner_rect, out.state.offset.y)));
    drawn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_near_an_edge_or_the_wheel_scrolls_the_list() {
        let view = Rect::from_min_size(pos2(0.0, 100.0), vec2(400.0, 400.0));
        let dt = 1.0 / 60.0;
        assert_eq!(drag_scroll(view, Some(pos2(200.0, 300.0)), 0.0, dt), 0.0, "the middle stays");
        assert!(drag_scroll(view, Some(pos2(200.0, 495.0)), 0.0, dt) > 0.0, "near the bottom: down");
        assert!(drag_scroll(view, Some(pos2(200.0, 104.0)), 0.0, dt) < 0.0, "near the top: up");
        assert!(
            drag_scroll(view, Some(pos2(200.0, 530.0)), 0.0, dt) > drag_scroll(view, Some(pos2(200.0, 480.0)), 0.0, dt),
            "faster nearer the edge"
        );
        assert_eq!(drag_scroll(view, Some(pos2(200.0, 300.0)), -50.0, dt), 50.0, "the wheel");
        assert_eq!(drag_scroll(view, None, 0.0, f32::NAN), 0.0);
    }

    #[test]
    fn rows_in_view_finds_the_band() {
        let tops = [0.0, 30.0, 60.0, 136.0, 166.0];
        assert_eq!(rows_in_view(&tops, 0.0, 30.0), (0, 1));
        assert_eq!(rows_in_view(&tops, 35.0, 70.0), (1, 3));
        assert_eq!(rows_in_view(&tops, 140.0, 900.0), (3, 4));
        assert_eq!(rows_in_view(&tops, 900.0, 1000.0), (4, 4));
        assert_eq!(rows_in_view(&[0.0], 0.0, 100.0), (0, 0));
        assert_eq!(rows_in_view(&tops, -50.0, 10.0), (0, 1));
    }

    #[test]
    fn action_columns_sit_at_the_same_place_in_every_row() {
        let c = Columns { info_w: 120.0 };
        let id = egui::Id::new("t");
        let a = RowRects::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, ROW_H)), id, &c, GROUP_NAME_LEFT);
        let b = RowRects::new(Rect::from_min_size(pos2(0.0, 30.0), vec2(800.0, ROW_H)), id, &c, ITEM_NAME_LEFT);
        for col in [Col::ForImport, Col::Rename, Col::Group, Col::Hide, Col::Delete] {
            assert_eq!(a.col(col).x_range(), b.col(col).x_range(), "{col:?}");
        }
        assert!(a.col(Col::Delete).right() <= 800.0 && a.info.right() <= a.col(Col::ForImport).left());
        assert!(b.name.right() <= b.info.left());
        let n = RowRects::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, ROW_H)), id, &c, ITEM_NAME_LEFT);
        assert!(n.name.width() >= 0.0 && n.info.width() >= 0.0);
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const NONE: egui::Modifiers = egui::Modifiers::NONE;
    const SHIFT: egui::Modifiers = egui::Modifiers { shift: true, ..egui::Modifiers::NONE };
    const CTRL: egui::Modifiers = egui::Modifiers { ctrl: true, ..egui::Modifiers::NONE };
    const CMD: egui::Modifiers = egui::Modifiers { command: true, ..egui::Modifiers::NONE };

    /// Plain click selects one row, which becomes the anchor.
    #[test]
    fn a_plain_click_selects_only_that_row_and_anchors_there() {
        let order = ids(&["a", "b", "c"]);
        let (mut sel, mut anchor) = (ids(&["a", "c"]), None);
        select_click(&mut sel, &mut anchor, "b", &order, NONE);
        assert_eq!((sel, anchor), (ids(&["b"]), Some("b".to_string())));
    }

    /// Ctrl and ⌘ both toggle the row; the anchor moves to the clicked row either way.
    #[test]
    fn ctrl_or_command_click_adds_and_takes_out() {
        let order = ids(&["a", "b", "c", "d"]);
        for m in [CTRL, CMD] {
            let (mut sel, mut anchor) = (ids(&["a"]), Some("a".to_string()));
            select_click(&mut sel, &mut anchor, "c", &order, m);
            assert_eq!(sel, ids(&["a", "c"]), "added");
            assert_eq!(anchor.as_deref(), Some("c"));
            select_click(&mut sel, &mut anchor, "a", &order, m);
            assert_eq!(sel, ids(&["c"]), "taken out");
            assert_eq!(anchor.as_deref(), Some("a"), "the anchor is the row last clicked, even one just taken out");
            select_click(&mut sel, &mut anchor, "c", &order, m);
            assert!(sel.is_empty(), "the last one can be taken out");
        }
    }

    /// Shift-click selects the run from anchor to row (both ends in, either order); anchor stays; the run replaces
    /// the selection.
    #[test]
    fn shift_click_selects_the_run_between_the_anchor_and_the_row() {
        let order = ids(&["a", "b", "c", "d", "e"]);
        // downwards
        let (mut sel, mut anchor) = (ids(&["e"]), Some("b".to_string()));
        select_click(&mut sel, &mut anchor, "d", &order, SHIFT);
        assert_eq!(sel, ids(&["b", "c", "d"]), "both ends are in, and the old selection is replaced");
        assert_eq!(anchor.as_deref(), Some("b"), "the anchor stays");
        // upwards, same anchor
        select_click(&mut sel, &mut anchor, "a", &order, SHIFT);
        assert_eq!(sel, ids(&["a", "b"]));
        // on the anchor: that row alone
        select_click(&mut sel, &mut anchor, "b", &order, SHIFT);
        assert_eq!(sel, ids(&["b"]));
        // adjacent either way
        let (mut sel, mut anchor) = (Vec::new(), Some("c".to_string()));
        select_click(&mut sel, &mut anchor, "d", &order, SHIFT);
        assert_eq!(sel, ids(&["c", "d"]));
        select_click(&mut sel, &mut anchor, "b", &order, SHIFT);
        assert_eq!(sel, ids(&["b", "c"]));
        // the whole list
        let mut anchor = Some("a".to_string());
        select_click(&mut sel, &mut anchor, "e", &order, SHIFT);
        assert_eq!(sel, order);
        // shift with ctrl is still a run
        let mut anchor = Some("a".to_string());
        select_click(&mut sel, &mut anchor, "b", &order, egui::Modifiers { shift: true, ctrl: true, ..NONE });
        assert_eq!(sel, ids(&["a", "b"]));
    }

    /// Shift-click with nothing to run from (no anchor, anchor or row not listed) is a plain click: no panic; the row
    /// becomes the anchor.
    #[test]
    fn shift_click_without_a_usable_anchor_is_a_plain_click() {
        let order = ids(&["a", "b", "c"]);
        for anchor in [None, Some("gone".to_string())] {
            let (mut sel, mut anchor) = (ids(&["a"]), anchor);
            select_click(&mut sel, &mut anchor, "c", &order, SHIFT);
            assert_eq!((sel, anchor), (ids(&["c"]), Some("c".to_string())));
        }
        // row not in the list (list changed under the click)
        let (mut sel, mut anchor) = (ids(&["a"]), Some("a".to_string()));
        select_click(&mut sel, &mut anchor, "gone", &order, SHIFT);
        assert_eq!((sel, anchor), (ids(&["gone"]), Some("gone".to_string())));
        // an empty list
        let (mut sel, mut anchor) = (Vec::new(), Some("a".to_string()));
        select_click(&mut sel, &mut anchor, "a", &[], SHIFT);
        assert_eq!(sel, ids(&["a"]));
        // row listed twice: first place counts, no panic
        let dup = ids(&["a", "b", "a", "c"]);
        let (mut sel, mut anchor) = (Vec::new(), Some("c".to_string()));
        select_click(&mut sel, &mut anchor, "a", &dup, SHIFT);
        assert_eq!(sel, ids(&["a", "b", "a", "c"]));
    }

    /// Glide constants: zero at the band's inner edge, proportional to depth, capped at 1.5 bands (pointer far past
    /// the edge), dt clamped to 0.1 s, strict `top > 0` at the edge itself.
    #[test]
    fn the_edge_glide_is_capped_clamped_and_starts_inside_the_band() {
        let view = Rect::from_min_size(pos2(0.0, 100.0), vec2(400.0, 400.0));
        let at = |y: f32, dt: f32| drag_scroll(view, Some(pos2(200.0, y)), 0.0, dt);
        let dt = 0.05;
        // 140 = band inner edge at top, 460 at bottom: zero
        assert_eq!(at(140.0, dt), 0.0);
        assert_eq!(at(460.0, dt), 0.0);
        assert!(at(139.0, dt) < 0.0 && at(461.0, dt) > 0.0, "one point inside the band glides");
        // proportional inside the band: half-way = half the edge speed
        assert!((at(120.0, dt) - -(900.0 * 0.5 * dt)).abs() < 1e-3, "{}", at(120.0, dt));
        assert!((at(100.0, dt) + 900.0 * dt).abs() < 1e-3, "the view's own edge is full speed");
        // past the edge it keeps speeding up, capped at 1.5×
        assert!((at(70.0, dt) + 900.0 * 1.5 * dt).abs() < 1e-3, "{}", at(70.0, dt));
        assert_eq!(at(-5000.0, dt), at(70.0, dt), "capped");
        assert_eq!(at(5000.0, dt), at(530.0, dt), "capped at the bottom as at the top");
        // a long frame glides at most 0.1 s; negative dt = none
        assert_eq!(at(100.0, 5.0), at(100.0, 0.1));
        assert_eq!(at(100.0, -1.0), 0.0);
        // pointer beside the list: no glide
        assert_eq!(drag_scroll(view, Some(pos2(-1.0, 100.0)), 0.0, dt), 0.0);
        assert_eq!(drag_scroll(view, Some(pos2(401.0, 100.0)), 0.0, dt), 0.0);
    }

    /// A band starting exactly at a row includes it first; one ending exactly where a row starts excludes it.
    #[test]
    fn rows_in_view_at_exact_row_edges() {
        let tops = [0.0, 30.0, 60.0, 136.0, 166.0];
        assert_eq!(rows_in_view(&tops, 30.0, 60.0), (1, 2), "row 1 only: row 0 ends at 30, row 2 starts at 60");
        assert_eq!(rows_in_view(&tops, 29.999, 60.001), (0, 3));
        assert_eq!(rows_in_view(&tops, 60.0, 60.0), (2, 2), "an empty band shows no row");
        assert_eq!(rows_in_view(&[], 0.0, 10.0), (0, 0));
    }

    /// Confirmation height: as drawn when sensible (>20 points), at most 400, else the guess.
    #[test]
    fn the_confirm_height_is_what_was_drawn_within_limits() {
        let ctx = egui::Context::default();
        assert_eq!(confirm_h(&ctx), CONFIRM_H, "not drawn yet");
        note_confirm_h(&ctx, 20.5);
        assert_eq!(confirm_h(&ctx), 20.5);
        note_confirm_h(&ctx, 20.0);
        assert_eq!(confirm_h(&ctx), CONFIRM_H, "20 or less is no height");
        note_confirm_h(&ctx, 400.0);
        assert_eq!(confirm_h(&ctx), 400.0);
        note_confirm_h(&ctx, 400.5);
        assert_eq!(confirm_h(&ctx), 400.0, "capped");
        note_confirm_h(&ctx, f32::NAN);
        assert_eq!(confirm_h(&ctx), 400.0, "a NaN is not recorded");
    }

    /// A group dropped on a header goes inside unless it is the group itself or inside it; a name merely beginning like
    /// it (`ab` for `a`) is not inside. `preset_order::drop_place` (reordering lists) refuses the same moves.
    #[test]
    fn a_group_cannot_be_dropped_into_itself_or_its_own_subtree() {
        assert!(!can_drop_group("a", "a"));
        assert!(!can_drop_group("a", "a/b"));
        assert!(!can_drop_group("a", "a/b/c"));
        assert!(can_drop_group("a", "ab"), "a sibling whose name starts like it");
        assert!(can_drop_group("a/b", "a"), "out of its parent into its parent's header: the parent is not inside the child");
        assert!(can_drop_group("a", "b/a"));
        assert!(can_drop_group("a/b", "c"));
        for (moved, target) in [("a", "a"), ("a", "a/b"), ("a", "a/b/c")] {
            assert_eq!(crate::preset_order::drop_place(moved, target), None, "{moved} -> {target}");
        }
    }

    /// Row heights under a point are a point in both the slot and the drawn row.
    #[test]
    fn a_row_is_as_tall_as_its_slot() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))), ..Default::default() };
        let mut seen = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            virtual_list(ui, "t", &[0.0, 30.0, f32::NAN, 0.25], 200.0, |ui, i| seen.push((i, ui.max_rect().height())));
        });
        out.textures_delta.clear();
        assert_eq!(seen.len(), 4);
        for (i, h) in seen {
            let want = [1.0, 30.0, 1.0, 1.0][i];
            assert!((h - want).abs() < 1e-3, "row {i}: {h}");
        }
    }

    /// Bare egui context driving [`group_header`] with scripted pointer/key events.
    struct Rig {
        ctx: egui::Context,
        time: f64,
        renaming: Option<(String, String)>,
        open: bool,
        actions: Vec<String>,
        widgets: Vec<(String, Rect)>,
    }

    fn describe(a: &GroupAction) -> String {
        match a {
            GroupAction::Fold(o) => format!("fold:{o}"),
            GroupAction::Hide(h) => format!("hide:{h}"),
            GroupAction::Rename(n) => format!("rename:{n}"),
            GroupAction::Delete => "delete".into(),
            GroupAction::DropItems(i) => format!("items:{}", i.len()),
            GroupAction::DropGroup(g) => format!("dropGroup:{g}"),
            GroupAction::PlaceGroup { group, after } => format!("place:{group}:{after}"),
        }
    }

    impl Rig {
        fn new() -> Rig {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            Rig { ctx, time: 1.0, renaming: None, open: true, actions: Vec::new(), widgets: Vec::new() }
        }

        /// One frame of header `name` (profile-style group: a key, not a path) with `events`; the returned action is
        /// recorded and applied as an owner would (fold toggles `open`).
        fn frame(&mut self, name: &str, events: Vec<egui::Event>) {
            self.time += 0.02;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 300.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.ctx.data_mut(|d| d.remove::<crate::widgets::Registry>(egui::Id::new("lc-registry")));
            let head = GroupHead {
                key: "t",
                name,
                shown: name.to_string(),
                count: 3,
                open: self.open,
                all_hidden: false,
                deletable: true,
                renamable: true,
                paths: false,
            };
            let (t, c) = (Tokens::default(), Columns { info_w: 80.0 });
            let mut act = None;
            let renaming = &mut self.renaming;
            let mut out = self.ctx.run_ui(input, |ui| act = group_header(ui, &t, &c, &head, renaming));
            out.textures_delta.clear();
            self.widgets = self.ctx.data(|d| d.get_temp::<crate::widgets::Registry>(egui::Id::new("lc-registry"))).map(|r| r.0).unwrap_or_default();
            if let Some(a) = act {
                if let GroupAction::Fold(o) = a {
                    self.open = o;
                }
                self.actions.push(describe(&a));
            }
        }

        fn rect(&self, id: &str) -> Rect {
            self.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id} in {:?}", self.widgets))
        }

        fn click(&mut self, name: &str, at: egui::Pos2) {
            let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: NONE };
            self.frame(name, vec![egui::Event::PointerMoved(at)]);
            self.frame(name, vec![button(true)]);
            self.frame(name, vec![button(false)]);
        }

        fn key(&mut self, name: &str, key: egui::Key) {
            let ev = |pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: NONE };
            self.frame(name, vec![ev(true)]);
            self.frame(name, vec![ev(false)]);
        }
    }

    /// Double-clicking a group's name renames it and leaves the group as it was (the first click folded it; the
    /// second puts it back).
    #[test]
    fn double_clicking_a_group_name_renames_without_leaving_it_folded() {
        let mut rig = Rig::new();
        let name = "look:Landscapes";
        for _ in 0..3 {
            rig.frame(name, vec![]);
        }
        let at = rig.rect("tGroupHead:look:Landscapes").center();
        // single click folds
        rig.click(name, at);
        assert_eq!(rig.actions, ["fold:false"], "one click folds");
        assert!(rig.renaming.is_none());
        rig.actions.clear();
        rig.open = true;
        rig.time += 2.0; // (long enough after it that it is no first half of a double-click)
        // two quick clicks: rename, group unchanged
        rig.click(name, at);
        rig.click(name, at);
        assert!(rig.renaming.is_some(), "the double-click starts the rename: {:?}", rig.actions);
        assert!(rig.open, "the group is not left folded by the first click of the double-click: {:?}", rig.actions);
    }

    /// Committing the starting text is no rename however the owner seeded it: a profile group's header is keyed
    /// ("look:Landscapes") but edited by name; Return on the unchanged name emits nothing, a different name does.
    #[test]
    fn committing_an_unchanged_group_name_renames_nothing() {
        for (typed, expected) in [(None, vec![]), (Some("Landscapes 2"), vec!["rename:Landscapes 2".to_string()]), (Some("  Landscapes  "), vec![])] {
            let mut rig = Rig::new();
            let name = "look:Landscapes";
            // owner starts a rename seeding the edit with the group's name
            rig.renaming = Some((name.to_string(), "Landscapes".to_string()));
            for _ in 0..4 {
                rig.frame(name, vec![]);
            }
            if let Some(t) = typed {
                if let Some((_, text)) = rig.renaming.as_mut() {
                    *text = t.to_string();
                }
                rig.frame(name, vec![]);
            }
            rig.key(name, egui::Key::Enter);
            assert_eq!(rig.actions, expected, "typed {typed:?}");
            assert!(rig.renaming.is_none(), "the edit ended (typed {typed:?})");
        }
    }
}
