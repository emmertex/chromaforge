//! The list family and everything that floats: rows (list, tree, drive, preset, history, mask, keyword),
//! thumbnails with flag style A, the scroll bar, progress, menus, tooltips, notices and windows, and the
//! card that holds a group.

use std::hash::Hash;

use egui::{Align, Color32, CornerRadius, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, pos2, vec2};

use super::paint;
use super::parts::{Draw, Is, Mark, PLAIN, Text, sense, state_of};
use super::style::{Face, Faces, State, Style};
use crate::icons::Icon;

/// A row of a list or a tree.
#[derive(Clone, Copy, Default)]
pub struct Row<'a> {
    /// How deep it sits in its tree.
    pub depth: u8,
    /// Whether it is open, when it holds other rows.
    pub fold: Option<bool>,
    pub icon: Option<Icon>,
    /// A tick box in front of the name: ticked, a dash when some of the photos have it, or empty.
    pub tick: Option<Option<Icon>>,
    /// A small picture in the icon's place, painted into the rectangle it is given.
    pub picture: Option<&'a dyn Fn(&Painter, Rect)>,
    pub name: &'a str,
    pub strong: bool,
    /// A count, a time or a note at the right end.
    pub end: &'a str,
    /// Icons at the right end, from the right.
    pub tail: &'a [Tail<'a>],
    /// Its name waits in the second ink: a step that is undone, a mask that is off.
    pub quiet: bool,
}

/// An icon at the end of a row.
#[derive(Clone, Copy)]
pub struct Tail<'a> {
    pub icon: Icon,
    pub name: &'a str,
    /// Shown only while the pointer is on the row.
    pub on_hover: bool,
}

/// One line of a menu.
#[derive(Clone, Copy)]
pub enum Item<'a> {
    Line,
    /// The name of the group below it.
    Head(&'a str),
    Pick {
        name: &'a str,
        keys: &'a str,
        ticked: bool,
        more: bool,
        is: State,
    },
}

/// What a photo's thumbnail says about it.
#[derive(Clone, Copy, Default)]
pub struct Thumb<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub stars: usize,
    /// `FlagPickFilled` for a pick, `FlagReject` for a reject.
    pub flag: Option<Icon>,
    pub label: Option<usize>,
    pub edited: bool,
    /// How many photos its stack holds.
    pub stack: &'a str,
}

impl Draw<'_> {
    /// A row of a list, as wide as `rect`. Names start in one column; what opens a row stands left of it.
    pub fn row(&self, rect: Rect, row: &Row<'_>, state: State) -> Rect {
        let g = &self.s.grid;
        let whole = rect.shrink2(vec2(g.step + g.line, 0.0));
        let [hover, pressed, chosen] = self.s.row;
        let fill = match state {
            State::Hover => hover,
            State::Pressed => pressed,
            State::Selected => chosen,
            _ => Color32::TRANSPARENT,
        };
        self.p.add(paint::plate(self.p, whole, CornerRadius::ZERO, fill, fill));
        if state == State::Focused {
            self.p.rect_stroke(whole, CornerRadius::ZERO, Stroke::new(g.line, self.s.focus), egui::StrokeKind::Inside);
        }
        let ink = match state {
            State::Disabled => self.s.ink_off,
            State::Selected => self.s.ink,
            _ if row.quiet => self.s.ink_dim,
            _ => self.s.ink,
        };
        let quiet = match state {
            State::Disabled => self.s.ink_off,
            State::Selected => self.s.ink,
            _ => self.s.icon,
        };
        let (top, h) = (rect.top(), rect.height());
        let y = top + h / 2.0;
        let mut from = rect.left() + g.margin + f32::from(row.depth) * g.gutter;
        if let Some(open) = row.fold {
            self.icon(pos2(from + g.tick / 2.0, y), g.tick, if open { Icon::ChevronDown } else { Icon::ChevronRight }, quiet);
        }
        from += g.tick + g.step;
        if let Some(draw) = row.picture {
            let r = Rect::from_min_size(pos2(from, y - g.number_h / 2.0), vec2(g.thumb_w, g.number_h));
            draw(self.p, r);
            from += g.thumb_w + g.step + 2.0 * g.line;
        }
        if let Some(mark) = row.tick {
            let square = Rect::from_min_size(pos2(from, y - g.tick / 2.0), vec2(g.tick, g.tick));
            let face = self.s.field.at(if state == State::Disabled { state } else { State::Normal });
            self.face(square, self.small(), face);
            if let Some(mark) = mark {
                self.icon(square.center(), g.tick - 2.0 * g.line, mark, ink);
            }
            from += g.tick + g.step + 2.0 * g.line;
        }
        if let Some(icon) = row.icon {
            self.icon(pos2(from + g.tick / 2.0, y), g.tick, icon, quiet);
            from += g.tick + g.step + 2.0 * g.line;
        }
        let mut right = rect.right() - g.margin;
        let over = matches!(state, State::Hover | State::Pressed);
        for tail in row.tail {
            let c = pos2(right - g.tick / 2.0, y);
            if !tail.on_hover || over {
                self.icon(c, g.tick, tail.icon, if over { self.s.ink } else { quiet });
            }
            // the place stays free, so a name keeps its length under the pointer
            right -= g.list_row;
        }
        if !row.end.is_empty() {
            let room = Rect::from_min_max(pos2(from, top), pos2(right, top + h));
            let color = if matches!(state, State::Selected | State::Disabled) { ink } else { self.s.ink_dim };
            right = self.text(room, Align::Max, y, Text { color, ..self.body() }, row.end).rect.left() - g.pad;
        }
        let room = Rect::from_min_max(pos2(from, top), pos2(right, top + h));
        self.text(room, Align::Min, y, Text { color: ink, strong: row.strong, ..self.body() }, row.name);
        whole
    }

    /// Where the icon of tail number `i` of a row sits: its centre and the rectangle that answers a click.
    pub fn tail_hit(&self, rect: Rect, i: usize) -> Rect {
        let g = &self.s.grid;
        let x = rect.right() - g.margin - g.list_row * i as f32 - g.tick / 2.0;
        Rect::from_center_size(pos2(x, rect.center().y), vec2(g.list_row, rect.height()))
    }

    /// The frame of a thumbnail: the cell's grey, and what its flag changes (flag style A: a white strip
    /// under a pick, a black one under a reject). Returns the ink for the marks in `foot`.
    pub fn thumb_frame(&self, rect: Rect, foot: Rect, flag: Option<Icon>, state: State, selected: bool, active: bool) -> Color32 {
        let [plain, hover, chosen, top] = self.s.cell;
        let over = matches!(state, State::Hover | State::Pressed);
        let fill = match (selected, over) {
            (true, _) if active => top,
            (true, true) => self.s.cell_over,
            (true, false) => chosen,
            (false, true) => hover,
            (false, false) => plain,
        };
        self.block(rect, fill);
        match flag {
            Some(Icon::FlagReject) => {
                self.block(foot, self.s.rejected);
                ink_on(self.s.rejected, self.s.ink)
            }
            Some(_) => {
                self.block(foot, self.s.picked);
                self.s.picked_ink
            }
            None => self.s.ink,
        }
    }

    /// What goes over the picture: the shade on a rejected one, and the border round the active one.
    pub fn thumb_over(&self, photo: Rect, flag: Option<Icon>, active: bool) {
        if flag == Some(Icon::FlagReject) {
            self.block(photo, self.s.reject_shade);
        }
        if active {
            let round = photo.expand(self.s.grid.border);
            for side in [
                round.with_max_y(photo.top()),
                round.with_min_y(photo.bottom()),
                Rect::from_min_max(pos2(round.left(), photo.top()), photo.left_bottom()),
                Rect::from_min_max(photo.right_top(), pos2(round.right(), photo.bottom())),
            ] {
                self.block(side, self.s.active);
            }
        }
    }

    /// A photo in the grid: its name and type above it, its rating, flag, label and edits below it. The
    /// cell's own grey says whether it is selected, and the lightest one is the active photo. `picture`
    /// paints the photo into the rectangle it is given.
    pub fn thumbnail(&self, rect: Rect, c: &Thumb<'_>, state: State, selected: bool, active: bool, picture: &dyn Fn(&Painter, Rect)) {
        let g = &self.s.grid;
        let strip = rect.with_min_y(rect.bottom() - g.grid_marks);
        let marks = self.thumb_frame(rect, strip, c.flag, state, selected, active);
        if state == State::Focused {
            self.p.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(g.line, self.s.focus), egui::StrokeKind::Inside);
        }
        let (left, right) = (rect.left() + g.pad, rect.right() - g.pad);
        let (head, foot) = (rect.top() + g.step + g.number_h / 2.0, strip.center().y);
        let ink = self.ink(state);
        let mut from = self.badge(right, head, c.kind);
        if state == State::Disabled {
            // its drive or folder is away; the picture stays
            let at = Rect::from_min_size(pos2(from - g.step - g.badge_h, head - g.badge_h / 2.0), vec2(g.badge_h, g.badge_h));
            self.p.add(paint::plate(self.p, at, CornerRadius::same(2), self.s.alarm, self.s.alarm));
            self.icon(at.center(), g.mark, Icon::Warning, ink_on(self.s.alarm, self.s.ink));
            from = at.left();
        }
        if !c.stack.is_empty() {
            from = self.badge(from - g.step, head, c.stack);
        }
        let name = Rect::from_min_max(pos2(left, rect.top() + g.step), pos2(from - g.step, rect.top() + g.step + g.number_h));
        self.text(name, Align::Min, head, Text { color: ink, ..self.body() }, c.name);
        let w = rect.width() - 2.0 * g.pad;
        let h = (w * 2.0 / 3.0).floor();
        let mid = (rect.top() + rect.bottom() - h) / 2.0;
        let photo = Rect::from_min_size(pos2(left, mid.floor()), vec2(w, h));
        picture(self.p, photo);
        self.thumb_over(photo, c.flag, active);
        let mut from = left;
        if let Some(icon) = c.flag {
            self.icon(pos2(from + g.tick / 2.0, foot), g.tick, icon, marks);
            from += g.tick + g.step;
        }
        for i in 0..c.stars {
            self.icon(pos2(from + g.tick / 2.0 + i as f32 * g.tick, foot), g.tick, Icon::StarFilled, marks);
        }
        let mut x = right;
        if let Some(color) = c.label.and_then(|i| self.s.labels.get(i)) {
            let chip = Rect::from_min_size(pos2(x - g.tick, foot - g.tick / 2.0), vec2(g.tick, g.tick));
            self.p.add(paint::plate(self.p, chip, CornerRadius::same(2), self.s.badge, self.s.badge));
            self.p.add(paint::plate(self.p, chip.shrink(g.line), CornerRadius::same(1), *color, *color));
            x -= g.tick + g.step;
        }
        if c.edited {
            self.icon(pos2(x - g.tick / 2.0, foot), g.tick, Icon::Sliders, marks);
        }
    }

    /// The bar beside a list that is longer than its room, or under a strip that is. `at` is the part in view, 0 to 1.
    pub fn scroll(&self, lane: Rect, at: [f32; 2], state: State) -> Rect {
        let g = &self.s.grid;
        let y = |t: f32| (lane.top() + lane.height() * t).round();
        let x = |t: f32| (lane.left() + lane.width() * t).round();
        let thumb = if lane.width() > lane.height() {
            Rect::from_min_max(pos2(x(at[0]), lane.top()), pos2(x(at[1]), lane.bottom()))
        } else {
            Rect::from_min_max(pos2(lane.left(), y(at[0])), pos2(lane.right(), y(at[1])))
        };
        let [back, rest, hover, held] = self.s.scroll;
        let color = match state {
            State::Pressed => held,
            State::Hover => hover,
            _ => rest,
        };
        let round = CornerRadius::same(g.radius);
        self.p.add(paint::plate(self.p, lane, round, back, back));
        self.p.add(paint::plate(self.p, thumb.shrink(g.line), round, color, color));
        thumb
    }

    /// How far a job is.
    pub fn progress(&self, rect: Rect, share: f32) {
        let g = &self.s.grid;
        self.face(rect, CornerRadius::same(2), &self.s.field.normal);
        let full = rect.shrink(g.line);
        let done = full.with_max_x((full.left() + full.width() * share.clamp(0.0, 1.0)).round());
        self.p.add(paint::plate(self.p, done, CornerRadius::same(1), self.s.accent, self.s.accent));
    }

    /// The line between two parts of a window or a menu, cut in from side to side.
    pub fn divider(&self, x0: f32, x1: f32, y: f32) {
        paint::rule(self.p, self.s, x0, x1, y);
    }

    /// A surface that floats over the app: a window, a menu, a tooltip.
    pub fn float(&self, r: Rect) {
        paint::shadow(self.p, r, self.s.grid.radius, self.s.shadow);
        self.face(r, self.round(), &self.s.window);
    }

    /// How tall a menu of `items` is.
    pub fn menu_h(&self, items: &[Item<'_>]) -> f32 {
        let g = &self.s.grid;
        items.iter().map(|i| if matches!(i, Item::Line) { g.pad } else { g.control_h }).sum::<f32>() + 2.0 * g.step
    }

    /// One line of a menu: a tick on the left, the name, its shortcut and an arrow for a submenu on the right.
    pub fn menu_row(&self, r: Rect, name: &str, keys: &str, ticked: bool, more: bool, state: State) {
        let g = &self.s.grid;
        if matches!(state, State::Hover | State::Pressed) {
            self.block(r, self.s.row[2]);
        }
        let ink = self.ink(state);
        let mid = r.center().y;
        if ticked {
            self.icon(pos2(r.left() + g.pad + g.tick / 2.0, mid), g.tick, Icon::Check, ink);
        }
        let left = r.left() + 1.5 * g.pad + g.tick;
        let mut right = r.right() - g.pad;
        if more {
            self.icon(pos2(right - g.tick / 2.0, mid), g.tick, Icon::ChevronRight, if state == State::Hover { ink } else { self.s.icon });
            right -= g.tick;
        }
        if !keys.is_empty() {
            let color = if state == State::Normal { self.s.ink_dim } else { ink };
            right = self.text(r.with_max_x(right), Align::Max, mid, Text { color, ..self.body() }, keys).rect.left() - g.pad;
        }
        let room = Rect::from_min_max(pos2(left, r.top()), pos2(right, r.bottom()));
        self.text(room, Align::Min, mid, Text { color: ink, ..self.body() }, name);
    }

    /// A menu. Returns the top of the item that has another menu open beside it.
    pub fn menu(&self, at: Pos2, w: f32, items: &[Item<'_>]) -> f32 {
        let g = &self.s.grid;
        let rect = Rect::from_min_size(at, vec2(w, self.menu_h(items)));
        self.float(rect);
        let (mut y, mut open) = (rect.top() + g.step, rect.top());
        for item in items {
            if let Item::Head(name) = *item {
                let room = Rect::from_min_max(pos2(rect.left() + 1.5 * g.pad + g.tick + g.line, y), pos2(rect.right() - g.pad, y + g.control_h));
                self.text(room, Align::Min, room.center().y, self.strong(), name);
                y += g.control_h;
                continue;
            }
            let Item::Pick { name, keys, ticked, more, is } = *item else {
                self.divider(rect.left() + g.line, rect.right() - g.line, y + g.step - g.line);
                y += g.pad;
                continue;
            };
            let r = Rect::from_min_size(pos2(rect.left() + g.line, y), vec2(w - 2.0 * g.line, g.control_h));
            if is == State::Hover && more {
                open = y;
            }
            self.menu_row(r, name, keys, ticked, more, is);
            y += g.control_h;
        }
        open
    }

    /// What a part is for, under the pointer. Returns its right edge.
    pub fn tip(&self, at: Pos2, text: &str, keys: &str) -> f32 {
        let g = &self.s.grid;
        let t = self.body();
        let (a, b) = (self.wide(text), if keys.is_empty() { 0.0 } else { self.wide(keys) + g.gutter });
        let rect = Rect::from_min_size(at, vec2(a + b + 2.0 * g.pad, g.control_h));
        self.float(rect);
        let room = rect.shrink2(vec2(g.pad - g.line / 2.0, 0.0));
        self.text(room, Align::Min, rect.center().y, t, text);
        if !keys.is_empty() {
            self.text(room, Align::Max, rect.center().y, self.dim(), keys);
        }
        rect.right()
    }

    /// A message over the photo: an icon, what happened, a line about it, and what to do next. Returns its bottom.
    pub fn notice(&self, at: Pos2, w: f32, alarm: bool, words: [&str; 2], action: &str) -> f32 {
        let g = &self.s.grid;
        let place = self.p.add(Shape::Noop);
        let icon = if alarm { (Icon::Warning, self.s.alarm_ink) } else { (Icon::Info, self.s.ink) };
        let top = at.y + g.pad;
        let mid = top + g.control_h / 2.0;
        self.icon(pos2(at.x + g.gutter + g.icon / 2.0, mid), g.tool_icon, icon.0, icon.1);
        let left = at.x + g.gutter + g.tool_icon + g.pad;
        let close = pos2(at.x + w - g.gutter - g.tick / 2.0, mid);
        self.icon(close, g.icon, Icon::Close, self.s.icon);
        let mut right = close.x - g.gutter - g.tick / 2.0;
        if !action.is_empty() {
            let key = Rect::from_min_max(pos2(right - 2.0 * g.number_w, top), pos2(right, top + g.control_h));
            self.key(key, Mark::Text(action), State::Normal);
            right = key.left() - g.pad;
        }
        self.text(Rect::from_min_max(pos2(left, top), pos2(right, top + g.control_h)), Align::Min, mid, self.strong(), words[0]);
        let mut y = top + g.control_h;
        if !words[1].is_empty() {
            y = self.paragraph(Rect::from_min_max(pos2(left, y), pos2(close.x - g.gutter, y)), self.dim(), words[1]).0;
        }
        let rect = Rect::from_min_max(at, pos2(at.x + w, y + g.pad));
        let face = paint::face(self.p, rect, self.round(), &self.s.window);
        self.p.set(place, Shape::Vec(vec![paint::shadow_shape(rect, g.radius, self.s.shadow), face]));
        rect.bottom()
    }

    /// A window: its title bar, its body, and its keys in one row at the bottom right, the default one last.
    /// Returns the body.
    pub fn window(&self, rect: Rect, title: &str, keys: &[(&str, State)], go: (&str, State)) -> Rect {
        let g = &self.s.grid;
        let bar = self.window_bar(rect, title);
        let w = 2.0 * g.number_w;
        let low = rect.bottom() - g.gutter - g.footer_key;
        let mut x = rect.right() - g.gutter - w;
        self.go(Rect::from_min_size(pos2(x, low), vec2(w, g.footer_key)), go.0, go.1);
        for (name, state) in keys.iter().rev() {
            x -= w + g.step;
            self.key(Rect::from_min_size(pos2(x, low), vec2(w, g.footer_key)), Mark::Text(name), *state);
        }
        Rect::from_min_max(pos2(rect.left() + g.gutter, bar.bottom() + g.gutter), pos2(rect.right() - g.gutter, low - g.gutter))
    }

    /// A window's float and title bar (with its close mark). Returns the bar.
    pub fn window_bar(&self, rect: Rect, title: &str) -> Rect {
        let g = &self.s.grid;
        self.float(rect);
        let bar = Rect::from_min_size(rect.min + vec2(g.line, g.line), vec2(rect.width() - 2.0 * g.line, g.header_h));
        let face = Face { under: Color32::TRANSPARENT, ..self.s.header.normal };
        self.face(bar, CornerRadius { nw: 2, ne: 2, sw: 0, se: 0 }, &face);
        self.block(Rect::from_min_size(bar.left_bottom(), vec2(bar.width(), g.line)), self.s.seam);
        let t = Text { size: self.s.text.window, ..self.body() };
        self.text(bar.shrink2(vec2(g.gutter - g.line, 0.0)).with_max_x(bar.right() - 3.0 * g.gutter), Align::Min, bar.center().y, t, title);
        self.icon(pos2(bar.right() - g.gutter - g.tick / 2.0 + g.line, bar.center().y), g.icon, Icon::Close, self.s.icon);
        bar
    }

    /// The keys at the end of a section's bar, from the right, joined.
    pub fn header_keys(&self, panel: Rect, top: f32, keys: &[(Icon, &str)], state_of: impl Fn(usize) -> State) {
        let g = &self.s.grid;
        let w = g.control_h * keys.len() as f32;
        let y = top + g.seam + (g.header_h - g.seam - g.control_h) / 2.0;
        let r = Rect::from_min_size(pos2(panel.right() - g.margin - w, y), vec2(w, g.control_h));
        let marks: Vec<Mark<'_>> = keys.iter().map(|(icon, name)| Mark::Icon(*icon, name)).collect();
        self.segments(r, &marks, None, state_of);
    }
}

/// The ink that reads on a `ground` of any theme: `ink` on a light one, white on a dark one.
pub fn ink_on(ground: Color32, ink: Color32) -> Color32 {
    let luma = 0.2126 * f32::from(ground.r()) + 0.7152 * f32::from(ground.g()) + 0.0722 * f32::from(ground.b());
    if luma < 128.0 {
        Color32::from_gray(0xf0)
    } else if ink_luma(ink) < 128.0 {
        ink
    } else {
        Color32::from_gray(0x20)
    }
}

fn ink_luma(c: Color32) -> f32 {
    0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b())
}

// ---------------------------------------------------------------------------------------------------
// Ready-made
// ---------------------------------------------------------------------------------------------------

/// A row of a list, tree, preset list, history or mask list, as wide as `rect`. Tails answer clicks on
/// their own: ask [`tail`] for a tail's response.
pub fn row(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, row: &Row<'_>, is: Is) -> Response {
    let d = Draw::of(ui);
    let hit = rect.shrink2(vec2(d.s.grid.step + d.s.grid.line, 0.0));
    let resp = ui.interact(hit, ui.id().with(id), sense(is));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, is.enabled, is.selected, row.name));
    d.row(rect, row, state_of(&resp, is));
    resp
}

/// The response of tail number `i` (from the right) of a row drawn in `rect`.
pub fn tail(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, i: usize, name: &str) -> Response {
    let d = Draw::of(ui);
    ui.interact(d.tail_hit(rect, i), ui.id().with(id).with(i), Sense::click()).on_hover_text(name)
}

/// A photo in the grid; see [`Draw::thumbnail`].
pub fn thumbnail(
    ui: &Ui,
    rect: Rect,
    id: impl Hash + std::fmt::Debug,
    c: &Thumb<'_>,
    active: bool,
    picture: &dyn Fn(&Painter, Rect),
    is: Is,
) -> Response {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, is.enabled, is.selected, c.name));
    let state = if is.enabled { state_of(&resp, PLAIN) } else { State::Disabled };
    let state = if state == State::Normal && is.selected { State::Normal } else { state };
    Draw::of(ui).thumbnail(rect, c, state, is.selected, active, picture);
    resp
}

/// A scroll bar's thumb in `lane`; drag it to move the view.
pub fn scroll(ui: &Ui, lane: Rect, id: impl Hash + std::fmt::Debug, at: [f32; 2]) -> Response {
    let d = Draw::of(ui);
    let y = |t: f32| (lane.top() + lane.height() * t).round();
    let x = |t: f32| (lane.left() + lane.width() * t).round();
    let thumb = if lane.width() > lane.height() {
        Rect::from_min_max(pos2(x(at[0]), lane.top()), pos2(x(at[1]), lane.bottom()))
    } else {
        Rect::from_min_max(pos2(lane.left(), y(at[0])), pos2(lane.right(), y(at[1])))
    };
    let resp = ui.interact(thumb, ui.id().with(id), Sense::click_and_drag());
    d.scroll(lane, at, state_of(&resp, PLAIN));
    resp
}

/// A sunken card that holds a group of rows, with its name at the head of the control column when it has
/// one. The card spans the Ui's width less one step on each side; its contents are laid out by `add`.
/// Rows start `caption_first - step` below the card's top when it has a name, `step` below when not.
pub fn card<R>(ui: &mut Ui, name: Option<&str>, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let s = super::style_of(ui);
    let g = s.grid;
    let place = ui.painter().add(Shape::Noop);
    let panel = ui.max_rect();
    let top = ui.cursor().top();
    let head = if name.is_some() { g.caption_first - g.step } else { g.step };
    let out = ui.scope(|ui| {
        ui.add_space(head);
        let r = add(ui);
        ui.add_space(g.step);
        r
    });
    let bottom = out.response.rect.bottom();
    let tray = Rect::from_min_max(pos2(panel.left() + g.step, top), pos2(panel.right() - g.step, bottom));
    let d = Draw::of(ui);
    ui.painter().set(place, paint::face(d.p, tray, d.round(), &s.tray));
    if let Some(name) = name {
        let cols = s.cols(panel.width());
        d.caption(&cols, panel.left(), top, name);
    }
    egui::InnerResponse::new(out.inner, out.response)
}

/// The frame of a window or a dialog: the window face, its outline, and the soft shadow.
pub fn window_frame(s: &Style) -> egui::Frame {
    egui::Frame::new()
        .fill(s.window.bottom)
        .stroke(Stroke::new(s.grid.line, s.window.edge))
        .corner_radius(CornerRadius::same(s.grid.radius))
        .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color: s.shadow })
}

/// The frame of a menu or a drop-down list, one step in from its outline.
pub fn menu_frame(s: &Style) -> egui::Frame {
    window_frame(s).inner_margin(egui::Margin::same(s.grid.step as i8))
}

/// The faces of a key as colours for egui's own widgets: what its `inactive`, `hovered` and `active`
/// states fill with.
pub fn widget_fills(f: &Faces) -> [Color32; 3] {
    let mid = |face: &Face| face.top.lerp_to_gamma(face.bottom, 0.5);
    [mid(&f.normal), mid(&f.hover), mid(&f.pressed)]
}
