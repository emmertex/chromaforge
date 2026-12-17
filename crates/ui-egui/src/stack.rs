//! Where the pill and the messages sit when they share the window.
//!
//! The pill (`panels::surface_osd`) and the messages (`panels::toast`) used to find their own places, so a pill and a
//! message at the same position drew over each other. Now one function places all of them, and each keeps its own
//! painting. Each box keeps the offset from its edge that its settings give it; when two would overlap, the later one
//! keeps its place and the earlier one moves inward, as messages already did among themselves.

use egui::{Rect, Vec2, pos2, vec2};
use lcc_surface::settings::OsdPosition;
use serde_json::{Value, json};

use crate::LccApp;
use crate::theme::Tokens;

/// The space kept between two boxes (points).
pub const GAP: f32 = 8.0;
/// How far the pill sits from the edge of the view, at Down / Up and at Down Low / Up High (points).
const PILL_OFFSET: f32 = 80.0;
const PILL_EDGE_OFFSET: f32 = 20.0;

/// One box to place: the edge it hangs from, how far from that edge it likes to sit, and its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub top: bool,
    pub offset: f32,
    pub size: Vec2,
}

/// Place `slots`, oldest first, in `canvas`; the result has one entry per slot in the same order, `None` for a box that
/// would leave the view. Boxes hang from the top or the bottom edge and are centred across. At each edge the newest
/// takes its own offset; an older one takes its own offset too unless that would touch a box already placed (within
/// [`GAP`]), and then it moves inward past it.
pub fn place(canvas: Rect, slots: &[Slot]) -> Vec<Option<Rect>> {
    let mut out = vec![None; slots.len()];
    for top in [false, true] {
        // the stretches (distance from the edge) already taken
        let mut taken: Vec<(f32, f32)> = Vec::new();
        for (i, s) in slots.iter().enumerate().rev().filter(|(_, s)| s.top == top) {
            let mut d = s.offset.max(0.0);
            while let Some(&(_, end)) = taken.iter().filter(|&&(a, b)| d < b + GAP && d + s.size.y + GAP > a).max_by(|x, y| x.1.total_cmp(&y.1)) {
                d = end + GAP;
            }
            taken.push((d, d + s.size.y));
            let y = if top { canvas.top() + d } else { canvas.bottom() - d - s.size.y };
            let rect = Rect::from_min_size(pos2(canvas.center().x - s.size.x / 2.0, y), s.size);
            if rect.top() >= canvas.top()
                && rect.bottom() <= canvas.bottom()
                && let Some(slot) = out.get_mut(i)
            {
                *slot = Some(rect);
            }
        }
    }
    out
}

/// What kind of thing a box in the stack is.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Pill,
    /// A message, by its kind's id (`message`, `error`, `sticky`).
    Message(&'static str),
    /// The message with a button.
    Action,
}

impl Kind {
    pub fn id(&self) -> &'static str {
        match self {
            Kind::Pill => "pill",
            Kind::Message(id) => id,
            Kind::Action => "action",
        }
    }
}

/// One box of the stack as it is placed now.
#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    pub text: String,
    /// Seconds before it starts to fade; `None` for a message that stays until dismissed.
    pub secs_left: Option<f64>,
    pub top: bool,
    pub rect: Option<Rect>,
}

/// The stack as this frame places it, oldest first: the messages shown, the pill, and the message with a button, which
/// always comes last (nearest the edge).
pub struct Stack {
    pub entries: Vec<Entry>,
}

impl Stack {
    /// The rect of the pill, when one shows and fits.
    pub fn pill(&self) -> Option<Rect> {
        self.entries.iter().find(|e| e.kind == Kind::Pill).and_then(|e| e.rect)
    }

    /// The rects of the messages in `toasts_shown` order, `None` where one doesn't fit.
    pub fn messages(&self) -> Vec<Option<Rect>> {
        self.entries.iter().filter(|e| matches!(e.kind, Kind::Message(_))).map(|e| e.rect).collect()
    }
}

/// Lay out everything on screen: reads the app, draws nothing. A box that doesn't fit in the view isn't drawn (a pill
/// with too many messages in front of it, or a very short window). The pill goes in where it came on among the messages (by
/// `pill_since`), so a pill that updates in place keeps its place, and one that has just appeared is the newest.
pub fn layout(app: &LccApp, ctx: &egui::Context) -> Stack {
    let now = ctx.input(|i| i.time);
    let canvas = app.canvas_rect.unwrap_or_else(|| ctx.content_rect());
    let t = Tokens::get(ctx);
    let m = app.ui.settings.messages.clone();
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("toast")));
    let wrap = (canvas.width() - 80.0).clamp(200.0, 720.0);
    let top = m.from_top(crate::slideshow_show::full_screen_playing(app));
    let gap = m.edge_gap();

    let mut entries: Vec<(Entry, Slot, f64)> = Vec::new();
    for toast in app.ui.toasts_shown().into_iter().filter(|t| t.until >= now) {
        let look = crate::toast::look(&t, toast.kind, 1.0, &m);
        let button = if toast.key.is_some() { crate::toast::DISMISS_WIDTH * m.size.clamp(0.5, 2.0) as f32 } else { 0.0 };
        let galley = painter.layout(toast.text.clone(), t.font(look.font), look.text, wrap - button);
        let size = look.size(galley.size()) + vec2(button, 0.0);
        let secs_left = toast.key.is_none().then_some(toast.until - now);
        let kind = Kind::Message(toast.kind.id());
        entries.push((
            Entry { kind, text: toast.text.clone(), secs_left, top, rect: None },
            Slot { top, offset: gap, size },
            if toast.key.is_some() { f64::NEG_INFINITY } else { toast.at },
        ));
    }
    if let Some((readout, age, _)) = crate::panels::surface_osd::visible(app) {
        let osd = &app.surface.settings().osd;
        let pill_top = matches!(osd.position, OsdPosition::Top | OsdPosition::TopEdge);
        let own = if matches!(osd.position, OsdPosition::Top | OsdPosition::Bottom) { PILL_OFFSET } else { PILL_EDGE_OFFSET };
        // where it was drawn last counts too: it moves inward when a message comes, and stays there when one leaves
        let offset = own.max(app.surface.pill_d.filter(|(at, _)| *at == osd.position).map_or(0.0, |(_, d)| d));
        let size = crate::panels::surface_osd::pill_size(canvas, osd, &readout);
        let secs_left = (f64::from(osd.display_ms) / 1000.0 - age).max(0.0);
        let since = app.surface.pill_since.unwrap_or(now);
        let at = entries.iter().rposition(|(_, _, at)| at.is_finite() && *at <= since).map_or(0, |i| i + 1);
        entries.insert(
            at,
            (
                Entry { kind: Kind::Pill, text: readout.title.clone(), secs_left: Some(secs_left), top: pill_top, rect: None },
                Slot { top: pill_top, offset, size },
                since,
            ),
        );
    }
    // (its height is known from the frame it was drawn in: until then it takes no room)
    if let Some(a) = app.ui.toast_action.as_ref().filter(|a| a.until >= now && app.ui.toast_action_h > 0.0) {
        let size = vec2(0.0, app.ui.toast_action_h);
        entries.push((
            Entry { kind: Kind::Action, text: a.text.clone(), secs_left: Some(a.until - now), top, rect: None },
            Slot { top, offset: gap, size },
            f64::INFINITY,
        ));
    }
    let slots: Vec<Slot> = entries.iter().map(|(_, s, _)| *s).collect();
    let rects = place(canvas, &slots);
    Stack {
        entries: entries
            .into_iter()
            .zip(rects)
            .map(|((mut e, _, _), r)| {
                e.rect = r;
                e
            })
            .collect(),
    }
}

/// The stack for `ui.inspect`: each entry's kind, text, seconds left, edge and where it is.
pub fn json(app: &LccApp, ctx: &egui::Context) -> Value {
    let stack = layout(app, ctx);
    Value::Array(
        stack
            .entries
            .iter()
            .map(|e| {
                let at = e.rect.map(|r| json!({"x": r.left(), "y": r.top(), "w": r.width(), "h": r.height()}));
                let mut v = json!({"kind": e.kind.id(), "text": e.text, "edge": if e.top { "top" } else { "bottom" }, "rect": at});
                if let (Some(s), Some(o)) = (e.secs_left, v.as_object_mut()) {
                    o.insert("secsLeft".into(), json!(s));
                }
                v
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))
    }

    fn slot(top: bool, offset: f32, h: f32) -> Slot {
        Slot { top, offset, size: vec2(100.0, h) }
    }

    #[test]
    fn boxes_at_different_edges_or_far_apart_keep_their_offsets() {
        let r = place(canvas(), &[slot(true, 20.0, 40.0), slot(false, 20.0, 40.0), slot(false, 200.0, 40.0)]);
        assert_eq!(r[0].map(|r| r.top()), Some(20.0));
        assert_eq!(r[1].map(|r| r.bottom()), Some(580.0));
        assert_eq!(r[2].map(|r| r.bottom()), Some(400.0));
    }

    #[test]
    fn the_newest_of_two_that_meet_keeps_the_edge_and_the_older_moves_inward() {
        let r = place(canvas(), &[slot(false, 20.0, 40.0), slot(false, 20.0, 60.0)]);
        let (older, newer) = (r[0].expect("fits"), r[1].expect("fits"));
        assert_eq!(newer.bottom(), 580.0);
        assert!(older.bottom() <= newer.top() - GAP, "{older:?} {newer:?}");
    }

    #[test]
    fn an_older_box_with_a_larger_offset_stays_clear_of_a_newer_one_that_reaches_it() {
        // the older sits at 100, the newer at 20 and tall enough to reach it: the older moves past it
        let r = place(canvas(), &[slot(false, 100.0, 40.0), slot(false, 20.0, 90.0)]);
        let (older, newer) = (r[0].expect("fits"), r[1].expect("fits"));
        assert!(older.bottom() <= newer.top() - GAP, "{older:?} {newer:?}");
        // and one that clears it by the gap keeps its offset
        let r = place(canvas(), &[slot(false, 100.0, 40.0), slot(false, 20.0, 60.0)]);
        assert_eq!(r[0].map(|r| r.bottom()), Some(500.0));
    }

    #[test]
    fn many_boxes_at_one_edge_stack_without_touching() {
        let slots = vec![slot(true, 10.0, 30.0); 6];
        let r: Vec<Rect> = place(canvas(), &slots).into_iter().flatten().collect();
        assert_eq!(r.len(), 6);
        for w in r.windows(2) {
            assert!(w[0].top() >= w[1].bottom() + GAP, "{w:?}");
        }
    }

    #[test]
    fn a_box_that_would_leave_the_view_is_not_placed() {
        let r = place(canvas(), &[slot(false, 590.0, 40.0), slot(true, 0.0, 10.0)]);
        assert_eq!(r[0], None);
        assert!(r[1].is_some());
    }
}
