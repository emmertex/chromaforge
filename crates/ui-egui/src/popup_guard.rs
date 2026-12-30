//! A right-click menu that cannot get stuck.
//!
//! egui closes a context menu on the click that lands outside it and on Esc, but only when its
//! own check sees them: the menu must have been drawn in the previous frame and the click must
//! come through as one. A menu that missed that moment stayed on the photographer's screen with
//! no way to remove it, and ate Esc and the shortcuts as long as it lived. After the frame has
//! been drawn, [`end`] looks again: a context menu (a popup opened at the pointer) that was already
//! open the frame before and still is, closes when
//! - a click landed outside the menus (any mouse button),
//! - Esc was pressed, or
//! - the photo, the module or the tool panel it was opened over changed.
//!
//! Menus that egui closed itself, menus opened or moved by this frame's right-click, and the
//! buttons-and-dropdowns popups (not opened at the pointer) are left to egui.

use egui::{Context, Id, Order, Popup, Pos2};

/// A context menu as first seen: which one, where it opened, and what it was opened over (taken the frame after it
/// opens, once the right-click's own selection change has landed).
#[derive(Clone, Copy)]
struct Seen {
    popup: Id,
    at: Pos2,
    over: Option<u64>,
}

/// One per window: each has its own menus.
fn slot(ctx: &Context) -> Id {
    Id::new(("popup-guard", ctx.viewport_id()))
}

/// The open context menu's id: the foreground layer whose id is the open popup's, with a pointer position.
fn open_context_menu(ctx: &Context) -> Option<(Id, Pos2)> {
    if !Popup::is_any_open(ctx) {
        return None;
    }
    let ids: Vec<Id> = ctx.memory(|m| m.layer_ids().filter(|l| l.order == Order::Foreground).map(|l| l.id).collect());
    ids.into_iter().find_map(|id| Popup::position_of_id(ctx, id).filter(|_| Popup::is_id_open(ctx, id)).map(|at| (id, at)))
}

/// What a menu is open over: the photo, the module (view) and the tool panel.
fn key(app: &crate::LccApp) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    app.session.active().hash(&mut h);
    format!("{:?}{:?}", app.ui.view, app.ui.right).hash(&mut h);
    h.finish()
}

/// Call after the frame is drawn.
pub fn end(app: &crate::LccApp, ctx: &Context) {
    let id = slot(ctx);
    let Some((popup, at)) = open_context_menu(ctx) else {
        ctx.data_mut(|d| d.remove::<Seen>(id));
        return;
    };
    let seen = ctx.data(|d| d.get_temp::<Seen>(id)).filter(|s| s.popup == popup && s.at == at);
    // opened (or moved to the pointer) by this frame
    let Some(seen) = seen else {
        ctx.data_mut(|d| d.insert_temp(id, Seen { popup, at, over: None }));
        return;
    };
    let now = key(app);
    let (click, esc) = ctx.input(|i| (i.pointer.any_click().then(|| i.pointer.interact_pos()).flatten(), i.key_pressed(egui::Key::Escape)));
    // (menus, and anything else drawn above the panels, count as inside)
    let outside = click.is_some_and(|p| !ctx.layer_id_at(p).is_some_and(|l| matches!(l.order, Order::Foreground | Order::Tooltip)));
    if outside || esc || seen.over.is_some_and(|over| over != now) {
        Popup::close_id(ctx, popup);
        ctx.data_mut(|d| d.remove::<Seen>(id));
        ctx.request_repaint();
    } else if seen.over.is_none() {
        ctx.data_mut(|d| d.insert_temp(id, Seen { over: Some(now), ..seen }));
    }
}

/// A click away from an open popup only dismisses it, as Esc would: the press (and its release) never reach the
/// widgets under the pointer. egui's own check closes the popup after the widgets have seen the click, so the
/// click acts twice.
///
/// [`Shield::filter`] runs over a frame's raw events before egui reads them: it takes out a press that lands outside
/// the open popup (and the release that ends it), and [`Shield::dismiss`] then closes the popup before anything is
/// drawn. What is under the pointer is asked at the press, not noted earlier: egui remembers the place of every menu
/// it has ever shown, and those must not count.
///
/// A text field being typed in is dismissed the same way by a click on a photo ([`Shield::photo`]): it ends the edit and
/// keeps the selection. A click on a control still ends the edit and works the control.
#[derive(Default)]
pub struct Shield {
    /// The window's context, from the last frame drawn.
    ctx: Option<Context>,
    /// The menu bar's menu titles: a click on one switches the open menu to it, as on every menu bar.
    titles: Vec<egui::Rect>,
    /// A press of this button was taken out, so its release goes too.
    held: [bool; egui::NUM_POINTER_BUTTONS],
    /// A press was taken out this frame: close the popup.
    close: bool,
    /// A press was taken out this frame: end the edit in the focused text field.
    end_edit: bool,
    /// The widgets of the last frame whose click selects or zooms a photo.
    photos: Vec<Id>,
}

fn slot_of(b: egui::PointerButton) -> usize {
    match b {
        egui::PointerButton::Primary => 0,
        egui::PointerButton::Secondary => 1,
        egui::PointerButton::Middle => 2,
        egui::PointerButton::Extra1 => 3,
        egui::PointerButton::Extra2 => 4,
    }
}

/// Is `pos` on the open popup or a submenu of it? A submenu opens above its menu; a dialog the popup was opened from,
/// a message or a panel lies below it.
fn on_popup(ctx: &Context, pos: Pos2) -> bool {
    let Some(hit) = ctx.layer_id_at(pos).filter(|l| matches!(l.order, Order::Foreground | Order::Tooltip)) else { return false };
    // (back to front)
    let layers: Vec<egui::LayerId> = ctx.memory(|m| m.layer_ids().collect());
    let place = |found: &dyn Fn(&egui::LayerId) -> bool| layers.iter().position(found);
    match (place(&|l| Popup::is_id_open(ctx, l.id)), place(&|l| *l == hit)) {
        (Some(popup), Some(hit)) => hit >= popup,
        // (a popup drawn under another id: anything above the panels may be it)
        _ => true,
    }
}

/// The widget a click at `pos` goes to: the topmost one there that takes clicks or drags.
fn widget_at(ctx: &Context, pos: Pos2) -> Option<Id> {
    let layer = ctx.layer_id_at(pos)?;
    ctx.viewport(|v| {
        let there = v.prev_pass.widgets.get_layer(layer).filter(|w| w.enabled && w.sense.interactive() && w.interact_rect.contains(pos));
        there.last().map(|w| w.id)
    })
}

/// Does a tool take clicks and drags on the photo, with this tool panel open? Its click is the tool's, as a button's is
/// the button's, so the photo is not marked with [`Shield::photo`] then.
pub fn photo_tool_in_use(app: &crate::LccApp, right: crate::state::RightPanel) -> bool {
    use crate::state::RightPanel;
    !app.ui.tool.is_empty() || app.ui.draw_faces || matches!(right, RightPanel::Crop | RightPanel::Remove | RightPanel::Masking | RightPanel::RedEye)
}

fn ended_slot() -> Id {
    Id::new("click-away-ended-edit")
}

/// Did a click away end the edit in a text field this frame? That press reaches no widget, so a box that closes on a
/// press outside it asks here too.
pub fn ended_edit(ctx: &Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(ended_slot())) == Some(frame)
}

impl Shield {
    /// Call while drawing, for a widget whose click selects or zooms a photo (or clears the selection).
    pub fn photo(&mut self, widget: &egui::Response) {
        self.photos.push(widget.id);
    }

    /// Call after the frame is drawn, with the menu bar's titles.
    pub fn publish(&mut self, ctx: &Context, titles: impl Iterator<Item = egui::Rect>) {
        self.titles.clear();
        self.titles.extend(titles);
        if self.ctx.is_none() {
            self.ctx = Some(ctx.clone());
        }
    }

    /// Call on each frame's raw events, before egui reads them.
    pub fn filter(&mut self, raw: &mut egui::RawInput) {
        let Self { ctx: Some(ctx), titles, held, close, end_edit, photos } = self else { return };
        raw.events.retain(|event| {
            let egui::Event::PointerButton { pos, button, pressed, .. } = event else { return true };
            // (a right-click elsewhere asks for a menu of its own: it moves an open context menu)
            if *button == egui::PointerButton::Secondary {
                return true;
            }
            let Some(held) = held.get_mut(slot_of(*button)) else { return true };
            if !*pressed {
                return !std::mem::take(held);
            }
            // (an earlier press in this frame has already dismissed what was open)
            if *close || *end_edit {
                return true;
            }
            if Popup::is_any_open(ctx) {
                *close = !titles.iter().any(|r| r.contains(*pos)) && !on_popup(ctx, *pos);
            } else if ctx.text_edit_focused() {
                *end_edit = widget_at(ctx, *pos).is_some_and(|w| photos.contains(&w));
            }
            *held = *close || *end_edit;
            !*held
        });
    }

    /// Call before the frame is drawn: closes the popup, or ends the edit, a click away was taken out for.
    pub fn dismiss(&mut self, ctx: &Context) {
        if std::mem::take(&mut self.close) {
            Popup::close_all(ctx);
            ctx.request_repaint();
        }
        if std::mem::take(&mut self.end_edit) {
            ctx.memory_mut(|m| {
                if let Some(field) = m.focused() {
                    m.surrender_focus(field);
                }
            });
            // (read before `data_mut`: asking the context again inside it would deadlock)
            let frame = ctx.cumulative_frame_nr();
            ctx.data_mut(|d| d.insert_temp(ended_slot(), frame));
            ctx.request_repaint();
        }
        self.photos.clear();
    }
}
