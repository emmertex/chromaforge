//! The parts of the new look: keys, tabs, section headers, fields, choices and the slider's pieces.
//!
//! Two layers, both taking a rectangle somebody else allocated:
//! - [`Draw`] paints a part in a given [`State`] and asks nothing of the pointer. Existing widgets that
//!   keep their own interaction code, and the gallery, use it.
//! - The free functions below it ([`key`], [`segments`], [`tick`], ...) are ready-made: they interact on
//!   the rectangle, read the state, paint, and return the [`Response`].
//!
//! Text sits with its capitals centred on a row's middle and its baseline on a whole pixel, so every
//! label, value and key on a row shares one baseline.

use std::hash::Hash;

use egui::epaint::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Ui, pos2, vec2};

use super::paint;
use super::style::{Cols, Face, Faces, State, Style};
use crate::icons::{self, Icon};
use crate::theme::FONT_SEMIBOLD;

/// What a part is told about itself besides the pointer.
#[derive(Clone, Copy, Debug)]
pub struct Is {
    pub selected: bool,
    pub enabled: bool,
}
pub const CHOSEN: Is = Is { selected: true, enabled: true };
pub const PLAIN: Is = Is { selected: false, enabled: true };
pub const OFF: Is = Is { selected: false, enabled: false };

impl Is {
    pub fn when(enabled: bool) -> Is {
        if enabled { PLAIN } else { OFF }
    }
}

/// What a key shows.
#[derive(Clone, Copy, Debug)]
pub enum Mark<'a> {
    Text(&'a str),
    /// An icon and its name (tooltip, screen reader).
    Icon(Icon, &'a str),
    /// An icon with its name beside it.
    Both(Icon, &'a str),
    /// A chip of colour, and its name.
    Chip(Color32, &'a str),
}

impl Mark<'_> {
    pub fn name(&self) -> &str {
        match self {
            Mark::Text(n) | Mark::Icon(_, n) | Mark::Both(_, n) | Mark::Chip(_, n) => n,
        }
    }
}

/// A line of text: size, weight, colour.
#[derive(Clone, Copy, Debug)]
pub struct Text {
    pub size: f32,
    pub strong: bool,
    pub color: Color32,
}

/// Where a line of text ended up, and whether it had to be cut short.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub rect: Rect,
    pub elided: bool,
}

/// The state a part is in from what its response says. The pointer wins, then the part's own choice,
/// then the keyboard.
pub fn state_of(resp: &Response, is: Is) -> State {
    if !is.enabled {
        State::Disabled
    } else if resp.is_pointer_button_down_on() || resp.dragged() {
        State::Pressed
    } else if is.selected {
        State::Selected
    } else if resp.has_focus() {
        State::Focused
    } else if resp.hovered() {
        State::Hover
    } else {
        State::Normal
    }
}

/// The sense a part answers with.
pub fn sense(is: Is) -> Sense {
    if is.enabled { Sense::click() } else { Sense::hover() }
}

/// Paints the parts of the look with a painter and a style.
#[derive(Clone, Copy)]
pub struct Draw<'a> {
    pub p: &'a Painter,
    pub s: &'a Style,
}

impl<'a> Draw<'a> {
    pub fn new(p: &'a Painter, s: &'a Style) -> Draw<'a> {
        Draw { p, s }
    }
    /// The painter of `ui`, with the style of its theme.
    pub fn of(ui: &'a Ui) -> Draw<'a> {
        Draw { p: ui.painter(), s: super::style_of(ui) }
    }

    pub fn body(&self) -> Text {
        Text { size: self.s.text.body, strong: false, color: self.s.ink }
    }
    pub fn dim(&self) -> Text {
        Text { color: self.s.ink_dim, ..self.body() }
    }
    pub fn strong(&self) -> Text {
        Text { strong: true, ..self.body() }
    }
    pub fn round(&self) -> CornerRadius {
        CornerRadius::same(self.s.grid.radius)
    }
    /// A tick box's and a switch cap's smaller corners.
    pub fn small(&self) -> CornerRadius {
        CornerRadius::same(self.s.grid.radius.min(2))
    }
    pub fn ink(&self, state: State) -> Color32 {
        if state == State::Disabled { self.s.ink_off } else { self.s.ink }
    }
    /// The colour of an icon that is not the point of a part: quiet at rest, ink when lit.
    pub fn quiet(&self, state: State) -> Color32 {
        match state {
            State::Disabled => self.s.ink_off,
            State::Normal => self.s.icon,
            _ => self.s.ink,
        }
    }
    pub fn px(&self) -> f32 {
        self.p.pixels_per_point()
    }
    pub fn snap(&self, v: f32) -> f32 {
        paint::snap(self.p, v)
    }

    pub fn icon(&self, centre: Pos2, size: f32, icon: Icon, color: Color32) {
        icons::paint(self.p, Rect::from_center_size(centre, vec2(size, size)), icon, color);
    }

    pub fn block(&self, rect: Rect, c: Color32) {
        self.p.add(paint::block(self.p, rect, c));
    }
    pub fn face(&self, rect: Rect, radius: CornerRadius, f: &Face) {
        self.p.add(paint::face(self.p, rect, radius, f));
    }

    /// One line of text in `inside`, its capitals centred on `y` and its baseline on a whole pixel.
    pub fn text(&self, inside: Rect, align: Align, y: f32, t: Text, text: &str) -> Placed {
        // Inter's capitals are 0.727 of its size
        const CAPS: f32 = 0.727;
        let family = if t.strong { FontFamily::Name(FONT_SEMIBOLD.into()) } else { FontFamily::Proportional };
        let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(FontId::new(t.size, family), t.color));
        job.wrap = TextWrapping { max_width: inside.width().max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let galley = self.p.layout_job(job);
        let base = galley.rows.first().and_then(|r| r.glyphs.first().map(|g| r.pos.y + g.pos.y)).unwrap_or_default();
        let w = galley.size().x;
        let x = self.snap(match align {
            Align::Min => inside.left(),
            Align::Center => inside.center().x - w / 2.0,
            Align::Max => inside.right() - w,
        });
        let baseline = self.snap(y + t.size * CAPS / 2.0);
        let rect = Rect::from_min_max(pos2(x, baseline - t.size * CAPS), pos2(x + w, baseline));
        let elided = galley.elided;
        self.p.galley(pos2(x, baseline - base), galley, t.color);
        Placed { rect, elided }
    }

    /// How wide `text` is in the size of the panels.
    pub fn wide(&self, text: &str) -> f32 {
        let font = FontId::proportional(self.s.text.body);
        self.p.layout_no_wrap(text.to_owned(), font, self.s.ink).size().x.ceil() + 2.0 * self.s.grid.line
    }
    /// The room a key with `text` on it takes.
    pub fn key_w(&self, text: &str) -> f32 {
        self.wide(text) + 2.0 * (self.s.grid.pad + self.s.grid.line)
    }

    // ---- keys ----

    /// A raised key: a button, a tool, or one part of a joined row. `quiet` text waits in the second ink.
    /// `parts` is the key's whole outline and the room its content has (they differ in a joined row).
    /// Returns whether its text was cut short.
    pub fn key_in(&self, faces: &Faces, [rect, content]: [Rect; 2], radius: CornerRadius, what: Mark<'_>, state: State, quiet: bool) -> bool {
        let g = &self.s.grid;
        self.face(rect, radius, faces.at(state));
        // the default key stands on the accent: its words are the accent's ink in every theme
        let on_accent = std::ptr::eq(faces, &self.s.go) && state != State::Disabled;
        match what {
            Mark::Text(text) => {
                let color = if on_accent {
                    self.s.accent_ink
                } else if quiet && state == State::Normal {
                    self.s.ink_dim
                } else {
                    self.ink(state)
                };
                // a square key holds one letter
                let pad = if content.width() <= g.control_h { g.step } else { g.pad };
                let room = content.shrink2(vec2(pad, 0.0));
                return self.text(room, Align::Center, content.center().y, Text { color, ..self.body() }, text).elided;
            }
            Mark::Icon(icon, _) => {
                let size = if content.height() > g.control_h { g.tool_icon } else { g.icon };
                self.icon(content.center(), size, icon, self.quiet(state));
            }
            Mark::Both(icon, text) => {
                let color = if quiet && state == State::Normal { self.s.ink_dim } else { self.ink(state) };
                let at = pos2(content.left() + g.pad + g.icon / 2.0, content.center().y);
                self.icon(at, g.icon, icon, if state == State::Normal { self.s.icon } else { color });
                let room =
                    Rect::from_min_max(pos2(content.left() + g.pad + g.icon + g.step + 2.0 * g.line, content.top()), content.max - vec2(g.step, 0.0));
                return self.text(room, Align::Min, content.center().y, Text { color, ..self.body() }, text).elided;
            }
            Mark::Chip(color, _) => {
                let side = g.tick - 2.0 * g.line;
                let chip = Rect::from_center_size(content.center(), vec2(side, side));
                let color = if state == State::Disabled { color.lerp_to_gamma(self.s.panel, 0.65) } else { color };
                self.p.add(paint::plate(self.p, chip, CornerRadius::same(2), color, color));
            }
        }
        false
    }

    /// A raised key. Returns whether its text was cut short.
    pub fn key(&self, rect: Rect, what: Mark<'_>, state: State) -> bool {
        self.key_in(&self.s.key, [rect, rect], self.round(), what, state, false)
    }

    /// The default key of a window or a card: the one Enter presses (blue). Returns whether its
    /// text was cut short.
    pub fn go(&self, rect: Rect, text: &str, state: State) -> bool {
        self.key_in(&self.s.go, [rect, rect], self.round(), Mark::Text(text), state, false)
    }

    /// The cells of joined keys: `rows` holds the number of keys in each row; each row fills the whole width
    /// and every row the same height. Neighbours share one outline. Cells count from the top left.
    pub fn joined(&self, rect: Rect, rows: &[usize]) -> Vec<Joint> {
        let g = &self.s.grid;
        let r = g.radius;
        let h = rect.height() / rows.len().max(1) as f32;
        let mut cells = Vec::new();
        let mut index = 0;
        for (j, count) in rows.iter().enumerate() {
            let w = rect.width() / (*count).max(1) as f32;
            let (first, last) = (j == 0, j + 1 == rows.len());
            for i in 0..*count {
                let cell = Rect::from_min_size(rect.min + vec2(w * i as f32, h * j as f32), vec2(w, h));
                let left = if i > 0 { cell.left() - g.line } else { cell.left() };
                let top = if first { cell.top() } else { cell.top() - g.line };
                let at = |x: bool, y: bool| if x && y { r } else { 0 };
                let (start, end) = (i == 0, i + 1 == *count);
                let radius = CornerRadius { nw: at(start, first), sw: at(start, last), ne: at(end, first), se: at(end, last) };
                cells.push(Joint { outer: Rect::from_min_max(pos2(left, top), cell.max), content: cell, radius, index });
                index += 1;
            }
        }
        cells
    }

    /// One key of a joined row. Returns whether its text was cut short.
    pub fn joint(&self, j: &Joint, what: Mark<'_>, state: State) -> bool {
        self.key_in(&self.s.key, [j.outer, j.content], j.radius, what, state, true)
    }

    /// Joined keys of one width: the chosen one drawn last, as its outline lies over its neighbours'.
    pub fn segments(&self, rect: Rect, items: &[Mark<'_>], chosen: Option<usize>, state_of: impl Fn(usize) -> State) {
        let cells = self.joined(rect, &[items.len()]);
        let order = (0..cells.len()).filter(|i| Some(*i) != chosen).chain(chosen);
        for i in order {
            if let (Some(c), Some(m)) = (cells.get(i), items.get(i)) {
                self.joint(c, *m, state_of(i));
            }
        }
    }

    // ---- tabs and headers ----

    /// The cells of tabs on a card whose top edge is `top`, sharing `[from, to]`.
    pub fn tab_cells(&self, [from, to]: [f32; 2], top: f32, count: usize) -> Vec<Rect> {
        let g = &self.s.grid;
        let w = (to - from) / count.max(1) as f32;
        (0..count).map(|i| Rect::from_min_size(pos2(from + w * i as f32, top - g.control_h), vec2(w, g.control_h))).collect()
    }

    /// One tab of [`Self::tab_cells`]: the chosen one opens into the card (one surface, no line between
    /// them). `index` is its place, `top` the card's top edge.
    pub fn tab(&self, cell: Rect, index: usize, top: f32, name: &str, chosen: bool, state: State) -> Placed {
        let g = &self.s.grid;
        let state = if chosen { State::Selected } else { state };
        let round = CornerRadius { sw: 0, se: 0, ..self.round() };
        // neighbours share one outline, and so do a tab and the card
        let left = if index > 0 { cell.left() - g.line } else { cell.left() };
        let body = Rect::from_min_max(pos2(left, cell.top()), pos2(cell.right(), top + g.line));
        let face = *self.s.tab.at(state);
        self.face(body, round, &face);
        let ink = if chosen {
            let join = Rect::from_min_max(pos2(body.left() + g.line, top), pos2(body.right() - g.line, top + g.line));
            self.block(join, face.bottom);
            self.strong()
        } else {
            Text { color: if state == State::Normal { self.s.ink_dim } else { self.s.ink }, ..self.body() }
        };
        self.text(cell.shrink2(vec2(g.pad, 0.0)), Align::Center, cell.center().y, ink, name)
    }

    /// The tray under tabs, its top corners square where they meet the tabs.
    pub fn tray_under_tabs(&self, rect: Rect) {
        self.face(rect, CornerRadius { nw: 0, ne: 0, ..self.round() }, &self.s.tray);
    }

    /// The bar that opens and closes a section: a dark seam, then a raised bar with a chevron and the title.
    /// `rect` is as tall as `grid.header_h` and includes the seam.
    pub fn header(&self, rect: Rect, title: &str, open: bool, state: State) -> Placed {
        let g = &self.s.grid;
        self.block(rect.with_max_y(rect.top() + g.seam), self.s.seam);
        let bar = rect.with_min_y(rect.top() + g.seam);
        self.face(bar, CornerRadius::ZERO, self.s.header.at(state));
        let y = bar.center().y;
        self.icon(pos2(rect.left() + g.margin + g.tick / 2.0, y), g.icon, if open { Icon::ChevronDown } else { Icon::ChevronRight }, self.ink(state));
        let room = Rect::from_min_max(pos2(rect.left() + g.margin + g.tick + g.pad, bar.top()), pos2(bar.right() - g.margin, bar.bottom()));
        self.text(room, Align::Min, y, Text { size: self.s.text.title, strong: false, color: self.ink(state) }, title)
    }

    /// The bar at the foot of a column: raised, a dark line on its top edge.
    pub fn bar(&self, bar: Rect) {
        self.face(bar, CornerRadius::ZERO, &self.s.header.normal);
        self.block(bar.with_max_y(bar.top() + self.s.grid.line), self.s.seam);
    }

    // ---- fields ----

    /// A sunken drop-down: the choice, and a chevron at its right end.
    pub fn dropdown(&self, rect: Rect, text: &str, state: State) -> Placed {
        let g = &self.s.grid;
        self.face(rect, self.round(), self.s.field.at(state));
        if state == State::Selected {
            // a list that is at work, such as a filter: the solid grey of every selection
            let [.., chosen] = self.s.row;
            self.p.add(paint::plate(self.p, rect.shrink(g.line), self.round(), chosen, chosen));
        }
        let chevron = pos2(rect.right() - g.pad - g.tick / 2.0 + g.line, rect.center().y);
        self.icon(chevron, g.tick, Icon::ChevronDown, if state == State::Disabled { self.s.ink_off } else { self.s.icon });
        let room = Rect::from_min_max(pos2(rect.left() + g.pad, rect.top()), pos2(chevron.x - g.pad, rect.bottom()));
        self.text(room, Align::Min, rect.center().y, Text { color: self.ink(state), ..self.body() }, text)
    }

    /// A sunken text field. `hint` text waits in the second ink; a focused field shows its caret.
    pub fn field(&self, rect: Rect, text: &str, hint: bool, state: State) -> Placed {
        let g = &self.s.grid;
        self.face(rect, self.round(), self.s.field.at(state));
        let color = if hint && state != State::Disabled && state != State::Focused { self.s.ink_dim } else { self.ink(state) };
        let room = rect.shrink2(vec2(g.pad, 0.0));
        let placed = self.text(room, Align::Min, rect.center().y, Text { color, ..self.body() }, text);
        if state == State::Focused {
            self.caret(placed.rect.right() + g.line, rect);
        }
        placed
    }

    pub fn caret(&self, x: f32, rect: Rect) {
        let h = self.s.grid.tick;
        let r = Rect::from_min_size(pos2(x.round(), (rect.center().y - h / 2.0).round()), vec2(self.s.grid.line, h));
        self.block(r, self.s.ink);
    }

    /// Just the sunken face of a number, centred in `cell` and `grid.number_h` high: for a number whose
    /// text is a field somebody else draws. Returns the face's rectangle.
    pub fn number_face(&self, cell: Rect, state: State) -> Rect {
        let rect = Rect::from_center_size(cell.center(), vec2(cell.width(), self.s.grid.number_h));
        self.face(rect, self.round(), self.s.number.at(state));
        rect
    }

    /// The number at the end of a slider row. Right aligned, so digits line up down the panel.
    pub fn number(&self, cell: Rect, text: &str, state: State) {
        let g = &self.s.grid;
        let rect = self.number_face(cell, state);
        let room = Rect::from_min_max(pos2(rect.left() + g.step, rect.top()), pos2(cell.right() - g.pad, rect.bottom()));
        let placed = self.text(room, Align::Max, rect.center().y, Text { color: self.ink(state), ..self.body() }, text);
        if state == State::Focused {
            self.caret(placed.rect.right() + g.line, rect);
        }
    }

    /// A row's label: right aligned in the label column, right beside the control it names.
    pub fn label(&self, cols: &Cols, x: f32, y: f32, text: &str, color: Color32) -> Placed {
        let g = &self.s.grid;
        let room = Rect::from_min_max(pos2(x + cols.margin, y - g.control_h / 2.0), pos2(x + cols.margin + cols.label_w, y + g.control_h / 2.0));
        self.text(room, Align::Max, y, Text { color, ..self.body() }, text)
    }

    /// A sunken field with a magnifier; a field with words in it can be cleared at its right end.
    pub fn search(&self, rect: Rect, text: &str, hint: &str, state: State) {
        let g = &self.s.grid;
        self.face(rect, self.round(), self.s.field.at(state));
        let quiet = if state == State::Disabled { self.s.ink_off } else { self.s.icon };
        let y = rect.center().y;
        self.icon(pos2(rect.left() + g.pad + g.tick / 2.0, y), g.tick, Icon::Search, quiet);
        let clear = pos2(rect.right() - g.pad - g.tick / 2.0 + g.line, y);
        let room = Rect::from_min_max(pos2(rect.left() + 1.5 * g.pad + g.tick, rect.top()), pos2(clear.x - g.pad, rect.bottom()));
        let (color, shown) = match (text.is_empty(), state == State::Disabled) {
            (_, true) => (self.s.ink_off, if text.is_empty() { hint } else { text }),
            (true, _) => (self.s.ink_dim, hint),
            (false, _) => (self.s.ink, text),
        };
        let r = self.text(room, Align::Min, y, Text { color, ..self.body() }, shown).rect;
        if !text.is_empty() {
            self.icon(clear, g.tick, Icon::Close, quiet);
        }
        if state == State::Focused {
            self.caret(if text.is_empty() { room.left() - g.line } else { r.right() + g.line }, rect);
        }
    }

    /// Text on as many lines as it needs. Returns the y below the last one and where the last one ends.
    pub fn paragraph(&self, room: Rect, t: Text, text: &str) -> (f32, f32) {
        let g = &self.s.grid;
        let galley = self.p.layout(text.to_owned(), FontId::proportional(t.size), t.color, room.width());
        let lines: Vec<String> = galley.rows.iter().map(|r| r.text().trim_end().to_owned()).collect();
        let (mut y, mut end) = (room.top(), room.left());
        for line in lines {
            let r = Rect::from_min_size(pos2(room.left(), y), vec2(room.width(), g.leading));
            end = self.text(r, Align::Min, r.center().y.floor(), t, &line).rect.right();
            y += g.leading;
        }
        (y, end)
    }

    /// A sunken field of several lines, for a sentence.
    pub fn prompt(&self, rect: Rect, text: &str, hint: &str, state: State) {
        let g = &self.s.grid;
        self.face(rect, self.round(), self.s.field.at(state));
        let room = rect.shrink2(vec2(g.pad, g.step));
        let (color, shown) = if text.is_empty() { (self.s.ink_dim, hint) } else { (self.s.ink, text) };
        let color = if state == State::Disabled { self.s.ink_off } else { color };
        let (y, end) = self.paragraph(room, Text { color, ..self.body() }, shown);
        if state == State::Focused {
            let line = Rect::from_min_size(pos2(room.left(), y - g.leading), vec2(room.width(), g.leading));
            self.caret(if text.is_empty() { room.left() - g.line } else { end + g.line }, line);
        }
    }

    /// The height a prompt field needs for `lines` lines.
    pub fn prompt_h(&self, lines: f32) -> f32 {
        self.s.grid.leading * lines + 2.0 * self.s.grid.step
    }

    /// A field whose value needs another look: a red outline, and what to type right below it.
    pub fn alarm(&self, rect: Rect, advice: &str) {
        let g = &self.s.grid;
        self.p.rect_stroke(rect, self.round(), egui::Stroke::new(g.line, self.s.alarm), egui::StrokeKind::Inside);
        if !advice.is_empty() {
            let room = Rect::from_min_size(pos2(rect.left(), rect.bottom() + g.line), vec2(rect.width(), g.leading));
            self.text(room, Align::Min, room.center().y, Text { color: self.s.alarm_ink, ..self.body() }, advice);
        }
    }

    // ---- choices ----

    /// The tick box itself: sunken, with `mark` in it (a tick, a dash when some photos have it, or nothing).
    pub fn tick_box(&self, square: Rect, mark: Option<Icon>, state: State) {
        let g = &self.s.grid;
        self.face(square, self.small(), self.s.field.at(state));
        if let Some(mark) = mark {
            self.icon(square.center(), g.tick - 2.0 * g.line, mark, self.ink(state));
        }
    }

    /// A tick box and its name at `left`, centred on `y`. Returns the box, the name's rect and whether it was cut.
    pub fn tick(&self, left: f32, y: f32, text: &str, strong: bool, mark: Option<Icon>, state: State) -> (Rect, Placed) {
        let g = &self.s.grid;
        let side = g.tick;
        let square = Rect::from_min_size(pos2(left, y - side / 2.0), vec2(side, side));
        let need = if strong { 0.0 } else { self.wide(text) };
        let room =
            Rect::from_min_size(pos2(square.right() + g.pad, y - g.control_h / 2.0), vec2((g.control_w / 2.0 - side - g.pad).max(need), g.control_h));
        let ink = if state == State::Disabled { self.s.ink_off } else { self.s.ink };
        let placed = self.text(room, Align::Min, y, Text { color: ink, strong, ..self.body() }, text);
        self.tick_box(square, mark, state);
        (square, placed)
    }

    /// The ring of a radio choice, `on` or off.
    pub fn radio_ring(&self, ring: Rect, on: bool, state: State) {
        let g = &self.s.grid;
        let round = CornerRadius::same((g.tick / 2.0) as u8);
        let f = *self.s.field.at(state);
        self.p.add(paint::plate(self.p, ring, round, f.edge, f.edge));
        self.p.add(paint::plate(self.p, ring.shrink(g.line), round, f.top, f.bottom));
        if on {
            let ink = self.ink(state);
            self.p.add(paint::plate(self.p, ring.shrink(g.step - g.line), round, ink, ink));
        }
    }

    /// A radio choice and its name at `left`, centred on `y`.
    pub fn radio(&self, left: f32, y: f32, text: &str, on: bool, state: State) -> (Rect, Placed) {
        let g = &self.s.grid;
        let ring = Rect::from_min_size(pos2(left, y - g.tick / 2.0), vec2(g.tick, g.tick));
        let room = Rect::from_min_size(pos2(ring.right() + g.pad, y - g.control_h / 2.0), vec2(g.control_w / 2.0 - g.tick - g.pad, g.control_h));
        let color = if state == State::Disabled { self.s.ink_off } else { self.s.ink };
        let placed = self.text(room, Align::Min, y, Text { color, ..self.body() }, text);
        self.radio_ring(ring, on, state);
        (ring, placed)
    }

    /// A sunken slot with a raised cap: right and blue is on.
    pub fn switch(&self, rect: Rect, on: bool, state: State) {
        let mut slot = *self.s.field.at(state);
        if on && state != State::Disabled {
            slot = Face { top: self.s.accent, bottom: self.s.accent, ..slot };
        }
        self.face(rect, self.round(), &slot);
        let half = vec2(rect.width() / 2.0, rect.height());
        let left = if on { rect.center().x } else { rect.left() };
        let cap = Rect::from_min_size(pos2(left, rect.top()), half).shrink(2.0 * self.s.grid.line);
        let face = Face { under: Color32::TRANSPARENT, ..*self.s.cap.at(if state == State::Focused { State::Normal } else { state }) };
        self.face(cap, self.small(), &face);
    }

    /// Five stars in a sunken field: `lit` are given, `under` are under the pointer.
    pub fn stars(&self, rect: Rect, lit: usize, under: usize, state: State) {
        let g = &self.s.grid;
        self.face(rect, self.round(), self.s.field.at(state));
        for i in 0..5 {
            let c = pos2(rect.left() + g.pad + g.icon / 2.0 + i as f32 * (g.icon + g.step), rect.center().y);
            let (icon, color) = match state {
                State::Disabled => (if i < lit { Icon::StarFilled } else { Icon::Star }, self.s.ink_off),
                _ if i < lit => (Icon::StarFilled, self.s.ink),
                _ if i < under => (Icon::Star, self.s.ink),
                _ => (Icon::Star, self.s.ink_off),
            };
            self.icon(c, g.icon, icon, color);
        }
    }

    /// The room five stars take.
    pub fn stars_w(&self) -> f32 {
        let g = &self.s.grid;
        2.0 * g.pad + 5.0 * g.icon + 4.0 * g.step
    }

    /// A file type or a count on a dark plate ending at `right`. Returns where it starts.
    pub fn badge(&self, right: f32, y: f32, text: &str) -> f32 {
        let g = &self.s.grid;
        let w = self.badge_w(text);
        let r = Rect::from_min_size(pos2(right - w, y - g.badge_h / 2.0), vec2(w, g.badge_h));
        self.p.add(paint::plate(self.p, r, CornerRadius::same(2), self.s.badge, self.s.badge));
        let t = Text { color: super::rows::ink_on(self.s.badge, self.s.ink), ..self.body() };
        self.text(r.shrink2(vec2(g.step, 0.0)), Align::Center, y, t, text);
        r.left()
    }

    pub fn badge_w(&self, text: &str) -> f32 {
        let g = &self.s.grid;
        self.p.layout_no_wrap(text.to_owned(), FontId::proportional(self.s.text.body), self.s.ink).size().x.ceil() + 2.0 * (g.step + g.line)
    }

    /// A word on a key of its own, with a cross that takes it away.
    pub fn chip(&self, at: Pos2, text: &str, state: State) -> Rect {
        let g = &self.s.grid;
        let r = Rect::from_min_size(at, vec2(self.chip_w(text), g.number_h + 2.0 * g.line));
        self.key_in(&self.s.key, [r, r], self.round(), Mark::Text(""), state, false);
        let ink = self.ink(state);
        let cross = pos2(r.right() - g.pad - g.tick / 2.0 + g.line, r.center().y);
        let room = Rect::from_min_max(pos2(r.left() + g.pad, r.top()), pos2(cross.x - g.tick / 2.0, r.bottom()));
        self.text(room, Align::Min, r.center().y, Text { color: ink, ..self.body() }, text);
        self.icon(cross, g.tick - 2.0 * g.line, Icon::Close, if state == State::Disabled { ink } else { self.s.icon });
        r
    }

    /// The room a [`Self::chip`] takes.
    pub fn chip_w(&self, text: &str) -> f32 {
        let g = &self.s.grid;
        self.wide(text) + 2.0 * g.pad + g.step + g.tick
    }

    // ---- sliders ----

    /// Where the pieces of a slider row fall. `row` is the row's rectangle across the whole panel width
    /// (as high as `grid.slider_row`); `cols` come from [`Style::cols`] for the panel's width, and
    /// `row.left()` is the panel's left edge.
    pub fn slider_geometry(&self, cols: &Cols, row: Rect) -> SliderGeometry {
        let g = &self.s.grid;
        let y = row.top() + (row.height() / 2.0).floor();
        let control = Rect::from_min_size(pos2(row.left() + cols.control_x, row.top()), vec2(cols.control_w, row.height()));
        let track = Rect::from_min_size(pos2(control.left(), y - g.track_h / 2.0), vec2(cols.track_w, g.track_h));
        let number = Rect::from_min_max(pos2(control.right() - cols.number_w, y - g.control_h / 2.0), pos2(control.right(), y + g.control_h / 2.0));
        SliderGeometry { y, track, hit: control.with_max_x(control.right() - cols.number_w), number }
    }

    /// A slider row: label, track with the lit trail from its default, the Bold wheel, and the number.
    /// Shares (0 to 1) are along the track; `rest` is where the control's default sits.
    #[allow(clippy::too_many_arguments)]
    pub fn slider(
        &self,
        cols: &Cols,
        row: Rect,
        label: &str,
        stops: &[Color32],
        rest: Option<f32>,
        at: f32,
        moved: bool,
        state: State,
        number: &str,
    ) -> SliderGeometry {
        let geo = self.slider_geometry(cols, row);
        let on = state != State::Disabled;
        self.label(cols, row.left(), geo.y, label, self.ink(state));
        paint::track(self.p, self.s, geo.track, stops, rest, at, on);
        // typing changes the number, so only the number shows it
        let grip = paint::Grip { state: if state == State::Focused { State::Normal } else { state }, moved };
        paint::thumb(self.p, self.s, geo.track.left() + geo.track.width() * at, geo.y, grip);
        self.number(geo.number, number, state);
        geo
    }

    // ---- trays and cards ----

    /// A sunken card that holds a group of rows.
    pub fn tray(&self, rect: Rect) {
        self.face(rect, self.round(), &self.s.tray);
    }

    /// A group's name, at the head of the control column.
    pub fn caption(&self, cols: &Cols, x: f32, card_top: f32, text: &str) -> Placed {
        let g = &self.s.grid;
        let room = Rect::from_min_max(pos2(x + cols.control_x, card_top), pos2(x + cols.width - cols.margin, card_top + g.caption_first - g.step));
        self.text(room, Align::Min, room.center().y, self.strong(), text)
    }
}

/// One cell of joined keys, from [`Draw::joined`]: its whole outline (which overlaps its neighbour's by a
/// line), the room its content centres in, and its corners.
#[derive(Clone, Copy, Debug)]
pub struct Joint {
    pub outer: Rect,
    pub content: Rect,
    pub radius: CornerRadius,
    pub index: usize,
}

/// The pieces of a slider row.
#[derive(Clone, Copy, Debug)]
pub struct SliderGeometry {
    /// The row's middle line.
    pub y: f32,
    /// The track, `grid.track_h` high.
    pub track: Rect,
    /// What the pointer drags: the track's column, without the number.
    pub hit: Rect,
    /// The number's cell.
    pub number: Rect,
}

// ---------------------------------------------------------------------------------------------------
// Ready-made parts: allocate, read the state, paint, return the response.
// ---------------------------------------------------------------------------------------------------

fn touch(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, sense: Sense) -> Response {
    ui.interact(rect, ui.id().with(id), sense)
}

/// The paint that follows a part's text: the full text under the pointer when it was cut short.
fn full_text(resp: Response, placed: Placed, text: &str) -> Response {
    full_name(resp, placed.elided, text)
}

fn full_name(resp: Response, elided: bool, text: &str) -> Response {
    if elided { resp.on_hover_text(text) } else { resp }
}

/// A raised key (button, tool, joined part).
pub fn key(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, what: Mark<'_>, is: Is) -> Response {
    let d = Draw::of(ui);
    let resp = touch(ui, rect, id, sense(is));
    let name = what.name().to_owned();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, is.enabled, is.selected, name.as_str()));
    let elided = d.key(rect, what, state_of(&resp, is));
    match what {
        Mark::Icon(..) | Mark::Chip(..) if !name.is_empty() => resp.on_hover_text(name),
        _ => full_name(resp, elided, &name),
    }
}

/// The default key of a window or a card.
pub fn go(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, text: &str, is: Is) -> Response {
    let resp = touch(ui, rect, id, sense(is));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, is.enabled, text));
    let elided = Draw::of(ui).go(rect, text, state_of(&resp, is));
    full_name(resp, elided, text)
}

/// Joined keys, one of them chosen. Returns the key that was clicked.
pub fn segments(
    ui: &Ui,
    rect: Rect,
    id: impl Hash + std::fmt::Debug + Copy,
    items: &[Mark<'_>],
    chosen: Option<usize>,
    enabled: bool,
) -> Option<usize> {
    array(ui, rect, id, &[items], chosen, enabled)
}

/// Joined keys in rows of one height; each row fills the whole width. They count from the top left.
pub fn array(
    ui: &Ui,
    rect: Rect,
    id: impl Hash + std::fmt::Debug + Copy,
    rows: &[&[Mark<'_>]],
    chosen: Option<usize>,
    enabled: bool,
) -> Option<usize> {
    let d = Draw::of(ui);
    let counts: Vec<usize> = rows.iter().map(|r| r.len()).collect();
    let cells = d.joined(rect, &counts);
    let marks: Vec<Mark<'_>> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    let mut clicked = None;
    let order = (0..cells.len()).filter(|i| Some(*i) != chosen).chain(chosen);
    for i in order {
        let (Some(cell), Some(mark)) = (cells.get(i), marks.get(i)) else { continue };
        let is = Is { selected: Some(i) == chosen, enabled };
        let resp = touch(ui, cell.content, (id, i), sense(is));
        let name = mark.name().to_owned();
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, is.enabled, is.selected, name.as_str()));
        let elided = d.joint(cell, *mark, state_of(&resp, is));
        let no_words = matches!(mark, Mark::Icon(..) | Mark::Chip(..)) && !name.is_empty();
        let resp = full_name(resp, elided || no_words, &name);
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// Tabs on top of a card whose top edge is `top`, sharing `[from, to]`. Returns the tab that was clicked.
pub fn tabs(ui: &Ui, [from, to]: [f32; 2], top: f32, id: impl Hash + std::fmt::Debug + Copy, items: &[&str], chosen: usize) -> Option<usize> {
    let d = Draw::of(ui);
    let cells = d.tab_cells([from, to], top, items.len());
    let mut clicked = None;
    // the chosen tab last: it lies in front
    for i in (0..items.len()).filter(|i| *i != chosen).chain([chosen]) {
        let (Some(cell), Some(name)) = (cells.get(i), items.get(i)) else { continue };
        let resp = touch(ui, *cell, (id, i), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, i == chosen, *name));
        let state = if i == chosen { State::Selected } else { state_of(&resp, PLAIN) };
        let placed = d.tab(*cell, i, top, name, i == chosen, state);
        let resp = full_text(resp, placed, name);
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// The bar that opens and closes a section. `rect` is `grid.header_h` high.
pub fn header(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, title: &str, open: bool, is: Is) -> Response {
    let resp = touch(ui, rect, id, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, is.enabled, open, title));
    let placed = Draw::of(ui).header(rect, title, open, state_of(&resp, is));
    full_text(resp, placed, title)
}

/// A sunken drop-down showing `text`. The list that opens from it is yours: use [`super::rows::menu`].
pub fn dropdown(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, text: &str, is: Is) -> Response {
    let (resp, placed) = dropdown_bare(ui, rect, id, text, is);
    full_text(resp, placed, text)
}

/// [`dropdown`] without the hover text of a cut name, for a caller whose hover text already holds the name.
pub fn dropdown_bare(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, text: &str, is: Is) -> (Response, Placed) {
    let resp = touch(ui, rect, id, sense(is));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, is.enabled, text));
    let placed = Draw::of(ui).dropdown(rect, text, state_of(&resp, is));
    (resp, placed)
}

/// A tick box and its name; a click flips `on`. Returns the response of the whole target.
pub fn tick(ui: &Ui, left: f32, y: f32, id: impl Hash + std::fmt::Debug, text: &str, strong: bool, on: &mut bool, is: Is) -> Response {
    let resp = tick_as(ui, left, y, id, text, strong, if *on { Some(Icon::Check) } else { None }, is);
    if resp.clicked() {
        *on = !*on;
    }
    resp
}

/// A tick box that shows `mark`: a tick, a dash when some of its photos have it, or nothing.
pub fn tick_as(ui: &Ui, left: f32, y: f32, id: impl Hash + std::fmt::Debug, text: &str, strong: bool, mark: Option<Icon>, is: Is) -> Response {
    let d = Draw::of(ui);
    let g = &d.s.grid;
    // the whole name answers the pointer; the box is laid under it once the state is known
    let probe = Rect::from_min_size(pos2(left, y - g.tick / 2.0), vec2(g.tick, g.tick));
    let hit = probe
        .union(Rect::from_min_size(pos2(probe.right() + g.pad, y - g.control_h / 2.0), vec2(d.wide(text), g.control_h)))
        .expand2(vec2(0.0, g.step));
    let resp = touch(ui, hit, id, sense(is));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, is.enabled, mark == Some(Icon::Check), text));
    let (_, placed) = d.tick(left, y, text, strong, mark, state_of(&resp, is));
    full_text(resp, placed, text)
}

/// One of several choices, of which exactly one holds.
pub fn radio(ui: &Ui, left: f32, y: f32, id: impl Hash + std::fmt::Debug, text: &str, on: bool, is: Is) -> Response {
    let d = Draw::of(ui);
    let g = &d.s.grid;
    let ring = Rect::from_min_size(pos2(left, y - g.tick / 2.0), vec2(g.tick, g.tick));
    let hit = ring.union(Rect::from_min_size(pos2(ring.right() + g.pad, ring.top()), vec2(d.wide(text), g.tick))).expand2(vec2(0.0, g.step));
    let resp = touch(ui, hit, id, sense(is));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, is.enabled, on, text));
    let (_, placed) = d.radio(left, y, text, on, state_of(&resp, is));
    full_text(resp, placed, text)
}

/// A sunken slot with a raised cap: right and blue is on. A click flips `on`.
pub fn switch(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, name: &str, on: &mut bool, is: Is) -> Response {
    let resp = touch(ui, rect, id, sense(is));
    if resp.clicked() {
        *on = !*on;
    }
    let lit = *on;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, is.enabled, lit, name));
    Draw::of(ui).switch(rect, lit, state_of(&resp, is));
    resp
}

/// A number with its sunken face. The edit is the caller's.
pub fn number(ui: &Ui, cell: Rect, id: impl Hash + std::fmt::Debug, text: &str, is: Is) -> Response {
    let resp = touch(ui, cell, id, Sense::click_and_drag());
    Draw::of(ui).number(cell, text, state_of(&resp, is));
    resp
}

/// A sunken text field showing `text` (or `hint` in the second ink when `hint` is set).
pub fn field(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, text: &str, hint: bool, is: Is) -> Response {
    let resp = touch(ui, rect, id, sense(is));
    let placed = Draw::of(ui).field(rect, text, hint, state_of(&resp, is));
    full_text(resp, placed, text)
}

/// A sunken search field.
pub fn search(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, text: &str, hint: &str, is: Is) -> Response {
    let resp = touch(ui, rect, id, sense(is));
    Draw::of(ui).search(rect, text, hint, state_of(&resp, is));
    resp
}

/// A sunken field of several lines.
pub fn prompt(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, text: &str, hint: &str, is: Is) -> Response {
    let resp = touch(ui, rect, id, sense(is));
    Draw::of(ui).prompt(rect, text, hint, state_of(&resp, is));
    resp
}

/// Five stars; the response is of the whole field.
pub fn stars(ui: &Ui, rect: Rect, id: impl Hash + std::fmt::Debug, lit: usize, under: usize, is: Is) -> Response {
    let resp = touch(ui, rect, id, sense(is));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Slider, is.enabled, "Stars"));
    Draw::of(ui).stars(rect, lit, under, state_of(&resp, is));
    resp
}

/// A word on a key of its own, with a cross that takes it away.
pub fn chip(ui: &Ui, at: Pos2, id: impl Hash + std::fmt::Debug, text: &str, is: Is) -> Response {
    let d = Draw::of(ui);
    let r = Rect::from_min_size(at, vec2(d.chip_w(text), d.s.grid.number_h + 2.0 * d.s.grid.line));
    let resp = touch(ui, r, id, sense(is));
    d.chip(at, text, state_of(&resp, is));
    resp
}

/// The line between two parts of a window or a menu, cut in from side to side.
pub fn divider(ui: &Ui, x0: f32, x1: f32, y: f32) {
    let d = Draw::of(ui);
    paint::rule(d.p, d.s, x0, x1, y);
}

/// A shape that waits for a rectangle that is not known yet: [`under`] it, draw the contents, then
/// [`fill_under`]. Cards and trays use this.
pub fn under(ui: &Ui) -> egui::layers::ShapeIdx {
    ui.painter().add(Shape::Noop)
}

/// Fills a place kept by [`under`] with a sunken tray.
pub fn fill_under(ui: &Ui, place: egui::layers::ShapeIdx, rect: Rect) {
    let d = Draw::of(ui);
    ui.painter().set(place, paint::face(d.p, rect, d.round(), &d.s.tray));
}

/// A tick box with its name on a row of its own, as wide as the room it is given: a click flips `value`
/// (and marks the response changed). The one tick for dialogs, settings and panels.
pub fn check(ui: &mut Ui, value: &mut bool, text: &str) -> Response {
    let s = super::style_of(ui);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), s.grid.tick_row), Sense::hover());
    let id = ui.auto_id_with(("look-check", text));
    let mut resp = tick(ui, row.left(), row.center().y, id, text, false, value, PLAIN);
    if resp.clicked() {
        resp.mark_changed();
    }
    resp
}
