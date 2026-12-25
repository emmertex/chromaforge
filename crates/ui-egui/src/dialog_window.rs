//! How the app's dialogs get their width (`docs/dialog-windows.md`).
//!
//! egui sizes a window from its content of the frame before and lays the content out in that size, so a row a few
//! points wider than its room widens the window with every frame. Here the width goes one way only: it is measured
//! once when the window opens, held while it is open, and the content is laid out in it and can't change it. It is
//! measured again when something the layout depends on changes ([`Key`]).

use std::hash::{Hash, Hasher};

use egui::{Context, Id, InnerResponse, Rect, Ui, UiBuilder, vec2};

use crate::dialog_frame::SCREEN_MARGIN;

/// The width of a window that asks for none that can be used (egui's own default).
const FALLBACK_W: f32 = 340.0;
/// On a screen too narrow for the margins the window may take this much of it.
const NARROW_W: f32 = 240.0;
/// The height the content is offered. It takes what it needs, so the height follows the content both ways; were it
/// offered the window's own, a row of keys centred in its room would keep all of it (egui opens a window 400 tall).
const ROOM_H: f32 = 32.0;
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
    /// Passes drawn with this key.
    passes: u8,
    /// The pass it was last drawn in: a window not drawn in the pass before has been closed since.
    last: u64,
}

/// Gives a window a width that is held ([`HeldWindow`]).
pub trait HoldWidth<'open> {
    /// The window, with the egui id `id`, opening `width` points wide (frame included), or as much wider as its content
    /// needs, within the screen. `None`: it sizes itself, as one the user can resize or a phone's sheet does.
    fn held(self, id: Id, width: impl Into<Option<f32>>) -> HeldWindow<'open>;
}

impl<'open> HoldWidth<'open> for egui::Window<'open> {
    fn held(self, id: Id, width: impl Into<Option<f32>>) -> HeldWindow<'open> {
        HeldWindow { window: self.id(id), id, width: width.into(), page: 0, lists: false }
    }
}

/// A window whose width is measured when it opens and held while it is open: every dialog the user can't resize.
pub struct HeldWindow<'open> {
    window: egui::Window<'open>,
    id: Id,
    width: Option<f32>,
    page: u64,
    lists: bool,
}

impl HeldWindow<'_> {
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

    pub fn show<R>(self, ctx: &Context, add: impl FnOnce(&mut Ui) -> R) -> Option<InnerResponse<Option<R>>> {
        let Self { window, id, width, page, lists } = self;
        // (below the title bar: opened, moved and sized)
        let window = window.constrain_to(crate::dialog_frame::usable_rect(ctx));
        let Some(asked) = width else {
            let shown = window.show(ctx, add);
            #[cfg(test)]
            note(ctx, id, None);
            return shown;
        };
        let screen = ctx.content_rect().size();
        let key = Key {
            page,
            text: crate::theme::ui_font_size(ctx),
            language: crate::i18n::language(),
            zoom: ctx.pixels_per_point().to_bits(),
            // (a size that is no number is 0, a huge one the largest: `as` saturates)
            screen: [screen.x.round() as i32, screen.y.round() as i32],
            look: crate::look::active(ctx),
        };
        let room = room(screen.x);
        let at = id.with("held-width");
        let now = ctx.cumulative_pass_nr();
        let open = ctx.data(|d| d.get_temp::<Held>(at)).filter(|h| now <= h.last.saturating_add(1));
        // (while the app's window is resized it stays as wide as its content is known to need, else it would draw the
        // width it asks for, too narrow, at every step)
        let resized = |h: &Held| h.asked == asked && h.key == Key { screen: h.key.screen, ..key };
        let mut held = match open {
            Some(h) if h.key == key => h,
            Some(h) if resized(&h) => Held { key, width: within(h.wanted, room), passes: 0, ..h },
            _ => Held { key, width: within(asked, room), asked, wanted: asked, answered: SLACK, passes: 0, last: now },
        };
        let width = held.width;
        let mut over = 0.0;
        let shown = window.default_width(width).min_width(width).max_width(width).show(ctx, |ui| {
            // the content gets a region of its own: what it takes beyond the width can't reach the window's size
            let given = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), if lists { ui.available_height() } else { ROOM_H }));
            let mut content = ui.new_child(UiBuilder::new().max_rect(given));
            let out = add(&mut content);
            let took = content.min_rect();
            over = took.right() - given.right();
            ui.advance_cursor_after_rect(Rect::from_min_size(given.min, vec2(given.width(), took.height())));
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
        held.passes = held.passes.saturating_add(1);
        held.last = now;
        ctx.data_mut(|d| d.insert_temp(at, held));
        #[cfg(test)]
        note(ctx, id, Some(over));
        shown
    }
}

/// A window as it was last drawn, for the tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Drawn {
    pub id: Id,
    pub rect: Rect,
    /// How far its content ran past the width it holds (that much is cut off); `None`: its width isn't held.
    pub over: Option<f32>,
    pass: u64,
}

#[cfg(test)]
fn note(ctx: &Context, id: Id, over: Option<f32>) {
    let Some(rect) = ctx.memory(|m| m.area_rect(id)) else { return };
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let all: &mut Vec<Drawn> = d.get_temp_mut_or_default(Id::new("windows-drawn"));
        all.retain(|w| w.id != id);
        all.push(Drawn { id, rect, over, pass });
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

/// `width` as a window can use it: a number, and no wider than `room`.
fn within(width: f32, room: f32) -> f32 {
    if width.is_finite() && width > 0.0 { width.min(room) } else { FALLBACK_W.min(room) }
}

#[cfg(test)]
#[path = "tests_dialog_window.rs"]
mod tests;
