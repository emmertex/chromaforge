//! Every size, gap and colour of the new look. Charcoal is the approved design, number for number;
//! the other three themes get faces derived from their own tokens with the same rule: light falls
//! from above, so a raised face is light on its top line with a shadow under it, and a sunken face
//! is dark on its top line with a light lip under it.
//!
//! Nothing outside this file types in a number that can be seen.

use std::sync::OnceLock;

use egui::Color32;

use crate::theme::{ThemeKind, Tokens};

const fn grey(v: u8) -> Color32 {
    Color32::from_gray(v)
}
const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}
const NONE: Color32 = Color32::TRANSPARENT;

/// One lit surface: the fill top to bottom, the 1 px outline, the lit line just inside the top
/// edge, the shade line just inside the bottom edge, and the line just below the face (a shadow
/// when raised, a lip when sunken).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub top: Color32,
    pub bottom: Color32,
    pub edge: Color32,
    pub lit: Color32,
    pub shade: Color32,
    pub under: Color32,
}

impl Face {
    const fn raised(top: u8, bottom: u8, edge: u8, lit: u8, under: u8) -> Face {
        Face { top: grey(top), bottom: grey(bottom), edge: grey(edge), lit: grey(lit), shade: NONE, under: grey(under) }
    }
    const fn sunken(top: u8, bottom: u8, edge: u8, lip: u8) -> Face {
        Face { top: grey(top), bottom: grey(bottom), edge: grey(edge), lit: NONE, shade: NONE, under: grey(lip) }
    }
    const fn flat(fill: Color32, edge: Color32) -> Face {
        Face { top: fill, bottom: fill, edge, lit: NONE, shade: NONE, under: NONE }
    }
    pub const fn edged(self, edge: Color32) -> Face {
        Face { edge, ..self }
    }
    /// The same face with every colour passed through `f`.
    fn map(self, f: &impl Fn(Color32) -> Color32) -> Face {
        Face { top: f(self.top), bottom: f(self.bottom), edge: f(self.edge), lit: f(self.lit), shade: f(self.shade), under: f(self.under) }
    }
}

/// What the pointer, the keyboard or the photo is doing to a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Normal,
    Hover,
    Pressed,
    Focused,
    Selected,
    Disabled,
}

impl State {
    pub const ALL: [State; 6] = [State::Normal, State::Hover, State::Pressed, State::Focused, State::Selected, State::Disabled];

    pub fn name(self) -> &'static str {
        match self {
            State::Normal => "Normal",
            State::Hover => "Hover",
            State::Pressed => "Pressed",
            State::Focused => "Focused",
            State::Selected => "Selected",
            State::Disabled => "Disabled",
        }
    }
}

/// One part's face in each [`State`].
#[derive(Clone, Copy, Debug)]
pub struct Faces {
    pub normal: Face,
    pub hover: Face,
    pub pressed: Face,
    pub focused: Face,
    pub selected: Face,
    pub disabled: Face,
}

impl Faces {
    pub fn at(&self, state: State) -> &Face {
        match state {
            State::Normal => &self.normal,
            State::Hover => &self.hover,
            State::Pressed => &self.pressed,
            State::Focused => &self.focused,
            State::Selected => &self.selected,
            State::Disabled => &self.disabled,
        }
    }
    fn map(self, f: &impl Fn(Color32) -> Color32) -> Faces {
        Faces {
            normal: self.normal.map(f),
            hover: self.hover.map(f),
            pressed: self.pressed.map(f),
            focused: self.focused.map(f),
            selected: self.selected.map(f),
            disabled: self.disabled.map(f),
        }
    }
}

/// Sizes in points. `step` is the one spacing unit: every gap is a multiple of it.
#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub step: f32,
    /// The three columns every row shares, and the space round them.
    pub margin: f32,
    pub label_w: f32,
    pub gutter: f32,
    pub control_w: f32,
    pub number_w: f32,
    /// Row heights.
    pub slider_row: f32,
    pub control_h: f32,
    pub header_h: f32,
    pub footer_h: f32,
    pub list_row: f32,
    pub form_row: f32,
    /// A row of tick boxes, and the line of readings under the histogram.
    pub tick_row: f32,
    pub reading_row: f32,
    /// The bottom row's buttons.
    pub footer_key: f32,
    /// Extra space between two groups of sliders, below a group name, and for a section's first name.
    pub divide: f32,
    pub caption: f32,
    pub caption_first: f32,
    pub histogram_h: f32,
    /// Space between a border and the text inside it.
    pub pad: f32,
    pub number_h: f32,
    pub track_h: f32,
    pub tick: f32,
    pub icon: f32,
    pub tool_icon: f32,
    pub switch_w: f32,
    pub switch_h: f32,
    pub radius: u8,
    /// The dark seam above a section header.
    pub seam: f32,
    pub line: f32,
    /// From one line of a paragraph to the next.
    pub leading: f32,
    /// Photos: a mask's thumbnail in a list row, and a thumbnail cell.
    pub thumb_w: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub badge_h: f32,
    pub scroll_w: f32,
    /// The marks' line under a photo in the Library grid, and the border round the active photo.
    pub grid_marks: f32,
    pub border: f32,
    /// A drive or a card in the Import list.
    pub drive_row: f32,
    /// On the photo: a mask pin and a handle.
    pub pin: f32,
    pub handle: f32,
    /// A mark on a thumbnail.
    pub mark: f32,
}

/// The four text sizes.
#[derive(Clone, Copy, Debug)]
pub struct Type {
    pub body: f32,
    pub list: f32,
    pub title: f32,
    pub window: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub name: &'static str,
    /// Dark themes brighten a face towards the pointer; light themes darken it.
    pub dark: bool,
    pub grid: Grid,
    pub text: Type,
    /// The slider handle (Bold wheel): its size at rest.
    pub wheel: [f32; 2],

    pub ink: Color32,
    pub ink_dim: Color32,
    pub ink_off: Color32,
    pub icon: Color32,

    /// The panel, the photo area beside it, and the seam between sections.
    pub panel: Color32,
    pub canvas: Color32,
    pub seam: Color32,
    /// A drawn line, and the light line under it that makes it look cut in.
    pub rule: Color32,
    pub rule_lip: Color32,
    pub accent: Color32,
    pub accent_ink: Color32,
    pub focus: Color32,

    /// Raised: you can press it.
    pub header: Faces,
    pub key: Faces,
    /// A tab on a card: the chosen one has the card's own surface, the others lie behind it.
    pub tab: Faces,
    pub cap: Faces,
    pub cap_rest: f32,
    /// Sunken: you can type in it, or it holds content.
    pub field: Faces,
    pub number: Faces,
    pub well: Face,
    pub tray: Face,
    /// The one key a window starts with Enter.
    pub go: Faces,

    /// A grey track's dark end, middle and light end.
    pub track: [Color32; 3],
    /// How bright a track is along its whole length, and between its default and the handle.
    pub track_rest: f32,
    pub track_lit: f32,
    pub track_lit_colour: f32,
    /// How much the lit span is taller than its track, above and below.
    pub lit_grow: f32,

    /// A row of a list: under the pointer, pressed, and chosen.
    pub row: [Color32; 3],
    /// A thumbnail's cell: plain, under the pointer, selected, active.
    pub cell: [Color32; 4],
    /// A selected thumbnail under the pointer.
    pub cell_over: Color32,
    /// Flag style A: the strip under a pick, under a reject, the ink on a pick, and the shade over a rejected photo.
    pub picked: Color32,
    pub rejected: Color32,
    pub picked_ink: Color32,
    pub reject_shade: Color32,
    /// The border round the active photo.
    pub active: Color32,
    /// Behind a type badge or a count.
    pub badge: Color32,
    /// What went wrong: the outline of its field, and its words.
    pub alarm: Color32,
    pub alarm_ink: Color32,
    /// The scroll bar's lane and its thumb at rest, under the pointer and dragged.
    pub scroll: [Color32; 4],
    /// Floating surfaces.
    pub window: Face,
    pub shadow: Color32,
    pub labels: [Color32; 5],
    /// A thin line on the photo (a mask's outline, a handle): light, with a dark line either side.
    pub guide: Color32,
    pub guide_shade: Color32,
}

const GRID: Grid = Grid {
    step: 4.0,
    margin: 12.0,
    label_w: 70.0,
    gutter: 12.0,
    control_w: 344.0,
    number_w: 44.0,
    slider_row: 21.0,
    control_h: 22.0,
    header_h: 32.0,
    footer_h: 38.0,
    list_row: 20.0,
    form_row: 26.0,
    tick_row: 20.0,
    reading_row: 28.0,
    footer_key: 26.0,
    divide: 12.0,
    caption: 26.0,
    caption_first: 22.0,
    histogram_h: 112.0,
    pad: 8.0,
    number_h: 16.0,
    track_h: 2.0,
    tick: 12.0,
    icon: 14.0,
    tool_icon: 16.0,
    switch_w: 28.0,
    switch_h: 16.0,
    radius: 3,
    seam: 2.0,
    line: 1.0,
    leading: 15.0,
    thumb_w: 24.0,
    cell_w: 160.0,
    cell_h: 148.0,
    badge_h: 14.0,
    scroll_w: 10.0,
    grid_marks: 20.0,
    border: 2.0,
    drive_row: 30.0,
    pin: 18.0,
    handle: 7.0,
    mark: 10.0,
};

const TYPE: Type = Type { body: 10.5, list: 12.0, title: 13.0, window: 15.0 };
const FOCUS: Color32 = rgb(0x4a93f0);
const ACCENT: Color32 = rgb(0x0165dd);

const fn blue(top: u32, bottom: u32, lit: u32) -> Face {
    Face { top: rgb(top), bottom: rgb(bottom), edge: grey(0x14), lit: rgb(lit), shade: NONE, under: grey(0x22) }
}
const GO: Faces = Faces {
    normal: blue(0x2070de, 0x0455bb, 0x5596ec),
    hover: blue(0x2e7eec, 0x1264cc, 0x6ca6f4),
    pressed: Face { lit: NONE, ..blue(0x03408e, 0x0450ac, 0) },
    focused: Face { edge: Color32::WHITE, ..blue(0x2070de, 0x0455bb, 0x5596ec) },
    selected: blue(0x2070de, 0x0455bb, 0x5596ec),
    disabled: Face { top: rgb(0x343c48), bottom: rgb(0x303742), edge: grey(0x22), lit: rgb(0x3c4450), shade: NONE, under: grey(0x2c) },
};

const TAB: Face = Face { top: grey(0x42), bottom: grey(0x34), edge: grey(0x18), lit: grey(0x52), shade: NONE, under: NONE };

/// The approved design, Charcoal.
const CHARCOAL: Style = Style {
    name: "charcoal",
    dark: true,
    grid: GRID,
    text: TYPE,
    wheel: [13.0, 12.0],
    ink: Color32::WHITE,
    ink_dim: grey(0xc8),
    ink_off: grey(0x78),
    icon: grey(0xb4),
    panel: grey(0x32),
    canvas: grey(0x1c),
    seam: grey(0x14),
    rule: grey(0x1b),
    rule_lip: grey(0x3a),
    accent: ACCENT,
    accent_ink: Color32::WHITE,
    focus: FOCUS,
    header: Faces {
        normal: Face::raised(0x49, 0x3a, 0x14, 0x5e, 0x22).edged(NONE),
        hover: Face::raised(0x52, 0x42, 0x14, 0x6a, 0x22).edged(NONE),
        pressed: Face::sunken(0x32, 0x38, 0x14, 0x3c).edged(NONE),
        focused: Face::raised(0x49, 0x3a, 0x14, 0x5e, 0x22).edged(FOCUS),
        selected: Face::raised(0x6c, 0x60, 0x14, 0x84, 0x22).edged(NONE),
        disabled: Face::raised(0x3a, 0x35, 0x1c, 0x42, 0x2a).edged(NONE),
    },
    key: Faces {
        normal: Face::raised(0x50, 0x3e, 0x17, 0x68, 0x22),
        hover: Face::raised(0x5c, 0x4a, 0x17, 0x78, 0x22),
        pressed: Face::sunken(0x2a, 0x32, 0x12, 0x42),
        focused: Face::raised(0x50, 0x3e, 0x17, 0x68, 0x22).edged(FOCUS),
        selected: Face::raised(0x78, 0x66, 0x17, 0x92, 0x22),
        disabled: Face::raised(0x39, 0x35, 0x22, 0x3f, 0x2c),
    },
    tab: Faces {
        normal: TAB,
        hover: Face { top: grey(0x4c), bottom: grey(0x3c), lit: grey(0x60), ..TAB },
        pressed: Face { top: grey(0x2a), bottom: grey(0x30), lit: NONE, ..TAB },
        focused: TAB.edged(FOCUS),
        selected: Face::flat(grey(0x24), grey(0x18)),
        disabled: Face { top: grey(0x36), bottom: grey(0x32), lit: NONE, ..TAB },
    },
    cap: Faces {
        normal: Face::raised(0xc6, 0x7c, 0x10, 0xe2, 0x18),
        hover: Face::raised(0xee, 0xa6, 0x10, 0xff, 0x18),
        pressed: Face::raised(0xff, 0xd0, 0x10, 0xff, 0x18),
        focused: Face::raised(0xee, 0xa6, 0x10, 0xff, 0x18).edged(FOCUS),
        selected: Face::raised(0xc6, 0x7c, 0x10, 0xe2, 0x18),
        disabled: Face::raised(0x58, 0x4a, 0x1c, 0x60, 0x22),
    },
    cap_rest: 0.66,
    field: Faces {
        normal: Face::sunken(0x17, 0x20, 0x10, 0x48),
        hover: Face::sunken(0x1c, 0x26, 0x10, 0x5c),
        pressed: Face::sunken(0x12, 0x18, 0x0c, 0x48),
        focused: Face::sunken(0x10, 0x14, 0x10, 0x48).edged(FOCUS),
        selected: Face::sunken(0x17, 0x20, 0x10, 0x48),
        disabled: Face::sunken(0x2a, 0x2c, 0x22, 0x38),
    },
    number: Faces {
        normal: Face::sunken(0x17, 0x1e, 0x10, 0x3c),
        hover: Face::sunken(0x22, 0x2c, 0x10, 0x58),
        pressed: Face::sunken(0x30, 0x3a, 0x10, 0x60),
        focused: Face::sunken(0x0e, 0x12, 0x10, 0x3c).edged(FOCUS),
        selected: Face::sunken(0x17, 0x1e, 0x10, 0x3c),
        disabled: Face::sunken(0x24, 0x26, 0x1e, 0x2e),
    },
    well: Face::sunken(0x06, 0x0d, 0x04, 0x4a),
    tray: Face::sunken(0x24, 0x29, 0x18, 0x40),
    go: GO,
    track: [grey(0x48), grey(0x5a), grey(0x8c)],
    track_rest: 0.82,
    track_lit: 1.7,
    track_lit_colour: 1.4,
    lit_grow: 1.0,
    row: [grey(0x36), grey(0x1c), grey(0x5c)],
    cell: [grey(0x28), grey(0x3a), grey(0x50), grey(0x76)],
    cell_over: grey(0x5c),
    picked: grey(0xc4),
    rejected: grey(0x0c),
    picked_ink: grey(0x14),
    reject_shade: Color32::from_black_alpha(110),
    active: Color32::WHITE,
    badge: grey(0x18),
    alarm: rgb(0xd24c4c),
    alarm_ink: rgb(0xffa098),
    scroll: [grey(0x1a), grey(0x56), grey(0x6c), grey(0x88)],
    window: Face::raised(0x36, 0x30, 0x10, 0x50, 0x10),
    shadow: Color32::from_black_alpha(0x78),
    labels: [rgb(0xc04545), rgb(0xc8a038), rgb(0x4e9a50), rgb(0x4678c4), rgb(0x8c5cb8)],
    guide: Color32::WHITE,
    guide_shade: Color32::from_black_alpha(0x90),
};

/// The look's style for a theme: built once, shared for the life of the app.
pub fn of(kind: ThemeKind) -> &'static Style {
    static STYLES: OnceLock<[Style; 4]> = OnceLock::new();
    let all = STYLES.get_or_init(|| ThemeKind::ALL.map(|k| Style::for_theme(k, &Tokens::for_kind(k))));
    let i = ThemeKind::ALL.iter().position(|k| *k == kind).unwrap_or(0);
    all.get(i).unwrap_or(&CHARCOAL)
}

/// `a` towards `b` by `t`, in gamma space as egui blends.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

impl Style {
    /// The approved design.
    pub const fn charcoal() -> &'static Style {
        &CHARCOAL
    }

    /// The style of a theme from its tokens. Charcoal is the design itself.
    pub fn for_theme(kind: ThemeKind, t: &Tokens) -> Style {
        match kind {
            ThemeKind::Charcoal => CHARCOAL,
            ThemeKind::Midnight => CHARCOAL.darker_by(t),
            ThemeKind::Silver | ThemeKind::Paper => CHARCOAL.light(kind, t),
        }
    }

    /// A dark theme: the design's own greys, scaled so its panel is the theme's chrome. The ladder from
    /// canvas to light line keeps its order, so raised and sunken stay raised and sunken.
    fn darker_by(self, t: &Tokens) -> Style {
        let ratio = |theme: u8, base: u8| f32::from(theme) / f32::from(base.max(1));
        let (rr, rg, rb) = (ratio(t.chrome.r(), self.panel.r()), ratio(t.chrome.g(), self.panel.g()), ratio(t.chrome.b(), self.panel.b()));
        // dark greys scale; light ones (ink, icons, the handle) stay as they are
        let f = move |c: Color32| {
            if c.a() == 0 {
                return c;
            }
            let part = |v: u8, r: f32| {
                let k = ((f32::from(v) - 80.0) / 112.0).clamp(0.0, 1.0);
                (f32::from(v) * (r + (1.0 - r) * k)).clamp(0.0, 255.0).round() as u8
            };
            let same = c.r() == c.g() && c.g() == c.b();
            if same { Color32::from_rgba_premultiplied(part(c.r(), rr), part(c.g(), rg), part(c.b(), rb), c.a()) } else { c }
        };
        let mut s = self.recoloured(&f);
        s.name = "midnight";
        s.panel = t.chrome;
        s.canvas = t.canvas;
        s.seam = f(self.seam);
        s.ink = t.text_label;
        s.ink_dim = t.text_dim;
        s.ink_off = t.text_disabled;
        s.icon = t.icon;
        s.accent = t.accent;
        s
    }

    fn recoloured(self, f: &impl Fn(Color32) -> Color32) -> Style {
        Style {
            seam: f(self.seam),
            rule: f(self.rule),
            rule_lip: f(self.rule_lip),
            header: self.header.map(f),
            key: self.key.map(f),
            tab: self.tab.map(f),
            cap: self.cap.map(f),
            field: self.field.map(f),
            number: self.number.map(f),
            well: self.well.map(f),
            tray: self.tray.map(f),
            track: self.track.map(f),
            row: self.row.map(f),
            cell: self.cell.map(f),
            cell_over: f(self.cell_over),
            rejected: f(self.rejected),
            badge: f(self.badge),
            scroll: self.scroll.map(f),
            window: self.window.map(f),
            ..self
        }
    }

    /// A light theme. The same parts and the same light, built from the theme's panel: a raised face is
    /// lighter on top and darker below, a sunken one darker on top with a light lip under it. Chosen and
    /// pressed faces are pushed in (darker), as a key that stays down.
    fn light(self, kind: ThemeKind, t: &Tokens) -> Style {
        let (w, k, p) = (Color32::WHITE, Color32::BLACK, t.chrome);
        let paper = kind == ThemeKind::Paper;
        let raised = |lift: f32, drop: f32, edge: f32, shadow: f32| Face {
            top: mix(p, w, lift),
            bottom: mix(p, k, drop),
            edge: mix(p, k, edge),
            lit: mix(p, w, (lift + 0.25).min(1.0)),
            shade: NONE,
            under: mix(p, k, shadow),
        };
        let sunken = |top: f32, bottom: f32, edge: f32, lip: f32| Face {
            top: mix(p, k, top),
            bottom: mix(p, k, bottom),
            edge: mix(p, k, edge),
            lit: NONE,
            shade: NONE,
            under: mix(p, w, lip),
        };
        let field = |top: f32, bottom: f32, edge: f32| Face {
            top: mix(t.field, k, top),
            bottom: mix(t.field, k, bottom),
            edge: mix(p, k, edge),
            lit: NONE,
            shade: NONE,
            under: mix(p, w, 0.8),
        };
        let bar = |lift: f32, drop: f32| Face {
            top: mix(p, w, lift),
            bottom: mix(p, k, drop),
            edge: NONE,
            lit: mix(p, w, 0.8),
            shade: NONE,
            under: mix(p, k, 0.2),
        };
        let focus = FOCUS;
        let key = Faces {
            normal: raised(0.7, 0.05, 0.38, 0.14),
            hover: raised(0.95, 0.01, 0.42, 0.18),
            pressed: sunken(0.2, 0.1, 0.45, 0.6),
            focused: raised(0.7, 0.05, 0.38, 0.14).edged(focus),
            selected: sunken(0.26, 0.15, 0.45, 0.5),
            disabled: Face { top: mix(p, w, 0.3), bottom: mix(p, w, 0.12), edge: mix(p, k, 0.12), lit: NONE, shade: NONE, under: NONE },
        };
        let tab_base = Face { top: mix(p, k, 0.08), bottom: mix(p, k, 0.14), edge: mix(p, k, 0.3), lit: mix(p, w, 0.4), shade: NONE, under: NONE };
        let tray = Face {
            top: mix(p, k, if paper { 0.06 } else { 0.1 }),
            bottom: mix(p, k, 0.04),
            edge: mix(p, k, 0.22),
            lit: NONE,
            shade: NONE,
            under: mix(p, w, 0.8),
        };
        let number = |top: f32, edge: f32| Face {
            top: mix(t.field, k, top),
            bottom: t.field,
            edge: mix(p, k, edge),
            lit: NONE,
            shade: NONE,
            under: mix(p, w, 0.8),
        };
        let dark_cap = |top: u8, bottom: u8| Face::raised(top, bottom, 0x30, top.saturating_add(0x18), 0x90);
        Style {
            name: if paper { "paper" } else { "silver" },
            dark: false,
            ink: t.text_label,
            ink_dim: t.text_dim,
            ink_off: t.text_disabled,
            icon: t.icon,
            panel: p,
            canvas: t.canvas,
            seam: mix(p, k, 0.38),
            rule: mix(p, k, 0.22),
            rule_lip: mix(p, w, 0.8),
            accent: t.accent,
            header: Faces {
                normal: bar(0.35, 0.07),
                hover: bar(0.55, 0.04),
                pressed: Face { top: mix(p, k, 0.14), bottom: mix(p, k, 0.08), edge: NONE, lit: NONE, shade: NONE, under: mix(p, w, 0.4) },
                focused: Face { edge: focus, ..bar(0.35, 0.07) },
                selected: bar(0.1, 0.18),
                disabled: bar(0.2, 0.04),
            },
            key,
            tab: Faces {
                normal: tab_base,
                hover: Face { top: mix(p, k, 0.04), bottom: mix(p, k, 0.1), ..tab_base },
                pressed: Face { top: mix(p, k, 0.2), bottom: mix(p, k, 0.16), lit: NONE, ..tab_base },
                focused: tab_base.edged(focus),
                selected: Face { top: tray.top, bottom: tray.top, edge: tray.edge, lit: NONE, shade: NONE, under: NONE },
                disabled: Face { top: mix(p, k, 0.04), bottom: mix(p, k, 0.04), lit: NONE, ..tab_base },
            },
            cap: Faces {
                normal: dark_cap(0x7c, 0x5a),
                hover: dark_cap(0x5e, 0x40),
                pressed: dark_cap(0x38, 0x24),
                focused: dark_cap(0x5e, 0x40).edged(focus),
                selected: dark_cap(0x7c, 0x5a),
                disabled: Face::raised(0xb8, 0xaa, 0x98, 0xc4, 0xb0),
            },
            cap_rest: 1.0,
            field: Faces {
                normal: field(0.06, 0.0, 0.4),
                hover: field(0.09, 0.0, 0.5),
                pressed: field(0.14, 0.04, 0.5),
                focused: field(0.06, 0.0, 0.4).edged(focus),
                selected: field(0.06, 0.0, 0.4),
                disabled: Face { top: mix(p, k, 0.04), bottom: mix(p, k, 0.04), edge: mix(p, k, 0.14), lit: NONE, shade: NONE, under: NONE },
            },
            number: Faces {
                normal: number(0.06, 0.38),
                hover: number(0.1, 0.5),
                pressed: number(0.18, 0.5),
                focused: number(0.06, 0.38).edged(focus),
                selected: number(0.06, 0.38),
                disabled: Face { top: mix(p, k, 0.04), bottom: mix(p, k, 0.04), edge: mix(p, k, 0.12), lit: NONE, shade: NONE, under: NONE },
            },
            // photos stay on a dark ground whatever the theme
            well: CHARCOAL.well,
            tray,
            go: Faces {
                disabled: Face { top: mix(p, k, 0.1), bottom: mix(p, k, 0.12), edge: mix(p, k, 0.2), lit: NONE, shade: NONE, under: NONE },
                ..GO
            },
            track: [mix(p, k, 0.3), mix(p, k, 0.22), mix(p, k, 0.1)],
            track_rest: 1.0,
            track_lit: 0.45,
            track_lit_colour: 0.7,
            row: [mix(p, k, 0.07), mix(p, k, 0.12), mix(p, k, 0.2)],
            cell: [mix(p, k, 0.05), mix(p, k, 0.1), mix(p, k, 0.18), mix(p, k, 0.3)],
            cell_over: mix(p, k, 0.24),
            badge: mix(p, k, 0.55),
            scroll: [mix(p, k, 0.08), mix(p, k, 0.3), mix(p, k, 0.42), mix(p, k, 0.55)],
            window: raised(0.5, 0.04, 0.4, 0.3),
            shadow: Color32::from_black_alpha(0x40),
            ..self
        }
    }

    /// Where the columns of a panel `width` points wide fall: the label column keeps its width, the
    /// number box keeps its width, and the track takes what is left.
    pub fn cols(&self, width: f32) -> Cols {
        self.cols_with(width, self.grid.label_w)
    }

    /// [`Self::cols`] with a label column of `label_w` (a panel whose names are shorter, or longer).
    pub fn cols_with(&self, width: f32, label_w: f32) -> Cols {
        let g = &self.grid;
        let control_x = g.margin + label_w + g.gutter;
        let control_w = (width - control_x - g.margin).max(g.number_w + 2.0 * g.gutter);
        Cols {
            margin: g.margin,
            label_w,
            gutter: g.gutter,
            control_x,
            control_w,
            number_w: g.number_w,
            track_w: control_w - g.number_w - g.gutter,
            width,
        }
    }
}

/// The columns of one panel width, from [`Style::cols`]. Offsets are from the panel's left edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cols {
    pub margin: f32,
    pub label_w: f32,
    pub gutter: f32,
    /// Where the control column starts, and how wide it is (track, gutter, number).
    pub control_x: f32,
    pub control_w: f32,
    pub number_w: f32,
    pub track_w: f32,
    pub width: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At the picture's width the columns are the kit's: label 70, control 344, track 288.
    #[test]
    fn columns_at_450_are_the_pictures() {
        let c = Style::charcoal().cols(450.0);
        assert_eq!((c.control_x, c.control_w, c.track_w), (94.0, 344.0, 288.0));
    }

    /// From the narrowest to the widest right panel the track stays a track.
    #[test]
    fn columns_fit_every_panel_width() {
        for w in [250.0, 318.0, 450.0, 520.0] {
            let c = Style::charcoal().cols(w);
            assert!(c.track_w >= 40.0, "{w}: {c:?}");
            assert!(c.control_x + c.control_w <= w - c.margin + 0.001, "{w}: {c:?}");
        }
    }

    /// Light falls from above in every theme: a raised key is lighter on its top line than under it,
    /// a sunken field is darker on its top than at its foot.
    #[test]
    fn light_falls_from_above_in_every_theme() {
        let lum = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
        for kind in ThemeKind::ALL {
            let s = of(kind);
            assert!(lum(s.key.normal.top) > lum(s.key.normal.bottom), "{kind:?} key");
            assert!(lum(s.key.normal.lit) >= lum(s.key.normal.top), "{kind:?} key lit");
            assert!(lum(s.field.normal.top) <= lum(s.field.normal.bottom), "{kind:?} field");
        }
    }

    /// Text on every face reads: ink against the key's face is at least 4.5:1 in every theme.
    #[test]
    fn ink_reads_on_every_face() {
        use crate::button::contrast;
        for kind in ThemeKind::ALL {
            let s = of(kind);
            for (name, face) in
                [("key", s.key.normal), ("hover", s.key.hover), ("field", s.field.normal), ("header", s.header.normal), ("tray", s.tray)]
            {
                for fill in [face.top, face.bottom] {
                    assert!(contrast(s.ink, fill) >= 4.5, "{kind:?} {name}: {:?} on {fill:?}", s.ink);
                }
            }
        }
    }
}
