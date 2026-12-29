//! Parts for windows and for the photo: pages under named tabs, devices with two lines, tables, the blocks a file name
//! is made of, a row on its way to another place, a running job, a closed section that says what is in it, the mark
//! of a change, a window whose keys are as wide as the longest, and the pins, handles and guides on the photo.

use egui::{Align, Color32, CornerRadius, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, pos2, vec2};

use super::paint;
use super::parts::{Draw, Is, Mark, PLAIN, Text, sense, state_of};
use super::rows::Row;
use super::style::State;
use crate::icons::Icon;

/// A column of a table: its name, and how wide it is.
pub type Column<'a> = (&'a str, f32);

/// A part of a file name.
#[derive(Clone, Copy)]
pub enum Part<'a> {
    Block(&'a str),
    Word(&'a str),
}

/// The keys in a window's last row: one at the left that stands apart, then the others at the right, the default one last.
#[derive(Clone, Copy, Default)]
pub struct Foot<'a> {
    pub apart: Option<(&'a str, State)>,
    pub keys: &'a [(&'a str, State)],
    pub go: Option<(&'a str, State)>,
}

impl Draw<'_> {
    // ---- pages and devices ----

    /// The cells of tabs as wide as their names that together reach from `from` to `to`, standing on `top`.
    pub fn named_tab_cells(&self, [from, to]: [f32; 2], top: f32, names: &[&str]) -> Vec<Rect> {
        let g = &self.s.grid;
        let need: Vec<f32> = names.iter().map(|n| self.wide(n)).collect();
        let spare = ((to - from - need.iter().sum::<f32>()) / names.len().max(1) as f32).floor();
        let mut cells = Vec::new();
        let mut x = from;
        for w in &need {
            cells.push(Rect::from_min_size(pos2(x, top - g.control_h), vec2(w + spare, g.control_h)));
            x += w + spare;
        }
        if let Some(last) = cells.last_mut() {
            *last = last.with_max_x(to);
        }
        cells
    }

    /// Joined keys of two lines: a device, and what it does now. One that says `later` cannot be used yet.
    pub fn state_keys(&self, rect: Rect, items: &[(&str, &str)], chosen: usize, later: &str, state_of: impl Fn(usize) -> State) {
        let g = &self.s.grid;
        let marks: Vec<Mark<'_>> = items.iter().map(|_| Mark::Text("")).collect();
        self.segments(rect, &marks, Some(chosen), &state_of);
        let w = rect.width() / items.len().max(1) as f32;
        let (body, dim) = (self.body(), self.dim());
        for (i, (name, now)) in items.iter().enumerate() {
            let cell = Rect::from_min_size(pos2(rect.left() + w * i as f32, rect.top()), vec2(w, rect.height())).shrink2(vec2(g.pad, 0.0));
            let mid = cell.center().y;
            let off = Text { color: self.s.ink_off, ..body };
            let (top, low) = if *now == later { (off, off) } else { (body, if i == chosen { body } else { dim }) };
            self.text(cell, Align::Center, mid - g.leading / 2.0, top, name);
            self.text(cell, Align::Center, mid + g.leading / 2.0, low, now);
        }
    }

    // ---- tables and file names ----

    /// The names over a table's columns.
    pub fn table_head(&self, at: Pos2, columns: &[Column<'_>]) {
        let mut x = at.x;
        for (name, w) in columns {
            let room = Rect::from_min_size(pos2(x, at.y), vec2(*w - self.s.grid.pad, self.s.grid.list_row));
            self.text(room, Align::Min, room.center().y, self.strong(), name);
            x += w;
        }
    }

    /// A row of a table, `h` high, in a list that starts at `x` and is `w` wide. Its words start at `from`.
    pub fn table_row(&self, [x, w, from]: [f32; 3], [top, h]: [f32; 2], columns: &[Column<'_>], cells: &[&str], state: State) {
        self.row(Rect::from_min_size(pos2(x, top), vec2(w, h)), &Row::default(), state);
        let mut x = from;
        for (i, ((_, w), cell)) in columns.iter().zip(cells).enumerate() {
            let room = Rect::from_min_size(pos2(x, top), vec2(*w - self.s.grid.pad, h));
            let color = if i == 0 || matches!(state, State::Selected | State::Disabled) { self.ink(state) } else { self.s.ink_dim };
            self.text(room, Align::Min, room.center().y, Text { color, ..self.body() }, cell);
            x += w;
        }
    }

    /// A field that holds a file name made of blocks and words.
    pub fn blocks(&self, rect: Rect, parts: &[Part<'_>], state: State) {
        let g = &self.s.grid;
        self.field(rect, "", false, state);
        let mut x = rect.left() + g.step;
        for part in parts {
            match part {
                Part::Block(name) => {
                    let r = Rect::from_min_size(pos2(x, rect.center().y - g.number_h / 2.0), vec2(self.key_w(name), g.number_h));
                    self.key(r, Mark::Text(name), state);
                    x = r.right();
                }
                Part::Word(word) => {
                    let room = Rect::from_min_size(pos2(x + g.step, rect.top()), vec2(self.wide(word), rect.height()));
                    self.text(room, Align::Min, rect.center().y, self.body(), word);
                    x = room.right() + g.step - 2.0 * g.line;
                }
            }
        }
    }

    // ---- rows on the move, jobs, marks ----

    /// Where a row lands when it is let go.
    pub fn drop_line(&self, x0: f32, x1: f32, y: f32) {
        let g = &self.s.grid;
        self.block(Rect::from_min_max(pos2(x0, y - g.line), pos2(x1, y + g.line)), self.s.focus);
    }

    /// A row on its way to another place, over everything else.
    pub fn lifted(&self, at: Pos2, w: f32, row: &Row<'_>) {
        let h = self.s.grid.control_h;
        self.float(Rect::from_min_size(at, vec2(w, h)));
        self.row(Rect::from_min_size(at, vec2(w, h)), row, State::Normal);
    }

    /// The mark of something that has changed since it was saved.
    pub fn dot(&self, centre: Pos2, color: Color32) {
        let g = &self.s.grid;
        let side = g.badge_h / 2.0 - g.line;
        let r = Rect::from_center_size(centre.round(), vec2(side, side));
        self.p.add(paint::plate(self.p, r, CornerRadius::same((side / 2.0) as u8), color, color));
    }

    /// The Cancel key of a job at `at`, `w` wide.
    pub fn job_key(&self, at: Pos2, w: f32) -> Rect {
        let g = &self.s.grid;
        let line = Rect::from_min_size(at, vec2(w, g.control_h));
        Rect::from_min_max(pos2(line.right() - 1.5 * g.number_w, line.top()), line.max)
    }

    /// A job at work: its name and its Cancel key, how far it is, and what it is doing. Returns its bottom.
    pub fn job(&self, at: Pos2, w: f32, name: &str, share: f32, now: &str, cancel: State) -> f32 {
        let g = &self.s.grid;
        let line = Rect::from_min_size(at, vec2(w, g.control_h));
        let key = self.job_key(at, w);
        self.text(line.with_max_x(key.left() - g.pad), Align::Min, line.center().y, self.body(), name);
        self.key(key, Mark::Text("Cancel"), cancel);
        let bar = Rect::from_min_size(pos2(at.x, line.bottom() + g.step), vec2(w, g.pad));
        self.progress(bar, share);
        let under = Rect::from_min_size(pos2(at.x, bar.bottom() + g.step), vec2(w, g.leading));
        self.text(under, Align::Min, under.center().y, self.dim(), now);
        under.bottom()
    }

    /// What a closed section says about what is in it, in line with the words in the fields of an open one.
    /// `bar` is the section's bar (`grid.header_h` high, as [`Draw::header`] draws it); `control_x` is where the
    /// control column starts.
    pub fn summary(&self, bar: Rect, control_x: f32, says: &str) {
        let g = &self.s.grid;
        let room = Rect::from_min_max(pos2(bar.left() + control_x + g.pad, bar.top() + g.seam), pos2(bar.right() - g.margin, bar.bottom()));
        self.text(room, Align::Min, room.center().y, self.dim(), says);
    }

    /// A small row that opens more controls, and what they are for. `x` is the control column, `row` the row.
    pub fn more(&self, x: f32, row: Rect, says: &str) -> Rect {
        let g = &self.s.grid;
        let y = row.center().y;
        self.icon(pos2(x + g.tick / 2.0, y), g.tick, Icon::ChevronRight, self.s.icon);
        let room = Rect::from_min_max(pos2(x + g.tick + g.pad, row.top()), pos2(row.right(), row.bottom()));
        let end = self.text(room, Align::Min, y, self.body(), "More options").rect.right();
        self.text(room.with_min_x((end + g.gutter).round()), Align::Min, y, self.dim(), says);
        Rect::from_min_max(pos2(x, row.top()), pos2(end, row.bottom()))
    }

    // ---- a window whose keys are as wide as the longest ----

    /// The width of every key of a window's last row: the one with the longest words sets it.
    pub fn foot_key_w(&self, foot: &Foot<'_>) -> f32 {
        let names = foot.apart.iter().chain(foot.keys).chain(foot.go.iter()).map(|(n, _)| *n);
        names.map(|n| self.key_w(n)).fold(2.0 * self.s.grid.number_w, f32::max)
    }

    /// A window `rect` big with its title bar and its keys in one row at the bottom: one apart at the left, the others
    /// at the right, the default one last. Returns the body.
    pub fn window_keys(&self, rect: Rect, title: &str, foot: &Foot<'_>) -> Rect {
        let g = &self.s.grid;
        let bar = self.window_bar(rect, title);
        let low = rect.bottom() - g.gutter - g.footer_key;
        let key = self.foot_key_w(foot);
        let at = |x: f32| Rect::from_min_size(pos2(x, low), vec2(key, g.footer_key));
        let mut x = rect.right() - g.gutter - key;
        if let Some((name, st)) = foot.go {
            self.go(at(x), name, st);
            x -= key + g.step;
        }
        for (name, st) in foot.keys.iter().rev() {
            self.key(at(x), Mark::Text(name), *st);
            x -= key + g.step;
        }
        if let Some((name, st)) = foot.apart {
            self.key(at(rect.left() + g.gutter), Mark::Text(name), st);
        }
        Rect::from_min_max(pos2(rect.left() + g.gutter, bar.bottom() + g.gutter), pos2(rect.right() - g.gutter, low - g.gutter))
    }

    // ---- on the photo ----

    /// A thin line that reads on any photo: light, with a dark line on either side.
    pub fn guide(&self, points: &[Pos2], dashed: bool) {
        let (w, light, dark) = (self.s.grid.line, self.s.guide, self.s.guide_shade);
        if dashed {
            self.p.extend(Shape::dashed_line(points, Stroke::new(3.0 * w, dark), self.s.grid.pad, self.s.grid.pad));
            self.p.extend(Shape::dashed_line(points, Stroke::new(w, light), self.s.grid.pad, self.s.grid.pad));
        } else {
            self.p.add(Shape::line(points.to_vec(), Stroke::new(3.0 * w, dark)));
            self.p.add(Shape::line(points.to_vec(), Stroke::new(w, light)));
        }
    }

    /// The square a mask's shape is changed by.
    pub fn handle(&self, at: Pos2) {
        let side = self.s.grid.handle;
        let r = Rect::from_min_size((at - vec2(side, side) / 2.0).round(), vec2(side, side));
        self.p.add(paint::plate(self.p, r.expand(self.s.grid.line), CornerRadius::same(2), self.s.guide_shade, self.s.guide_shade));
        self.block(r, self.s.guide);
    }

    /// The square a pin takes.
    pub fn pin_rect(&self, at: Pos2) -> Rect {
        let g = &self.s.grid;
        Rect::from_min_size((at - vec2(g.pin, g.pin) / 2.0).round(), vec2(g.pin, g.pin))
    }

    /// A mask's pin: filled blue while the mask is selected.
    pub fn pin(&self, at: Pos2, icon: Icon, state: State) {
        let g = &self.s.grid;
        let r = self.pin_rect(at);
        let round = CornerRadius::same((g.pin / 2.0) as u8);
        let fill = match state {
            State::Selected => self.s.accent,
            State::Hover => self.s.row[2],
            _ => self.s.panel,
        };
        self.p.add(paint::plate(self.p, r.expand(g.line), round, self.s.guide_shade, self.s.guide_shade));
        self.p.add(paint::plate(self.p, r, round, self.s.guide, self.s.guide));
        self.p.add(paint::plate(self.p, r.shrink(g.line), round, fill, fill));
        self.icon(r.center(), g.tick, icon, Color32::WHITE);
    }
}

// ---------------------------------------------------------------------------------------------------
// Ready-made
// ---------------------------------------------------------------------------------------------------

/// A mask's pin on the photo, `at` its centre; click and drag are the caller's.
pub fn pin(ui: &Ui, at: Pos2, id: impl std::hash::Hash + std::fmt::Debug, icon: Icon, is: Is) -> Response {
    let d = Draw::of(ui);
    let resp = ui.interact(d.pin_rect(at), ui.id().with(id), if is.enabled { Sense::click_and_drag() } else { Sense::hover() });
    d.pin(at, icon, state_of(&resp, is));
    resp
}

/// A table row (`[x, w, from]` the list, `[top, h]` the row).
pub fn table_row(
    ui: &Ui,
    list: [f32; 3],
    span: [f32; 2],
    id: impl std::hash::Hash + std::fmt::Debug,
    columns: &[Column<'_>],
    cells: &[&str],
    is: Is,
) -> Response {
    let d = Draw::of(ui);
    let rect = Rect::from_min_size(pos2(list[0], span[0]), vec2(list[1], span[1]));
    let resp = ui.interact(rect, ui.id().with(id), sense(is));
    d.table_row(list, span, columns, cells, state_of(&resp, is));
    resp
}

/// A job: its name, how far it is and what it is doing. Returns the bottom and the Cancel key's response.
pub fn job(ui: &Ui, at: Pos2, w: f32, id: impl std::hash::Hash + std::fmt::Debug, name: &str, share: f32, now: &str) -> (f32, Response) {
    let d = Draw::of(ui);
    let resp = ui.interact(d.job_key(at, w), ui.id().with(id), Sense::click());
    let bottom = d.job(at, w, name, share, now, state_of(&resp, PLAIN));
    (bottom, resp)
}

/// Tabs as wide as their names that together reach from one side of their page to the other, standing on `top`.
pub fn named_tabs(
    ui: &Ui,
    span: [f32; 2],
    top: f32,
    id: impl std::hash::Hash + std::fmt::Debug + Copy,
    names: &[&str],
    chosen: usize,
) -> Option<usize> {
    let d = Draw::of(ui);
    let cells = d.named_tab_cells(span, top, names);
    let mut clicked = None;
    for i in (0..names.len()).filter(|i| *i != chosen).chain([chosen]) {
        let (Some(cell), Some(name)) = (cells.get(i), names.get(i)) else { continue };
        let resp = ui.interact(*cell, ui.id().with((id, i)), Sense::click());
        let state = if i == chosen { State::Selected } else { state_of(&resp, PLAIN) };
        d.tab(*cell, i, top, name, i == chosen, state);
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}
