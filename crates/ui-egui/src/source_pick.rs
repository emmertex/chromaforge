//! Choosing sources in the sidebar: a plain click shows one source, Cmd-click (Ctrl elsewhere) adds or takes out one,
//! Shift-click shows the rows from the last plain or Cmd click to this one, within one section (Catalog, Folders,
//! Collections). Every sidebar (the Classic and the modern one, and the modern source list) goes through
//! [`clicked`], so they choose alike; what is chosen is a `library.source` call, the gesture's command.
//!
//! The rows a range takes are the ones listed last frame, in the order listed: those of the open tree, scrolled out of
//! view or not, folded sections and collapsed folders left out. Each source row says it is there with [`drawn`].

use egui::{Context, Id, Response};
use lcc_engine::{LibrarySource, Session, UnionMember};
use serde_json::{Value, json};

use crate::LccApp;

/// A part of the sidebar a Shift range stays inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Catalog,
    Folders,
    Collections,
}

/// The rows drawn this frame and the last, in order: `(frame, rows)`.
#[derive(Clone, Default)]
struct Rows {
    pass: u64,
    now: Vec<(Section, Value)>,
    last: Vec<(Section, Value)>,
    /// The rows in `now`, as keys: a long folder tree is looked up, not scanned, once per row each frame.
    seen: std::collections::HashSet<String>,
    /// The keys held when the button last went down: a list that takes its click a frame late (the modern source
    /// list) still sees a Cmd or Shift let go of with the button.
    pressed: egui::Modifiers,
    /// The pass the button last went down or up in: the keys count only for a click soon after it went up (not for a
    /// row chosen with the keyboard or a screen reader long after a Shift-click elsewhere), however long it was held.
    pressed_pass: u64,
}

/// How many passes after the button went up its keys still count (the click lands a frame or two later).
const PRESS_PASSES: u64 = 4;

impl Rows {
    /// The keys held when the button went down, if it went up just now.
    fn pressed_now(&self, pass: u64) -> egui::Modifiers {
        if pass.saturating_sub(self.pressed_pass) <= PRESS_PASSES { self.pressed } else { egui::Modifiers::NONE }
    }
}

fn rows_id() -> Id {
    Id::new("source-pick-rows")
}

fn anchor_id() -> Id {
    Id::new("source-pick-anchor")
}

/// A source row is in the sidebar (call it every frame, also while the row is scrolled out of view, in the order of the
/// sidebar).
pub(crate) fn drawn(ctx: &Context, section: Section, params: &Value) {
    let pass = ctx.cumulative_pass_nr();
    let (pressed, released) = ctx.input(|i| (i.pointer.any_pressed().then_some(i.modifiers), i.pointer.any_released()));
    ctx.data_mut(|d| {
        let rows = d.get_temp_mut_or_default::<Rows>(rows_id());
        if rows.pass != pass {
            rows.last = std::mem::take(&mut rows.now);
            rows.seen.clear();
            rows.pass = pass;
        }
        if let Some(m) = pressed {
            rows.pressed = m;
            rows.pressed_pass = pass;
        } else if released {
            rows.pressed_pass = pass;
        }
        // (a row drawn twice in one frame, the Classic and the modern sidebar both open, counts once)
        if rows.seen.insert(format!("{section:?}{params}")) {
            rows.now.push((section, params.clone()));
        }
    });
}

/// Whether the click being handled adds to the sources (Cmd or Shift held, now or when the button went down).
pub(crate) fn adds(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let pressed = ctx.data(|d| d.get_temp::<Rows>(rows_id()).map(|r| r.pressed_now(pass)).unwrap_or_default());
    let m = ctx.input(|i| i.modifiers) | pressed;
    m.command || m.shift
}

/// Whether `kind` can be shown with others (`LibrarySource::joins_union` by its `library.source` kind).
fn joins(params: &Value) -> bool {
    !matches!(params.get("kind").and_then(Value::as_str), Some("missing" | "recentlyDeleted" | "memories"))
}

/// The rows between `from` and `to` (both included) in `section`, in the order drawn: `None` when either isn't there.
fn range(rows: &[(Section, Value)], section: Section, from: &Value, to: &Value) -> Option<Vec<Value>> {
    let ours: Vec<&Value> = rows.iter().filter(|(s, _)| *s == section).map(|(_, p)| p).collect();
    let a = ours.iter().position(|p| *p == from)?;
    let b = ours.iter().position(|p| *p == to)?;
    let (lo, hi) = (a.min(b), a.max(b));
    let mut picked: Vec<Value> = ours.get(lo..=hi)?.iter().map(|p| (*p).clone()).filter(joins).collect();
    // the anchor first: it stays the primary source
    if let Some(i) = picked.iter().position(|p| p == from) {
        let anchor = picked.remove(i);
        picked.insert(0, anchor);
    }
    Some(picked)
}

/// What a click on a source row asks of `library.source`, given the keys held (`command`: Cmd on macOS, Ctrl
/// elsewhere) and the row the last plain or Cmd click was on.
pub(crate) fn request(
    section: Section,
    params: &Value,
    command: bool,
    shift: bool,
    anchor: Option<&(Section, Value)>,
    rows: &[(Section, Value)],
) -> Value {
    if shift
        && let Some((_, from)) = anchor.filter(|(at, _)| *at == section)
        && let Some(sources) = range(rows, section, from, params).filter(|r| !r.is_empty())
    {
        return json!({"sources": sources});
    }
    // Cmd, or Shift across sections (or with no row to start from): one row added or taken out
    if command || shift {
        let mut p = params.clone();
        if let Some(m) = p.as_object_mut() {
            m.insert("mode".into(), json!("toggle"));
        }
        return p;
    }
    params.clone()
}

/// A source row was clicked: show it, add it, or show a range, by the keys held; reports a failure.
pub(crate) fn clicked(app: &mut LccApp, resp: &Response, section: Section, params: Value) {
    let ctx = resp.ctx.clone();
    let (anchor, rows) = ctx.data(|d| (d.get_temp::<(Section, Value)>(anchor_id()), d.get_temp::<Rows>(rows_id()).unwrap_or_default()));
    // the keys held now, or when the button went down
    let m = ctx.input(|i| i.modifiers) | rows.pressed_now(ctx.cumulative_pass_nr());
    // last frame's rows, with this frame's drawn so far (the clicked row is among them)
    let mut seen = rows.last.clone();
    for r in rows.now {
        if !seen.contains(&r) {
            seen.push(r);
        }
    }
    let p = request(section, &params, m.command, m.shift, anchor.as_ref(), &seen);
    // a range keeps its start; a plain or Cmd click starts the next range
    if !m.shift || anchor.as_ref().is_none_or(|(at, _)| *at != section) {
        ctx.data_mut(|d| d.insert_temp(anchor_id(), (section, params)));
    }
    let result = app.run("library.source", p);
    // a source that can't join the others replaced them: say so
    if app.report(&ctx, result).is_some_and(|r| r.get("replaced").is_some()) {
        let title = crate::i18n::source_title(&app.session);
        app.toast(&ctx, crate::i18n::tr_format!("“{}” can't be shown with other sources: it is shown alone", title));
    }
}

/// Whether `m` is shown: the source shown, or one of the sources shown together.
fn shown(s: &Session, m: impl Fn(&UnionMember) -> bool, single: bool) -> bool {
    match s.union() {
        Some(members) => members.iter().any(m),
        None => single,
    }
}

/// Whether the collection (or set, or smart collection) `id` is shown, alone or with others: its row is highlighted.
pub(crate) fn album_shown(s: &Session, id: lcc_catalog::AlbumId) -> bool {
    shown(s, |m| m.source == LibrarySource::Album(id), s.source == LibrarySource::Album(id))
}

/// Whether the Catalog source `src` is shown, alone or with others.
pub(crate) fn source_shown(s: &Session, src: LibrarySource) -> bool {
    shown(s, |m| m.source == src, s.source == src)
}

/// Whether the library folder `path` is shown, alone or with others.
pub(crate) fn folder_shown(s: &Session, path: &str, same: impl Fn(&str, &str) -> bool) -> bool {
    let single = s.source == LibrarySource::LibraryFolder && s.library_folder.as_deref().is_some_and(|f| same(f, path));
    shown(s, |m| m.source == LibrarySource::LibraryFolder && m.folder.as_deref().is_some_and(|f| same(f, path)), single)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys held at a button-down count for the click that follows, not for one long after (a row chosen with
    /// the keyboard or a screen reader after a Shift-click in the grid).
    #[test]
    fn keys_held_at_a_button_down_count_only_just_after_it() {
        let rows = Rows { pressed: egui::Modifiers::SHIFT, pressed_pass: 10, ..Default::default() };
        assert_eq!(rows.pressed_now(11), egui::Modifiers::SHIFT);
        assert_eq!(rows.pressed_now(10 + PRESS_PASSES + 1), egui::Modifiers::NONE);
    }

    fn a(id: u64) -> Value {
        json!({"kind": "album", "id": id})
    }

    fn rows() -> Vec<(Section, Value)> {
        vec![
            (Section::Catalog, json!({"kind": "all"})),
            (Section::Catalog, json!({"kind": "memories"})),
            (Section::Catalog, json!({"kind": "picks"})),
            (Section::Collections, a(1)),
            (Section::Collections, a(2)),
            (Section::Collections, a(3)),
            (Section::Collections, a(4)),
        ]
    }

    #[test]
    fn a_plain_click_shows_one_and_cmd_toggles_one() {
        assert_eq!(request(Section::Collections, &a(2), false, false, None, &rows()), a(2));
        assert_eq!(request(Section::Collections, &a(2), true, false, None, &rows()), json!({"kind": "album", "id": 2, "mode": "toggle"}));
    }

    #[test]
    fn shift_takes_the_rows_between_in_the_order_shown_with_the_start_first() {
        let anchor = (Section::Collections, a(4));
        let r = request(Section::Collections, &a(2), false, true, Some(&anchor), &rows());
        assert_eq!(r, json!({"sources": [a(4), a(2), a(3)]}));
    }

    #[test]
    fn shift_stays_in_its_section_and_leaves_out_what_cant_join() {
        // from a collection to a Catalog row: that row added, as Cmd adds it
        let anchor = (Section::Collections, a(1));
        let r = request(Section::Catalog, &json!({"kind": "picks"}), false, true, Some(&anchor), &rows());
        assert_eq!(r, json!({"kind": "picks", "mode": "toggle"}));
        // within Catalog: On This Day in between is left out
        let anchor = (Section::Catalog, json!({"kind": "all"}));
        let r = request(Section::Catalog, &json!({"kind": "picks"}), false, true, Some(&anchor), &rows());
        assert_eq!(r, json!({"sources": [{"kind": "all"}, {"kind": "picks"}]}));
        // a start row no longer drawn (its folder folded away): one row added
        let anchor = (Section::Collections, a(9));
        let r = request(Section::Collections, &a(2), false, true, Some(&anchor), &rows());
        assert_eq!(r, json!({"kind": "album", "id": 2, "mode": "toggle"}));
    }
}
