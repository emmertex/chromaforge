//! The filmstrip in the new look (Compact - Dense). `detail::filmstrip` hands over to [`strip`] when the look
//! is on; Classic and Modern keep drawing their own. Cells are painted by `look::film`; selection, scrolling,
//! resizing, stacks and dragging behave as they do in the other layouts.

use crate::widgets::FollowFocus as _;
use egui::{Align, Rect, Sense, pos2, vec2};
use lcc_catalog::{Flag, MediaKind};
use serde_json::json;

use super::detail;
use crate::LccApp;
use crate::icons::Icon;
use crate::look::film::{Cell, GAP, HEAD, LIP, Size};
use crate::look::parts::{Draw, Text};
use crate::look::style::{State, Style};
use crate::widgets::register;

/// A video's length as the cell shows it: `0:42`, `1:05:09`.
pub(crate) fn clock(secs: f64) -> String {
    let s = if secs.is_finite() { secs.round().clamp(0.0, 359_999.0) as u64 } else { 0 };
    let (h, m, sec) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m}:{sec:02}") }
}

/// The photo's label as the index of its colour in the style.
fn label_index(l: lcc_catalog::ColorLabel) -> Option<usize> {
    lcc_catalog::ColorLabel::ALL.iter().position(|c| *c == l)
}

/// Tests turn the old Compact strip back on to time the two against each other.
#[cfg(test)]
pub(crate) static OLD_STRIP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Is the old Compact strip asked for? Only a test can ask.
pub(crate) fn old_strip() -> bool {
    #[cfg(test)]
    {
        OLD_STRIP.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        false
    }
}

pub(crate) fn strip(app: &mut LccApp, ui: &mut egui::Ui, r: Rect) {
    let s: &'static Style = crate::look::style_of(ui);
    let painter = ui.painter().clone();
    let d = Draw::new(&painter, s);
    // the strip: its grey, and the top edge that resizes it (2 px, brighter under the pointer)
    d.block(r, s.canvas);
    let edge = detail::film_resize(app, ui, r);
    let line = if edge.dragged() {
        s.focus
    } else if edge.hovered() {
        s.icon
    } else {
        s.seam
    };
    d.block(r.with_max_y(r.top() + GAP), line);

    let names = app.ui.settings.film_names;
    let size = Size::of(r.height(), names);
    let pitch = size.pitch();
    let map_filter = (app.ui.module == crate::module::ModuleId::Map && app.map.filter != lcc_engine::cmd::map::LocationFilter::All)
        .then(|| app.map.filter.clone());
    let ids = if map_filter.is_some() { app.map.film_ids(&mut app.session) } else { app.session.visible_cloned() };
    let active = app.session.selection.active;

    let head = Rect::from_min_max(pos2(r.left(), r.top() + GAP), pos2(r.right(), (r.top() + GAP + HEAD - GAP).min(r.bottom())));
    d.block(head, s.panel);
    // the filmstrip filter (flags, rating, colour labels) at the right of the line; the source line gives it room
    let filter_left = super::film_filter::show(app, ui, head, &crate::theme::Tokens::get(ui.ctx()));
    let source_head = Rect::from_min_max(head.min, pos2(filter_left.max(head.left()), head.bottom()));
    source_line(app, ui, &d, source_head, ids.len(), map_filter.is_some());
    let body = Rect::from_min_max(pos2(r.left(), head.bottom()), r.max);
    if ids.is_empty() {
        let why = if map_filter.is_some() {
            lcc_brand::msgid("No photos match the Location Filter")
        } else if app.session.filter != Default::default() {
            "No photos match the filters (View → Clear Filters)"
        } else {
            "No photos"
        };
        d.text(body, Align::Center, body.center().y, d.dim(), crate::i18n::tr(why));
        return;
    }
    let cells = Rect::from_min_size(body.min, vec2(body.width(), size.cell.y.min(body.height())));
    let ppp = ui.ctx().pixels_per_point();
    let thumb_px = detail::film_thumb_px(size.cell.x, ppp);

    let total = ids.len() as f32 * pitch;
    let view_w = cells.width();
    // the bar under the cells: it moves the view when its thumb is dragged
    let lane = Rect::from_min_max(pos2(r.left() + LIP, r.bottom() - LIP - s.grid.scroll_w), pos2(r.right() - LIP, r.bottom() - LIP));
    let width_id = egui::Id::new("film-cell-width");
    let last_w = ui.data(|dd| dd.get_temp::<f32>(width_id));
    ui.data_mut(|dd| dd.insert_temp(width_id, pitch));
    let mut set_offset: Option<f32> = None;
    if let (Some(old_w), Some(old_off)) = (last_w, app.film_scroll)
        && (old_w - pitch).abs() > 0.01
        && old_w > 0.0
    {
        let at = active.and_then(|a| ids.iter().position(|id| *id == a));
        set_offset = Some(detail::film_rescroll(old_off, old_w, pitch, at));
    }
    let max_off = (total - view_w).max(0.0);
    if total > view_w + 0.5 && lane.width() > 8.0 {
        let off = app.film_scroll.unwrap_or(0.0).clamp(0.0, max_off);
        let at = [off / total, ((off + view_w) / total).min(1.0)];
        let resp = crate::look::rows::scroll(ui, lane, "filmScroll", at);
        register(ui.ctx(), "filmstrip:scroll", lane);
        if resp.dragged() {
            let dx = resp.drag_delta().x;
            if dx.is_finite() && dx != 0.0 && lane.width() > 0.0 {
                set_offset = Some((off + dx * total / lane.width()).clamp(0.0, max_off));
            }
        }
    }

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(cells));
    // a vertical mouse wheel scrolls the strip sideways (horizontal trackpad scrolls still work)
    child.style_mut().always_scroll_the_only_direction = true;
    // only a new active photo (or the strip appearing) scrolls it; see `grid::follow_active`
    let follow = super::grid::follow_active(child.ctx(), egui::Id::new("film-follow-active"), active, app.session.source);
    register(ui.ctx(), "filmstrip", child.max_rect());
    let wheel = super::grid::wheel_step(&child, egui::Id::new("film-wheel"), cells, cells.width(), true, app.ui.settings.wheel_scroll_speed);
    let mut area = egui::ScrollArea::horizontal();
    if let Some(off) = set_offset {
        area = area.horizontal_scroll_offset(off);
    }
    area.id_salt("filmstrip")
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show_viewport_following(&mut child, |ui, vp| {
            if wheel != egui::Vec2::ZERO {
                ui.scroll_with_delta_animation(wheel, egui::style::ScrollAnimation::none());
            }
            let (area, _) = ui.allocate_exact_size(vec2(total, cells.height()), Sense::hover());
            app.film_scroll = Some(vp.left());
            let painter = ui.painter().clone();
            let d = Draw::new(&painter, s);
            app.film_queue.strip(app.renderer.frame());
            for (i, id) in ids.iter().enumerate() {
                if Some(*id) == active {
                    app.film_queue.active(i);
                }
                let cr = Rect::from_min_size(pos2(area.left() + i as f32 * pitch, area.top()), size.cell);
                let local = Rect::from_min_size(pos2(i as f32 * pitch, 0.0), cr.size());
                // centred when it is (partly) off screen; a click on a visible thumbnail leaves the strip alone
                if follow && Some(*id) == active && !(local.left() >= vp.left() && local.right() <= vp.right()) {
                    ui.scroll_to_rect(cr, Some(egui::Align::Center));
                }
                if !local.intersects(vp.expand2(vec2(pitch * 4.0, 0.0))) {
                    continue;
                }
                app.film_queue.cell(i, *id, local.intersects(vp));
                one(app, ui, &d, *id, cr, local.intersects(vp), &size, thumb_px);
            }
            // the empty space after the last photo clears the selection and the active photo; the gaps between the cells, above
            // and below them have no click handler, so a stray click there keeps a culling selection
            let after = Rect::from_min_max(pos2(area.right(), area.top()), pos2(cells.right(), area.bottom()));
            if after.width() > 0.5 {
                let resp = ui.interact(after, egui::Id::new("film-after-last"), Sense::click());
                app.popup_shield.photo(&resp);
                if resp.clicked() {
                    let _ = app.run("library.select", json!({"ids": [], "mode": "replace"}));
                }
            }
        });
}

/// The line under the strip's top edge: the source, how many photos, how many are selected, the open file.
fn source_line(app: &mut LccApp, ui: &egui::Ui, d: &Draw<'_>, head: Rect, shown: usize, location_filter: bool) {
    let g = &d.s.grid;
    if head.height() < 8.0 || head.width() < 40.0 {
        return;
    }
    let filtering = location_filter || app.session.filter != Default::default();
    let count = super::chips::count_text(shown, app.session.source_total(), filtering);
    let selected = crate::i18n::tr_format!("{n} selected", n = app.session.selection.ids.len());
    let name = app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| p.file_name.clone()).filter(|n| !n.is_empty());
    let source = crate::i18n::source_title(&app.session);
    let (left, right) = (head.left() + g.margin, head.right() - g.margin);
    let y = head.center().y;
    let strong = d.strong();
    let (count_w, sel_w) = (d.wide(&count), d.wide(&selected));
    let name_w = name.as_deref().map_or(0.0, |n| d.wide(n));
    let source_w = d.wide(&source) + 2.0;
    let rest = count_w + g.gutter + sel_w + if name_w > 0.0 { g.gutter + name_w } else { 0.0 };
    let mut x = left;
    if right - left - rest - g.gutter >= 30.0 {
        let room = (right - left - rest - g.gutter).min(source_w);
        let r = d.text(Rect::from_min_max(pos2(x, head.top()), pos2(x + room, head.bottom())), Align::Min, y, strong, &source);
        x = r.rect.right().max(x + room.min(source_w)) + g.gutter;
    }
    let put = |x: f32, text: &str, t: Text| {
        let room = Rect::from_min_max(pos2(x, head.top()), pos2(right.max(x), head.bottom()));
        d.text(room, Align::Min, y, t, text).rect
    };
    let c = put(x, &count, d.dim());
    register(ui.ctx(), "film:count", Rect::from_min_max(c.min, pos2(c.right(), c.bottom())));
    let s = put(c.right() + g.gutter, &selected, d.dim());
    if let Some(name) = name {
        let n = put(s.right() + g.gutter, &name, d.body());
        register(ui.ctx(), "film:fileName", n);
    }
}

/// One photo of the strip: its interaction, its cell and the rules of a click.
#[allow(clippy::too_many_arguments)]
fn one(app: &mut LccApp, ui: &mut egui::Ui, d: &Draw<'_>, id: lcc_catalog::PhotoId, cr: Rect, in_view: bool, size: &Size, thumb_px: usize) {
    // in the Map module photos are dragged from the strip onto the map to geotag them
    let map = app.ui.module == crate::module::ModuleId::Map;
    // in a regular album they are dragged along the strip to put them in Custom Order
    let reorder = !map && super::grid::custom_order_source(app).is_some();
    // cells drawn ahead of the scroll (off view, under the side panels) take no clicks or keyboard focus
    let sense = if !in_view {
        Sense::hover()
    } else if map || reorder {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let resp = ui.interact(cr, egui::Id::new(("film", id.0)), sense);
    app.popup_shield.photo(&resp);
    // asked for first: a failure left by an earlier request is not this tile's verdict once a new one is on its way
    super::grid::request_thumb(app, id, thumb_px, 8);
    if let Some(photo) = app.session.catalog.photo(id).cloned() {
        super::grid::show_tiny_first(app, ui.ctx(), &photo);
    }
    if in_view {
        super::grid::note_cell(app, id);
    }
    let failed = app.renderer.thumb(id).is_none() && app.renderer.thumb_failure(id).is_some();
    crate::widgets::announce(&resp, detail::film_spoken(app.session.catalog.photo(id).map_or("", |p| p.file_name.as_str()), failed));
    if (map || reorder) && resp.drag_started() {
        if !app.session.selection.contains(id) {
            let _ = app.run("library.select", json!({"ids": [id.0]}));
        }
        app.ui.dragging_photos = Some(app.session.selection.ids.iter().map(|p| p.0).collect());
    } else if reorder && let Some(dragged) = app.ui.dragging_photos.clone() {
        super::grid::reorder_drop(app, ui, id, cr, &dragged);
    }
    register(ui.ctx(), format!("film:{}", id.0), cr);

    let sel = app.session.selection.state_of(id);
    let selected = sel != lcc_engine::SelectionState::NotSelected;
    let is_active = sel == lcc_engine::SelectionState::Active;
    let state = if resp.is_pointer_button_down_on() || resp.dragged() {
        State::Pressed
    } else if resp.has_focus() {
        State::Focused
    } else if resp.hovered() {
        State::Hover
    } else {
        State::Normal
    };

    // what the photo says, from what the catalog already holds
    let marks = app.ui.settings.film_badges;
    // the original's drive or folder is away: the cell says so, and the tip says what to do
    let away = app
        .session
        .catalog
        .photo(id)
        .is_some_and(|p| matches!(&p.source, lcc_catalog::Source::File { path } if app.session.media.availability.is_offline(path)))
        .then(|| vec![crate::i18n::tr("Original offline · no smart preview").to_string()]);
    // (a failure shows as one, not as the tiny copy of an earlier thumbnail)
    let thumb = if failed { None } else { app.renderer.thumb_or_tiny(id) };
    let stack_note = app.session.catalog.stack_of(id).map(|st| {
        let text = if st.collapsed { st.photos.len().to_string() } else { format!("{}/{}", st.position(id).unwrap_or(0) + 1, st.photos.len()) };
        (st.collapsed, text)
    });
    let Some(ph) = app.session.catalog.photo(id) else { return };
    let stem = ph.file_name.rsplit_once('.').map(|(n, _)| n).unwrap_or(&ph.file_name).to_owned();
    let video = if ph.kind == MediaKind::Video { ph.duration.map(clock).unwrap_or_default() } else { String::new() };
    let copy = ph.virtual_copy_name().unwrap_or_default().to_owned();
    // the plate lights under the pointer (where it stood last frame)
    let stack_key = egui::Id::new(("film-stack-rect", id.0));
    let stack_hover =
        ui.data(|dd| dd.get_temp::<Rect>(stack_key)).is_some_and(|r| ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| r.contains(p)));
    let data = Cell {
        name: &stem,
        kind: &ph.format,
        stars: if marks { usize::from(ph.rating.min(5)) } else { 0 },
        flag: match ph.flag {
            _ if !marks => None,
            Flag::Pick => Some(Icon::FlagPickFilled),
            Flag::Reject => Some(Icon::FlagReject),
            Flag::None => None,
        },
        label: ph.label.filter(|_| marks).and_then(label_index),
        edited: marks && ph.is_edited(),
        cropped: marks && super::cells::cropped(&ph.develop),
        exported: marks && ph.exported.is_some(),
        stack: stack_note.as_ref().map_or("", |(_, t)| t.as_str()),
        stack_hover,
        copy: &copy,
        video: &video,
        away: away.is_some(),
        loading: thumb.is_none() && !failed,
        unreadable: failed,
    };

    // the picture is as large as the room allows, in the thumbnail's own shape
    let room = size.room(cr);
    let photo = match &thumb {
        Some(tex) if tex.size[0] > 0 && tex.size[1] > 0 => {
            let [tw, th] = tex.size;
            let k = (room.width() / tw as f32).min(room.height() / th as f32);
            Rect::from_center_size(room.center(), vec2((tw as f32 * k).round().max(1.0), (th as f32 * k).round().max(1.0)))
        }
        _ => room,
    };
    let t = crate::theme::Tokens::get(ui.ctx());
    let skeleton = thumb.is_none() && !failed;
    let picture = |p: &egui::Painter, r: Rect| {
        if let Some(tex) = &thumb {
            p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
        } else if skeleton {
            p.rect_filled(r, 0.0, t.skeleton);
            super::grid::paint_loading_cue(p, &t, r, r, "film:badge:loading:", id.0);
        }
    };
    register(ui.ctx(), format!("filmmarks:{}", id.0), cr.with_min_y(cr.bottom() - crate::look::film::MARKS));
    let placed = d.film_cell(cr, &data, size, state, selected, is_active, photo, &picture);
    let picture_rect = photo;
    for (kind, at) in [("crop", placed.crop), ("video", placed.video), ("copy", placed.copy)] {
        if let Some(at) = at {
            register(ui.ctx(), format!("film{kind}:{}", id.0), at);
        }
    }

    if let Some(lines) = away
        && let Some(at) = placed.away
    {
        register(ui.ctx(), format!("badge:missing:{}", id.0), at);
        let tip = ui.interact(at, egui::Id::new(("missing-badge", id.0)), Sense::hover());
        tip.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, lines.join(". ")));
        tip.on_hover_ui(|ui| {
            ui.label(egui::RichText::new(lines.first().cloned().unwrap_or_default()).strong());
            for line in lines.iter().skip(1) {
                ui.label(line);
            }
        });
    }
    // a stack's mark: a click expands / collapses it
    ui.data_mut(|dd| match placed.stack {
        Some(at) => {
            dd.insert_temp(stack_key, at);
        }
        None => {
            dd.remove::<Rect>(stack_key);
        }
    });
    if let (Some((collapsed, _)), Some(at)) = (stack_note, placed.stack) {
        let hit = at.expand2(vec2(1.0, 2.0));
        let badge = ui.interact(hit, egui::Id::new(("film-stack-badge", id.0)), Sense::click()).on_hover_text(if collapsed {
            "Stack (click to expand)"
        } else {
            "Stack (click to collapse)"
        });
        crate::widgets::announce(&badge, crate::i18n::tr(if collapsed { "Expand Stack" } else { "Collapse Stack" }));
        register(ui.ctx(), format!("filmstack:{}", id.0), hit);
        if badge.clicked() {
            super::grid::toggle_stack(app, ui.ctx(), id);
        }
    }

    if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        let compare = app.ui.view == crate::state::ViewMode::Compare;
        let r = if compare && !m.command && !m.shift {
            // Compare: the clicked photo replaces the active side (or swaps with the other one)
            app.run("compare.set", json!({"id": id.0}))
        } else if compare {
            // ⌘/Ctrl- and Shift-clicks change the selection; the pair on screen stays (#187)
            super::compare::select_with_modifier(app, id, !m.command)
        } else if app.ui.view == crate::state::ViewMode::Survey && !m.command && !m.shift {
            // Survey: keep the surveyed group; a thumbnail outside it joins, one inside only becomes active
            app.run("library.select", json!({"ids": [id.0], "mode": "add"}))
        } else {
            // on the picture: the active photo changes, the set stays; on the frame: this photo alone
            let on_picture = resp.interact_pointer_pos().is_none_or(|at| picture_rect.contains(at));
            app.run("library.select", json!({"ids": [id.0], "mode": super::grid::click_mode(m, on_picture || is_active)}))
        };
        if compare && let Err(e) = r {
            app.toast_error(ui.ctx(), e);
        }
    }
    // a double-clicked thumbnail centres the map on its pin and zooms in, even when the pin was already on screen
    if map && resp.double_clicked() {
        let _ = app.run("map.reveal", json!({"force": true}));
    }
    // the same photo actions as the grid and loupe
    super::compare::activate_on_right_click(app, &resp, id);
    crate::widgets::context_menu(&resp, |ui| super::grid::context_menu(app, ui, id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_runs_as_a_clock() {
        assert_eq!(clock(42.0), "0:42");
        assert_eq!(clock(65.4), "1:05");
        assert_eq!(clock(3669.0), "1:01:09");
        assert_eq!(clock(f64::NAN), "0:00");
        assert_eq!(clock(-3.0), "0:00");
    }

    #[test]
    fn labels_map_onto_the_five_colours() {
        assert_eq!(label_index(lcc_catalog::ColorLabel::Red), Some(0));
        assert_eq!(label_index(lcc_catalog::ColorLabel::Purple), Some(4));
    }
}
