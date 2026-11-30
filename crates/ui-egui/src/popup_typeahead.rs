//! Typing a name in an open dropdown moves to the first item whose name starts with it.
//!
//! egui's menus don't do this on their own. The list items of a popup are drawn through
//! [`PopupItems`] (`pick_label`, `pick_value`: `selectable_label` and `selectable_value` with the
//! typeahead built in), which hands each item's name to [`feed`]. Text typed while the popup is
//! open builds up one search; a pause of [`RESET_AFTER`] seconds starts a new one. The item found
//! takes the keyboard focus (the highlight: Enter chooses it, the arrows move on from it) and is
//! scrolled into view. A text field with the focus, such as a menu's Search… box, keeps its typing.

use egui::{Context, Event, Id, Order, Response, Ui, WidgetText};

/// A pause this long (seconds) between two letters ends the search.
const RESET_AFTER: f64 = 1.0;

#[derive(Clone, Default)]
struct Search {
    /// What has been typed, lower-cased.
    text: String,
    /// Time of the last letter.
    last: f64,
    /// The pass this was last worked out for.
    pass: u64,
    /// The frame of that pass: a frame with no popup items drawn between two calls means the
    /// popup closed, and its search goes with it.
    frame: u64,
    /// The pass of a ↓ press that has yet to take the focus to the first item; 0 for none.
    arrowed: u64,
    /// Letters came in this pass, so the first matching item takes the focus.
    fresh: bool,
}

/// What this pass's input types: text, not a shortcut.
fn typed(ctx: &Context) -> String {
    ctx.input(|i| {
        if i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt {
            return String::new();
        }
        i.events
            .iter()
            .filter_map(|e| match e {
                Event::Text(t) => Some(t.chars().filter(|c| !c.is_control()).collect::<String>()),
                _ => None,
            })
            .collect()
    })
}

/// Take this pass's letters into the search, once per pass.
fn update(ctx: &Context) -> Search {
    let id = Id::new("popup-typeahead");
    let mut search: Search = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    let pass = ctx.cumulative_pass_nr();
    if search.pass != pass {
        search.pass = pass;
        let frame = ctx.cumulative_frame_nr();
        if frame > search.frame.saturating_add(1) {
            search.text.clear();
            search.arrowed = 0;
        }
        search.frame = frame;
        let letters = typed(ctx);
        let now = ctx.input(|i| i.time);
        search.fresh = !letters.is_empty();
        if search.fresh {
            if now - search.last > RESET_AFTER {
                search.text.clear();
            }
            search.text.push_str(&letters.to_lowercase());
            search.last = now;
        }
        ctx.data_mut(|d| d.insert_temp(id, search.clone()));
    }
    search
}

/// Whether `label` is the item the typed text asks for, and none before it was.
fn hit(ctx: &Context, label: &str) -> bool {
    let search = update(ctx);
    if !search.fresh || !label.trim_start().to_lowercase().starts_with(&search.text) {
        return false;
    }
    // the first match takes it: the rest of the list sees a search that is used up
    let id = Id::new("popup-typeahead");
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Search>(id).fresh = false);
    true
}

/// ↓ with nothing focused in the popup, or in its Search… field, takes the highlight to the first
/// item (egui's arrows only move on from an item that has it already). The item takes the focus a
/// frame after the key: in the frame of the press egui's own navigation would move on from it.
fn arrow_claims(ctx: &Context) -> bool {
    let id = Id::new("popup-typeahead");
    let pass = ctx.cumulative_pass_nr();
    let search = update(ctx);
    if search.arrowed != 0 && search.arrowed < pass {
        ctx.data_mut(|d| d.get_temp_mut_or_default::<Search>(id).arrowed = 0);
        return true;
    }
    if search.arrowed == 0
        && (!ctx.memory(|m| m.focused().is_some()) || ctx.text_edit_focused())
        && ctx.input(|i| i.key_pressed(egui::Key::ArrowDown))
    {
        ctx.data_mut(|d| d.get_temp_mut_or_default::<Search>(id).arrowed = pass);
        ctx.request_repaint();
    }
    false
}

/// Called with each item of a popup's list as it is drawn: when the typed text names it, it takes
/// the focus. Does nothing outside a popup, or while a text field has the focus.
pub fn feed(ui: &Ui, response: &Response, label: &str) {
    let ctx = ui.ctx();
    if ui.layer_id().order != Order::Foreground || !egui::Popup::is_any_open(ctx) {
        return;
    }
    if arrow_claims(ctx) {
        response.request_focus();
        response.scroll_to_me(None);
        return;
    }
    if ctx.text_edit_focused() {
        return;
    }
    if hit(ctx, label) {
        response.request_focus();
        response.scroll_to_me(None);
    }
}

/// An item chosen with Enter or Space closes its popup, as a click does (egui closes a popup on a
/// pointer click only). A popup whose items toggle in place (they stay open on a mouse click too,
/// as with `PopupCloseBehavior::CloseOnClickOutside`) calls this first, inside its contents.
pub fn stays_open(ui: &Ui) {
    let ctx = ui.ctx();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(Id::new("popup-stays-open"), pass));
}

fn stays_open_now(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<u64>(Id::new("popup-stays-open"))) == Some(pass)
}

/// `selectable_label` and `selectable_value` for the items of a dropdown list.
pub trait PopupItems {
    /// [`Ui::selectable_label`], and the item answers to typed names.
    fn pick_label(&mut self, selected: bool, text: impl Into<WidgetText>) -> Response;
    /// [`Ui::selectable_value`], and the item answers to typed names.
    fn pick_value<V: PartialEq>(&mut self, current: &mut V, alternative: V, text: impl Into<WidgetText>) -> Response;
}

impl PopupItems for Ui {
    fn pick_label(&mut self, selected: bool, text: impl Into<WidgetText>) -> Response {
        let text = text.into();
        let label = text.text().to_string();
        let response = self.selectable_label(selected, text);
        feed(self, &response, &label);
        let ctx = self.ctx();
        let popup = self.layer_id().order == Order::Foreground && egui::Popup::is_any_open(ctx);
        if popup && response.clicked() && !ctx.input(|i| i.pointer.any_click()) && !stays_open_now(ctx) {
            self.close();
        }
        response
    }

    fn pick_value<V: PartialEq>(&mut self, current: &mut V, alternative: V, text: impl Into<WidgetText>) -> Response {
        let mut response = self.pick_label(*current == alternative, text);
        if response.clicked() && *current != alternative {
            *current = alternative;
            response.mark_changed();
        }
        response
    }
}
