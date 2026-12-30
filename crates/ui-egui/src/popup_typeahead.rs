//! Typing a name in an open dropdown moves to the first item whose name starts with it.
//!
//! egui's menus don't do this on their own. The list items of a popup are drawn through
//! [`PopupItems`] (`pick_label`, `pick_value`: `selectable_label` and `selectable_value` with the
//! typeahead built in), which hands each item's name to [`feed`]. Text typed while the popup is
//! open builds up one search; a pause of [`RESET_AFTER`] seconds starts a new one. The item found
//! takes the keyboard focus (the highlight: Enter chooses it, the arrows move on from it) and is
//! scrolled into view. A text field with the focus, such as a menu's Search… box, keeps its typing.
//!
//! The arrow keys work the same way for every open popup (dropdowns, their submenus, context menus,
//! the menu bar's menus): see [`navigate`]. A popup holds the keyboard for navigation, so egui's
//! own arrow and Tab moves, which look for the nearest widget on any layer, never take the focus
//! out of it.
//!
//! A list opened from the keyboard in a dialog or window gives the focus back when it closes, so that
//! it can be filled in field by field: after Esc to its button, after a choice to the field Tab would
//! reach from there. The menus and dropdowns of the main window leave the keys to its shortcuts.

use egui::{Context, Event, FocusDirection, Id, Key, LayerId, Modifiers, Order, Response, Ui, WidgetText};

/// The most painted texts of a popup kept for typing to match (a very long list matches what it shows first).
const MAX_LABELS: usize = 500;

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

/// One focusable row of an open popup, as it was drawn.
#[derive(Clone, Copy)]
struct Row {
    id: Id,
    /// Where it was drawn.
    rect: egui::Rect,
    /// The current choice of its list.
    selected: bool,
    /// A submenu's row (it opens a list of its own).
    submenu: bool,
}

#[derive(Clone, Default)]
struct Nav {
    /// The rows drawn this pass, in order.
    now: Vec<Row>,
    /// The rows drawn on the pass before.
    last: Vec<Row>,
    /// The frontmost popup layer on the pass before.
    front: Option<LayerId>,
    /// The titles of the in-window menu bar, in order.
    bar: Vec<Id>,
    /// The layers a row was registered in, this pass and the one before: popups, whatever their id.
    popups: Vec<LayerId>,
    popups_last: Vec<LayerId>,
    /// The popup layers that read the arrow keys themselves, this pass and the one before.
    own: Vec<LayerId>,
    own_last: Vec<LayerId>,
    /// The row to scroll into view when it is drawn.
    scroll: Option<Id>,
    /// The submenu row to open, and the one to close, when it is drawn.
    open: Option<Id>,
    close: Option<Id>,
    /// The text the frontmost popup painted on its last pass, with where: what typing is matched
    /// against for a popup whose items don't hand in their names (a context menu's buttons).
    labels: Vec<(egui::Rect, String)>,
}

fn nav_id() -> Id {
    Id::new("popup-nav")
}

fn with_nav<R>(ctx: &Context, f: impl FnOnce(&mut Nav) -> R) -> R {
    ctx.data_mut(|d| f(d.get_temp_mut_or_default::<Nav>(nav_id())))
}

/// What closing a list with the keyboard does with the focus.
#[derive(Clone, Copy, PartialEq)]
enum Leave {
    /// Back to the button the list was opened from.
    Back,
    /// On to the field after that button.
    Onward,
}

/// The button a list was opened from with the keyboard.
#[derive(Clone, Copy)]
struct Opener {
    id: Id,
    layer: LayerId,
    /// What this pass's input asks for if the list closes on it; `None` when no such key was pressed (a click).
    leave: Option<Leave>,
    /// The list has closed with a choice and the button has the focus: the next pass steps on.
    step_on: bool,
}

fn opener_id() -> Id {
    Id::new("popup-opener")
}

/// At the end of the pass on which Enter or Space clicked a focused button and a popup opened. Only
/// while a dialog or window is up: a focused menu title or toolbar button of the main window would
/// hold its single-key shortcuts.
fn remember_opener(ctx: &Context, in_window: bool) {
    if !in_window || !egui::Popup::is_any_open(ctx) || with_nav(ctx, |nav| nav.front.is_some()) {
        return;
    }
    let keyed = ctx.input(|i| (i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)) && i.modifiers.is_none() && !i.pointer.any_click());
    let Some(id) = ctx.memory(|m| m.focused()).filter(|_| keyed) else { return };
    let Some(layer) = ctx.viewport(|v| v.this_pass.widgets.order(id)).map(|(layer, _)| layer) else { return };
    if ctx.read_response(id).is_some_and(|r| r.clicked()) {
        ctx.data_mut(|d| d.insert_temp(opener_id(), Opener { id, layer, leave: None, step_on: false }));
    }
}

/// The key that closed a list, while it is still held down.
fn held_id() -> Id {
    Id::new("popup-held-key")
}

/// The key that closed a list, while it is still held down: the app keeps it for [`drop_held`].
pub fn held_key(ctx: &Context) -> Option<Key> {
    let held = ctx.data(|d| d.get_temp::<Key>(held_id()))?;
    if ctx.input(|i| i.key_down(held)) {
        return Some(held);
    }
    ctx.data_mut(|d| d.remove::<Key>(held_id()));
    None
}

/// A key held on from closing a list doesn't repeat into what has the focus now: a repeating Enter
/// would press the dialog's next button, a Space type into its next text box, an Esc take the focus
/// back from the dropdown. Every press until the release is a repeat (the window backends don't mark
/// them, and egui marks them only after this), so the input is cleared of them before egui reads it.
pub fn drop_held(raw: &mut egui::RawInput, held: &mut Option<Key>) {
    raw.events.retain(|e| match e {
        Event::Key { key, pressed, .. } if Some(*key) == *held => {
            if !*pressed {
                *held = None;
            }
            !*pressed
        }
        Event::Text(t) => !(*held == Some(Key::Space) && t == " "),
        _ => true,
    });
}

/// At the start of each pass: note how an open list is being left, and once it has closed, move the
/// focus. The key that closed it was used on the pass before, so it can't act on the field reached.
fn follow_opener(ctx: &Context) {
    let Some(mut opener) = ctx.data(|d| d.get_temp::<Opener>(opener_id())) else { return };
    if opener.step_on {
        ctx.data_mut(|d| d.remove::<Opener>(opener_id()));
        if ctx.memory(|m| m.focused()) == Some(opener.id) {
            ctx.memory_mut(|m| m.move_focus(FocusDirection::Next));
            ctx.request_repaint();
        }
        return;
    }
    if egui::Popup::is_any_open(ctx) {
        opener.leave = ctx.input(|i| {
            let plain = |key: Key| i.key_pressed(key) && i.modifiers.is_none();
            if plain(Key::Escape) {
                Some(Leave::Back)
            } else if plain(Key::Enter) || plain(Key::Space) {
                Some(Leave::Onward)
            } else {
                None
            }
        });
        ctx.data_mut(|d| d.insert_temp(opener_id(), opener));
        return;
    }
    ctx.data_mut(|d| d.remove::<Opener>(opener_id()));
    // (a choice that opened a dialog over the button leaves the focus to that dialog)
    let Some(leave) = opener.leave else { return };
    if let Some(key) = [Key::Escape, Key::Enter, Key::Space].into_iter().find(|k| ctx.input(|i| i.key_down(*k))) {
        ctx.data_mut(|d| d.insert_temp(held_id(), key));
    }
    if !ctx.memory(|m| m.allows_interaction(opener.layer)) {
        return;
    }
    ctx.memory_mut(|m| m.request_focus(opener.id));
    // egui's step on is from a button that had the focus on the pass before: a combo box's button is
    // registered twice in a pass, and would take the focus straight back
    if leave == Leave::Onward {
        opener.step_on = true;
        ctx.data_mut(|d| d.insert_temp(opener_id(), opener));
    }
    ctx.request_repaint();
}

/// Record a row of an open popup, so the arrows can move the highlight over it. Does nothing
/// outside a popup. `selected` marks the current choice of its list, `submenu` a row that opens
/// another list.
pub fn register(ui: &Ui, response: &Response, selected: bool, submenu: bool) {
    let ctx = ui.ctx();
    if ui.layer_id().order != Order::Foreground || !egui::Popup::is_any_open(ctx) {
        return;
    }
    let row = Row { id: response.id, rect: response.rect, selected, submenu };
    let scroll = with_nav(ctx, |nav| {
        nav.now.push(row);
        if !nav.popups.contains(&ui.layer_id()) {
            nav.popups.push(ui.layer_id());
        }
        nav.scroll == Some(row.id) && nav.scroll.take().is_some()
    });
    if scroll {
        scroll_into_view(ui, response);
    }
}

/// Bring `response` into view in the popup's own scroll area. A row that is already in view is left
/// alone: a menu has no scroll area, so the request would go to the one it was opened from (the
/// photo grid) and scroll that.
fn scroll_into_view(ui: &Ui, response: &Response) {
    if !ui.clip_rect().contains_rect(response.rect) {
        response.scroll_to_me(None);
        // (the scroll area applies it on the next pass)
        ui.ctx().request_repaint();
    }
}

/// Whether `row`'s submenu has to be opened (→) or closed (←) on this pass; each is taken once.
pub fn submenu_request(ctx: &Context, row: Id) -> Option<bool> {
    with_nav(ctx, |nav| {
        if nav.open == Some(row) {
            nav.open = None;
            Some(true)
        } else if nav.close == Some(row) {
            nav.close = None;
            Some(false)
        } else {
            None
        }
    })
}

/// The id egui gives the list a submenu row opens.
fn submenu_layer(row: Id) -> Id {
    egui::containers::menu::SubMenu::id_from_widget_id(row)
}

/// The focusable rows of `layer` as they were drawn on the pass before, in order. `known` says
/// which of them are a list's current choice or a submenu's row (what only the list's own code knows).
fn rows_of(ctx: &Context, layer: LayerId, known: &[Row]) -> Vec<Row> {
    ctx.viewport(|v| {
        let mut seen = std::collections::HashSet::new();
        v.prev_pass
            .widgets
            .get_layer(layer)
            .filter(|w| w.enabled && w.sense.is_focusable() && w.id != layer.id && w.id != layer.id.with("move") && seen.insert(w.id))
            .map(|w| {
                let meta = known.iter().find(|r| r.id == w.id);
                Row { id: w.id, rect: w.rect, selected: meta.is_some_and(|r| r.selected), submenu: meta.is_some_and(|r| r.submenu) }
            })
            .collect()
    })
}

/// A popup that reads ↑ ↓ itself (a search field with its own result list) says so from its
/// contents: [`navigate`] still keeps egui's focus moves inside it, but leaves it the keys.
pub fn own_arrows(ui: &Ui) {
    let layer = ui.layer_id();
    with_nav(ui.ctx(), |nav| {
        if !nav.own.contains(&layer) {
            nav.own.push(layer);
        }
    });
}

/// The titles of the in-window menu bar, in order: ← and → in an open menu move to the next.
pub fn bar_titles(ctx: &Context, titles: &[Id]) {
    with_nav(ctx, |nav| nav.bar = titles.to_vec());
}

/// The row to go to from `list[from]` when `(dx, dy)` is the direction of the arrow: the nearest
/// row that lies that way and overlaps this one across the direction (the row below in a list, the
/// same weekday a week on in a calendar), else the nearest that lies that way at all.
fn step_from(list: &[Row], from: usize, dx: f32, dy: f32) -> Option<Row> {
    let here = list.get(from)?.rect;
    let c = here.center();
    let mut best: Option<(f32, Row)> = None;
    for (j, row) in list.iter().enumerate() {
        if j == from {
            continue;
        }
        let v = row.rect.center() - c;
        let along = v.x * dx + v.y * dy;
        if along <= 1.0 {
            continue;
        }
        let across = (v.x * dy - v.y * dx).abs();
        let overlaps = if dx == 0.0 { row.rect.x_range().intersects(here.x_range()) } else { row.rect.y_range().intersects(here.y_range()) };
        // (sideways only along a row: a list's rows, differing in width, are not left or right of each other)
        if dx != 0.0 && !overlaps {
            continue;
        }
        let score = if overlaps { along + across * 0.25 } else { 1.0e6 + along + across * 2.0 };
        if best.as_ref().is_none_or(|(b, _)| score < *b) {
            best = Some((score, *row));
        }
    }
    best.map(|(_, row)| row)
}

/// Arrow keys in an open popup, called once at the start of each pass. egui's own arrow and Tab
/// moves look for the nearest focusable widget on any layer, so from a popup they reach the
/// widgets behind it (a thumbnail the menu hangs over), and Enter then chooses that. While a popup
/// is open they are cancelled, and the highlight moves within the frontmost popup's focusable
/// widgets as they were drawn on the pass before (so it holds for any popup, whatever it is drawn
/// with):
/// - a list that has just opened puts the highlight on its current choice (its first row when it
///   has none), so the first ↓ visibly moves on;
/// - ↓ ↑ ← → move to the neighbouring row in that direction and stop at the ends (a list: the row
///   below or above; a calendar: the day a week on or a day on);
/// - → opens the highlighted submenu row, ← or Esc closes the submenu the highlight is in and goes
///   back to its row; in a menu bar's menu, ← and → at the top level move to the neighbouring menu.
///
/// ← and → are taken only when they do one of those things, so a slider in the popup keeps them,
/// and a popup whose contents read the arrows themselves says so with [`own_arrows`]. A text field
/// with the focus keeps ← → and ↑ (the cursor); ↓ takes the highlight from it.
pub fn navigate(ctx: &Context) {
    follow_opener(ctx);
    if !egui::Popup::is_any_open(ctx) {
        with_nav(ctx, |nav| *nav = Nav { bar: std::mem::take(&mut nav.bar), ..Nav::default() });
        return;
    }
    let (known, was_front, bar, own, registered, labels) = with_nav(ctx, |nav| {
        nav.last = std::mem::take(&mut nav.now);
        nav.own_last = std::mem::take(&mut nav.own);
        nav.popups_last = std::mem::take(&mut nav.popups);
        // (a request nothing drew a row for on its pass is stale)
        nav.open = None;
        nav.close = None;
        nav.scroll = None;
        (nav.last.clone(), nav.front, nav.bar.clone(), nav.own_last.clone(), nav.popups_last.clone(), nav.labels.clone())
    });
    ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
    // the frontmost popup: a layer that is an open popup's (a toast or a panel drawn above it is
    // not), or a submenu one of the registered rows opened. A combo box's list has no id
    // `is_id_open` knows, so a layer that registered a row counts too: that is only safe because
    // `register` runs while some popup is open and only for `pick_label` / menu / calendar rows,
    // which no other foreground area draws.
    let layers: Vec<LayerId> = ctx.memory(|m| m.layer_ids().filter(|l| l.order == Order::Foreground).collect());
    let is_popup =
        |l: &LayerId| egui::Popup::is_id_open(ctx, l.id) || registered.contains(l) || known.iter().any(|r| r.submenu && submenu_layer(r.id) == l.id);
    let drawn = |l: &LayerId| ctx.viewport(|v| v.prev_pass.widgets.get_layer(*l).next().is_some());
    let Some(front) = layers.into_iter().rev().find(|l| is_popup(l) && drawn(l)) else {
        return;
    };
    let list = rows_of(ctx, front, &known);
    let mut focused = ctx.memory(|m| m.focused());
    // a text field behind the popup (the name of the dialog it opened from) gives up the focus: the
    // popup holds the keyboard, and what is typed jumps to a matching item. Its own search field keeps it.
    if let Some(f) =
        focused.filter(|f| ctx.text_edit_focused() && ctx.viewport(|v| v.prev_pass.widgets.order(*f)).is_none_or(|(layer, _)| layer != front))
    {
        ctx.memory_mut(|m| m.surrender_focus(f));
        focused = None;
    }
    let text = ctx.text_edit_focused() && focused.is_some();
    if list.is_empty() {
        // nothing in it to take the keys: the widget that has the focus mustn't act on Enter or Space
        // (a submenu's own row keeps it: it is where ← and Esc take the highlight back to)
        let owner = known.iter().find(|r| r.submenu && submenu_layer(r.id) == front.id).copied();
        if let Some(f) = focused.filter(|f| !text && owner.is_none_or(|o| o.id != *f)) {
            ctx.memory_mut(|m| m.surrender_focus(f));
        }
        // a submenu whose items are all disabled still takes ← and Esc, back to its row: the arrows
        // are not left for the menu behind it, and Esc closes only the submenu
        if let Some(row) = owner {
            let take = |key: Key| ctx.input_mut(|i| i.key_pressed(key) && i.modifiers.is_none() && i.consume_key(Modifiers::NONE, key));
            let back = take(Key::Escape) | take(Key::ArrowLeft);
            for key in [Key::ArrowUp, Key::ArrowDown, Key::ArrowRight] {
                take(key);
            }
            if back {
                ctx.memory_mut(|m| m.request_focus(row.id));
                with_nav(ctx, |nav| nav.close = Some(row.id));
                ctx.request_repaint();
            }
        }
        return;
    }
    with_nav(ctx, |nav| nav.front = Some(front));
    if own.contains(&front) {
        return;
    }
    let at = focused.and_then(|f| list.iter().position(|r| r.id == f));
    let fresh = was_front != Some(front);
    // a widget no popup holds (the button that opened it, a field of the dialog behind) gives
    // up the focus, so Enter and Space can't act on it from behind the menu
    if let Some(f) = focused.filter(|f| at.is_none() && !text && !list.iter().any(|r| r.id == *f) && !known.iter().any(|r| r.id == *f)) {
        ctx.memory_mut(|m| m.surrender_focus(f));
    }
    // a key without modifiers pressed this pass, left in the input
    let pressed = |key: Key| ctx.input(|i| i.key_pressed(key) && i.modifiers.is_none());
    let take = |key: Key| pressed(key) && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
    // the row whose submenu this list is
    let owner = known.iter().find(|r| r.submenu && submenu_layer(r.id) == front.id).copied();
    let mut target: Option<Row> = None;
    // Esc closes the submenu only (egui would close the whole menu); the focus it cleared goes back
    if let Some(row) = owner.filter(|_| pressed(Key::Escape)) {
        take(Key::Escape);
        with_nav(ctx, |nav| nav.close = Some(row.id));
        target = Some(row);
    }
    // (the last current choice: a calendar's chosen day, not its selected tab above it)
    let start = || list.iter().rev().find(|r| r.selected).or(list.first()).copied();
    match (target, at) {
        (Some(_), _) => {}
        // (a text field outside the list, in the dialog behind, keeps its keys)
        (None, None) if text => {}
        (None, None) => {
            let down = take(Key::ArrowDown);
            let up = take(Key::ArrowUp);
            if fresh || down || up {
                target = start();
            }
        }
        (None, Some(i)) => {
            let go = |dx: f32, dy: f32| step_from(&list, i, dx, dy);
            if take(Key::ArrowDown) {
                target = go(0.0, 1.0);
            } else if !text && take(Key::ArrowUp) {
                target = go(0.0, -1.0);
            } else if !text && pressed(Key::ArrowRight) {
                if let Some(row) = list.get(i).filter(|r| r.submenu) {
                    take(Key::ArrowRight);
                    with_nav(ctx, |nav| nav.open = Some(row.id));
                } else if bar_neighbour(&bar, front, 1).is_some() {
                    take(Key::ArrowRight);
                    switch_bar_menu(ctx, &bar, front, 1);
                } else if let Some(row) = go(1.0, 0.0) {
                    take(Key::ArrowRight);
                    target = Some(row);
                }
            } else if !text && pressed(Key::ArrowLeft) {
                if let Some(row) = owner {
                    take(Key::ArrowLeft);
                    with_nav(ctx, |nav| nav.close = Some(row.id));
                    target = Some(row);
                } else if let Some(row) = go(-1.0, 0.0) {
                    take(Key::ArrowLeft);
                    target = Some(row);
                } else if bar_neighbour(&bar, front, -1).is_some() {
                    take(Key::ArrowLeft);
                    switch_bar_menu(ctx, &bar, front, -1);
                }
            }
        }
    }
    // typed letters: the first row whose painted name starts with them
    // (the names painted on the pass before are those of the layer in front then)
    if target.is_none() && !text && !fresh && !labels.is_empty() {
        let search = update(ctx);
        if search.fresh {
            let name = |row: &Row| {
                labels.iter().filter(|(r, _)| row.rect.contains(r.center())).min_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x)).map(|(_, t)| t)
            };
            let mut rows: Vec<&Row> = list.iter().collect();
            rows.sort_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y).then(a.rect.min.x.total_cmp(&b.rect.min.x)));
            if let Some(row) = rows.into_iter().find(|r| name(r).is_some_and(|t| t.trim_start().to_lowercase().starts_with(&search.text))) {
                target = Some(*row);
                // (used up: the items that hand in their names themselves don't take it again)
                ctx.data_mut(|d| d.get_temp_mut_or_default::<Search>(Id::new("popup-typeahead")).fresh = false);
            }
        }
    }
    if let Some(row) = target {
        ctx.memory_mut(|m| m.request_focus(row.id));
        with_nav(ctx, |nav| nav.scroll = Some(row.id));
        ctx.request_repaint();
    }
}

/// Called at the end of each pass: a focused widget nothing drew on this pass loses the focus. egui
/// lets a requested focus wait a frame for its widget (a menu that closed as an arrow moved the
/// highlight, a window that lost the focus and took its popups with it), but the accessibility tree
/// has no node for it, and the renderer panics.
pub fn settle(ctx: &Context, in_window: bool) {
    if let Some(front) = with_nav(ctx, |nav| nav.front).filter(|_| egui::Popup::is_any_open(ctx)) {
        let labels: Vec<(egui::Rect, String)> = ctx.graphics(|g| {
            g.get(front)
                .map(|list| {
                    list.all_entries()
                        .filter_map(|c| match &c.shape {
                            egui::Shape::Text(t) => Some((t.visual_bounding_rect(), t.galley.text().to_string())),
                            _ => None,
                        })
                        .take(MAX_LABELS)
                        .collect()
                })
                .unwrap_or_default()
        });
        with_nav(ctx, |nav| nav.labels = labels);
    }
    remember_opener(ctx, in_window);
    close_after_keyboard_choice(ctx);
    let Some(focused) = ctx.memory(|m| m.focused()) else { return };
    if !ctx.viewport(|v| v.this_pass.widgets.contains(focused)) {
        ctx.memory_mut(|m| m.surrender_focus(focused));
    }
}

/// Enter or Space on an item of an open menu closes the menu, as a click does (egui closes a menu on a
/// pointer click only): the dialog an item opens is not left under it. Called at the end of each pass.
/// A submenu's row opens its list instead, and a popup whose items work in place (a preset picker's
/// folds and stars, a calendar) calls [`stays_open`] and stays. The key that opens a popup from its
/// button (a dropdown, combo box or menu button with the focus) is left alone: egui turns it into a
/// click on the button, and the list it opened stays open.
pub fn close_after_keyboard_choice(ctx: &Context) {
    let keyed = ctx.input(|i| (i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)) && i.modifiers.is_none() && !i.pointer.any_click());
    if !keyed || ctx.text_edit_focused() || stays_open_now(ctx) || !egui::Popup::is_any_open(ctx) {
        return;
    }
    let Some(focused) = ctx.memory(|m| m.focused()) else { return };
    let layer = ctx.viewport(|v| v.this_pass.widgets.order(focused)).map(|(layer, _)| layer);
    let (submenu, rows, registered) = with_nav(ctx, |nav| {
        let rows: Vec<Row> = nav.now.iter().chain(&nav.last).copied().collect();
        let registered: Vec<LayerId> = nav.popups.iter().chain(&nav.popups_last).copied().collect();
        (nav.now.iter().any(|r| r.id == focused && r.submenu), rows, registered)
    });
    let in_popup = layer.is_some_and(|l| is_popup_layer(ctx, l, &rows, &registered));
    if !submenu && in_popup && ctx.read_response(focused).is_some_and(|r| r.clicked()) {
        egui::Popup::close_all(ctx);
    }
}

/// Whether `layer` is a popup's: an open popup's own layer (a combo box's list, a menu, a context
/// menu), one a list row was registered in, or a submenu a registered row opened. A submenu of
/// egui's own `ui.menu_button` is none of these unless a row in it registers (`pick_label`): its
/// plain buttons close the menu themselves with `ui.close()`.
fn is_popup_layer(ctx: &Context, layer: LayerId, rows: &[Row], registered: &[LayerId]) -> bool {
    layer.order == Order::Foreground
        && (egui::Popup::is_id_open(ctx, layer.id)
            || registered.contains(&layer)
            || rows.iter().any(|r| r.submenu && submenu_layer(r.id) == layer.id))
}

/// The title whose menu `step` places from the open one in the menu bar, when `front` is one of its
/// top-level menus (it wraps round at the ends).
fn bar_neighbour(bar: &[Id], front: LayerId, step: isize) -> Option<Id> {
    let here = bar.iter().position(|t| t.with("popup") == front.id)?;
    let next = here.checked_add_signed(step).filter(|n| *n < bar.len()).or_else(|| if step < 0 { bar.len().checked_sub(1) } else { Some(0) });
    next.and_then(|n| bar.get(n)).copied()
}

/// ← or → in a top-level menu of the menu bar: open the next (or previous) title's menu.
fn switch_bar_menu(ctx: &Context, bar: &[Id], front: LayerId, step: isize) {
    if let Some(next) = bar_neighbour(bar, front, step) {
        egui::Popup::open_id(ctx, next.with("popup"));
        ctx.request_repaint();
    }
}

/// Called with each item of a popup's list as it is drawn: when the typed text names it, it takes
/// the focus. Does nothing outside a popup, or while a text field has the focus.
pub fn feed(ui: &Ui, response: &Response, label: &str) {
    let ctx = ui.ctx();
    if ui.layer_id().order != Order::Foreground || !egui::Popup::is_any_open(ctx) {
        return;
    }
    if ctx.text_edit_focused() {
        return;
    }
    if hit(ctx, label) {
        response.request_focus();
        // (the highlight is drawn on the next pass: nothing else asks for one when the row needs no scroll)
        ui.ctx().request_repaint();
        scroll_into_view(ui, response);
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
        register(self, &response, selected, false);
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
