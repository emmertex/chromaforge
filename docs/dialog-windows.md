# Dialog windows

How the app's dialogs get their size and their place, and why. The code is `crates/ui-egui/src/dialog_window.rs`, with
what the app remembers of its windows in `window_memory.rs`; the list of windows is `crates/ui-egui/windows.json`.

## The three behaviours

**Each window has one of three behaviours, `window_memory::Keeps`. It covers the window's size and its place together.**

| `Keeps` | Size | Place |
|---|---|---|
| `Fixed` | the app's; no side can be dragged | opens in the middle; it can be moved while it is open, and that is forgotten |
| `UntilQuit` | the app's until the user drags a side, then the user's until the app quits | the same |
| `AcrossRestarts` | as `UntilQuit`, and saved in the settings (`keptWindows` in `ui.json`) | the same |

What a window holds gives the usual one: a question is `Fixed`, any other window `UntilQuit`. A window that is to have
another names it where it is declared, with the name it is saved under, which must never change:

```rust
window.held(Kind::Content, id, width).keeps(Keeps::AcrossRestarts, "presetsManager")
```

A question stays `Fixed` whatever it names. Settings, the Presets Manager, the Profile Manager, the floating Histogram and
the detached Masks list are `AcrossRestarts`. A plug-in's dialog has the one its manifest names
([`plugins.md`](plugins.md): `dialogKeeps`), or `UntilQuit`. No window remembers a size or a place with code of its own.

What is remembered is what the user gave, as they left it; it is fitted to the screen each time it is used. A saved value
that is no size or no place is as if it weren't there. **Window ▸ Panels ▸ Reset Window Sizes and Positions**
(`view.resetWindows`) forgets it all, for every window.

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
- **Without a touch screen a window with egui's own title bar is dragged by that alone** (`WindowDrag`), and then keeps
  the place it had: `current_pos` does nothing for it.
- **The place of a window outlives it.** egui keeps the state of every `Area` by its id until the app quits. It would
  be written to disk with eframe's `persistence` feature, which the app doesn't use.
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
5. Once the user drags a side, that size is theirs (below). A phone's sheet is as wide as the phone, and a palette
   asks for no width: `held(kind, id, None)` leaves it to egui.

Waiting for a size to settle and keeping that was considered and rejected: a window that grows never settles.

The cost is one extra layout pass in the frame a dialog opens (egui draws it again before showing it), and a third in
the next frame when the content needed more than the width asked for. After that a dialog is laid out once per frame,
as before.

## Which windows can be resized

**What a window holds decides whether it can be resized, in both directions or not at all.** A *question* (a few words
and keys) can't. A *form* (fields and controls to fill in) and *content* (a list, a grid, a preview or an editor) can,
both ways. A *palette* (a tool that stays beside the photo) has the sides its tool needs. Each window names what it
holds, `dialog_window::Kind`, in its `held(…)`, and gets its sides from that; none calls `resizable` itself but a
palette.

What the user gives a window by dragging a side:

- It is theirs. No change of text size, language or content moves it.
- It is kept for each dialog by itself, as long as [its behaviour](#the-three-behaviours) says: a dialog opened again has
  the size it was given.
- Each time it is used it is held to the screen, less its margins, and to the window's smallest size, but what is kept
  is what the user gave. So a smaller screen shows the window smaller, and it has its size back on the larger one.
- Dragged in one direction only, a window keeps the size it had in the other.
- Room given to the height goes to the body, and the footer stays at the bottom. Made shorter, the body scrolls. The
  smallest height is the one in the table, or more where the header, the footer and a little of the body need more.

The largest size of a dialog is the screen, less its margins. A palette stays within the screen; the Histogram leaves 40
points of its width and Masks 120 of its height. Sizes are in points, with the window's frame. One
number is a width: the height follows the content. A dialog of `Dialog` has the name it has
in `state.rs`; two of those aren't there: `import` is a screen over the whole window, and `settings` is the Settings row.

Every window in the table can be moved while it is open; only a phone's sheet can't. *Opens where* is for a window the user
hasn't moved, and *Place kept* is how long it stays where they moved it ([Where a window opens](#where-a-window-opens));
a window whose size is kept *across restarts* keeps its place as long.

<!-- windows:start, made by `cargo xtask windows --write` -->

| Window | Holds | Resizes | Opens at | Smallest | Size kept | Opens where | Place kept | Body scrolls |
|---|---|---|---|---|---|---|---|---|
| Catalog Opened Again | question | no | 456 | – | – | the middle | while open | no |
| Add Your Camera Roll? | question | no | 436 | – | – | the middle | while open | no |
| `catalog_ui.rs`: Welcome | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `catalog_ui.rs`: New Catalog | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `catalog_ui.rs`: Catalog Settings | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `catalog_ui.rs`: Export as Catalog | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `catalog_ui.rs`: Import from Another Catalog | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `catalog_ui.rs`: the XMP conflict | question | no | 440 | – | – | the middle | while open | yes |
| `catalog_ui.rs`: Refine Photos | question | no | 440 | – | – | the middle | while open | yes |
| `catalog_ui.rs`: Restore Catalog from Backup | content | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `catalog_ui.rs`: Metadata in Image Files | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| Review Comments | content | both | 560 | 280 × 160 | until quit | the middle | until quit | yes |
| Find Duplicates | content | both | 820 | 280 × 160 | until quit | the middle | until quit | yes |
| Edit In Presets | form | both | 420 | 280 × 160 | until quit | the middle | until quit | yes |
| Edit Photo | question | no | 380 | – | – | the middle | while open | no |
| Actions | palette | both | 360 | – | until quit | the top left, beside other palettes | until quit | yes |
| Import Warnings | content | both | 560 | 280 × 160 | until quit | the middle | until quit | yes |
| Edit Location | palette | no | 300 | – | – | the map's top left | until quit | no |
| Getting Started | form | both | 596 | 280 × 160 | until quit | the middle | until quit | yes |
| Edited Version Saved Again | question | no | 380 | – | – | the middle | while open | no |
| `dialogs.rs`: printReview | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: jobRefusal | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: publishService | form | both | 620 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: publishRepublish | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: cropOverlays | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: bookPrefs | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: timelapse | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: runPresets | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: emailPhoto | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: lightroomResult | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: contactSheet | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: newAlbum | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: renameAlbum | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: textPrompt | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: captureTime | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: labelNames | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: renamePhoto | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: rename | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: renamePerson | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: keywordTag | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: keywordSet | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: keywordCategories | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: moveKeyword | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: deleteKeyword | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: autoStack | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: advancedSearch | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: newSmartAlbum | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: whatsNew | content | both | 1140, or the screen | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: cull | form | both | 540 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: faceMaintenance | form | both | 580 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: qualityScanner | form | both | 540 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: denoiseModel | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: faceModel | question | no | 460 | – | – | the middle | while open | yes |
| `dialogs.rs`: systemInfo | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: dngValidation | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: update | question | no | 500 | – | – | the middle | while open | yes |
| `dialogs.rs`: allMetadata | content | both | 620 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: smartRules | content | both | 680 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: createPreset | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: createPresetFolder | form | both | 440 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: copySettings | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: syncSettings | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: syncCopies | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: syncSnapshots | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: updatePreset | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: pasteSettings | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: export | form | both | 900, a window in the Compact layout only | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: enhance | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: merge | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: pixelShiftOffer | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: confirmDeleteSources | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: chartProfile | content | both | 900 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: samModel | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: aiModels | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: lightroomCatalog | question | no | 440 | – | – | the middle | while open | yes |
| `dialogs.rs`: lightroomDestination | form | both | 480 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: lightroomQuestion | question | no | 480 | – | – | the middle | while open | yes |
| `dialogs.rs`: lightroomStopped | question | no | 480 | – | – | the middle | while open | yes |
| `dialogs.rs`: saveEffect | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: manageEffects | content | both | 560 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: presetsManager | content | both | 920 × four fifths of the screen, 900 at most | 560 × 360 | across restarts | the middle | until quit | yes |
| `dialogs.rs`: profileManager | content | both | 920 × four fifths of the screen, 900 at most | 560 × 360 | across restarts | the middle | until quit | yes |
| `dialogs.rs`: deleteEffects | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: genfillConsent | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: stopWaiting | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: vignettingCreateAnyway | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: vignettingReplace | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: confirmDelete | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: confirmPurge | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: confirmRemoval | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: movePhotos | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: moveFolder | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: deleteRejected | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: removeFolder | question | no | 380 | – | – | the middle | while open | yes |
| `dialogs.rs`: synchronizeFolder | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: about | question | no | 480 | – | – | the middle | while open | yes |
| `dialogs.rs`: shortcuts | content | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: viewOptions | form | both | 380, 700 in Compact | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: newPhotoDefault | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| `dialogs.rs`: watermark | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| Custom Metadata (over the Export, Export module and Publish Service settings) | form | both | 620 | 280 × 160 | until quit | the middle | until quit | yes |
| Upgrading your catalog | question | no | 476 | – | – | the middle | while open | no |
| Opening your catalog | question | no | 476 | – | – | the middle | while open | no |
| A catalog that couldn't be opened | question | no | 500 | – | – | the middle | while open | yes |
| Open a Catalog (the catalog chooser) | content | both | 536 | 280 × 160 | until quit | the middle | until quit | yes |
| A different signer | question | no | 420 | – | – | the middle | while open | no |
| Histogram (the floating histogram) | palette | width | 320 | 220 | across restarts | the photo's top right, beside the right panel | until quit | no |
| Masks (the detached mask list) | palette | both | 280 | 220 | across restarts | the photo's top right, beside the right panel | until quit | yes |
| Roles | palette | no | 320 | – | – | the top left, beside other palettes | until quit | no |
| The quit questions and the settings-file notice | question | no | 456 | – | – | the middle | while open | yes |
| Share the New Collection? | question | no | 420 | – | – | the middle | while open | no |
| Plug-in Manager | content | both | 850 × 640 | 650 × 420 | until quit | the middle | until quit | yes |
| Allow Permission (a plug-in's permission question) | question | no | 420 | – | – | the middle | while open | yes |
| Install Plug-in | question | no | 420 | – | – | the middle | while open | yes |
| A plug-in's own window | form | both | 420 | 280 × 160 | as the plug-in names, or until quit | the middle | until quit | yes |
| Update (a plug-in update's question) | question | no | 380 | – | – | the middle | while open | no |
| Live View | palette | both | 520 | – | until quit | the top left, beside other palettes | until quit | no |
| Tethered Capture Settings | form | both | 380 | 280 × 160 | until quit | the middle | until quit | yes |
| Identity Plate Editor | form | both | 560 | 280 × 160 | until quit | the middle | until quit | yes |
| Settings | form | both | 900 × 1340 and its frame, wider for its row of tabs | 620 × 420 and its frame | across restarts | the middle | until quit | yes |

<!-- windows:end -->

Before this rule, only these could be resized: Settings, the Presets and the Profile Manager, the Plug-in Manager, Find
Duplicates, Import Warnings, Review Comments, Edit In Presets and a plug-in's own window, and Export in its width only.
Every other form and content window in the table is new to it. No question could be, and none can now.

## Esc

Esc is the window's Cancel or Close, never its main action. `dialog_frame::esc_closes_in(false, app.text_focus, ctx, id)`,
with the window's own id, is true when the window is on top, no field or dropdown has the keys and Esc was pressed; it
takes the key. Do then what the window's Cancel or Close does. ⌘W on macOS sends the same Esc, and so does Back on
Android, except to the windows `keyboard::close_tool_window` and `modern::back` close themselves.

A window whose every answer is kept (Allow Permission: Deny is saved for the plug-in) takes no Esc. Say so in the manual
(`reference/shortcuts.md`), and leave its row in `tests_dialogs.rs` out of `esc_closes`.

## Where a window opens

**A window opens in the middle of the screen. One the user has moved opens where they left it, for as long as its
[behaviour](#the-three-behaviours) says; a question always opens in the middle.** No window but a palette says where it goes: `cargo xtask windows` refuses `anchor`, `default_pos`, `pivot` and the like
on any other. `held(…)` does it, in `place` and `note_place` of `dialog_window.rs`:

- Every dialog can be moved while it is open, by its title or an empty part of it. (The text in it can be selected, so
  that isn't one; a title is drawn with `dialog_frame::title_label`, which can't be.) Dragging a side counts as moving
  the window: it opens there again.
- Until it is moved a window stays in the middle, as its content grows or the screen changes. Once moved, its top left
  corner stays where it is.
- A question that follows another in the same window (another `.page(…)`) is in the middle again.
- Each dialog has a place of its own, as it has a size, also where several share one window.
- What is kept is where the user left it. Each time it is
  drawn the window is brought inside the usable part of the screen (below). So on a smaller screen, or after a display
  is gone, a window left outside it is at its edge, and it is back in its place on the larger one.
- A palette opens where its tool needs it (*Opens where* in the table; its own function, in the file `windows.json`
  names, says so, or egui does). Once the user has moved it, its place is kept as any other window's. egui sizes it;
  one that names what it can be with `.between(widths, heights)` has its size kept too.
- A phone's sheet (the app under 600 points wide) is fixed to the bottom of the screen and can't be moved
  (`HeldWindow::sheet`).

A plug-in's own window is a form unless its manifest names it `fixed`, which opens in the middle each time. Its permission
and install windows are questions, so they follow the same rule.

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

## The worst case

The smallest window the app allows is 900 × 560 points at a UI scale of 100 %: `window_place::MIN_SIZE`, which
`apps/app/src/main.rs` hands to the system as the least inner size. Every dialog must fit there with Large text in its
longest language. (At a larger UI scale the same window has fewer points; there only the place of a dialog is checked,
by `a_tiny_screen_keeps_the_bottom_of_every_phone_sheet`.)

`tests_worst_case.rs` opens each window that way, in both layouts and with the top bar as the title bar as on macOS, and
each page of Settings. It does so twice: in the smallest window, and in one as narrow but 3000 points tall, which shows
what the smallest one scrolls away (but for lists and the managers, which scroll at a height of their own). It fails when

- the window is off the screen, or its content is wider than it is;
- a text is cut off at the side or at the window's foot (scrolled out of a list is fine);
- a text is shortened with no tooltip that shows it whole;
- two texts lie over each other, a title runs under its Close key, or a text wraps into a column a letter or two wide;
- a key in the footer is outside the window, or a window that should have one has none.

It checks each window as it opens. It doesn't see what a click opens inside one (a menu, a folded group, another page of a
device), a state its sample doesn't have, or the screens that aren't dialogs (Import, and the Classic layout's
Export). Live View needs a camera, so it isn't opened.

The longest language is measured, not assumed: each message a window shows is laid out in every language in the font it is
drawn in, and the language with the widest sum is taken. (A text put together from parts counts the same in all.) Georgian is the longest for
most windows, then German, Russian and French. (A build without craft-fonts leaves out the languages it would draw as empty
boxes, so set `CRAFT_FONTS_DIR`, as CI does.) The test prints its choice for each window (`LANG …`, with
`--nocapture`). A second test opens the same windows in English at Medium in a usual app window, as a control: a
problem there is one of the check's own, or a window that never fits.

Both run with the crate's tests, in about 55 s on a 16-core Mac. A sum can miss the one long word that breaks a row, so
a third, ignored test takes every language (about nine minutes); run it after a change to a window's rows or to the
catalogs:

```
cargo test -p lcc-ui-egui --lib tests_worst_case -- --include-ignored
```

With `CHROMAFORGE_TEST_SHOTS=<folder>` set, each window in the smallest app window is saved there as
`worst-<window>-<classic|compact>.png` (but not Opening and Upgrading your catalog, which only show progress).

What makes a window fail, and what to do instead:

- A row that can't wrap: use `horizontal_wrapped`, or put a long note on a line of its own.
- A text field with a wide `desired_width`: egui caps it at the room there is, so the window never learns how wide it
  should be. Ask for the width with `text_field::at_width`.
- A shortened text: give it a tooltip with the whole text (`look::parts`, `text_field::whole_hint` and `whole_text` do).

## Adding a window

Build it with `egui::Window::new(…)…held(kind, id, width).show(ctx, …)`, and list it in `windows.json` with what it holds
and the size it opens at; then `cargo xtask windows --write` adds its row to the table above. `cargo xtask windows` fails
when the code and the list disagree on the kind of a window or of a dialog in it, on a palette's sides, or on a width
written as a number. The survey of every window (`tests_all_windows.rs`) checks the kind and the width again as each one
opens. A new `Dialog` goes in `kind()` in `panels/dialogs.rs` and
in the `shows` of its entry. Lay a form or content out with `dialog_frame::ModalLayout`, so its body takes the room the
user gives it. A window that shows several dialogs gives each a size of its own with `.size_of(…)`; one that opens at a
height as well as a width names both with `.sized(opens, least)`. One whose size and place aren't kept as is usual for its
kind names its [behaviour](#the-three-behaviours) with `.keeps(…)`, and has it as `kept` in `windows.json`. A window that shows one question or another names the
one shown with `.page(…)`. One whose lists share the height the window has left adds
`.with_lists()`; a list of its own height sets both `max_height` and `min_scrolled_height`.
