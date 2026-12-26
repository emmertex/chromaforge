//! How the app's dialogs get their size (`docs/dialog-windows.md`).
//!
//! egui sizes a window from its content of the frame before and lays the content out in that size, so a row a few
//! points wider than its room widens the window with every frame. Here the width goes one way only: it is measured
//! once when the window opens, held while it is open, and the content is laid out in it and can't change it. It is
//! measured again when something the layout depends on changes ([`Key`]).
//!
//! What a window holds ([`Kind`]) decides whether the user can drag its sides; once they have, its size is theirs. It
//! also decides where the window opens: in the middle, or where the user left it ([`place`]).

use std::hash::{Hash, Hasher};

use egui::{Context, Id, InnerResponse, Pos2, Rect, Ui, UiBuilder, Vec2, vec2};

use crate::dialog_frame::SCREEN_MARGIN;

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

/// What a window holds, which decides whether the user can resize it (docs/dialog-windows.md has the rule).
/// `windows.json` lists each window's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An answer or a confirmation: as large as its text and keys, and no more; always opens in the middle.
    Question,
    /// Fields and settings: resizable, and opens where it was left.
    Form,
    /// A list, a grid, a preview or an editor: resizable, and opens where it was left.
    Content,
    /// A tool beside the photo, not a dialog: it says for itself which of its sides can be dragged, and where it opens.
    Palette,
}

impl Kind {
    /// The user can drag the window's sides, both ways, and its size is then theirs.
    pub fn resizable(self) -> bool {
        matches!(self, Self::Form | Self::Content)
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
            kept: None,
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
    kept: Option<&'open mut Option<[f32; 2]>>,
    aside: f32,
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

    /// The size the user gave it is kept here (across starts, when the app writes it down), not only while the app runs.
    pub fn kept(mut self, size: &'open mut Option<[f32; 2]>) -> Self {
        self.kept = Some(size);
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
        let Self { window, kind, id, width, page, lists, opens, min, sizes, kept, aside } = self;
        // (below the title bar: opened, moved and sized)
        let usable = crate::dialog_frame::usable_rect(ctx);
        let window = window.constrain_to(usable);
        let Some(asked) = width else {
            crate::dialog_frame::set_fills(ctx, id, false);
            let shown = if kind == Kind::Palette { window } else { window.resizable(false) }.show(ctx, add);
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
        let dragged = kind.resizable() && side_dragged(ctx, id);
        let user = user_size(ctx, sizes, kept, dragged);
        let middle = usable.center() + vec2(aside, 0.0);
        if dragged || (kind.resizable() && (user.is_some() || opens.is_some())) {
            // (clamped each time it is used and kept as the user left it, so it is back once the screen allows)
            let size = user.or(opens).unwrap_or(max).max(min).min(max);
            // (while a side is dragged egui moves the corner itself)
            let window = if dragged { window } else { place(window, ctx, id, sizes, (kind, page), middle, Some(size)) };
            let shown = show_filled(window, ctx, id, kind, Sizes { size, min, max, user, at: sizes, dragged }, asked, add);
            note_place(ctx, id, sizes, dragged);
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
        let window = if kind == Kind::Palette { window } else { place(window, ctx, id, sizes, (kind, page), middle, None) };
        let (mut over, mut took_h) = (0.0, 0.0);
        let window = window.default_width(width).min_width(width).max_width(width);
        // (egui gives a window whose sides can be dragged the largest height its content ever had: it is told the height)
        let window = match held.height.filter(|_| kind.resizable()) {
            Some(h) => window.resizable(true).min_height(h).max_height(h),
            None => window.resizable(false),
        };
        let shown = window.show(ctx, |ui| {
            // the content gets a region of its own: what it takes beyond the width can't reach the window's size
            let room_h = match lists {
                true if kind.resizable() => ui.available_height().max(LISTS_H.min(max.y)),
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
        if let Some(w) = shown.as_ref().filter(|_| kind.resizable() && held.passes >= MEASURED_PASS) {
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
            ctx.data_mut(|d| d.insert_temp(sizes.with(OPENED), size));
        }
        if kind != Kind::Palette {
            note_place(ctx, id, sizes, dragged);
        }
        held.passes = held.passes.saturating_add(1);
        held.last = now;
        ctx.data_mut(|d| d.insert_temp(at, held));
        #[cfg(test)]
        note(ctx, id, kind, Some(over), Some(asked));
        shown
    }
}

/// The size of a window whose content fills it, and what the user can make of it.
struct Sizes {
    size: Vec2,
    min: Vec2,
    max: Vec2,
    /// The size the user gave it, as they left it.
    user: Option<Vec2>,
    /// The key its sizes are under.
    at: Id,
    /// The user is dragging one of its sides.
    dragged: bool,
}

/// Shows a window at the size the user gave it, or the one it opens at: its content is laid out in that and can't change it.
fn show_filled<'open, R>(
    window: egui::Window<'open>,
    ctx: &Context,
    id: Id,
    kind: Kind,
    sizes: Sizes,
    asked: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<Option<R>>> {
    let Sizes { size, min, max, user, at, dragged } = sizes;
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
        if dragged {
            // (a press on a side that moves nothing gives no size, and a side that isn't moved keeps the one it had,
            // which a small screen may be cutting)
            let before = ctx.data(|d| d.get_temp::<Vec2>(at.with(OPENED))).unwrap_or(now);
            let moved = [(now.x - before.x).abs() > SLACK, (now.y - before.y).abs() > SLACK];
            if moved[0] || moved[1] {
                let left = user.unwrap_or(now);
                let size = vec2(if moved[0] { now.x } else { left.x }, if moved[1] { now.y } else { left.y });
                // (once moved, a side stays the user's, back where it was as well)
                let before = vec2(if moved[0] { f32::INFINITY } else { before.x }, if moved[1] { f32::INFINITY } else { before.y });
                ctx.data_mut(|d| {
                    d.insert_temp(at.with(USER), size);
                    d.insert_temp(at.with(OPENED), before);
                });
            }
        } else {
            ctx.data_mut(|d| d.insert_temp(at.with(OPENED), now));
        }
    }
    #[cfg(test)]
    note(ctx, id, kind, None, Some(asked));
    #[cfg(not(test))]
    let _ = (kind, asked);
    shown
}

/// Where a window is, in the memory of this run only.
#[derive(Clone, Copy, Default)]
struct Place {
    /// Its top left corner, where the user left it; `None`: it is in the middle.
    at: Option<Pos2>,
    /// The user is moving it, or one of its sides.
    moving: bool,
    /// Which of its pages it shows.
    page: u64,
    /// The pass it was last drawn in.
    last: u64,
}

/// Puts a window (its places under the key `at`) where the user left it, or in the `middle`. A question is only left
/// where it is while it is open, and the next one the window asks (another `page`) is in the middle again. `size`: its
/// size, when it is known before it is drawn.
fn place<'open>(
    window: egui::Window<'open>,
    ctx: &Context,
    id: Id,
    at: Id,
    (kind, page): (Kind, u64),
    middle: Pos2,
    size: Option<Vec2>,
) -> egui::Window<'open> {
    let mut left = ctx.data(|d| d.get_temp::<Place>(at.with(PLACE))).unwrap_or_default();
    let opened = ctx.cumulative_pass_nr() > left.last.saturating_add(1);
    if opened || left.page != page {
        left.moving &= !opened;
        left.page = page;
        if !kind.resizable() {
            left.at = None;
        }
        ctx.data_mut(|d| d.insert_temp(at.with(PLACE), left));
    }
    // (kept as the user left it: the window is held inside the screen each time it is drawn)
    // (`Rect::clamp` panics on a screen turned inside out, as insets larger than it make it)
    let usable = crate::dialog_frame::usable_rect(ctx);
    window.current_pos(left.at.filter(|p| p.is_finite()).map(|p| p.min(usable.max).max(usable.min)).unwrap_or_else(|| {
        let size = size.or_else(|| ctx.memory(|m| m.area_rect(id)).map(|r| r.size())).unwrap_or_default();
        middle - size / 2.0
    }))
}

/// Keeps where the user has moved the window to. `side`: one of its sides is being dragged.
fn note_place(ctx: &Context, id: Id, at: Id, side: bool) {
    let Some(rect) = ctx.memory(|m| m.area_rect(id)) else { return };
    let grabbed = side || ctx.dragged_id() == Some(id.with("move"));
    // (a press that moves nothing leaves the window where it is, and in the middle)
    let far = ctx.input(|i| i.pointer.press_origin().zip(i.pointer.latest_pos()).is_some_and(|(from, to)| from.distance(to) > SLACK));
    let last = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let p: &mut Place = d.get_temp_mut_or_default(at.with(PLACE));
        // (a side's last step comes in the pass after the button is up)
        p.moving = grabbed && (far || p.moving);
        if p.moving {
            p.at = Some(rect.min);
        }
        p.last = last;
    });
}

/// The key under which the place of a window is.
const PLACE: &str = "place";
/// The key under which a window's size is while the user hasn't changed it.
const OPENED: &str = "opened-size";
/// The key under which the size the user gave a window is.
const USER: &str = "user-size";

/// The size the user gave a window, under the key `id`, unclamped. A drag's is written to where it is `kept` once it ends.
fn user_size(ctx: &Context, id: Id, kept: Option<&mut Option<[f32; 2]>>, dragged: bool) -> Option<Vec2> {
    let given = ctx.data(|d| d.get_temp::<Vec2>(id.with(USER)));
    let Some(kept) = kept else { return given };
    if dragged {
        return given.or(usable_size(*kept));
    }
    if let Some(size) = given {
        *kept = Some([size.x.round(), size.y.round()]);
        ctx.data_mut(|d| d.remove::<Vec2>(id.with(USER)));
    }
    usable_size(*kept)
}

/// A size read from the settings, when it is one.
fn usable_size(size: Option<[f32; 2]>) -> Option<Vec2> {
    size.map(Vec2::from).filter(|s| s.is_finite() && s.min_elem() > 0.0)
}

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
