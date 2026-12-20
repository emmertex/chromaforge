//! The filmstrip's cell in the new look: where each thing a photo says has its own place.
//!
//! The grey of the cell is the selection, the white border round the picture is the active photo, the foot under
//! the picture is the flag (flag style A) and colour is always a label. The line over the photo says what the file
//! is (name, type, stack, copy, video, file away); the line under it says what was decided (flag, stars, label,
//! edited, cropped, exported). Sizes are the kit's (`film.rs` of the mock-up crate).

use egui::{Align, CornerRadius, Rect, Vec2, pos2, vec2};

use super::parts::{Draw, Text};
use super::style::{State, Style};
use crate::icons::Icon;

/// The window frame: menu bar, module bar and one module key (the kit's numbers).
pub const MENU_BAR: f32 = 34.0;
pub const MODULE_BAR: f32 = 42.0;
pub const MODULE_W: f32 = 92.0;

/// The strip's source line, and the room under the cells that holds the scroll bar.
pub const HEAD: f32 = 20.0;
pub const FOOT: f32 = 18.0;
/// The line over the photo, the line under it, the space between a cell's edge and its picture.
pub const NAME: f32 = 16.0;
pub const MARKS: f32 = 14.0;
pub const LIP: f32 = 4.0;
pub const PAD: f32 = 6.0;
/// The space between two cells, and between two marks.
pub const GAP: f32 = 2.0;
/// The smallest picture a cell gives up its name line for.
pub const NAMED: f32 = 48.0;

/// How a strip of one height shares its room out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    /// The room for a photo, three wide by two high.
    pub photo: Vec2,
    pub cell: Vec2,
    /// From the cell's top to the photo, and whether a name fits there.
    pub top: f32,
    pub named: bool,
}

impl Size {
    /// The cell of a strip `height` high. A small strip gives the name's line to the picture; `names` false does too.
    pub fn of(height: f32, names: bool) -> Self {
        let named = Self::with(height, true);
        if names && named.photo.y >= NAMED { named } else { Self::with(height, false) }
    }

    /// With the names shown, or with their line given to the picture.
    pub fn with(height: f32, named: bool) -> Self {
        let height = if height.is_finite() { height } else { 142.0 };
        let cell = (height - HEAD - FOOT).max(MARKS + LIP + 2.0 * PAD);
        let top = if named { NAME } else { PAD };
        let h = (cell - LIP - MARKS - top).max(1.0);
        let w = (h * 1.5).floor();
        Self { photo: vec2(w, h), cell: vec2(w + 2.0 * PAD, cell), top, named }
    }

    /// From one cell to the next.
    pub fn pitch(&self) -> f32 {
        self.cell.x + GAP
    }

    /// Where the picture goes in the cell at `rect`.
    pub fn room(&self, rect: Rect) -> Rect {
        Rect::from_min_size(rect.min + vec2(PAD, self.top), self.photo)
    }
}

/// What a photo's cell says about it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cell<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub stars: usize,
    /// `FlagPickFilled` for a pick, `FlagReject` for a reject.
    pub flag: Option<Icon>,
    /// Index into the style's five labels.
    pub label: Option<usize>,
    pub edited: bool,
    pub cropped: bool,
    pub exported: bool,
    /// A stack's count, or this photo's place in an open one.
    pub stack: &'a str,
    pub stack_hover: bool,
    /// A virtual copy's name.
    pub copy: &'a str,
    /// How long a video runs.
    pub video: &'a str,
    /// Its drive or folder is away.
    pub away: bool,
    /// The small preview shows while a better one is made.
    pub loading: bool,
    /// The file is there and has no picture in it.
    pub unreadable: bool,
}

/// Where the clickable marks of a drawn cell are.
#[derive(Clone, Copy, Debug, Default)]
pub struct Placed {
    pub stack: Option<Rect>,
    pub away: Option<Rect>,
    pub crop: Option<Rect>,
    pub video: Option<Rect>,
    pub copy: Option<Rect>,
}

impl Placed {
    fn note(&mut self, mark: Mark<'_>, r: Rect) {
        match mark {
            Mark::Alarm => self.away = Some(r),
            Mark::Plate(_, _, _, true) => self.stack = Some(r),
            Mark::Plate(Some(Icon::Filmstrip), ..) => self.video = Some(r),
            Mark::Plate(None, ..) => self.copy = Some(r),
            Mark::Icon(Icon::Crop) => self.crop = Some(r),
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
enum Mark<'a> {
    Icon(Icon),
    Stars(usize),
    Label(usize),
    /// One star and how many there are.
    Rating(usize),
    /// On a dark plate: a count, a name or a length.
    Plate(Option<Icon>, &'a str, bool, bool),
    Alarm,
}

const COUNT: [&str; 6] = ["0", "1", "2", "3", "4", "5"];

impl Draw<'_> {
    /// One photo of the strip. `photo` is where its picture is, inside `size.room(rect)`; `picture` paints it. The
    /// cell round the photo is part of the cell: the caller makes it one click target.
    pub fn film_cell(
        &self,
        rect: Rect,
        c: &Cell<'_>,
        size: &Size,
        state: State,
        selected: bool,
        active: bool,
        photo: Rect,
        picture: &dyn Fn(&egui::Painter, Rect),
    ) -> Placed {
        let s = self.s;
        let foot = rect.with_min_y(rect.bottom() - MARKS);
        let ink = self.thumb_frame(rect, foot, c.flag, state, selected, active);
        let marks_ink = ink;
        if c.unreadable {
            self.block(photo, s.badge);
            self.icon(photo.center(), s.grid.icon, Icon::Warning, s.alarm_ink);
        } else {
            picture(self.p, photo);
        }
        self.thumb_over(photo, c.flag, active);

        let mut out = Placed::default();
        // what the file is
        let mut about: Vec<Mark<'_>> = Vec::new();
        if c.away || c.unreadable {
            about.push(Mark::Alarm);
        }
        if c.loading {
            about.push(Mark::Icon(Icon::More));
        }
        let stack = size.named.then_some(Icon::Stack);
        for (icon, text, hover, is_stack) in
            [(stack, c.stack, c.stack_hover, true), (Some(Icon::Filmstrip), c.video, false, false), (None, c.copy, false, false)]
        {
            if !text.is_empty() {
                about.push(Mark::Plate(icon, text, hover, is_stack));
            }
        }
        // what was decided about it
        let mut right: Vec<Mark<'_>> = c.label.map(Mark::Label).into_iter().collect();
        let room = size.room(rect);
        let band = Rect::from_min_max(pos2(rect.left() + PAD, rect.top()), pos2(rect.right() - PAD, rect.bottom()));
        let room = Rect::from_min_max(pos2(band.left(), room.top()), pos2(band.right(), room.bottom()));
        if size.named {
            self.film_name(rect, room, c, &about, state, selected, &mut out);
        } else {
            right.append(&mut about);
        }
        for (on, icon) in [(c.edited, Icon::Sliders), (c.cropped, Icon::Crop), (c.exported, Icon::Share)] {
            right.extend(on.then_some(Mark::Icon(icon)));
        }
        self.film_marks(foot, room, c, right, marks_ink, &mut out);
        if state == State::Focused {
            self.p.rect_stroke(rect, CornerRadius::ZERO, egui::Stroke::new(s.grid.line, s.focus), egui::StrokeKind::Inside);
        }
        out
    }

    /// The line over the photo: its name, then its type where there is room, and what else the file is.
    #[allow(clippy::too_many_arguments)]
    fn film_name(&self, rect: Rect, room: Rect, c: &Cell<'_>, about: &[Mark<'_>], _state: State, selected: bool, out: &mut Placed) {
        let line = rect.with_max_y(rect.top() + NAME);
        let y = line.center().y;
        let ink = if c.away && !selected { self.s.ink_dim } else { self.s.ink };
        let mut to = room.right();
        for mark in about {
            to -= self.film_mark_w(*mark);
            let r = self.film_mark(to, y, *mark, ink);
            out.note(*mark, r);
            to -= LIP;
        }
        let kind = self.wide(c.kind);
        if to - kind - LIP - self.wide(c.name) >= room.left() {
            let r = Rect::from_min_max(pos2(to - kind, line.top()), pos2(to, line.bottom()));
            let quiet = if selected { ink } else { self.s.ink_dim };
            self.text(r, Align::Max, y, Text { color: quiet, ..self.body() }, c.kind);
            to = r.left() - LIP;
        }
        let r = Rect::from_min_max(pos2(room.left(), line.top()), pos2(to.max(room.left()), line.bottom()));
        self.text(r, Align::Min, y, Text { color: ink, ..self.body() }, c.name);
    }

    /// The line under the photo: the flag and the stars from the left, `right` from the right. In a small cell the
    /// stars become a number, and the last ones of `right` go first.
    fn film_marks(&self, foot: Rect, room: Rect, c: &Cell<'_>, mut right: Vec<Mark<'_>>, ink: egui::Color32, out: &mut Placed) {
        let y = foot.center().y;
        let flag = c.flag.map_or(0.0, |i| self.film_mark_w(Mark::Icon(i)) + GAP);
        let stars = c.stars.min(5);
        let few = if stars > 0 { self.film_mark_w(Mark::Rating(stars)) + GAP } else { 0.0 };
        // the marks keep their own edges clear, so the last pixel may be shared
        let width = room.width() + self.s.grid.line;
        let mut used = flag + few;
        right.retain(|m| {
            let w = self.film_mark_w(*m);
            let fits = used + w <= width;
            used += if fits { w + GAP } else { 0.0 };
            fits
        });
        let mut x = room.left();
        if let Some(icon) = c.flag {
            self.film_mark(x, y, Mark::Icon(icon), ink);
            x += flag;
        }
        if stars > 0 {
            let all = Mark::Stars(stars);
            let shown = if used - few + self.film_mark_w(all) <= width { all } else { Mark::Rating(stars) };
            self.film_mark(x, y, shown, ink);
        }
        let mut x = room.right();
        for m in right {
            x -= self.film_mark_w(m);
            let r = self.film_mark(x, y, m, ink);
            out.note(m, r);
            x -= GAP;
        }
    }

    /// The room a mark takes.
    fn film_mark_w(&self, mark: Mark<'_>) -> f32 {
        let g = &self.s.grid;
        match mark {
            // the stars' own points keep them apart
            Mark::Stars(n) => n as f32 * (g.mark - g.line) + g.line,
            Mark::Rating(n) => g.mark + self.wide(COUNT.get(n).copied().unwrap_or_default()),
            Mark::Plate(icon, text, ..) => self.wide(text) + LIP + icon.map_or(0.0, |_| g.mark + GAP),
            Mark::Icon(_) | Mark::Label(_) | Mark::Alarm => g.mark,
        }
    }

    /// Paints one mark at `x` on the line `y`; returns the room it took.
    fn film_mark(&self, x: f32, y: f32, mark: Mark<'_>, ink: egui::Color32) -> Rect {
        let s: &Style = self.s;
        let g = &s.grid;
        let side = g.mark;
        let square = |x: f32| Rect::from_min_size(pos2(x, y - side / 2.0), vec2(side, side));
        let corner = CornerRadius::same(2);
        let whole = Rect::from_min_size(pos2(x, y - side / 2.0), vec2(self.film_mark_w(mark), side));
        match mark {
            Mark::Icon(icon) => self.icon(square(x).center(), side, icon, ink),
            Mark::Stars(n) => {
                for i in 0..n {
                    self.icon(square(x + i as f32 * (side - g.line)).center(), side, Icon::StarFilled, ink);
                }
            }
            Mark::Rating(n) => {
                let text = COUNT.get(n).copied().unwrap_or_default();
                self.icon(square(x).center(), side, Icon::StarFilled, ink);
                let room = Rect::from_min_size(pos2(x + side, y - side / 2.0), vec2(self.wide(text), side));
                self.text(room, Align::Min, y, Text { color: ink, ..self.body() }, text);
            }
            Mark::Label(i) => {
                if let Some(color) = s.labels.get(i) {
                    // a dark edge keeps the colour clear of every grey and of a light foot
                    self.p.add(super::paint::plate(self.p, square(x), corner, s.badge, s.badge));
                    self.p.add(super::paint::plate(self.p, square(x).shrink(g.line), CornerRadius::same(1), *color, *color));
                }
            }
            Mark::Alarm => {
                let r = square(x).expand(g.line);
                self.p.add(super::paint::plate(self.p, r, corner, s.alarm, s.alarm));
                self.icon(square(x).center(), side, Icon::Warning, s.ink);
            }
            Mark::Plate(icon, text, hover, _) => {
                let r = Rect::from_min_size(pos2(x, y - side / 2.0 - g.line), vec2(self.film_mark_w(mark), side + 2.0 * g.line));
                let [_, lit, ..] = s.scroll;
                let plate = if hover { lit } else { s.badge };
                self.p.add(super::paint::plate(self.p, r, corner, plate, plate));
                let mut from = r.left() + GAP;
                if let Some(icon) = icon {
                    self.icon(pos2(from + side / 2.0, y), side, icon, s.ink);
                    from += side + GAP;
                }
                let room = Rect::from_min_max(pos2(from, r.top()), r.max);
                self.text(room, Align::Min, y, self.body(), text);
                return r;
            }
        }
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_strip_has_the_kits_cell() {
        let s = Size::of(142.0, true);
        assert_eq!(s.cell, vec2(117.0, 104.0));
        assert_eq!(s.photo, vec2(105.0, 70.0));
        assert_eq!(s.top, NAME);
        assert_eq!(s.pitch(), 119.0);
    }

    #[test]
    fn the_smallest_strip_gives_the_name_line_to_the_picture() {
        let s = Size::of(96.0, true);
        assert!(!s.named);
        assert_eq!(s.top, PAD);
        assert_eq!(s.photo.y, 34.0);
    }

    #[test]
    fn names_off_gives_the_line_to_the_picture_at_any_height() {
        assert!(!Size::of(220.0, false).named);
        assert!(Size::of(220.0, true).named);
    }

    #[test]
    fn hostile_heights_give_a_cell() {
        for h in [f32::NAN, f32::INFINITY, -5.0, 0.0, 1e9] {
            let s = Size::of(h, true);
            assert!(s.cell.x.is_finite() && s.cell.y.is_finite() && s.cell.x > 0.0);
        }
    }
}
