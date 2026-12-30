use crate::widgets::FollowFocus as _;
use egui::{Id, Rect, Sense, Ui, vec2};

pub const ARROW: f32 = 16.0;

const EDGE: f32 = 6.0;

const SPEED: f32 = 600.0;

fn anchor_id(depth: usize) -> Id {
    Id::new(("lc-menu-anchor", depth))
}

pub fn set_anchor(ctx: &egui::Context, depth: usize, row: Rect) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(anchor_id(depth), (row, pass)));
}

fn anchor(ctx: &egui::Context, depth: usize) -> Option<Rect> {
    anchor_at(ctx.data(|d| d.get_temp(anchor_id(depth))), ctx.cumulative_pass_nr())
}

fn anchor_at(stored: Option<(Rect, u64)>, pass: u64) -> Option<Rect> {
    stored.filter(|(_, at)| at.saturating_add(1) == pass).map(|(row, _)| row)
}

pub fn level_room(screen: Rect, bar_bottom: Option<f32>, depth: usize, anchor: Option<Rect>, rows: Option<f32>, frame: f32) -> f32 {
    let top = bar_bottom.unwrap_or(screen.top()).max(screen.top()) + EDGE;
    let bottom = screen.bottom() - EDGE;
    let below_bar = bottom - top;
    let room = match anchor.filter(|_| depth > 1) {
        Some(row) => {
            let (down, up) = (bottom - row.top(), row.bottom() - top);
            let opens_up = |h: f32| row.top() - (frame - 2.0) / 2.0 + h + frame > screen.bottom();
            let want = rows.unwrap_or(f32::INFINITY);
            if want > down && up > down && opens_up(want.min(up)) { up } else { down }.min(below_bar)
        }
        None => below_bar,
    } - frame;
    if room.is_finite() { room.max(4.0 * ARROW) } else { 4.0 * ARROW }
}

fn pointer_on(ui: &Ui, rect: Rect) -> bool {
    ui.ctx().pointer_hover_pos().is_some_and(|p| rect.contains(p) && ui.ctx().layer_id_at(p) == Some(ui.layer_id()))
}

pub fn level(ui: &mut Ui, depth: usize, bar_bottom: Option<f32>, rows: impl FnOnce(&mut Ui)) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect();

    let frame = ui.spacing().menu_margin.sum().y + 2.0;
    let key = ui.id().with(("lc-menu-level", depth));

    let content: Option<f32> = ctx.data(|d| d.get_temp(key));
    let room = level_room(screen, bar_bottom, depth, anchor(&ctx, depth), content, frame);
    let over = content.is_some_and(|h| h > room + 0.5);
    let up = over.then(|| ui.allocate_exact_size(vec2(0.0, ARROW), Sense::hover()).0);
    let height = if over { room - 2.0 * ARROW } else { room };

    let out = egui::ScrollArea::vertical()
        .id_salt(("menu-level", depth))
        .max_height(height)
        .min_scrolled_height(height)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .scroll_source(egui::containers::scroll_area::ScrollSource::ALL)
        .show_following(ui, rows);
    let down = over.then(|| ui.allocate_exact_size(vec2(0.0, ARROW), Sense::hover()).0);
    ctx.data_mut(|d| d.insert_temp(key, out.content_size.y));
    crate::widgets::register(&ctx, format!("menu-level:{depth}"), ui.min_rect());
    let (Some(up), Some(down)) = (up, down) else { return };
    let t = crate::theme::Tokens::get(&ctx);
    let x = ui.min_rect().x_range();
    let max = (out.content_size.y - out.inner_rect.height()).max(0.0);
    let offset = out.state.offset.y;
    let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1);
    let mut target = offset;
    for (strip, dir, live) in [(up, -1.0, offset > 0.5), (down, 1.0, offset < max - 0.5)] {
        let strip = Rect::from_x_y_ranges(x, strip.y_range());
        let c = strip.center();
        crate::icons::paint(
            ui.painter(),
            Rect::from_center_size(c, vec2(16.0, 16.0)),
            if dir < 0.0 { crate::icons::Icon::ChevronUp } else { crate::icons::Icon::ChevronDown },
            if live { t.text } else { t.text_disabled },
        );
        let id = key.with(dir < 0.0);
        let r = ui.interact(strip, id, Sense::hover());
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, live, crate::i18n::tr(if dir < 0.0 { "Scroll menu up" } else { "Scroll menu down" }))
        });
        if live && pointer_on(ui, strip) {
            target = (offset + dir * SPEED * dt.max(1.0 / 120.0)).clamp(0.0, max);
            ctx.request_repaint();
        }

        if pointer_on(ui, strip) {
            let wheel = ctx.input(|i| i.smooth_scroll_delta.y);
            if wheel != 0.0 {
                target = (target - wheel).clamp(0.0, max);
            }
        }
    }
    if target != offset {
        let mut st = out.state;
        st.offset.y = target;
        st.store(&ctx, out.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn level_room_keeps_every_level_below_the_bar() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 703.0));
        let (bar, frame) = (Some(42.0), 14.0);
        let below = 703.0 - EDGE - (42.0 + EDGE) - frame;
        assert_eq!(level_room(screen, bar, 1, None, None, frame), below);

        let row = Rect::from_min_size(pos2(100.0, 80.0), vec2(200.0, 30.0));
        assert_eq!(level_room(screen, bar, 2, Some(row), None, frame), 703.0 - EDGE - 80.0 - frame);

        let low = Rect::from_min_size(pos2(100.0, 600.0), vec2(200.0, 30.0));
        assert_eq!(level_room(screen, bar, 2, Some(low), None, frame), 630.0 - (42.0 + EDGE) - frame);

        assert_eq!(level_room(screen, bar, 2, Some(low), Some(50.0), frame), 703.0 - EDGE - 600.0 - frame);

        let odd = Rect::from_min_size(pos2(100.0, -50.0), vec2(200.0, 30.0));
        assert!(level_room(screen, bar, 2, Some(odd), None, frame) <= below);
        assert_eq!(level_room(Rect::from_min_size(egui::Pos2::ZERO, vec2(100.0, 40.0)), bar, 1, None, None, frame), 4.0 * ARROW);
        assert_eq!(level_room(screen, Some(f32::NAN), 1, None, None, frame), level_room(screen, None, 1, None, None, frame));
        assert_eq!(level_room(Rect::NOTHING, bar, 2, Some(row), None, frame), 4.0 * ARROW);

        assert_eq!(level_room(screen, bar, 1, Some(low), None, frame), below);
    }

    #[test]
    fn an_anchor_is_read_on_the_next_frame_only() {
        let row = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 24.0));

        assert_eq!(anchor_at(Some((row, 7)), 8), Some(row));

        assert_eq!(anchor_at(Some((row, 7)), 7), None);
        assert_eq!(anchor_at(Some((row, 7)), 9), None);
        assert_eq!(anchor_at(None, 8), None);
        assert_eq!(anchor_at(Some((row, u64::MAX)), 0), None);
    }
}
