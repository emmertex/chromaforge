//! How the app's dialogs get their size (`docs/dialog-windows.md`).
//!
//! egui sizes a window from its content of the frame before and lays the content out in that size, so a row a few
//! points wider than its room widens the window with every frame. Here the width goes one way only: it is measured
//! once when the window opens, held while it is open, and the content is laid out in it and can't change it. It is
//! measured again when something the layout depends on changes ([`Key`]).
//!
//! Each window has one of three behaviours ([`Keeps`]), usually the one that goes with what it holds ([`Kind`]). It
//! decides whether the user can drag the window's sides, and how long the size and the place they give it are kept
//! (`window_memory` has them).

use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;

use egui::{Context, Id, InnerResponse, Pos2, Rect, Ui, UiBuilder, Vec2, vec2};

use crate::dialog_frame::SCREEN_MARGIN;
use crate::window_memory::{Keeps, Key as Kept, give, given};

/// The width of a window that asks for none that can be used (egui's own default).
const FALLBACK_W: f32 = 340.0;
/// On a screen too narrow for the margins the window may take this much of it.
const NARROW_W: f32 = 240.0;
/// The height the content is offered. It takes what it needs, so the height follows the content both ways; were it
/// offered the window's own, a row of keys centred in its room would keep all of it (egui opens a window 400 tall).
const ROOM_H: f32 = 32.0;
/// The least height offered to content whose lists take what the window has left.
const LISTS_H: f32 = 360.0;
/// On a screen too short for the margins the window may take this much of it.
const SHORT_H: f32 = 160.0;
/// An overshoot too small to see.
const SLACK: f32 = 0.5;
/// The pass (counted from 0) whose content is measured: the first lays out what remembers its size (grids, the
/// dialog's scrolling body) without knowing it.
const MEASURED_PASS: u8 = 1;

/// What a dialog's layout depends on: its width is measured again when any of it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    page: u64,
    text: crate::theme::UiFontSize,
    language: crate::i18n::Locale,
    zoom: u32,
    screen: [i32; 2],
    look: bool,
}

/// A window's width while it is open.
#[derive(Clone, Copy, Debug)]
struct Held {
    key: Key,
    width: f32,
    /// The width the window asked for, and the one its content turned out to need (the screen may allow less).
    asked: f32,
    wanted: f32,
    /// How far its content ran past its width when it was widened for that. A row that overshoots any width it is given
    /// does so again in the new one, which is no reason to widen it again.
    answered: f32,
    /// The height it is drawn at, once known, when its sides can be dragged, and how much of that is the frame's.
    height: Option<f32>,
    chrome: f32,
    /// Passes drawn with this key.
    passes: u8,
    /// The pass it was last drawn in: a window not drawn in the pass before has been closed since.
    last: u64,
}

/// What a window holds, which gives it its usual behaviour (docs/dialog-windows.md has the rule).
/// `windows.json` lists each window's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An answer or a confirmation: as large as its text and keys, and no more. Always [`Keeps::Fixed`].
    Question,
    /// Fields and settings.
    Form,
    /// A list, a grid, a preview or an editor.
    Content,
    /// A tool beside the photo, not a dialog: it says for itself which of its sides can be dragged, and where it opens.
    Palette,
}

impl Kind {
    /// The behaviour of a window that names none.
    pub fn usual(self) -> Keeps {
        match self {
            Self::Question => Keeps::Fixed,
            Self::Form | Self::Content | Self::Palette => Keeps::UntilQuit,
        }
    }
}

/// The smallest the user can make a window that names no smallest size of its own.
pub const MIN_SIZE: Vec2 = vec2(280.0, 160.0);

/// Gives a window a size that is held ([`HeldWindow`]).
pub trait HoldWidth<'open> {
    /// The window, with the egui id `id`, opening `width` points wide (frame included), or as much wider as its content
    /// needs, within the screen. `None`: its size is not held, as a phone's sheet or a palette with its own.
    fn held(self, kind: Kind, id: Id, width: impl Into<Option<f32>>) -> HeldWindow<'open>;
}

impl<'open> HoldWidth<'open> for egui::Window<'open> {
    fn held(self, kind: Kind, id: Id, width: impl Into<Option<f32>>) -> HeldWindow<'open> {
        HeldWindow {
            window: self.id(id),
            kind,
            id,
            width: width.into(),
            page: 0,
            lists: false,
            opens: None,
            min: MIN_SIZE,
            sizes: id,
            keeps: kind.usual(),
            name: String::new(),
            bounds: None,
            aside: 0.0,
        }
    }
}

/// A window whose size is measured when it opens and held while it is open, until the user drags one of its sides.
pub struct HeldWindow<'open> {
    window: egui::Window<'open>,
    kind: Kind,
    id: Id,
    width: Option<f32>,
    page: u64,
    lists: bool,
    opens: Option<Vec2>,
    min: Vec2,
    sizes: Id,
    keeps: Keeps,
    name: String,
    bounds: Option<Bounds>,
    aside: f32,
}

/// The widths and the heights a palette can have (`None`: its height follows its content).
struct Bounds {
    widths: RangeInclusive<f32>,
    heights: Option<RangeInclusive<f32>>,
}

impl<'open> HeldWindow<'open> {
    /// Which of the window's pages (steps, questions) is shown: each is measured on its own.
    pub fn page(mut self, page: impl Hash) -> Self {
        let mut h = std::hash::DefaultHasher::new();
        page.hash(&mut h);
        self.page = h.finish();
        self
    }

    /// Its content has lists that take the height the window has left: they are offered that, not [`ROOM_H`].
    pub fn with_lists(mut self) -> Self {
        self.lists = true;
        self
    }

    /// It opens at this size, both ways, instead of measuring its content, which fills it; the user can make it as small
    /// as `min`. (Sizes are the window's own, frame included.)
    pub fn sized(mut self, opens: Vec2, min: Vec2) -> Self {
        self.width = Some(opens.x);
        self.opens = Some(opens);
        self.min = min;
        self
    }

    /// One window that shows several dialogs: the size the user gives each is its own.
    pub fn size_of(mut self, dialog: impl Hash + std::fmt::Debug) -> Self {
        self.sizes = self.id.with(dialog);
        self
    }

    /// How long it keeps the size and the place the user gives it, when that isn't what is usual for its kind (a question
    /// stays [`Keeps::Fixed`]). `name`: what they are saved under; it is the window's for good.
    pub fn keeps(mut self, keeps: Keeps, name: impl Into<String>) -> Self {
        if self.kind != Kind::Question {
            self.keeps = keeps;
            self.name = name.into();
        }
        self
    }

    /// A palette with no width held: the widths, and the heights unless its content decides them, the user can give it.
    pub fn between(mut self, widths: RangeInclusive<f32>, heights: Option<RangeInclusive<f32>>) -> Self {
        self.window = self.window.min_width(*widths.start()).max_width(*widths.end());
        if let Some(h) = &heights {
            self.window = self.window.min_height(*h.start()).max_height(*h.end());
        }
        self.bounds = Some(Bounds { widths, heights });
        self
    }

    /// A phone's sheet: `width` wide, fixed to the bottom of the screen, moved by `offset`.
    pub fn sheet(mut self, width: f32, offset: Vec2) -> Self {
        self.window = self.window.default_width(width).min_width(width).max_width(width).anchor(egui::Align2::CENTER_BOTTOM, offset);
        self
    }

    /// It opens this far to the right of the middle (a phone's cutout takes one side of the screen).
    pub fn aside(mut self, x: f32) -> Self {
        self.aside = x;
        self
    }

    pub fn show<R>(self, ctx: &Context, add: impl FnOnce(&mut Ui) -> R) -> Option<InnerResponse<Option<R>>> {
        let Self { window, kind, id, width, page, lists, opens, min, sizes, keeps, name, bounds, aside } = self;
        let left = match keeps {
            Keeps::AcrossRestarts => Kept::Saved(name),
            Keeps::Fixed | Keeps::UntilQuit => Kept::Run(sizes),
        };
        let resizable = matches!(kind, Kind::Form | Kind::Content) && keeps != Keeps::Fixed;
        // (another of the dialogs that share the window is opened as another page is)
        let page_shown = page ^ sizes.value();
        // (egui places a palette, and keeps where it is and how large by its id: another one starts afresh)
        let (window, id) = match crate::window_memory::resets(ctx) {
            n if n > 0 && kind == Kind::Palette => (window.id(id.with(("reset", n))), id.with(("reset", n))),
            _ => (window, id),
        };
        // (below the title bar: opened, moved and sized)
        let usable = crate::dialog_frame::usable_rect(ctx);
        let window = window.constrain_to(usable);
        let Some(asked) = width else {
            crate::dialog_frame::set_fills(ctx, id, false);
            let shown =
                if kind == Kind::Palette { show_palette(window, ctx, id, &left, bounds, add) } else { window.resizable(false).show(ctx, add) };
            #[cfg(test)]
            note(ctx, id, kind, None, None);
            return shown;
        };
        // (egui overrules the place of a window that is dragged by its title bar only, as one with a title bar is)
        let window = if kind == Kind::Palette { window } else { window.drag_area(egui::WindowDrag::Anywhere) };
        let screen = ctx.content_rect().size();
        let max = largest(ctx);
        // (never so short that the keys at its foot are out of it)
        let min = vec2(min.x, min.y.max(crate::dialog_frame::least_height(ctx, id))).min(max);
        let dragged = resizable && side_dragged(ctx, id);
        let user = given(ctx, &left).size;
        let middle = usable.center() + vec2(aside, 0.0);
        if dragged || (resizable && (user.is_some() || opens.is_some())) {
            // (clamped each time it is used and kept as the user left it, so it is back once the screen allows)
            let size = user.or(opens).unwrap_or(max).max(min).min(max);
            // (while a side is dragged egui moves the corner itself)
            let window = if dragged { window } else { place(window, ctx, id, &left, (keeps, page_shown), middle, Some(size)) };
            let shown = show_filled(window, ctx, id, kind, Sizes { size, min, max, user, key: &left, dragged }, asked, add);
            note_place(ctx, id, &left, dragged);
            return shown;
        }
        crate::dialog_frame::set_fills(ctx, id, false);
        let key = Key {
            page,
            text: crate::theme::ui_font_size(ctx),
            language: crate::i18n::language(),
            zoom: ctx.pixels_per_point().to_bits(),
            // (a size that is no number is 0, a huge one the largest: `as` saturates)
            screen: [screen.x.round() as i32, screen.y.round() as i32],
            look: crate::look::active(ctx),
        };
        let room = max.x;
        let at = id.with("held-width");
        let now = ctx.cumulative_pass_nr();
        let open = ctx.data(|d| d.get_temp::<Held>(at)).filter(|h| now <= h.last.saturating_add(1));
        // (while the app's window is resized it stays as wide as its content is known to need, else it would draw the
        // width it asks for, too narrow, at every step)
        let resized = |h: &Held| h.asked == asked && h.key == Key { screen: h.key.screen, ..key };
        let mut held = match open {
            Some(h) if h.key == key => h,
            Some(h) if resized(&h) => Held { key, width: within(h.wanted, room), passes: 0, height: None, ..h },
            _ => Held { key, width: within(asked, room), asked, wanted: asked, answered: SLACK, passes: 0, height: None, chrome: 0.0, last: now },
        };
        let width = held.width;
        let window = if kind == Kind::Palette {
            place_palette(window, ctx, id, &left, false)
        } else {
            place(window, ctx, id, &left, (keeps, page_shown), middle, None)
        };
        let (mut over, mut took_h) = (0.0, 0.0);
        let window = window.default_width(width).min_width(width).max_width(width);
        // (egui gives a window whose sides can be dragged the largest height its content ever had: it is told the height)
        let window = match held.height.filter(|_| resizable) {
            Some(h) => window.resizable(true).min_height(h).max_height(h),
            None => window.resizable(false),
        };
        let shown = window.show(ctx, |ui| {
            // the content gets a region of its own: what it takes beyond the width can't reach the window's size
            let room_h = match lists {
                true if resizable => ui.available_height().max(LISTS_H.min(max.y)),
                true => ui.available_height(),
                false => ROOM_H,
            };
            let given = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), room_h));
            let mut content = ui.new_child(UiBuilder::new().max_rect(given));
            let out = add(&mut content);
            let took = content.min_rect();
            over = took.right() - given.right();
            took_h = took.height();
            ui.advance_cursor_after_rect(Rect::from_min_size(given.min, vec2(given.width(), took_h)));
            out
        });
        if held.passes == MEASURED_PASS && over > held.answered {
            // (on a narrow screen the width is less than what it is known to want)
            held.wanted = held.wanted.max((width + over).ceil());
            held.answered = over + SLACK;
            held.width = within(held.wanted, room);
            // (egui allows one extra pass a frame, taken by now when the window has just opened: then the next frame)
            ctx.request_discard("dialog width measured");
            ctx.request_repaint();
        }
        if held.passes == MEASURED_PASS + 1 && width >= within(held.wanted, f32::INFINITY) {
            // what it still runs past the width it wanted
            held.answered = over.max(0.0) + SLACK;
        }
        if held.passes == 0 {
            // (egui may draw the measured pass in this same frame, so the first isn't seen)
            ctx.request_discard("dialog width not measured yet");
        }
        if let Some(w) = shown.as_ref().filter(|_| resizable && held.passes >= MEASURED_PASS) {
            let size = w.response.rect.size();
            match held.height {
                None => (held.chrome, held.height) = (size.y - took_h, Some(size.y)),
                Some(h) if (took_h + held.chrome - h).abs() > SLACK => {
                    held.height = Some(took_h + held.chrome);
                    ctx.request_discard("dialog height changed");
                    ctx.request_repaint();
                }
                Some(_) => {}
            }
            ctx.data_mut(|d| d.insert_temp(id.with(OPENED), size));
        }
        note_place(ctx, id, &left, dragged);
        held.passes = held.passes.saturating_add(1);
        held.last = now;
        ctx.data_mut(|d| d.insert_temp(at, held));
        #[cfg(test)]
        note(ctx, id, kind, Some(over), Some(asked));
        shown
    }
}

/// The size of a window whose content fills it, and what the user can make of it.
struct Sizes<'k> {
    size: Vec2,
    min: Vec2,
    max: Vec2,
    /// The size the user gave it, as they left it.
    user: Option<Vec2>,
    /// Where that is remembered.
    key: &'k Kept,
    /// The user is dragging one of its sides.
    dragged: bool,
}

/// Shows a window at the size the user gave it, or the one it opens at: its content is laid out in that and can't change it.
fn show_filled<'open, R>(
    window: egui::Window<'open>,
    ctx: &Context,
    id: Id,
    kind: Kind,
    sizes: Sizes<'_>,
    asked: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<Option<R>>> {
    let Sizes { size, min, max, user, key, dragged } = sizes;
    crate::dialog_frame::set_fills(ctx, id, true);
    let window = window.resizable(true);
    // (only while a side is dragged does egui decide the size)
    let window = if dragged { window.min_size(min).max_size(max) } else { window.default_size(size).min_size(size).max_size(size) };
    let mut sizing = false;
    let shown = window.show(ctx, |ui| {
        // (when a drag starts egui lays the content out once, unseen, as narrow as it goes: the least width it can have)
        sizing = ui.is_sizing_pass();
        let given = Rect::from_min_size(ui.cursor().min, ui.available_size().max(Vec2::ZERO));
        let mut content = ui.new_child(UiBuilder::new().max_rect(given));
        let out = add(&mut content);
        let w = if sizing { content.min_rect().width() } else { given.width() };
        ui.advance_cursor_after_rect(Rect::from_min_size(given.min, vec2(w, given.height())));
        out
    });
    if let Some(w) = shown.as_ref().filter(|_| !sizing) {
        let now = w.response.rect.size();
        crate::dialog_frame::note_least_height(ctx, id, now.y);
        note_size(ctx, id, key, now, user, dragged);
    }
    #[cfg(test)]
    note(ctx, id, kind, None, Some(asked));
    #[cfg(not(test))]
    let _ = (kind, asked);
    shown
}

/// Shows a palette egui sizes, within its `bounds`: where the user left it, and as large.
fn show_palette<R>(
    window: egui::Window<'_>,
    ctx: &Context,
    id: Id,
    key: &Kept,
    bounds: Option<Bounds>,
    add: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<Option<R>>> {
    let dragged = side_dragged(ctx, id);
    let user = given(ctx, key).size;
    let mut window = place_palette(window, ctx, id, key, dragged);
    if let Some((b, size)) = bounds.as_ref().zip(user).filter(|_| !dragged) {
        // (held to the screen each time, and kept as the user left it)
        let w = size.x.min(*b.widths.end()).max(*b.widths.start());
        window = window.default_width(w).min_width(w).max_width(w);
        if let Some(heights) = &b.heights {
            let h = size.y.min(*heights.end()).max(*heights.start());
            window = window.default_height(h).min_height(h).max_height(h);
        }
    }
    let mut room = None;
    let shown = window.show(ctx, |ui| {
        room = (!ui.is_sizing_pass()).then_some(ui.max_rect());
        add(ui)
    });
    if let Some((w, room)) = shown.as_ref().zip(room).filter(|_| bounds.is_some()) {
        // (it is only as tall as its content: what the user gave it is the room it has, with the frame below)
        let rect = w.response.rect;
        let now = vec2(rect.width(), room.bottom() - rect.top() + (rect.right() - room.right()));
        note_size(ctx, id, key, now, user, dragged);
    }
    note_place(ctx, id, key, dragged);
    shown
}

/// Puts a palette where the user left it. (Until they move it, it is where its tool or egui puts it.)
fn place_palette<'open>(window: egui::Window<'open>, ctx: &Context, id: Id, key: &Kept, side: bool) -> egui::Window<'open> {
    let Some(at) = given(ctx, key).at.filter(|p| p.is_finite() && !side && !move_dragged(ctx, id)) else { return window };
    let usable = crate::dialog_frame::usable_rect(ctx);
    let was = ctx.memory(|m| m.area_rect(id));
    let size = was.map(|r| r.size()).unwrap_or_default();
    let at = at.min(usable.max - size).max(usable.min);
    if was.is_some_and(|r| r.min.distance(at) <= 1.0) {
        return window;
    }
    // (egui overrules the place of a window that is dragged by its title bar only, which one with a title bar is)
    window.drag_area(egui::WindowDrag::Anywhere).current_pos(at)
}

/// Remembers the size `now` of a window while the user drags one of its sides. `user`: the size they gave it before.
fn note_size(ctx: &Context, id: Id, key: &Kept, now: Vec2, user: Option<Vec2>, dragged: bool) {
    if !dragged {
        ctx.data_mut(|d| d.insert_temp(id.with(OPENED), now));
        return;
    }
    // (a press on a side that moves nothing gives no size, and a side that isn't moved keeps the one it had, which a
    // small screen may be cutting)
    let before = ctx.data(|d| d.get_temp::<Vec2>(id.with(OPENED))).unwrap_or(now);
    let moved = [(now.x - before.x).abs() > SLACK, (now.y - before.y).abs() > SLACK];
    if moved[0] || moved[1] {
        let left = user.unwrap_or(now);
        let size = vec2(if moved[0] { now.x } else { left.x }, if moved[1] { now.y } else { left.y });
        // (once moved, a side stays the user's, back where it was as well)
        let before = vec2(if moved[0] { f32::INFINITY } else { before.x }, if moved[1] { f32::INFINITY } else { before.y });
        give(ctx, key, |g| g.size = Some(size));
        ctx.data_mut(|d| d.insert_temp(id.with(OPENED), before));
    }
}

/// What is going on with a window's place while it is open.
#[derive(Clone, Copy, Default)]
struct Place {
    /// The user is moving it, or one of its sides.
    moving: bool,
    /// Which of its pages it shows.
    page: u64,
    /// The pass it was last drawn in.
    last: u64,
}

/// Puts a window where the user left it, or in the `middle`. A fixed one is only left where it is while it is open, and
/// the next thing it asks (another `page`) is in the middle again. `size`: its size, when it is known before it is drawn.
fn place<'open>(
    window: egui::Window<'open>,
    ctx: &Context,
    id: Id,
    key: &Kept,
    (keeps, page): (Keeps, u64),
    middle: Pos2,
    size: Option<Vec2>,
) -> egui::Window<'open> {
    let mut now = ctx.data(|d| d.get_temp::<Place>(id.with(PLACE))).unwrap_or_default();
    let opened = ctx.cumulative_pass_nr() > now.last.saturating_add(1);
    if opened || now.page != page {
        now.moving &= !opened;
        now.page = page;
        if keeps == Keeps::Fixed {
            give(ctx, key, |g| g.at = None);
        }
        ctx.data_mut(|d| d.insert_temp(id.with(PLACE), now));
    }
    // (kept as the user left it: the window is held inside the screen each time it is drawn)
    // (`Rect::clamp` panics on a screen turned inside out, as insets larger than it make it)
    let usable = crate::dialog_frame::usable_rect(ctx);
    let left = given(ctx, key).at.filter(|p| p.is_finite());
    window.current_pos(left.map(|p| p.min(usable.max).max(usable.min)).unwrap_or_else(|| {
        let size = size.or_else(|| ctx.memory(|m| m.area_rect(id)).map(|r| r.size())).unwrap_or_default();
        middle - size / 2.0
    }))
}

/// Keeps where the user has moved the window to. `side`: one of its sides is being dragged.
fn note_place(ctx: &Context, id: Id, key: &Kept, side: bool) {
    let Some(rect) = ctx.memory(|m| m.area_rect(id)) else { return };
    let grabbed = side || move_dragged(ctx, id);
    // (a press that moves nothing leaves the window where it is, and in the middle)
    let far = ctx.input(|i| i.pointer.press_origin().zip(i.pointer.latest_pos()).is_some_and(|(from, to)| from.distance(to) > SLACK));
    let last = ctx.cumulative_pass_nr();
    let moving = ctx.data_mut(|d| {
        let p: &mut Place = d.get_temp_mut_or_default(id.with(PLACE));
        // (a side's last step comes in the pass after the button is up)
        p.moving = grabbed && (far || p.moving);
        p.last = last;
        p.moving
    });
    if moving {
        give(ctx, key, |g| g.at = Some(rect.min));
    }
}

/// Whether the user is moving the window `id`, by its body or by egui's title bar (egui's own ids for them,
/// `containers/area.rs` and `containers/window.rs`).
fn move_dragged(ctx: &Context, id: Id) -> bool {
    ctx.dragged_id().is_some_and(|dragged| dragged == id.with("move") || dragged == id.with("__title_click"))
}

/// The key under which [`Place`] is.
const PLACE: &str = "place";
/// The key under which a window's size is while the user hasn't changed it.
const OPENED: &str = "opened-size";

/// Whether the user is dragging a side or a corner of the window `id` (egui's own ids for them, `containers/window.rs`).
fn side_dragged(ctx: &Context, id: Id) -> bool {
    const SIDES: [&str; 8] = ["left", "right", "top", "bottom", "right_bottom", "right_top", "left_bottom", "left_top"];
    let on = ctx.dragged_id().is_some_and(|dragged| {
        [egui::Order::Middle, egui::Order::Foreground].into_iter().any(|order| {
            let side = Id::new(egui::LayerId::new(order, id)).with("edge_drag");
            SIDES.iter().any(|s| side.with(*s) == dragged)
        })
    });
    // (egui applies a drag's last step in the pass after it, so that one counts as well)
    let was = ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(id.with("side-dragged")), on));
    on || was
}

/// A window as it was last drawn, for the tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Drawn {
    pub id: Id,
    pub rect: Rect,
    /// How far its content ran past the width it holds (that much is cut off); `None`: its width isn't held.
    pub over: Option<f32>,
    pub kind: Kind,
    /// The width it asks to open at.
    pub asked: Option<f32>,
    pass: u64,
}

#[cfg(test)]
fn note(ctx: &Context, id: Id, kind: Kind, over: Option<f32>, asked: Option<f32>) {
    let Some(rect) = ctx.memory(|m| m.area_rect(id)) else { return };
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let all: &mut Vec<Drawn> = d.get_temp_mut_or_default(Id::new("windows-drawn"));
        all.retain(|w| w.id != id);
        all.push(Drawn { id, rect, over, kind, asked, pass });
    });
}

/// Every window drawn in the last frame.
#[cfg(test)]
pub(crate) fn drawn(ctx: &Context) -> Vec<Drawn> {
    // (between frames the pass number is already the next frame's)
    let now = ctx.cumulative_pass_nr();
    let all: Vec<Drawn> = ctx.data(|d| d.get_temp(Id::new("windows-drawn"))).unwrap_or_default();
    all.into_iter().filter(|w| w.pass + 1 >= now).collect()
}

/// The widest a dialog may be on a screen `screen_w` wide.
fn room(screen_w: f32) -> f32 {
    if !screen_w.is_finite() || screen_w <= 0.0 {
        return FALLBACK_W;
    }
    (screen_w - 2.0 * SCREEN_MARGIN).max(screen_w.min(NARROW_W)).max(1.0)
}

/// The largest the user can make a window, and the largest one opens at.
pub fn largest(ctx: &Context) -> Vec2 {
    vec2(room(ctx.content_rect().width()), tallest(crate::dialog_frame::usable_rect(ctx).height()))
}

/// The tallest a window whose content fills it may be in an area `usable_h` tall.
fn tallest(usable_h: f32) -> f32 {
    if !usable_h.is_finite() || usable_h <= 0.0 {
        return SHORT_H;
    }
    (usable_h - 2.0 * SCREEN_MARGIN).max(usable_h.min(SHORT_H)).max(1.0)
}

/// `width` as a window can use it: a number, and no wider than `room`.
fn within(width: f32, room: f32) -> f32 {
    if width.is_finite() && width > 0.0 { width.min(room) } else { FALLBACK_W.min(room) }
}

#[cfg(test)]
#[path = "tests_dialog_window.rs"]
mod tests;
