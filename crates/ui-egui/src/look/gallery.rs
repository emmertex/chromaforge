//! The headless gallery: every part of the look in every condition, drawn by the app's own `look` module into
//! three pictures laid out like the kit's parts sheets (`mockups/out/full/22-parts-1.png` and its two
//! neighbours), so the two can be compared side by side.
//!
//! `cargo test -p lcc-ui-egui look::gallery` renders the sheets in all four themes and checks them. Set
//! `LOOK_GALLERY_DIR` to a folder to get the pictures as PNG files (`parts-1.png`, `parts-2.png`, `parts-3.png`;
//! Charcoal also at 2x as `parts-1-2x.png`; the other themes as `parts-1-midnight.png` and so on).

use egui::{Align, Color32, ColorImage, CornerRadius, Painter, RawInput, Rect, Ui, pos2, vec2};

use super::forms::{Column, Foot, Part};
use super::paint;
use super::parts::{Draw, Mark, Text};
use super::rows::{Item, Row, Tail, Thumb};
use super::style::{Cols, Grid, State, Style, Type};
use crate::icons::Icon;
use crate::softpaint::{self, TextureStore};
use crate::theme::{self, ThemeKind};

const NAMES: f32 = 112.0;
const CELL: f32 = 156.0;
const CONDITIONS: [&str; 7] = ["Normal", "Hover", "Pressed", "Focused, typing", "Selected", "Disabled", "Error"];
pub const CONTROLS_W: f32 = 12.0 + NAMES + 12.0 + 7.0 * CELL;
pub const SLIDERS_W: f32 = 3.0 * 450.0;
pub const WINDOWS_W: f32 = 1044.0;
pub const LISTS_W: f32 = 12.0 + 2.0 * (268.0 + 12.0) + 504.0 + 12.0 + 320.0 + 12.0;

type SheetFn = fn(&Draw<'_>, &Ui) -> f32;

/// Draws a sheet in `kind` at `scale` pixels per point. `draw` returns where the sheet ends; the picture is as
/// high as that (measured in a first pass).
fn render(kind: ThemeKind, width: f32, scale: f32, draw: SheetFn) -> ColorImage {
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    theme::set_compact(&ctx, true);
    theme::apply_kind(&ctx, kind);
    ctx.set_pixels_per_point(scale);
    let mut textures = TextureStore::default();
    let mut bottom = 0.0f32;
    let mut last = None;
    for height in [3000.0, 0.0] {
        let height = if height == 0.0 { bottom.ceil().max(1.0) } else { height };
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
        // the first frames load the fonts, the last one is laid out with them
        for _ in 0..3 {
            let raw = RawInput { screen_rect: Some(rect), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                let d = Draw::of(ui);
                d.block(ui.max_rect(), d.s.panel);
                bottom = draw(&d, ui);
            });
            textures.apply(std::mem::take(&mut out.textures_delta));
            last = Some((out.shapes, out.pixels_per_point, height));
        }
    }
    let Some((shapes, ppp, height)) = last else { return ColorImage::new([0, 0], Vec::new()) };
    let px = [(width * ppp).round() as usize, (height * ppp).round() as usize];
    softpaint::paint(&ctx.tessellate(shapes, ppp), &textures, px, ppp, Color32::BLACK)
}

fn save(dir: &std::path::Path, name: &str, image: &ColorImage) {
    let [w, h] = image.size;
    let rgb: Vec<u8> = image.pixels.iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect();
    if let Some(img) = image::RgbImage::from_raw(w as u32, h as u32, rgb) {
        let _ = std::fs::create_dir_all(dir);
        let _ = img.save(dir.join(name));
    }
}

/// The state shown in the first sheet's column `col` (the sixth is Selected's neighbour, Error draws as Normal).
fn state_at(col: usize) -> State {
    match col {
        1 => State::Hover,
        2 => State::Pressed,
        3 => State::Focused,
        4 => State::Selected,
        5 => State::Disabled,
        _ => State::Normal,
    }
}

struct Sheet<'a> {
    d: &'a Draw<'a>,
    y: f32,
}

impl Sheet<'_> {
    /// One part: its name in the first column, then one cell per condition in `cells`.
    fn line(&mut self, name: &str, h: f32, cells: &[usize], mut draw: impl FnMut(Rect, State, bool)) {
        let g = self.d.s.grid;
        let mid = self.y + (if h > g.header_h { g.control_h } else { h } / 2.0).round();
        self.d.text(Rect::from_min_size(pos2(g.margin, self.y), vec2(NAMES, h)), Align::Max, mid, self.d.body(), name);
        for col in cells {
            let left = g.margin + NAMES + g.gutter + CELL * *col as f32;
            draw(Rect::from_min_size(pos2(left, self.y), vec2(CELL - g.gutter, h)), state_at(*col), *col == 6);
        }
        self.y += h + g.pad;
    }

    fn part(&mut self) {
        let g = self.d.s.grid;
        self.d.divider(g.margin, CONTROLS_W - g.margin, self.y - g.line);
        self.y += g.pad;
    }
}

const LIVE: &[usize] = &[0, 1, 2, 3, 5];
const EACH: &[usize] = &[0, 1, 2, 3, 4, 5];
const TYPED: &[usize] = &[0, 1, 3, 5, 6];

/// Joined keys: the first cell shows the condition, the chosen one is chosen, the rest rest.
fn joined(st: State, chosen: Option<usize>) -> impl Fn(usize) -> State {
    move |i| match (st == State::Disabled, Some(i) == chosen, i) {
        (true, _, _) => State::Disabled,
        (_, _, 0) if st != State::Selected => st,
        (_, true, _) => State::Selected,
        _ => State::Normal,
    }
}

/// Keys, fields, choices and marks: the kit's first parts sheet.
pub fn controls(d: &Draw<'_>, _ui: &Ui) -> f32 {
    let s = d.s;
    let g = s.grid;
    let mut sheet = Sheet { d, y: g.pad };
    for (col, name) in CONDITIONS.iter().enumerate() {
        let room = Rect::from_min_size(pos2(g.margin + NAMES + g.gutter + CELL * col as f32, sheet.y), vec2(CELL - g.gutter, g.control_h));
        d.text(room, Align::Min, room.center().y, d.strong(), name);
    }
    sheet.y += g.control_h + g.pad;
    sheet.part();

    let h = g.control_h;
    sheet.line("Button", h, EACH, |r, st, _| {
        d.key(r.with_max_x(r.center().x), Mark::Text("Auto"), st);
    });
    sheet.line("Default button", h, LIVE, |r, st, _| {
        d.go(r.with_max_x(r.center().x), "Export", st);
    });
    sheet.line("Joined buttons", h, EACH, |r, st, _| {
        let chosen = Some(if st == State::Selected { 0 } else { 2 });
        d.segments(r, &[Mark::Text("Hue"), Mark::Text("Sat"), Mark::Text("Lum")], chosen, joined(st, chosen));
    });
    sheet.line("Modules", g.form_row, EACH, |r, st, _| {
        let big = Style { text: Type { body: s.text.window, ..s.text }, ..*s };
        let d = Draw::new(d.p, &big);
        let chosen = Some(usize::from(st != State::Selected));
        d.segments(r, &[Mark::Text("Map"), Mark::Text("Library")], chosen, joined(st, chosen));
    });
    sheet.line("Buttons with icons", g.form_row, EACH, |r, st, _| {
        let chosen = (st == State::Selected).then_some(0);
        d.segments(r, &[Mark::Both(Icon::Brush, "Brush"), Mark::Both(Icon::Linear, "Linear")], chosen, joined(st, chosen));
    });
    sheet.line("Tool strip", g.form_row, EACH, |r, st, _| {
        let tools = [Icon::Sliders, Icon::Crop, Icon::Eraser, Icon::RedEye, Icon::Mask, Icon::Reset].map(|i| Mark::Icon(i, "Tool"));
        let chosen = Some(if st == State::Selected { 0 } else { 4 });
        d.segments(r, &tools, chosen, joined(st, chosen));
    });
    let square = |r: Rect| r.with_max_x(r.left() + h);
    sheet.line("Icon button", h, EACH, |r, st, _| {
        d.key(square(r), Mark::Icon(Icon::Plus, "Add"), st);
    });
    sheet.line("Pick on photo", h, EACH, |r, st, _| {
        d.key(square(r), Mark::Icon(Icon::PhotoTarget, "Pick on photo"), st);
    });
    sheet.line("Pick white balance", h, EACH, |r, st, _| {
        d.key(square(r), Mark::Icon(Icon::Picker, "Pick a neutral colour"), st);
    });
    sheet.line("Tabs on a card", h + g.tick_row, &[0, 1, 2, 3, 4], |r, st, _| {
        let top = r.top() + g.control_h;
        d.tray_under_tabs(Rect::from_min_max(pos2(r.left(), top), pos2(r.right(), r.bottom())));
        let chosen = usize::from(st != State::Selected);
        for (i, cell) in d.tab_cells([r.left(), r.right()], top, 2).into_iter().enumerate() {
            let state = if i == 0 { st } else { State::Normal };
            d.tab(cell, i, top, ["Mixer", "Points"].get(i).copied().unwrap_or(""), i == chosen, state);
        }
    });
    sheet.line("Section, closed", g.header_h, LIVE, |r, st, _| {
        d.header(r.with_max_y(r.top() + g.header_h), "Tone Curve", false, st);
    });
    sheet.line("Section, open", g.header_h, LIVE, |r, st, _| {
        d.header(r.with_max_y(r.top() + g.header_h), "Basic", true, st);
    });
    sheet.part();

    let tall = h + g.leading;
    sheet.line("Number", tall, TYPED, |r, st, error| {
        let cell = Rect::from_min_size(r.min, vec2(g.number_w, h));
        d.number(cell, if error { "250" } else { "+12" }, if error { State::Normal } else { st });
        if error {
            d.alarm(Rect::from_center_size(cell.center(), vec2(cell.width(), g.number_h)), "");
            let room = Rect::from_min_size(pos2(r.left(), cell.bottom()), vec2(r.width(), g.leading));
            d.text(room, Align::Min, room.center().y, Text { color: s.alarm_ink, ..d.body() }, "Type 0 to 100");
        }
    });
    sheet.line("Text", tall, TYPED, |r, st, error| {
        let field = r.with_max_y(r.top() + h);
        d.field(field, if error { "Album/June" } else { "Harbour Wedding" }, false, if error { State::Normal } else { st });
        if error {
            d.alarm(field, "");
            let room = Rect::from_min_size(pos2(r.left(), field.bottom()), vec2(r.width(), g.leading));
            d.text(room, Align::Min, room.center().y, Text { color: s.alarm_ink, ..d.body() }, "Use a name without /");
        }
    });
    sheet.line("Text, empty", h, &[0, 1, 3, 5], |r, st, _| {
        d.field(r, if st == State::Focused { "" } else { "Album name" }, st != State::Focused, st);
    });
    sheet.line("Search", h, &[0, 1, 3, 5], |r, st, _| {
        d.search(r, if st == State::Focused { "wedd" } else { "" }, "Search photos", st);
    });
    let two = d.prompt_h(2.0);
    sheet.line("Prompt", two, &[0, 1, 3, 5], |r, st, _| {
        d.prompt(
            r.with_max_y(r.top() + two),
            if st == State::Focused { "A calm sea with soft evening light" } else { "" },
            "What should be there",
            st,
        );
    });
    sheet.line("Drop-down", h, EACH, |r, st, _| {
        d.dropdown(r, "None", st);
    });
    sheet.part();

    for (name, mark) in [("Tick box, off", None), ("Tick box, on", Some(Icon::Check)), ("Tick box, mixed", Some(Icon::Minus))] {
        sheet.line(name, g.tick_row, LIVE, |r, st, _| {
            d.tick(r.left(), r.center().y, "Original Photo", false, mark, st);
        });
    }
    for (name, on) in [("Radio, off", false), ("Radio, on", true)] {
        sheet.line(name, g.tick_row, LIVE, |r, st, _| {
            d.radio(r.left(), r.center().y, "Selected photos", on, st);
        });
    }
    for (name, on) in [("Switch, off", false), ("Switch, on", true)] {
        sheet.line(name, g.tick_row, LIVE, |r, st, _| {
            d.switch(Rect::from_min_size(pos2(r.left(), r.center().y - g.switch_h / 2.0), vec2(g.switch_w, g.switch_h)), on, st);
        });
    }
    sheet.part();

    sheet.line("Stars", h, &[0, 1, 3, 4, 5], |r, st, _| {
        let (lit, under) = match st {
            State::Hover => (2, 4),
            State::Selected | State::Focused => (4, 0),
            _ => (0, 0),
        };
        d.stars(Rect::from_min_size(r.min, vec2(d.stars_w(), h)), lit, under, st);
    });
    sheet.line("Flags", h, EACH, |r, st, _| {
        let r = Rect::from_min_size(r.min, vec2(3.0 * g.form_row, h));
        let flags = [Mark::Icon(Icon::FlagPickFilled, "Pick"), Mark::Icon(Icon::FlagPick, "Unflagged"), Mark::Icon(Icon::FlagReject, "Reject")];
        let chosen = Some(if st == State::Selected { 0 } else { 1 });
        d.segments(r, &flags, chosen, joined(st, chosen));
    });
    sheet.line("Colour labels", h, EACH, |r, st, _| {
        let names = ["Red", "Yellow", "Green", "Blue", "Purple"];
        let chips: Vec<Mark<'_>> = s.labels.iter().zip(names).map(|(c, n)| Mark::Chip(*c, n)).collect();
        let r = Rect::from_min_size(r.min, vec2(5.0 * g.form_row, h));
        let chosen = (st == State::Selected).then_some(0);
        d.segments(r, &chips, chosen, joined(st, chosen));
    });
    sheet.line("Type and count", h, &[0], |r, _, _| {
        let mut x = r.left();
        for text in ["RAW", "JPG", "DNG", "MOV", "3"] {
            x += d.badge_w(text);
            d.badge(x, r.center().y, text);
            x += g.step;
        }
    });
    sheet.y + g.step
}

// ---- the sliders sheet ----

/// A track's colour stops, as the app draws them.
#[derive(Clone, Copy)]
enum Track {
    Plain,
    Temp,
    Saturation,
    Vibrance,
    Orange,
}

impl Track {
    fn stops(self, s: &Style) -> Vec<Color32> {
        let rgb = |hex: u32| Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        let [dark, _, light] = s.track;
        match self {
            Track::Plain => vec![dark, light],
            Track::Temp => [0x193961, 0x47566a, 0x60666d, 0x70705b, 0x737339, 0x75742a].map(rgb).to_vec(),
            Track::Saturation => [0x787878, 0xa8604e, 0xdc4632].map(rgb).to_vec(),
            Track::Vibrance => [0x787878, 0xa05a70, 0xd04068].map(rgb).to_vec(),
            Track::Orange => {
                let c = rgb(0xbb6600);
                let g = Color32::from_gray(0x45);
                vec![g, g.lerp_to_gamma(c, 0.6), c]
            }
        }
    }
}

/// One slider's numbers.
struct Spec {
    label: &'static str,
    min: f32,
    max: f32,
    reset: f32,
    value: f32,
    track: Track,
}

impl Spec {
    fn share(&self, v: f32) -> f32 {
        ((v - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }
    fn text(&self) -> String {
        let t = format!("{:.0}", self.value);
        if self.min < 0.0 && self.value > 0.0 { format!("+{t}") } else { t }
    }
}

const fn spec(label: &'static str, min: f32, max: f32, reset: f32, value: f32, track: Track) -> Spec {
    Spec { label, min, max, reset, value, track }
}

/// A column of the window, laid out as the kit's panel: section bars and sunken cards.
struct Panel<'a> {
    d: Draw<'a>,
    cols: Cols,
    x: f32,
    y: f32,
    carded: bool,
}

impl<'a> Panel<'a> {
    fn new(d: Draw<'a>, x: f32, y: f32, width: f32) -> Panel<'a> {
        Panel { cols: d.s.cols(width), d, x, y, carded: false }
    }
    fn section(&mut self, title: &str, open: bool) {
        let g = self.d.s.grid;
        if self.carded {
            self.y -= g.step;
        }
        self.d.header(Rect::from_min_size(pos2(self.x, self.y), vec2(self.cols.width, g.header_h)), title, open, State::Normal);
        self.y += g.header_h + if open { g.pad } else { 0.0 };
        self.carded = false;
    }
    /// A card: its tray is filled in by [`Self::end`] below the rows.
    fn card(&mut self, name: Option<&str>) -> (egui::layers::ShapeIdx, f32) {
        let g = self.d.s.grid;
        let place = self.d.p.add(egui::Shape::Noop);
        let top = self.y - g.step;
        if let Some(name) = name {
            self.d.caption(&self.cols, self.x, top, name);
            self.y = top + g.caption_first - g.step + g.step;
        }
        (place, top)
    }
    fn end(&mut self, (place, top): (egui::layers::ShapeIdx, f32)) {
        let g = self.d.s.grid;
        let tray = Rect::from_min_max(pos2(self.x + g.step, top), pos2(self.x + self.cols.width - g.step, self.y + g.step));
        self.d.p.set(place, paint::face(self.d.p, tray, self.d.round(), &self.d.s.tray));
        self.y += g.divide;
        self.carded = true;
    }
    fn slider(&mut self, spec: &Spec, state: State) {
        let g = self.d.s.grid;
        let row = Rect::from_min_size(pos2(self.x, self.y), vec2(self.cols.width, g.slider_row));
        let moved = (spec.value - spec.reset).abs() > f32::EPSILON;
        let stops = spec.track.stops(self.d.s);
        self.d.slider(&self.cols, row, spec.label, &stops, Some(spec.share(spec.reset)), spec.share(spec.value), moved, state, &spec.text());
        self.y += g.slider_row;
    }
}

/// The slider in each condition, grey and coloured, for each place a default can have; and the cards sliders
/// live in: the kit's second parts sheet.
pub fn sliders(d: &Draw<'_>, _ui: &Ui) -> f32 {
    let s = d.s;
    let g = s.grid;
    let columns = [
        ("Default in the middle", -100.0, 100.0, 0.0, 36.0, Track::Temp),
        ("Default at the left", 0.0, 100.0, 0.0, 40.0, Track::Saturation),
        ("Default at a set value", 0.0, 150.0, 40.0, 95.0, Track::Vibrance),
    ];
    let cases: [(&str, State); 6] = [
        ("At default", State::Normal),
        ("Changed", State::Normal),
        ("Hover", State::Hover),
        ("Dragged", State::Pressed),
        ("Typing", State::Focused),
        ("Disabled", State::Disabled),
    ];
    let mut bottom = 0.0f32;
    for (i, (title, min, max, reset, moved, coloured)) in columns.into_iter().enumerate() {
        let mut p = Panel::new(*d, i as f32 * 450.0, 0.0, 450.0);
        p.section(title, true);
        for (name, track) in [("Grey track", Track::Plain), ("Coloured track", coloured)] {
            let card = p.card(Some(name));
            for (label, state) in cases {
                let value = if label == "At default" { reset } else { moved };
                p.slider(&spec(label, min, max, reset, value, track), state);
            }
            p.end(card);
        }
        bottom = bottom.max(p.y);
    }

    // the cards, as the panels use them
    let top = bottom;
    let mut p = Panel::new(*d, 0.0, top, 450.0);
    p.section("Card with a group name", true);
    let card = p.card(Some("Presence"));
    p.slider(&spec("Texture", -100.0, 100.0, 0.0, 18.0, Track::Plain), State::Normal);
    p.slider(&spec("Clarity", -100.0, 100.0, 0.0, 0.0, Track::Plain), State::Normal);
    p.end(card);
    let mut low = p.y;

    let mut p = Panel::new(*d, 450.0, top, 450.0);
    p.section("Card with tabs", true);
    // the tabs stand on the card's top edge
    p.y += g.control_h;
    let card_top = p.y - g.step;
    let place = d.p.add(egui::Shape::Noop);
    let (from, to) = (p.x + g.step, p.x + p.cols.width - g.step);
    for (i, cell) in d.tab_cells([from, to], card_top, 2).into_iter().enumerate() {
        d.tab(cell, i, card_top, ["Mixer", "Point Color"].get(i).copied().unwrap_or(""), i == 0, State::Normal);
    }
    // Adjust: two joined keys as wide as a track
    let c = p.cols;
    d.label(&c, p.x, p.y + g.control_h / 2.0, "Adjust", s.ink);
    let key = Rect::from_min_size(pos2(p.x + c.control_x, p.y), vec2(c.track_w, g.control_h));
    d.segments(key, &[Mark::Text("HSL"), Mark::Text("Color")], Some(0), |i| if i == 0 { State::Selected } else { State::Normal });
    p.y += g.control_h + g.step;
    p.slider(&spec("Orange", -100.0, 100.0, 0.0, -15.0, Track::Orange), State::Normal);
    let tray = Rect::from_min_max(pos2(from, card_top), pos2(to, p.y + g.step));
    d.p.set(place, paint::face(d.p, tray, CornerRadius { nw: 0, ne: 0, ..d.round() }, &s.tray));
    p.y += g.divide;
    low = low.max(p.y);

    let mut p = Panel::new(*d, 900.0, top, 450.0);
    p.section("Card whose name turns it on", true);
    let card = p.card(None);
    d.tick(p.x + p.cols.control_x, p.y - g.step + (g.caption_first - g.step) / 2.0, "AI Denoise", true, Some(Icon::Check), State::Normal);
    p.y += g.caption_first - g.step;
    p.slider(&spec("Amount", 0.0, 100.0, 50.0, 50.0, Track::Plain), State::Normal);
    p.end(card);
    // the settings of a tool that is not in use: ready to change, a step behind the ones in use
    let waits = Style { ink: s.ink_dim, track_lit: if s.dark { 1.2 } else { s.track_lit }, ..*s };
    let mut q = Panel::new(Draw::new(d.p, &waits), p.x, p.y, 450.0);
    q.carded = p.carded;
    let card = q.card(None);
    q.slider(&spec("Tool waits", 0.0, 100.0, 50.0, 22.0, Track::Plain), State::Normal);
    q.end(card);
    low.max(q.y)
}

// ---- the lists sheet ----

/// An invented photo: a sky, a low sun and three bands of hills, in a palette picked by `scene`.
fn photo(scene: usize) -> impl Fn(&Painter, Rect) {
    move |p: &Painter, r: Rect| {
        let palettes: [[u32; 5]; 4] = [
            [0x4c5e78, 0xd8a888, 0x706670, 0x444650, 0x20262a],
            [0x2a1f4a, 0xf0a070, 0x604050, 0x3a2e44, 0x1a1620],
            [0x6a9ac8, 0xd8e8f0, 0x6a8a6a, 0x486848, 0x24382a],
            [0x203848, 0x80b0b8, 0x587080, 0x344858, 0x182430],
        ];
        let c = |hex: u32| Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        let pal = palettes.get(scene % palettes.len()).copied().unwrap_or([0; 5]);
        p.add(paint::plate(p, r, CornerRadius::ZERO, c(pal[0]), c(pal[1])));
        let sun = Rect::from_center_size(pos2(r.left() + r.width() * 0.62, r.top() + r.height() * 0.5), vec2(14.0, 14.0));
        p.add(paint::plate(p, sun, CornerRadius::same(7), Color32::from_rgb(0xff, 0xec, 0xc8), Color32::from_rgb(0xff, 0xdc, 0xa8)));
        let clip = p.with_clip_rect(r);
        for (i, shade) in pal.get(2..).unwrap_or(&[]).iter().enumerate() {
            let i = i as f32;
            let mut mesh = egui::Mesh::default();
            for n in 0..=24u32 {
                let t = n as f32 / 24.0;
                let y = r.top() + r.height() * (0.58 + 0.14 * i + 0.06 * (t * (5.0 + i * 3.0) + i * 2.0 + scene as f32).sin());
                mesh.colored_vertex(pos2(r.left() + r.width() * t, y), c(*shade));
                mesh.colored_vertex(pos2(r.left() + r.width() * t, r.bottom()), c(*shade));
                if n > 0 {
                    let k = 2 * n;
                    mesh.add_triangle(k - 2, k - 1, k);
                    mesh.add_triangle(k - 1, k, k + 1);
                }
            }
            clip.add(egui::Shape::mesh(mesh));
        }
    }
}

/// A mask's small picture: a soft ramp.
fn mask_picture(p: &Painter, r: Rect) {
    p.add(paint::plate(p, r, CornerRadius::ZERO, Color32::from_gray(0xf0), Color32::BLACK));
}

/// A card of rows that starts with its own name at the row names' column.
struct Cards<'a> {
    d: &'a Draw<'a>,
    x: f32,
    y: f32,
    names: f32,
    w: f32,
}

impl Cards<'_> {
    fn card(&mut self, name: &str, rows: &mut dyn FnMut(&mut Cards<'_>)) {
        let g = self.d.s.grid;
        let place = self.d.p.add(egui::Shape::Noop);
        let top = self.y - g.step;
        let room = Rect::from_min_max(pos2(self.x + self.names, top), pos2(self.x + self.w - g.margin, top + g.caption_first));
        self.d.text(room, Align::Min, room.center().y, self.d.strong(), name);
        self.y = top + g.caption_first;
        rows(self);
        let tray = Rect::from_min_max(pos2(self.x + g.step, top), pos2(self.x + self.w - g.step, self.y + g.step));
        self.d.p.set(place, paint::face(self.d.p, tray, self.d.round(), &self.d.s.tray));
        self.y += g.divide;
    }
    fn row(&mut self, h: f32, row: &Row<'_>, state: State) {
        self.d.row(Rect::from_min_size(pos2(self.x, self.y), vec2(self.w, h)), row, state);
        self.y += h;
    }
}

/// Lists, thumbnails, and everything that floats over the photo: the kit's third parts sheet.
pub fn lists(d: &Draw<'_>, _ui: &Ui) -> f32 {
    let s = d.s;
    let g = s.grid;
    let side = Style { grid: Grid { label_w: 56.0, control_w: 176.0, ..g }, ..*s };
    let sd = Draw::new(d.p, &side);
    let width = 268.0;
    let names = g.margin + g.tick + g.step;
    let title = |x: f32, y: f32, w: f32, text: &str| {
        d.text(Rect::from_min_size(pos2(x, y), vec2(w, g.control_h)), Align::Min, y + g.control_h / 2.0, d.strong(), text);
    };

    let mut c = Cards { d: &sd, x: g.margin - g.step, y: g.gutter, names, w: width };
    c.card("List row", &mut |c| {
        for (name, state) in [
            ("Normal", State::Normal),
            ("Hover", State::Hover),
            ("Pressed", State::Pressed),
            ("Focused", State::Focused),
            ("Selected", State::Selected),
            ("Disabled", State::Disabled),
        ] {
            c.row(g.list_row, &Row { icon: Some(Icon::Album), name, end: "128", ..Row::default() }, state);
        }
    });
    c.card("Tree, three levels", &mut |c| {
        for (depth, fold, name, end) in [
            (0, Some(true), "2026", "6,412"),
            (1, Some(true), "Weddings", "4,210"),
            (2, None, "Ceremony", "512"),
            (2, None, "Reception", "1,064"),
            (1, Some(false), "Portraits", "1,386"),
            (0, Some(false), "2025", "9,377"),
        ] {
            let state = match name {
                "Ceremony" => State::Selected,
                "Reception" => State::Hover,
                _ => State::Normal,
            };
            c.row(g.list_row, &Row { depth, fold, icon: Some(Icon::Folder), name, end, ..Row::default() }, state);
        }
    });
    c.card("Drive row", &mut |c| {
        for (name, end, state) in [("Photos (E:)", "", State::Normal), ("Studio (N:)", "Offline", State::Disabled)] {
            c.row(g.drive_row, &Row { fold: Some(false), icon: Some(Icon::Drive), name, strong: true, end, ..Row::default() }, state);
        }
    });
    c.card("Keyword row", &mut |c| {
        for (name, tick, state) in [
            ("On every photo", Some(Icon::Check), State::Normal),
            ("On some photos", Some(Icon::Minus), State::Normal),
            ("On none", None, State::Normal),
            ("Selected word", Some(Icon::Check), State::Selected),
        ] {
            c.row(g.list_row, &Row { fold: Some(false), tick: Some(tick), name, end: "512", ..Row::default() }, state);
        }
    });
    let mut bottom = c.y;

    let mut c = Cards { d: &sd, x: g.margin - g.step + width + g.gutter, y: g.gutter, names, w: width };
    let star = Tail { icon: Icon::StarFilled, name: "Favorite", on_hover: false };
    let star_off = Tail { icon: Icon::Star, name: "Add to Favorites", on_hover: true };
    let hide = Tail { icon: Icon::EyeOff, name: "Hide", on_hover: true };
    c.card("Preset row", &mut |c| {
        for (name, tail, state) in [
            ("Normal", [star_off, hide], State::Normal),
            ("Hover: star and hide", [star_off, hide], State::Hover),
            ("Favorite", [star, hide], State::Normal),
            ("Selected", [star, hide], State::Selected),
            ("Disabled", [star_off, hide], State::Disabled),
        ] {
            c.row(g.list_row, &Row { name, tail: &tail, ..Row::default() }, state);
        }
    });
    c.card("History row", &mut |c| {
        for (name, quiet, state) in [
            ("Clarity +12, undone", true, State::Normal),
            ("Exposure +0.35", false, State::Selected),
            ("Crop", false, State::Hover),
            ("Import", false, State::Normal),
        ] {
            c.row(g.list_row, &Row { icon: Some(Icon::Clock), name, quiet, ..Row::default() }, state);
        }
    });
    c.card("Mask row", &mut |c| {
        let link = Tail { icon: Icon::Link, name: "Several photos share this mask", on_hover: false };
        let eye = Tail { icon: Icon::Eye, name: "The mask's effect is on", on_hover: false };
        let shut = Tail { icon: Icon::EyeOff, name: "The mask's effect is off", on_hover: false };
        let pic: &dyn Fn(&Painter, Rect) = &mask_picture;
        c.row(
            g.list_row + 4.0,
            &Row { fold: Some(false), picture: Some(pic), name: "Shared", end: "3 photos", tail: &[eye, link], ..Row::default() },
            State::Normal,
        );
        c.row(
            g.list_row + 4.0,
            &Row { fold: Some(false), picture: Some(pic), name: "Effect off", quiet: true, tail: &[shut], ..Row::default() },
            State::Normal,
        );
    });
    c.card("Scroll bar", &mut |c| {
        let h = 3.0 * g.list_row;
        for (i, (name, state)) in [("Normal", State::Normal), ("Hover", State::Hover), ("Dragged", State::Pressed)].into_iter().enumerate() {
            let x = c.x + c.names + i as f32 * (side.grid.label_w + g.step);
            let lane = Rect::from_min_size(pos2(x, c.y), vec2(g.scroll_w, h));
            c.d.scroll(lane, [0.1 + 0.2 * i as f32, 0.5 + 0.2 * i as f32], state);
            let room = Rect::from_min_size(pos2(lane.right() + g.pad, c.y), vec2(side.grid.label_w - g.gutter, g.control_h));
            c.d.text(room, Align::Min, room.center().y, c.d.body(), name);
        }
        c.y += h;
    });
    c.card("Keyword on a photo", &mut |c| {
        let mut x = c.x + c.names;
        for (name, state) in [("Harbour", State::Normal), ("Hover", State::Hover), ("Off", State::Disabled)] {
            c.d.chip(pos2(x, c.y), name, state);
            x += c.d.chip_w(name) + g.step;
        }
        c.y += g.list_row;
    });
    c.card("Step keys", &mut |c| {
        let cols = c.d.s.cols(c.w);
        let r = Rect::from_min_size(pos2(c.x + cols.control_x, c.y), vec2(cols.control_w, g.control_h));
        c.d.label(&cols, c.x, c.y + g.control_h / 2.0, "Exposure", c.d.s.ink);
        let keys = [
            (Icon::ChevronDoubleLeft, "Big step down"),
            (Icon::ChevronLeft, "Step down"),
            (Icon::ChevronRight, "Step up"),
            (Icon::ChevronDoubleRight, "Big step up"),
        ]
        .map(|(i, n)| Mark::Icon(i, n));
        c.d.segments(r, &keys, None, |i| match i {
            1 => State::Hover,
            2 => State::Pressed,
            _ => State::Normal,
        });
        c.y += g.control_h;
    });
    bottom = bottom.max(c.y);

    // thumbnails: three across
    let x = g.margin + 2.0 * (width + g.gutter);
    title(x, g.pad, g.control_w, "Thumbnail");
    let top = g.pad + g.control_h;
    struct Cell {
        name: &'static str,
        scene: usize,
        thumb: Thumb<'static>,
        state: State,
        selected: bool,
        active: bool,
    }
    let base = Thumb { name: "", kind: "RAW", ..Thumb::default() };
    let cells = [
        Cell { name: "Plain", scene: 0, thumb: Thumb { name: "IMG_0412", ..base }, state: State::Normal, selected: false, active: false },
        Cell {
            name: "Hover",
            scene: 2,
            thumb: Thumb { name: "IMG_0413", kind: "JPG", stars: 3, ..base },
            state: State::Hover,
            selected: false,
            active: false,
        },
        Cell {
            name: "Selected",
            scene: 1,
            thumb: Thumb { name: "IMG_0414", stars: 4, flag: Some(Icon::FlagPickFilled), label: Some(2), edited: true, ..base },
            state: State::Selected,
            selected: true,
            active: false,
        },
        Cell {
            name: "Active",
            scene: 3,
            thumb: Thumb { name: "IMG_0415", stars: 5, flag: Some(Icon::FlagPickFilled), label: Some(1), edited: true, stack: "3", ..base },
            state: State::Selected,
            selected: true,
            active: true,
        },
        Cell {
            name: "Rejected",
            scene: 0,
            thumb: Thumb { name: "IMG_0416", flag: Some(Icon::FlagReject), ..base },
            state: State::Normal,
            selected: false,
            active: false,
        },
        Cell {
            name: "File is away",
            scene: 2,
            thumb: Thumb { name: "IMG_0417", label: Some(0), ..base },
            state: State::Disabled,
            selected: false,
            active: false,
        },
    ];
    for (i, cell) in cells.iter().enumerate() {
        let at = pos2(x + (i % 3) as f32 * (g.cell_w + g.gutter), top + (i / 3) as f32 * (g.cell_h + g.gutter));
        let rect = Rect::from_min_size(at, vec2(g.cell_w, g.cell_h));
        d.thumbnail(rect, &cell.thumb, cell.state, cell.selected, cell.active, &photo(cell.scene));
        let _ = cell.name;
    }

    // menus
    let mut y = top + 2.0 * (g.cell_h + g.gutter);
    title(x, y, g.control_w, "Menu with a submenu");
    y += g.control_h;
    let pick = |name: &'static str, keys: &'static str, ticked: bool, more: bool, is: State| Item::Pick { name, keys, ticked, more, is };
    let items = [
        pick("Copy Settings…", "Ctrl+Shift+C", false, false, State::Normal),
        pick("Paste Settings", "Ctrl+Shift+V", false, false, State::Disabled),
        Item::Line,
        pick("Show Edit Marks", "", true, false, State::Normal),
        pick("Set Rating", "", false, true, State::Hover),
        pick("Set Flag", "", false, true, State::Normal),
        Item::Line,
        pick("Show in Explorer", "Ctrl+R", false, false, State::Normal),
    ];
    let w = 220.0;
    let open = d.menu(pos2(x, y), w, &items);
    let ratings = [
        pick("5 Stars", "5", false, false, State::Normal),
        pick("4 Stars", "4", true, false, State::Hover),
        pick("3 Stars", "3", false, false, State::Normal),
    ];
    d.menu(pos2(x + w - g.line, open - g.step), 130.0, &ratings);
    let mut low = y + d.menu_h(&items);

    // a drop-down with its list open
    let at = x + w + 130.0 + g.gutter;
    title(at, y - g.control_h, g.control_w, "Drop-down, open");
    let field = Rect::from_min_size(pos2(at, y), vec2(160.0, g.control_h));
    d.dropdown(field, "None", State::Normal);
    let choices = [
        pick("Craft Neutral", "", false, false, State::Normal),
        pick("None", "", true, false, State::Normal),
        pick("Craft Vivid", "", false, false, State::Hover),
        pick("Browse…", "", false, false, State::Normal),
    ];
    d.menu(pos2(at, field.bottom() + g.line), field.width(), &choices);

    // tooltip
    y = low + g.gutter;
    title(x, y, g.control_w, "Tooltip");
    y += g.control_h;
    d.key(Rect::from_min_size(pos2(x, y), vec2(g.control_h, g.control_h)), Mark::Icon(Icon::PhotoTarget, "Pick on photo"), State::Hover);
    d.tip(pos2(x + g.control_h + g.pad, y), "Drag on the photo to adjust the tone under the pointer", "T");
    low = y + g.control_h + g.gutter;
    bottom = bottom.max(low);

    // messages, progress, a window
    let x = x + 3.0 * g.cell_w + 3.0 * g.gutter;
    let w = 320.0;
    title(x, g.pad, w, "Notice");
    let mut y = top;
    y = d.notice(pos2(x, y), w, false, ["3 photos moved to Album", ""], "Undo") + g.pad;
    title(x, y, w, "Error");
    y += g.control_h;
    y = d.notice(
        pos2(x, y),
        w,
        true,
        ["Export stopped at photo 18", "Drive E: is full. Free 2.1 GB or choose another folder, then try again."],
        "Try Again",
    ) + g.pad;
    title(x, y, w, "Progress");
    y += g.control_h;
    for (name, share, end) in [("Exporting 18 of 42", 0.43, "43 %"), ("Building previews", 1.0, "Done")] {
        let line = Rect::from_min_size(pos2(x, y), vec2(w, g.control_h));
        d.text(line, Align::Min, line.center().y, d.body(), name);
        d.text(line, Align::Max, line.center().y, d.dim(), end);
        d.progress(Rect::from_min_size(pos2(x, line.bottom()), vec2(w, g.pad)), share);
        y = line.bottom() + g.pad + g.step;
    }
    y += g.step;
    title(x, y, w, "Divider");
    y += g.control_h;
    d.divider(x, x + w, y);
    y += g.pad;
    title(x, y, w, "Window");
    y += g.control_h;
    let body = d.window(Rect::from_min_size(pos2(x, y), vec2(w, 180.0)), "New Collection", &[("Cancel", State::Normal)], ("Create", State::Normal));
    let from = body.left() + g.label_w;
    let mut row = body.top();
    for (i, name) in ["Name", "Inside"].into_iter().enumerate() {
        let mid = row + g.control_h / 2.0;
        d.text(Rect::from_min_max(pos2(body.left(), row), pos2(from - g.pad, row + g.control_h)), Align::Max, mid, d.body(), name);
        let r = Rect::from_min_max(pos2(from, row), pos2(body.right(), row + g.control_h));
        if i == 0 {
            d.field(r, "Lake House", false, State::Focused);
        } else {
            d.dropdown(r, "Clients", State::Normal);
        }
        row += g.form_row;
    }
    d.tick(from, row + g.control_h / 2.0, "Add the 4 selected photos", false, Some(Icon::Check), State::Normal);
    y += 180.0 + g.pad;
    bottom.max(y)
}

/// What windows need beyond the panels' parts: the kit's fourth parts sheet.
pub fn windows(d: &Draw<'_>, _ui: &Ui) -> f32 {
    let g = d.s.grid;
    let half = (WINDOWS_W - g.gutter) / 2.0;
    let (x, w) = (g.margin, half - 2.0 * g.margin);
    // a part's name; returns where the part starts
    let title = |x: f32, y: f32, w: f32, text: &str| -> f32 {
        d.text(Rect::from_min_size(pos2(x, y), vec2(w, g.control_h)), Align::Min, y + g.control_h / 2.0, d.strong(), text);
        y + g.control_h + g.step
    };

    // ---- left ----
    let y = title(x, g.pad, w, "Pages: chosen, hover, normal") + g.control_h;
    let names = ["Performance", "Display", "Generative Fill", "Sync"];
    d.tray_under_tabs(Rect::from_min_size(pos2(x, y), vec2(w, g.control_h)));
    let cells = d.named_tab_cells([x, x + w], y, &names);
    for i in (1..names.len()).chain([0]) {
        if let (Some(cell), Some(name)) = (cells.get(i), names.get(i)) {
            d.tab(*cell, i, y, name, i == 0, if i == 1 { State::Hover } else { State::Normal });
        }
    }

    let y = title(x, y + g.control_h + g.pad, w, "Device: name and what it does now");
    let devices = Rect::from_min_size(pos2(x, y), vec2(w, g.footer_h));
    d.state_keys(
        devices,
        &[("Keypad", "Offline"), ("MIDI controllers", "Connected"), (lcc_brand::msgid("Tangent panels"), lcc_brand::msgid("Coming later"))],
        1,
        lcc_brand::msgid("Coming later"),
        |i| match i {
            1 => State::Selected,
            2 => State::Disabled,
            _ => State::Normal,
        },
    );

    let y = title(x, devices.bottom() + g.pad, w, "Table row");
    let columns: [Column<'_>; 3] = [("Control", w / 3.0), ("Action", w / 3.0), ("Range", w / 3.0 - g.margin)];
    let from = x + g.gutter;
    let table = d.p.add(egui::Shape::Noop);
    d.table_head(pos2(from, y + g.step), &columns);
    let mut row = y + g.step + g.list_row;
    let list = [x - g.step, w + 2.0 * g.step, from];
    for (name, st) in [
        ("Normal", State::Normal),
        ("Hover", State::Hover),
        ("Focused", State::Focused),
        ("Selected", State::Selected),
        ("Disabled", State::Disabled),
    ] {
        d.table_row(list, [row, g.list_row], &columns, &[name, "Exposure", "0 to 100 %"], st);
        row += g.list_row;
    }
    d.p.set(table, paint::face(d.p, Rect::from_min_max(pos2(x, y), pos2(x + w, row + g.step)), d.round(), &d.s.tray));

    let y = title(x, row + g.gutter, w, "Row on its way to another place");
    let half_w = w / 2.0;
    let place = d.p.add(egui::Shape::Noop);
    for (i, name) in ["Weddings", "Portrait Clients", "Film Scans"].into_iter().enumerate() {
        let at = y + g.step + i as f32 * g.list_row;
        d.row(
            Rect::from_min_size(pos2(x - g.step, at), vec2(half_w, g.list_row)),
            &Row { icon: Some(Icon::Folder), name, ..Row::default() },
            State::Normal,
        );
    }
    let end = y + 2.0 * g.step + 3.0 * g.list_row;
    d.p.set(place, paint::face(d.p, Rect::from_min_max(pos2(x, y), pos2(x + half_w - 2.0 * g.step, end)), d.round(), &d.s.tray));
    d.drop_line(x + g.line, x + half_w - 2.0 * g.step - g.line, y + g.step + g.list_row);
    d.lifted(pos2(x + half_w, y + g.list_row), half_w, &Row { icon: Some(Icon::Folder), name: "B&W", end: "4", ..Row::default() });

    let y = title(x, end + g.pad, w, "Running job");
    let left = d.job(pos2(x, y), w, "Exporting 412 photos", 0.43, "177 of 412, about 6 min left", State::Normal);

    // ---- right ----
    let rx = half + g.gutter;
    let rw = half;
    let y = title(rx + g.margin, g.pad, rw - 2.0 * g.margin, "File name made of blocks, and a field being typed in");
    // the export form's wider label column
    let mut cols = d.s.cols(rw);
    cols.label_w = 136.0;
    cols.control_x = cols.margin + cols.label_w + cols.gutter;
    cols.control_w = rw - cols.control_x - cols.margin;
    let control = |y: f32| Rect::from_min_size(pos2(rx + cols.control_x, y), vec2(cols.control_w, g.control_h));
    let label = |y: f32, text: &str| {
        d.label(&cols, rx, y + g.control_h / 2.0, text, d.s.ink);
    };
    label(y, "Name");
    d.blocks(control(y), &[Part::Block("Couple"), Part::Word("-"), Part::Block("2026"), Part::Word("-"), Part::Block("0001")], State::Normal);
    let y = y + g.form_row;
    label(y, "Couple");
    d.field(control(y), "Smith-Jones", false, State::Focused);
    let y = y + g.form_row;
    d.more(rx + cols.control_x, Rect::from_min_size(pos2(rx + cols.control_x, y), vec2(cols.control_w, g.control_h)), "File size limit, HDR");
    let mut y = y + g.control_h + g.pad;
    for (name, says, st) in [("Size and sharpening", "Full size, no sharpening", State::Normal), ("Watermark", "Off", State::Hover)] {
        let bar = Rect::from_min_size(pos2(rx, y), vec2(rw, g.header_h));
        d.header(bar, name, false, st);
        d.summary(bar, 257.0 - g.pad, says);
        y += g.header_h;
    }
    let y = y + g.pad;

    let room = rx + g.margin;
    let rw_in = rw - 2.0 * g.margin;
    let y = title(room, y, rw_in, "Changed since it was saved");
    let line = Rect::from_min_size(pos2(room, y), vec2(rw_in, g.control_h));
    d.dot(pos2(line.left() + g.step, line.center().y), d.s.ink);
    d.text(line.with_min_x(line.left() + g.gutter), Align::Min, line.center().y, d.body(), "Client full size");

    let y = title(room, line.bottom() + g.pad, rw_in, "Menu with named groups");
    let items = [
        Item::Head("Favorites"),
        Item::Pick { name: "None", keys: "", ticked: true, more: false, is: State::Normal },
        Item::Line,
        Item::Head("Recent"),
        Item::Pick { name: "Warm Print", keys: "", ticked: false, more: false, is: State::Hover },
    ];
    d.menu(pos2(room, y), 4.0 * g.number_w, &items);

    let y = title(room, y + d.menu_h(&items) + g.gutter, rw_in, "Window, its keys as wide as the longest");
    let foot = Foot {
        apart: Some(("Delete from Disk", State::Normal)),
        keys: &[("Cancel", State::Normal)],
        go: Some(("Remove from Catalog", State::Normal)),
    };
    let win = Rect::from_min_size(pos2(room, y), vec2(rw_in, g.header_h + g.gutter + g.footer_key + 2.0 * g.gutter + g.step));
    d.window_keys(win, "Delete Photos", &foot);
    left.max(win.bottom()) + g.gutter
}

fn sheets() -> [(&'static str, f32, SheetFn); 4] {
    [("parts-1", CONTROLS_W, controls), ("parts-2", SLIDERS_W, sliders), ("parts-3", LISTS_W, lists), ("parts-4", WINDOWS_W, windows)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The marks on the black foot of a rejected photo are light in every theme, so its flag and stars show.
    #[test]
    fn the_foot_of_a_rejected_photo_has_light_marks_in_every_theme() {
        for kind in ThemeKind::ALL {
            let ctx = egui::Context::default();
            theme::set_compact(&ctx, true);
            theme::apply_kind(&ctx, kind);
            let s = super::super::style_ctx(&ctx);
            let p = Painter::new(ctx.clone(), egui::LayerId::background(), Rect::EVERYTHING);
            let d = Draw::new(&p, s);
            let cell = Rect::from_min_size(pos2(0.0, 0.0), vec2(150.0, 120.0));
            let foot = cell.with_min_y(cell.bottom() - 20.0);
            let ink = d.thumb_frame(cell, foot, Some(Icon::FlagReject), State::Normal, false, false);
            let luma = |c: Color32| 0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b());
            assert!(luma(ink) - luma(s.rejected) > 100.0, "{kind:?}: ink {ink:?} on {:?}", s.rejected);
        }
    }

    /// What stands on a colour of its own reads on it in every theme: the blue default key, a badge, the warning chip.
    #[test]
    fn marks_on_a_colour_of_their_own_read_in_every_theme() {
        let luma = |c: Color32| 0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b());
        for kind in ThemeKind::ALL {
            let ctx = egui::Context::default();
            theme::set_compact(&ctx, true);
            theme::apply_kind(&ctx, kind);
            let s = super::super::style_ctx(&ctx);
            let blue = s.go.normal.top.lerp_to_gamma(s.go.normal.bottom, 0.5);
            assert!((luma(s.accent_ink) - luma(blue)).abs() > 100.0, "{kind:?}: go ink {:?} on {blue:?}", s.accent_ink);
            let badge = super::super::rows::ink_on(s.badge, s.ink);
            assert!((luma(badge) - luma(s.badge)).abs() > 60.0, "{kind:?}: badge ink {badge:?} on {:?}", s.badge);
            let chip = super::super::rows::ink_on(s.alarm, s.ink);
            assert!((luma(chip) - luma(s.alarm)).abs() > 100.0, "{kind:?}: warning ink {chip:?} on {:?}", s.alarm);
        }
    }

    /// All three sheets draw in all four themes, are not empty, and are written out when `LOOK_GALLERY_DIR` is set.
    #[test]
    fn the_gallery_draws_every_part_in_every_theme() {
        let dir = std::env::var_os("LOOK_GALLERY_DIR").map(std::path::PathBuf::from);
        for kind in ThemeKind::ALL {
            for (name, width, draw) in sheets() {
                let scales: &[f32] = if kind == ThemeKind::Charcoal && dir.is_some() { &[1.0, 2.0] } else { &[1.0] };
                for scale in scales {
                    let image = render(kind, width, *scale, draw);
                    let [w, h] = image.size;
                    assert!(w as f32 >= width * scale - 1.0 && h > 100, "{kind:?} {name}: {w}x{h}");
                    // something is drawn: more than one colour
                    let first = image.pixels.first().copied().unwrap_or_default();
                    assert!(image.pixels.iter().any(|p| *p != first), "{kind:?} {name} is one colour");
                    if let Some(dir) = &dir {
                        let theme = if kind == ThemeKind::Charcoal { String::new() } else { format!("-{}", kind.id()) };
                        let size = if *scale > 1.0 { "-2x" } else { "" };
                        save(dir, &format!("{name}{theme}{size}.png"), &image);
                    }
                }
            }
        }
    }
}
