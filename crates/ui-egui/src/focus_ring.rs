//! The outline around whichever control has the keyboard focus.
//!
//! Drawn from one place, once a frame, so that every kind of control has the same cue, apart from its hovered,
//! pressed and selected looks. A control needs no code of its own for it. It goes away when the pointer is pressed
//! and comes back with the next key, so a dragged slider carries no outline.

use egui::{Context, Event, Id, Rect, Stroke, StrokeKind, pos2};

/// How far outside the control the outline sits, and how thick it is.
const GAP: f32 = 1.0;
const WIDTH: f32 = 2.0;

fn pointed_key() -> Id {
    Id::new("lc-focus-ring-pointed")
}

fn drawn_key() -> Id {
    Id::new("lc-focus-ring-drawn")
}

/// The control the outline was drawn around this frame, and that control's rectangle.
#[cfg(test)]
pub(crate) fn drawn(ctx: &Context) -> Option<(Id, Rect)> {
    ctx.data(|d| d.get_temp::<(u64, Id, Rect)>(drawn_key()))
        .filter(|(pass, ..)| *pass + 1 >= ctx.cumulative_pass_nr())
        .map(|(_, id, rect)| (id, rect))
}

/// Call once a frame in each viewport, after everything is laid out.
pub fn paint(ctx: &Context) {
    let (pressed, key) = ctx.input(|i| {
        // (as the keys came in: a control takes the ones it uses out of `events`)
        let key = i.raw.events.iter().any(|e| matches!(e, Event::Key { pressed: true, .. }));
        (i.pointer.any_pressed(), key)
    });
    if key {
        ctx.data_mut(|d| d.remove::<bool>(pointed_key()));
    } else if pressed {
        ctx.data_mut(|d| d.insert_temp(pointed_key(), true));
    }
    ctx.data_mut(|d| d.remove::<(u64, Id, Rect)>(drawn_key()));
    if ctx.data(|d| d.get_temp::<bool>(pointed_key())).is_some() {
        return;
    }
    let Some(id) = ctx.memory(|m| m.focused()) else { return };
    // a text box shows its own focus, and a handle on the photo draws its own circles
    if egui::TextEdit::load_state(ctx, id).is_some() || crate::canvas_keys::has_focus(ctx) {
        return;
    }
    let Some(resp) = ctx.read_response(id) else { return };
    let (rect, seen) = (resp.rect, resp.interact_rect);
    if !resp.enabled() || !seen.is_positive() || !rect.is_finite() {
        return;
    }
    // where a scroll area cuts the control off, the outline is cut off with it
    let room = GAP + WIDTH;
    let edge = |cut: bool, at: f32, open: f32| if cut { at } else { open };
    let clip = Rect::from_min_max(
        pos2(edge(seen.min.x > rect.min.x + 0.5, seen.min.x, rect.min.x - room), edge(seen.min.y > rect.min.y + 0.5, seen.min.y, rect.min.y - room)),
        pos2(edge(seen.max.x < rect.max.x - 0.5, seen.max.x, rect.max.x + room), edge(seen.max.y < rect.max.y - 0.5, seen.max.y, rect.max.y + room)),
    );
    let style = ctx.global_style();
    let color = style.visuals.selection.stroke.color;
    let radius = f32::from(style.visuals.widgets.active.corner_radius.nw) + GAP;
    ctx.layer_painter(resp.layer_id).with_clip_rect(clip).rect_stroke(rect.expand(GAP), radius, Stroke::new(WIDTH, color), StrokeKind::Outside);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(drawn_key(), (pass, id, rect)));
}
