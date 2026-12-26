//! Whether a pointer gesture at a point of a registered widget would reach it (`ui.clickWidget`,
//! `ui.dragWidget`, `ui.hoverWidget`): a widget scrolled under the edge of its scroll area, or
//! under a footer, has a rectangle there but gets no press. A window, dialog or menu lying over a
//! widget is not refused: the press goes to it, as a real pointer's does (that is how a click
//! outside closes a dropdown).
//!
//! Stricter than a real pointer at an edge: egui still gives a press a few points outside a widget
//! to it when nothing else is there, but a script is told the point is not on show.
//!
//! The registry ([`crate::widgets::register`]) holds rectangles only, so the egui widget behind one
//! is looked up in the last pass, which is what egui itself hit-tests the next press against.

use egui::{Context, LayerId, Pos2, Rect, Sense, WidgetRect};

/// Rounding between a registered rectangle and egui's, in points.
const SLACK: f32 = 0.5;

/// The gesture asked for.
#[derive(Clone, Copy)]
pub(crate) enum Gesture {
    Click,
    Drag,
    Hover,
}

impl Gesture {
    fn taken_by(self, sense: Sense) -> bool {
        match self {
            Self::Click => sense.senses_click(),
            Self::Drag => sense.senses_drag(),
            Self::Hover => sense.senses_click() || sense.senses_drag(),
        }
    }
}

/// Why the point `at` of the widget registered at `r` can't take `gesture`, or `None` when it can,
/// or when nothing tells: a rectangle registered for painting only has no egui widget behind it,
/// and a point outside `r` (`fx`/`fy` past 0..1) is the caller's own choice.
pub(crate) fn hidden(ctx: &Context, r: Rect, at: Pos2, gesture: Gesture) -> Option<&'static str> {
    if !r.is_positive() || !r.is_finite() {
        return Some("it has no size");
    }
    if !ctx.content_rect().contains(at) {
        return Some("the point is outside the window");
    }
    if !r.expand(SLACK).contains(at) {
        return None;
    }
    let top = ctx.layer_id_at(at);
    let (behind, covering) = ctx.viewport(|v| {
        let widgets = &v.prev_pass.widgets;
        let behind = behind(widgets.layers().flat_map(|(_, w)| w.iter()), r, top)?;
        // painted after it in its own layer, over only a part of it (a footer over a row's edge);
        // what lies inside it or holds it whole is a part of the same control
        let covering = widgets
            .layers()
            .filter(|(layer, _)| **layer == behind.layer_id)
            .flat_map(|(_, w)| w.iter().skip_while(|w| w.id != behind.id).skip(1))
            .any(|w| {
                w.enabled
                    && gesture.taken_by(w.sense)
                    && w.interact_rect.contains(at)
                    && !w.rect.expand(SLACK).contains_rect(behind.rect)
                    && !behind.rect.expand(SLACK).contains_rect(w.rect)
            });
        Some((behind, covering))
    })?;
    let shown = behind.interact_rect;
    if !shown.is_positive() || !shown.expand(SLACK).contains(at) {
        return Some("it is clipped there (scrolled under the edge of its panel)");
    }
    if covering {
        return Some("another part of the window lies over it there");
    }
    None
}

/// The egui widget a registered rectangle stands for: one with that very rectangle, or the
/// smallest one taking clicks or drags that holds it (a slider registers its track, a part of
/// what it allocates). One that only holds it must be on `top`, the layer under the pointer: what
/// a dialog or an overlay paints is not a part of a widget below it. `None` for paint only: every
/// `Ui` holds it, but none takes a pointer.
fn behind<'a>(widgets: impl Iterator<Item = &'a WidgetRect>, r: Rect, top: Option<LayerId>) -> Option<WidgetRect> {
    let same = |w: &WidgetRect| (w.rect.min - r.min).length() <= SLACK && (w.rect.max - r.max).length() <= SLACK;
    widgets
        .filter(|w| {
            same(w) || (Some(w.layer_id) == top && (w.sense.senses_click() || w.sense.senses_drag()) && w.rect.expand(SLACK).contains_rect(r))
        })
        // the exact one first, then the smallest; of equals the one on the higher layer
        .min_by(|a, b| (!same(a)).cmp(&!same(b)).then(a.rect.area().total_cmp(&b.rect.area())).then(b.layer_id.order.cmp(&a.layer_id.order)))
        .copied()
}

#[cfg(test)]
#[path = "tests_reach.rs"]
mod tests;
