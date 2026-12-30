//! Panes the user makes taller or shorter: a grip under the pane (a short bar; the pointer turns
//! into the up-and-down arrow over it) drags its bottom edge, and the height is remembered with
//! the app settings (`AppSettings::pane_heights`, by the pane's key). Double-clicking the grip
//! gives the pane its usual height back. Used by the Presets panel in the left column and the mask
//! effect lists.

use egui::{Sense, Ui, pos2, vec2};

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

/// The grip's height.
pub const GRIP_H: f32 = 8.0;

/// The height of pane `key`: the one the user dragged it to, else `default`; within `min..=max`.
pub fn height(app: &LccApp, key: &str, default: f32, min: f32, max: f32) -> f32 {
    let max = if max.is_finite() { max.max(min) } else { min.max(default) };
    let h = app.ui.settings.pane_heights.get(key).copied().filter(|h| h.is_finite()).unwrap_or(default);
    let h = if h.is_finite() { h } else { min };
    h.clamp(min, max)
}

/// The height after a drag of `dy` from `h`, within `min..=max`.
pub fn dragged(h: f32, dy: f32, min: f32, max: f32) -> f32 {
    let max = if max.is_finite() { max.max(min) } else { min };
    let n = h + if dy.is_finite() { dy } else { 0.0 };
    if n.is_finite() { n.clamp(min, max) } else { h.clamp(min, max) }
}

/// The grip under pane `key`, now `h` tall: dragging it changes the remembered height (within
/// `min..=max`); a double-click forgets it. Its widget id is `paneGrip:{key}`.
pub fn grip(app: &mut LccApp, ui: &mut Ui, key: &str, h: f32, min: f32, max: f32) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), GRIP_H), Sense::click_and_drag());
    register(ui.ctx(), format!("paneGrip:{key}"), r);
    let hot = resp.hovered() || resp.dragged();
    if hot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let c = r.center();
    let color = if hot { t.accent } else { t.divider };
    ui.painter().line_segment([pos2(c.x - 16.0, c.y), pos2(c.x + 16.0, c.y)], egui::Stroke::new(if hot { 3.0 } else { 2.0 }, color));
    if let Some((step, _)) = crate::widgets::resize_keys(ui, &resp, egui::Key::ArrowDown) {
        let n = dragged(h, step, min, max);
        if (n - h).abs() > 0.01 {
            app.ui.settings.pane_heights.insert(key.to_string(), n.round());
        }
    }
    if resp.double_clicked() {
        app.ui.settings.pane_heights.remove(key);
    } else if resp.dragged() {
        let n = dragged(h, resp.drag_delta().y, min, max);
        if (n - h).abs() > 0.01 {
            app.ui.settings.pane_heights.insert(key.to_string(), n.round());
        }
    }
    let tip = crate::i18n::tr("Drag to resize; double-click for the usual height");
    crate::widgets::announce(&resp, tip);
    let _ = resp.on_hover_text(tip);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_resizes_within_the_limits() {
        assert_eq!(dragged(300.0, 50.0, 120.0, 900.0), 350.0);
        assert_eq!(dragged(300.0, -500.0, 120.0, 900.0), 120.0);
        assert_eq!(dragged(300.0, 5000.0, 120.0, 900.0), 900.0);
        assert_eq!(dragged(300.0, f32::NAN, 120.0, 900.0), 300.0);
        assert_eq!(dragged(300.0, 10.0, 120.0, f32::INFINITY), 120.0);
    }
}
