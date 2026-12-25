# Dialog windows

How the app's dialogs get their size, and why. The code is `crates/ui-egui/src/dialog_window.rs`; the list of windows
is `crates/ui-egui/windows.json`.

## The problem

An egui window that the user can't resize takes its size from its content, and lays the content out in the size it had
the frame before. A row that asks for a few points more than its room therefore widens the window, gets more room, asks
for a few points more than that, and so on with every frame until the window reaches its maximum. Each repaint is a
step, so the window creeps while the app is idle and races while the pointer moves.

It has been fixed by hand three times: the Plug-in Manager's height, the Import Lightroom Catalog window's Location
row, and a gap in Export's footer. The app asks for the available width in more than two hundred places, so correcting
rows one at a time doesn't end it, and testing every combination of text size, language and screen isn't possible.

## What egui does (0.36.2)

Read in egui's source, `containers/window.rs`, `resize.rs`, `area.rs` and `modal.rs`:

- **The loop is in `Resize`.** `end` stores the content's size (`last_content_size`). The next `begin` sets
  `desired_size = desired_size.max(last_content_size)`, clamps it between the minimum and maximum, and hands it to the
  content as its room.
- **`max_width` clamps the room, not the content.** It ends the loop, since the room can't pass it, but the window is
  still drawn as wide as its content, so one that overshoots is a few points wider than its maximum.
- **`fixed_size` is the default, minimum and maximum size together**, not resizable. It stops the loop too, with the
  same overshoot, and it needs a height, which a dialog that follows its content doesn't have.
- **`auto_sized` makes it worse here:** its room is infinite, so text doesn't wrap and every full-width row is endless.
- **A remembered size only grows by itself.** `desired_size` never falls back to the content; it is reset by a smaller
  maximum, by the user's drag, or by another window id. A window that isn't resizable is drawn at its content's size,
  but its content is still given the largest room it ever had.
- **A `ScrollArea` takes the height it is offered**, up to `max_height`, and is never shorter than
  `min_scrolled_height`, 64 points unless it is set. In a short room a longer list therefore shows about three rows.
- **`anchor` makes a window immovable**, whatever `movable` says.
- **Windows are kept inside the screen by default** (`constrain`); `constrain_to` keeps them inside a smaller area,
  and limits their size to it as well.
- **`Modal`** is an anchored `Area` with a backdrop. It has no size of its own to offer.

## What others do

- egui's author gave tooltips the same treatment ([egui issue #4471](https://github.com/emilk/egui/issues/4471)):
  hide the first frame, use it to measure, take the size as constant while the tooltip is up, and forget it when it
  closes.
- Rerun, written by the same people, shows every modal through one wrapper that sets the width to a fixed value capped
  to the window and scrolls what doesn't fit
  ([`re_ui/src/modal.rs`](https://github.com/rerun-io/rerun/blob/main/crates/ui_tools/re_ui/src/modal.rs)).
- A proposal to stop egui's windows from growing or shrinking by themselves
  ([egui PR #4388](https://github.com/emilk/egui/pull/4388)) was closed without being merged, so there is no fix to
  wait for.
- egui's documentation recommends [`Context::request_discard`](https://docs.rs/egui/0.36.2/egui/struct.Context.html#method.request_discard)
  for a first layout that shouldn't be seen.

## The rule for sizes

**The width goes into a dialog's layout and never comes out of it.**

1. When a dialog opens it is laid out at the width it asks for. If its content needs more, it is given that much, once,
   up to the screen less its margins.
2. That width is held while the dialog is open. The content is laid out in a region of its own, so whatever it takes
   beyond the width can't reach the window's size.
3. It is measured again when something the layout depends on changes: the page (which question it shows), the text size,
   the language, the UI scale, the screen's size, or the layout. While only the screen changes, it starts from the
   width its content is known to need, so it doesn't jump while the app's window is resized.
4. The height follows the content up to the screen; past that the body scrolls between the header and the footer
   (`dialog_frame::ModalLayout`). The content is offered a short room, since a row of keys centred in its room takes
   all of it, and the window would never be shorter than the 400 points egui opens it at. The windows whose lists
   share the height that is left (every `Dialog`) are offered that instead.
5. An axis the user can resize is the user's: `held(id, None)` leaves the window to egui, and its size is kept within
   the screen by whoever opens it. A phone's sheet is as wide as the phone.

Waiting for a size to settle and keeping that was considered and rejected: a window that grows never settles.

The cost is one extra layout pass in the frame a dialog opens (egui draws it again before showing it), and a third in
the next frame when the content needed more than the width asked for. After that a dialog is laid out once per frame,
as before.

## Where a window may be

On macOS the app's own top bar is the window's title bar: the system draws its window buttons over the bar and moves
the app window by it. A dialog whose title lies under the bar is hard to drag, since the system can take the press
before the app sees it. So `held(…)` keeps every window, as it opens and as it is dragged, in
`dialog_frame::usable_rect(ctx)`: the screen below the title bar, or the whole screen where the bar isn't the title bar
(full screen, Windows, Linux). Work out a window's size and place from that rect, not from `ctx.content_rect()`, which
is for what covers the whole screen (the dimming behind a dialog).

A window dragged up stops at the bar with its title below it, so it can always be dragged back. A very small screen
gives up part of the bar's strip rather than leave no room. At extreme UI scales a
dialog can still be taller than what is left: a phone's sheet then runs off the top and keeps the keys in its footer on
the screen.

A screen that covers the whole window (Import, Export, and Settings in a small one) lies under the bar as well, and
starts its Back key beside the window buttons (`topbar::window_buttons_width`).

## Adding a window

Build it with `egui::Window::new(…)…held(id, width).show(ctx, …)`, and list it in `windows.json`. A window that shows
one question or another names the one shown with `.page(…)`. One whose lists share the height the window has left adds
`.with_lists()`; a list of its own height sets both `max_height` and `min_scrolled_height`.
