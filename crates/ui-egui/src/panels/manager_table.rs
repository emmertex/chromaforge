//! The table the Presets Manager draws its list as (ported from OneSlips' managers):
//! one row per group or preset, every row the same height. A group's header is a shaded band; its
//! open presets hang off an indent guide, alternate faintly and light up under the pointer. The
//! actions sit in fixed columns at the right edge, the same for groups and presets, so they form
//! columns down the list whatever the names' lengths; the count and the details are a muted column
//! just left of them. Confirmations open in the list at the row they are about (never at the top).
//!
//! Every row is exactly the list's width and every name is cut short to fit its column, so the
//! table never measures wider than the window gives it (a window that grows to fit its content
//! would otherwise widen itself frame after frame). Long lists draw only the rows in view
//! ([`virtual_list`]), so 10 000+ presets scroll smoothly.

use egui::{Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};

use crate::i18n::tr;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{icon_button, register};

/// Height of a row (headers too).
pub const ROW_H: f32 = 30.0;
/// Height of a confirmation's row (its text and buttons), until it was drawn once.
pub const CONFIRM_H: f32 = 84.0;
/// Width of an icon action's column.
const ICON_W: f32 = 28.0;
/// Width of the Group menu's column.
const GROUP_W: f32 = 74.0;
/// Where a preset's star sits (inside the indent guide).
const INDENT: f32 = 26.0;
/// Where a preset's group's indent guide runs (a line down the left of its rows).
const GUIDE_X: f32 = INDENT - 12.0;
/// Where the hairline under a preset's row starts (clear of the guide).
const SEPARATOR_LEFT: f32 = INDENT - 6.0;
/// Where a preset's name starts.
pub const ITEM_NAME_LEFT: f32 = INDENT + 26.0;
/// Where a group's name starts (after its fold arrow).
pub const GROUP_NAME_LEFT: f32 = 30.0;

/// An action column, left to right as they appear at the row's right edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    /// At Import (presets only).
    ForImport,
    Rename,
    /// The Group menu (presets only).
    Group,
    Hide,
    Delete,
}

/// The columns of the table.
#[derive(Clone, Copy, Debug)]
pub struct Columns {
    /// The muted details column (count for groups, badges for presets).
    pub info_w: f32,
}

impl Columns {
    fn cols(&self) -> [(Col, f32); 5] {
        [(Col::ForImport, ICON_W), (Col::Rename, ICON_W), (Col::Group, GROUP_W), (Col::Hide, ICON_W), (Col::Delete, ICON_W)]
    }

    /// Width of all the action columns.
    pub fn actions_w(&self) -> f32 {
        self.cols().iter().map(|(_, w)| w).sum::<f32>() + 6.0
    }
}

/// A row's parts: where its name goes, its details, and each action column.
pub struct RowRects {
    pub rect: Rect,
    /// The row's own id: its columns' widgets keep their ids from frame to frame whatever rows
    /// come before (a click lands on the widget it was aimed at).
    pub id: egui::Id,
    /// The name (after the fold arrow or the star).
    pub name: Rect,
    pub info: Rect,
    cols: [(Col, Rect); 5],
}

impl RowRects {
    pub fn new(rect: Rect, id: egui::Id, c: &Columns, name_left: f32) -> RowRects {
        let mut x = rect.right() - 6.0;
        let spec = c.cols();
        // the columns from the right edge in: each takes its width off `x`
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

    /// The rectangle of column `col`.
    pub fn col(&self, col: Col) -> Rect {
        self.cols.iter().find(|(c, _)| *c == col).map_or(Rect::from_min_size(self.rect.right_top(), vec2(0.0, 0.0)), |(_, r)| *r)
    }

    /// Run `f` in a child UI filling column `col`, its contents centred.
    pub fn in_col<R>(&self, ui: &mut Ui, col: Col, f: impl FnOnce(&mut Ui) -> R) -> R {
        let r = self.col(col);
        let b = UiBuilder::new().id_salt((self.id, col as u8)).max_rect(r).layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight));
        ui.scope_builder(b, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            f(ui)
        })
        .inner
    }

    /// Run `f` in a child UI over the name's place, laid out left to right.
    pub fn in_name<R>(&self, ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
        let b = UiBuilder::new().id_salt((self.id, "name")).max_rect(self.name).layout(egui::Layout::left_to_right(egui::Align::Center));
        ui.scope_builder(b, f).inner
    }

    /// Run `f` in a child UI over `r` (a preset's star, a group's fold arrow).
    pub fn in_lead<R>(&self, ui: &mut Ui, r: Rect, f: impl FnOnce(&mut Ui) -> R) -> R {
        ui.scope_builder(UiBuilder::new().id_salt((self.id, "lead")).max_rect(r), f).inner
    }
}

/// Allocate a full-width row `h` high (at the cursor) that senses clicks and drags, with an id of
/// its own (`key`: what the row shows, unique in the list).
pub fn row(ui: &mut Ui, h: f32, key: impl std::hash::Hash + std::fmt::Debug) -> (Rect, egui::Response, egui::Id) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width().max(0.0), h));
    let id = egui::Id::new(("managerRow", key));
    (rect, ui.interact(rect, id, Sense::click_and_drag()), id)
}

/// Click, Ctrl/⌘-click (add or take out) and Shift-click (a run of the list) on row `id`; `order`
/// is the rows as listed.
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

/// A selected row's highlight.
pub fn paint_selected(ui: &Ui, t: &Tokens, rect: Rect) {
    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 3.0, t.accent.gamma_multiply(0.22));
}

/// What is dragged in the list: presets (several at once) or a group.
#[derive(Clone, Debug, PartialEq)]
pub enum Dragged {
    Items(Vec<String>),
    Group(String),
}

fn drag_id(key: &str) -> egui::Id {
    egui::Id::new(("managerDrag", key))
}

/// Start dragging `d` in the list `key`.
pub fn drag_start(ctx: &egui::Context, key: &str, d: Dragged) {
    ctx.data_mut(|m| {
        m.insert_temp(drag_id(key), Some(d));
        m.insert_temp(any_drag_id(), true);
    });
}

fn any_drag_id() -> egui::Id {
    egui::Id::new("managerDragAny")
}

/// Something is being dragged in one of the manager lists (they scroll while it is).
pub fn dragging_any(ctx: &egui::Context) -> bool {
    ctx.data(|m| m.get_temp::<bool>(any_drag_id())).unwrap_or(false) && ctx.input(|i| i.pointer.any_down())
}

/// How far a list scrolls this frame while something is dragged over it: the wheel (egui's own
/// scrolling stops during a drag), plus a glide when the pointer is near the list's top or bottom
/// edge, faster the closer it is. Positive: down the list.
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

/// What is being dragged in the list `key`.
pub fn dragged(ctx: &egui::Context, key: &str) -> Option<Dragged> {
    ctx.data(|m| m.get_temp::<Option<Dragged>>(drag_id(key))).flatten()
}

/// While something is dragged in the list `key` over row `rect`: the row outlined as the place
/// it would go, and whether it was dropped this frame.
pub fn drop_target(ui: &Ui, t: &Tokens, key: &str, rect: Rect) -> Option<(Dragged, bool)> {
    let (d, _, released) = hover_drop(ui, key, rect)?;
    ui.painter().rect_stroke(rect.shrink(1.0), 3.0, egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
    Some((d, released))
}

/// What is dragged in the list `key` while the pointer is over row `rect` (and in view): it, where
/// the pointer is, and whether the button was released this frame.
fn hover_drop(ui: &Ui, key: &str, rect: Rect) -> Option<(Dragged, egui::Pos2, bool)> {
    let d = dragged(ui.ctx(), key)?;
    let pos = ui.input(|i| i.pointer.latest_pos())?;
    if !rect.contains(pos) || !ui.clip_rect().contains(pos) {
        return None;
    }
    let released = ui.input(|i| i.pointer.any_released());
    Some((d, pos, released))
}

/// While a group is dragged in the list `key` over header row `rect`: a line at its top or bottom
/// edge where the group would go, whether it was dropped this frame, and whether below the row.
pub fn place_target(ui: &Ui, t: &Tokens, key: &str, rect: Rect) -> Option<(Dragged, bool, bool)> {
    let (d, pos, released) = hover_drop(ui, key, rect)?;
    let after = pos.y > rect.center().y;
    let y = if after { rect.bottom() - 1.0 } else { rect.top() + 1.0 };
    ui.painter().line_segment([pos2(rect.left() + 4.0, y), pos2(rect.right() - 4.0, y)], egui::Stroke::new(3.0, t.accent));
    ui.painter().circle_filled(pos2(rect.left() + 5.0, y), 4.0, t.accent);
    Some((d, released, after))
}

/// Once a frame after the list `key` is drawn: the label following the pointer while something is
/// dragged (`label`: what it says), and the end of the drag when the button is up (the rows act
/// on the release first).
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
    egui::Area::new(egui::Id::new(("managerDragLabel", key))).order(egui::Order::Tooltip).interactable(false).fixed_pos(pos + vec2(14.0, 10.0)).show(
        ctx,
        |ui| {
            egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
                let label = ui.add(egui::Label::new(RichText::new(text).color(egui::Color32::WHITE).font(t.semibold(12.0))).extend());
                register(ui.ctx(), format!("drag:{key}"), label.rect);
            });
        },
    );
}

/// Paint a group header's band.
pub fn paint_group(ui: &Ui, t: &Tokens, rect: Rect, hovered: bool) {
    let fill = if hovered { t.hover } else { t.inset };
    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 3.0, fill);
}

/// Paint a preset's row: faint alternate shading (`n`: its place in the group), the hover
/// highlight, and the group's indent guide.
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

/// Draw text left-aligned and cut short to fit `r`.
pub fn text_in(ui: &Ui, r: Rect, text: &str, font: egui::FontId, color: egui::Color32) {
    let g = crate::widgets::one_line(ui.painter(), text, font, color, (r.width() - 2.0).max(8.0));
    ui.painter().with_clip_rect(r.intersect(ui.clip_rect())).galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, color);
}

/// Draw muted text right-aligned in `r` (the details column).
pub fn info_in(ui: &Ui, t: &Tokens, r: Rect, text: &str) {
    let g = crate::widgets::one_line(ui.painter(), text, t.font(11.0), t.text_dim, (r.width() - 2.0).max(8.0));
    ui.painter().with_clip_rect(r.intersect(ui.clip_rect())).galley(pos2(r.right() - g.size().x, r.center().y - g.size().y / 2.0), g, t.text_dim);
}

/// The automation id of part `part` of a group's header (`Fold`, `Rename`, `Hide`, `Delete`,
/// `Head`; `""` for the row itself): `{key}Group{part}:{name}`. Tests and agents key on these.
fn group_widget(key: &str, part: &str, name: &str) -> String {
    format!("{key}Group{part}:{name}")
}

/// A group's header row as the table draws it.
pub struct GroupHead<'a> {
    /// Widget id prefix (`{key}GroupFold:{name}`, `{key}GroupHide:{name}`…) and the drag's key.
    pub key: &'a str,
    pub name: &'a str,
    /// The name as shown (a built-in group's in the UI language).
    pub shown: String,
    pub count: usize,
    pub open: bool,
    pub all_hidden: bool,
    /// Delete is offered (groups holding built-in presets are hidden, not deleted).
    pub deletable: bool,
    /// Rename is offered (a camera model's group of camera profiles keeps its name).
    pub renamable: bool,
    /// Rename edits the whole path (`Parent/Group`), not only its last part, and a group dropped
    /// on the header goes before or after it (a reorder) instead of inside it.
    pub paths: bool,
}

/// What a group header asked for.
pub enum GroupAction {
    Fold(bool),
    Hide(bool),
    Rename(String),
    Delete,
    /// Presets dropped on the header: into this group.
    DropItems(Vec<String>),
    /// Group `group` dropped on this header: inside this one.
    DropGroup(String),
    /// Group `group` dropped on this header of a list that reorders ([`GroupHead::paths`]): before
    /// this one, or after it (`after`: the drop was in the lower half of the row).
    PlaceGroup {
        group: String,
        after: bool,
    },
}

/// Whether group `moved` dropped on the header of group `target` goes inside it: not on itself and
/// not on a group inside itself (`{moved}/…`: a group can't go into its own subtree). The reorder
/// ([`GroupAction::PlaceGroup`]) leaves the same question to `preset_order::drop_place`.
fn can_drop_group(moved: &str, target: &str) -> bool {
    moved != target && !target.starts_with(&format!("{moved}/"))
}

/// A group's header row: a shaded band with the fold arrow, its name and count; Rename, Hide /
/// Show and Delete in their columns. Clicking the band folds it; double-clicking its name renames
/// it; dragging it moves the group.
pub fn group_header(ui: &mut Ui, t: &Tokens, c: &Columns, h: &GroupHead, renaming: &mut Option<(String, String)>) -> Option<GroupAction> {
    let mut out = None;
    let sz = vec2(24.0, 24.0);
    let (rect, resp, id) = row(ui, ROW_H, (h.key, "group", h.name));
    register(ui.ctx(), group_widget(h.key, "", h.name), rect);
    paint_group(ui, t, rect, resp.contains_pointer());
    let renaming_this = renaming.as_ref().is_some_and(|(rg, _)| rg == h.name);
    if resp.drag_started() && renaming.is_none() {
        drag_start(ui.ctx(), h.key, Dragged::Group(h.name.to_string()));
    }
    if h.paths && matches!(dragged(ui.ctx(), h.key), Some(Dragged::Group(_))) {
        // a reorder: a line where the group would go, above or below this row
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
        // the first click of the double-click folded or unfolded the group (a click on the band
        // does, and egui reports it as a click before the second one makes it a double): put it back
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
            // the text the edit starts from, as the field first shows it: the owner may have seeded
            // it with something other than what `GroupHead::name` (an identity, e.g. "look:Landscapes")
            // gives, and committing that unchanged is no rename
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
        text_in(ui, rr.name, &h.shown, t.semibold(13.0), color);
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
    let (icon, tip) =
        if h.all_hidden { (Icon::EyeOff, "Show the group in the Presets panel") } else { (Icon::Eye, "Hide the group from the Presets panel") };
    if rr.in_col(ui, Col::Hide, |ui| icon_button(ui, &group_widget(h.key, "Hide", h.name), icon, sz, h.all_hidden, h.count > 0, tip)).clicked() {
        out = Some(GroupAction::Hide(!h.all_hidden));
    }
    let tip = if h.deletable { "Delete Group" } else { "Groups with built-in presets can be hidden, not deleted" };
    if rr.in_col(ui, Col::Delete, |ui| icon_button(ui, &group_widget(h.key, "Delete", h.name), Icon::Trash, sz, false, h.deletable, tip)).clicked() {
        out = Some(GroupAction::Delete);
    }
    out
}

fn confirm_h_id() -> egui::Id {
    egui::Id::new("managerTableConfirmH")
}

/// Record the height a confirmation box was drawn at (a virtual list makes its row that tall).
pub fn note_confirm_h(ctx: &egui::Context, h: f32) {
    if h.is_finite() {
        ctx.data_mut(|d| d.insert_temp(confirm_h_id(), h));
    }
}

/// The height of a group's confirmation box (as drawn last, else a guess).
pub fn confirm_h(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(confirm_h_id())).filter(|h| h.is_finite() && *h > 20.0).unwrap_or(CONFIRM_H).min(400.0)
}

/// Asking before one preset is deleted, in place of its row: the question at its name, Delete and
/// Cancel in the action columns' place. `Some(true)`: delete; `Some(false)`: cancelled.
pub fn confirm_item(ui: &mut Ui, t: &Tokens, c: &Columns, key: &str, question: &str) -> Option<bool> {
    let (rect, _, _) = row(ui, ROW_H, (key, "confirm"));
    ui.painter().rect_filled(rect, 3.0, t.inset);
    ui.painter().rect_stroke(rect.shrink(0.5), 3.0, egui::Stroke::new(1.0, t.caution.gamma_multiply(0.7)), egui::StrokeKind::Inside);
    let actions = Rect::from_min_max(pos2((rect.right() - c.actions_w().max(180.0)).max(rect.left()), rect.top()), rect.right_bottom());
    let text = Rect::from_min_max(pos2(rect.left() + INDENT, rect.top()), pos2((actions.left() - 8.0).max(rect.left() + INDENT), rect.bottom()));
    text_in(ui, text, question, t.font(13.0), t.text);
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

/// The place of a preset's star (the name follows it).
pub fn item_star(rect: Rect) -> Rect {
    Rect::from_min_size(pos2(rect.left() + INDENT - 4.0, rect.center().y - 12.0), vec2(24.0, 24.0))
}

/// The rows `first..end` of a list whose row `i` starts at `tops[i]` (with `tops[n]` its end)
/// that meet the band `y0..y1` of it.
pub fn rows_in_view(tops: &[f32], y0: f32, y1: f32) -> (usize, usize) {
    let n = tops.len().saturating_sub(1);
    let first = tops.partition_point(|t| *t <= y0).saturating_sub(1).min(n);
    let end = tops.partition_point(|t| *t < y1).min(n).max(first);
    (first, end)
}

/// A scrolling list of rows of different heights (`heights`), `height` tall and as wide as the
/// room it is given, drawing only those in view: `draw` gets each row's index and is laid out at
/// its place. Returns the rows drawn.
pub fn virtual_list(ui: &mut Ui, id: &str, heights: &[f32], height: f32, mut draw: impl FnMut(&mut Ui, usize)) -> std::ops::Range<usize> {
    // each row's slot, one rule for the offsets below and for the row drawn in it (a row is as tall as its slot)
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
    // while a row is dragged egui's own scrolling stops: the wheel and the edges scroll the list here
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
    let out = area.show_viewport(ui, |ui, view| {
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
        // a row narrower than its columns keeps its name inside the row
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

    /// A plain click selects one row and makes it the anchor.
    #[test]
    fn a_plain_click_selects_only_that_row_and_anchors_there() {
        let order = ids(&["a", "b", "c"]);
        let (mut sel, mut anchor) = (ids(&["a", "c"]), None);
        select_click(&mut sel, &mut anchor, "b", &order, NONE);
        assert_eq!((sel, anchor), (ids(&["b"]), Some("b".to_string())));
    }

    /// Ctrl and ⌘ both toggle: a row not selected is added, one selected is taken out; the anchor moves
    /// to the clicked row either way.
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

    /// Shift-click selects the run from the anchor to the row, both ends in, whichever is first; the
    /// anchor stays; the run replaces the selection (it does not add to it).
    #[test]
    fn shift_click_selects_the_run_between_the_anchor_and_the_row() {
        let order = ids(&["a", "b", "c", "d", "e"]);
        // downwards
        let (mut sel, mut anchor) = (ids(&["e"]), Some("b".to_string()));
        select_click(&mut sel, &mut anchor, "d", &order, SHIFT);
        assert_eq!(sel, ids(&["b", "c", "d"]), "both ends are in, and the old selection is replaced");
        assert_eq!(anchor.as_deref(), Some("b"), "the anchor stays");
        // upwards, from the same anchor
        select_click(&mut sel, &mut anchor, "a", &order, SHIFT);
        assert_eq!(sel, ids(&["a", "b"]));
        // on the anchor itself: that row alone
        select_click(&mut sel, &mut anchor, "b", &order, SHIFT);
        assert_eq!(sel, ids(&["b"]));
        // next door either way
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

    /// Shift-click with nothing to run from (no anchor, an anchor that is no longer listed, or a row
    /// that isn't listed) is a plain click: no panic, and the row becomes the anchor.
    #[test]
    fn shift_click_without_a_usable_anchor_is_a_plain_click() {
        let order = ids(&["a", "b", "c"]);
        for anchor in [None, Some("gone".to_string())] {
            let (mut sel, mut anchor) = (ids(&["a"]), anchor);
            select_click(&mut sel, &mut anchor, "c", &order, SHIFT);
            assert_eq!((sel, anchor), (ids(&["c"]), Some("c".to_string())));
        }
        // a row that is not in the list (the list changed under the click)
        let (mut sel, mut anchor) = (ids(&["a"]), Some("a".to_string()));
        select_click(&mut sel, &mut anchor, "gone", &order, SHIFT);
        assert_eq!((sel, anchor), (ids(&["gone"]), Some("gone".to_string())));
        // an empty list
        let (mut sel, mut anchor) = (Vec::new(), Some("a".to_string()));
        select_click(&mut sel, &mut anchor, "a", &[], SHIFT);
        assert_eq!(sel, ids(&["a"]));
        // a row listed twice: the first place is the one that counts, and it doesn't panic
        let dup = ids(&["a", "b", "a", "c"]);
        let (mut sel, mut anchor) = (Vec::new(), Some("c".to_string()));
        select_click(&mut sel, &mut anchor, "a", &dup, SHIFT);
        assert_eq!(sel, ids(&["a", "b", "a", "c"]));
    }

    /// The glide's constants: nothing at the band's inner edge, in step with the depth into it,
    /// capped at 1.5 bands (a pointer far past the edge), dt clamped to 0.1 s, and the strict `top > 0`
    /// at the edge itself.
    #[test]
    fn the_edge_glide_is_capped_clamped_and_starts_inside_the_band() {
        let view = Rect::from_min_size(pos2(0.0, 100.0), vec2(400.0, 400.0));
        let at = |y: f32, dt: f32| drag_scroll(view, Some(pos2(200.0, y)), 0.0, dt);
        let dt = 0.05;
        // 140 is exactly the band's inner edge at the top, 460 at the bottom: nothing yet
        assert_eq!(at(140.0, dt), 0.0);
        assert_eq!(at(460.0, dt), 0.0);
        assert!(at(139.0, dt) < 0.0 && at(461.0, dt) > 0.0, "one point inside the band glides");
        // proportional inside the band: half-way in is half the speed of the edge
        assert!((at(120.0, dt) - -(900.0 * 0.5 * dt)).abs() < 1e-3, "{}", at(120.0, dt));
        assert!((at(100.0, dt) + 900.0 * dt).abs() < 1e-3, "the view's own edge is full speed");
        // past the edge it keeps speeding up, to 1.5 times, and no more
        assert!((at(70.0, dt) + 900.0 * 1.5 * dt).abs() < 1e-3, "{}", at(70.0, dt));
        assert_eq!(at(-5000.0, dt), at(70.0, dt), "capped");
        assert_eq!(at(5000.0, dt), at(530.0, dt), "capped at the bottom as at the top");
        // a long frame glides no further than 0.1 s of it; a negative dt is none
        assert_eq!(at(100.0, 5.0), at(100.0, 0.1));
        assert_eq!(at(100.0, -1.0), 0.0);
        // a pointer beside the list doesn't glide it
        assert_eq!(drag_scroll(view, Some(pos2(-1.0, 100.0)), 0.0, dt), 0.0);
        assert_eq!(drag_scroll(view, Some(pos2(401.0, 100.0)), 0.0, dt), 0.0);
    }

    /// A band that starts exactly where a row does has that row first, and one that ends exactly
    /// where a row starts leaves that row out.
    #[test]
    fn rows_in_view_at_exact_row_edges() {
        let tops = [0.0, 30.0, 60.0, 136.0, 166.0];
        assert_eq!(rows_in_view(&tops, 30.0, 60.0), (1, 2), "row 1 only: row 0 ends at 30, row 2 starts at 60");
        assert_eq!(rows_in_view(&tops, 29.999, 60.001), (0, 3));
        assert_eq!(rows_in_view(&tops, 60.0, 60.0), (2, 2), "an empty band shows no row");
        assert_eq!(rows_in_view(&[], 0.0, 10.0), (0, 0));
    }

    /// A confirmation's height: as drawn when that is sensible (over 20 points), at most 400, else
    /// the guess.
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

    /// A group dropped on a header goes inside it unless that is the group itself or a group inside
    /// it; a name that only begins like it (`ab` for `a`) is not inside. `preset_order::drop_place`,
    /// which the reordering lists ask, refuses the same moves.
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

    /// Row heights under a point are a point in the slot and in the drawn row alike.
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

    /// A bare egui context that drives [`group_header`] with scripted pointer and key events.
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

        /// One frame of the header `name` (a profile-style group: a key, not a path) with `events`; the
        /// action it returned is recorded and applied as an owner would (a fold toggles `open`).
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

    /// Double-clicking a group's name renames it, and the group is left as it was: the first click of
    /// the pair folded it (a click on the band does), the second puts it back.
    #[test]
    fn double_clicking_a_group_name_renames_without_leaving_it_folded() {
        let mut rig = Rig::new();
        let name = "look:Landscapes";
        for _ in 0..3 {
            rig.frame(name, vec![]);
        }
        let at = rig.rect("tGroupHead:look:Landscapes").center();
        // a single click folds it
        rig.click(name, at);
        assert_eq!(rig.actions, ["fold:false"], "one click folds");
        assert!(rig.renaming.is_none());
        rig.actions.clear();
        rig.open = true;
        rig.time += 2.0; // (long enough after it that it is no first half of a double-click)
        // two clicks in quick succession: a rename, and the group as it was
        rig.click(name, at);
        rig.click(name, at);
        assert!(rig.renaming.is_some(), "the double-click starts the rename: {:?}", rig.actions);
        assert!(rig.open, "the group is not left folded by the first click of the double-click: {:?}", rig.actions);
    }

    /// Committing the text a rename started with is no rename, however the owner seeded it: a profile
    /// group's header is identified by a key ("look:Landscapes") but edited by its name; Return on the
    /// unchanged name emits nothing, and a different name emits it.
    #[test]
    fn committing_an_unchanged_group_name_renames_nothing() {
        for (typed, expected) in [(None, vec![]), (Some("Landscapes 2"), vec!["rename:Landscapes 2".to_string()]), (Some("  Landscapes  "), vec![])] {
            let mut rig = Rig::new();
            let name = "look:Landscapes";
            // the owner starts a rename of the group seeding the edit with the group's name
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
