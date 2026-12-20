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

fn slot() -> Id {
    Id::new("popup-guard")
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
    let Some((popup, at)) = open_context_menu(ctx) else {
        ctx.data_mut(|d| d.remove::<Seen>(slot()));
        return;
    };
    let seen = ctx.data(|d| d.get_temp::<Seen>(slot())).filter(|s| s.popup == popup && s.at == at);
    // opened (or moved to the pointer) by this frame
    let Some(seen) = seen else {
        ctx.data_mut(|d| d.insert_temp(slot(), Seen { popup, at, over: None }));
        return;
    };
    let now = key(app);
    let (click, esc) = ctx.input(|i| (i.pointer.any_click().then(|| i.pointer.interact_pos()).flatten(), i.key_pressed(egui::Key::Escape)));
    // (menus, and anything else drawn above the panels, count as inside)
    let outside = click.is_some_and(|p| !ctx.layer_id_at(p).is_some_and(|l| matches!(l.order, Order::Foreground | Order::Tooltip)));
    if outside || esc || seen.over.is_some_and(|over| over != now) {
        Popup::close_id(ctx, popup);
        ctx.data_mut(|d| d.remove::<Seen>(slot()));
        ctx.request_repaint();
    } else if seen.over.is_none() {
        ctx.data_mut(|d| d.insert_temp(slot(), Seen { over: Some(now), ..seen }));
    }
}
