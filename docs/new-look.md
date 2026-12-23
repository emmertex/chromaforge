# The new look: parts for screen builders

Code: `crates/ui-egui/src/look/`. The look is on when the Compact - Dense layout is (`look::active(ctx)`); Classic and
Modern draw as before. Read the style from any `Ui` with `look::style_of(ui)` (one lookup). Gallery of every part in
every condition: `LOOK_GALLERY_DIR=<folder> cargo test -p lcc-ui-egui look::gallery` writes `parts-1/2/3.png`
(plus `-2x`, and `-midnight`, `-silver`, `-paper`).

Two ways to use a part:

- **Ready-made** (`look::parts::*`, `look::rows::*`): you give a rectangle and an id; it reads the pointer, paints and
  returns the `Response`. Ids are any `Hash + Debug` value; register your widget id with `widgets::register` as usual.
- **Painter** (`Draw`): `let d = look::Draw::of(ui);` then `d.key(rect, mark, state)`. You own the interaction; use it
  when a widget has its own (sliders, thumbnails with drag, text fields).

`Is` says what the part knows about itself: `PLAIN`, `CHOSEN` (selected), `OFF` (disabled), `Is::when(enabled)`.
`State` is `Normal, Hover, Pressed, Focused, Selected, Disabled`. `Mark` is `Text(&str)`, `Icon(Icon, name)`,
`Both(Icon, text)`, `Chip(colour, name)`. Sizes come from `style.grid`; do not type numbers that can be seen.
Columns for a panel of width `w`: `style.cols(w)` gives margin 12, label 70, gutter 12, control, number 44, track.

| Part | Function | Arguments | When to use | Example |
|---|---|---|---|---|
| Key (button, tool) | `parts::key` | `ui, rect, id, Mark, Is` | Any raised button | `parts::key(ui, r, "auto", Mark::Text("Auto"), PLAIN).clicked()` |
| Default key (blue) | `parts::go` | `ui, rect, id, text, Is` | The one key Enter presses | `parts::go(ui, r, "ok", "Export", PLAIN)` |
| Joined keys, tool strip, flags, labels | `parts::segments` | `ui, rect, id, &[Mark], chosen, enabled` -> `Option<usize>` | One choice of a few | `parts::segments(ui, r, "mode", &[Mark::Text("HSL"), Mark::Text("Color")], Some(0), true)` |
| Joined keys in rows | `parts::array` | `ui, rect, id, &[&[Mark]], chosen, enabled` | A grid of choices | `parts::array(ui, r, "grid", &[&a, &b], None, true)` |
| Tabs on a card | `parts::tabs` | `ui, [from, to], card_top, id, &[&str], chosen` -> `Option<usize>` | Mixer / Point Color style tabs | `parts::tabs(ui, [x0, x1], top, "tabs", &["Mixer", "Points"], 0)` |
| Section header | `parts::header` | `ui, rect (grid.header_h), id, title, open, Is` | Collapsing section bar | `parts::header(ui, r, "basic", "Basic", open, PLAIN).clicked()` |
| Drop-down (the face) | `parts::dropdown` | `ui, rect, id, text, Is` | Choice from a list; open the list with `rows::menu` | `parts::dropdown(ui, r, "profile", "Craft Colour", PLAIN)` |
| Tick box | `parts::tick` / `tick_as` / `check` | `ui, left, y, id, text, strong, &mut bool, Is`; `check(ui, &mut bool, text)` for a row of its own | Yes/no; `tick_as` takes a mark (tick, `Minus` for mixed, none) | `parts::check(ui, &mut on, "Original Photo")` |
| Radio | `parts::radio` | `ui, left, y, id, text, on, Is` | One of several, exactly one holds | `parts::radio(ui, x, y, "sel", "Selected photos", on, PLAIN)` |
| Switch | `parts::switch` | `ui, rect, id, name, &mut bool, Is` | An on/off that acts at once | `parts::switch(ui, r, "snap", "Snap", &mut on, PLAIN)` |
| Number | `parts::number` | `ui, cell, id, text, Is` | The face of a value; the edit is yours | `parts::number(ui, cell, "n", "+12", PLAIN)` |
| Text field | `parts::field` | `ui, rect, id, text, hint, Is` | Sunken one-line text (draw the `TextField` inside) | `parts::field(ui, r, "name", "Album", false, PLAIN)` |
| Search | `parts::search` | `ui, rect, id, text, hint, Is` | Sunken search box | `parts::search(ui, r, "q", "", "Search photos", PLAIN)` |
| Prompt | `parts::prompt` | `ui, rect, id, text, hint, Is` | Several lines (height `d.prompt_h(lines)`) | `parts::prompt(ui, r, "p", "", "What should be there", PLAIN)` |
| Error on a field | `Draw::alarm` | `rect, advice` | Outline a field that holds a bad value | `d.alarm(field, "Type 0 to 100")` |
| Stars | `parts::stars` | `ui, rect, id, lit, under, Is` | Rating | `parts::stars(ui, r, "rate", 3, 0, PLAIN)` |
| Chip (keyword) | `parts::chip` | `ui, at, id, text, Is` | A word with a cross | `parts::chip(ui, pos, "kw", "Harbour", PLAIN)` |
| Type badge / count | `Draw::badge` | `right, y, text` | RAW, JPG, 3 | `d.badge(x, y, "RAW")` |
| Slider (panel) | `widgets::slider` | unchanged: `ui, spec, value, enabled, label` | Every develop control; draws track with trail from default and Bold wheel when dense | `widgets::slider(ui, spec, v, true, None)` |
| Slider (own interaction) | `Draw::slider` | `cols, row, label, stops, rest, at, moved, state, number` | A slider outside `widgets::slider` | `d.slider(&cols, row, "Hue", &stops, Some(0.5), 0.7, true, State::Normal, "+36")` |
| Card (sunken tray, group name) | `rows::card` | `ui, Option<name>, add` | A group of sliders or rows | `rows::card(ui, Some("Presence"), \|ui\| { ... })` |
| Trailing tray | `parts::under` / `fill_under` | `ui` / `ui, place, rect` | Fill a tray once its height is known | `let p = parts::under(ui); ...; parts::fill_under(ui, p, r)` |
| List, tree, drive, preset, history, mask row | `rows::row` | `ui, rect, id, &Row, Is` | Any row; `Row` has depth, fold, icon, tick, picture, name, end, tail, quiet | `rows::row(ui, r, id, &Row { name: "2026", fold: Some(true), ..Row::default() }, PLAIN)` |
| Row tail (star, eye, link) | `rows::tail` | `ui, rect, id, index, name` | Click answer of a tail icon | `rows::tail(ui, r, id, 0, "Hide").clicked()` |
| Thumbnail cell (flag style A, active border) | `rows::thumbnail` | `ui, rect, id, &Thumb, active, picture, Is` | Library grid, filmstrip, Import | `rows::thumbnail(ui, r, id, &thumb, active, &\|p, r\| draw(p, r), PLAIN)` |
| Scroll bar | `rows::scroll` | `ui, lane, id, [from, to]` | A list or strip longer than its room | `rows::scroll(ui, lane, "sb", [0.1, 0.4])` |
| Menu | `Draw::menu` / `menu_h` | `at, width, &[Item]` -> top of the open item | Menus and drop-down lists | `d.menu(pos, 220.0, &items)` |
| Tooltip | `Draw::tip` | `at, text, keys` | What a part is for | `d.tip(pos, "Pick on photo", "T")` |
| Notice / error | `Draw::notice` | `at, width, alarm, [title, line], action` -> bottom | Message over the photo | `d.notice(pos, 320.0, false, ["Moved", ""], "Undo")` |
| Progress | `Draw::progress` | `rect, share` | A running job | `d.progress(bar, 0.43)` |
| Divider | `parts::divider` | `ui, x0, x1, y` | Between parts of a window or menu | `parts::divider(ui, x0, x1, y)` |
| Window frame | `rows::window_frame` / `menu_frame` | `&Style` -> `egui::Frame` | Dialog / popup frame | `rows::window_frame(look::style_of(ui)).show(ui, ...)` |
| Window with title bar and keys | `Draw::window` | `rect, title, &[(name, State)], (go, State)` -> body | Painted dialog (the gallery) | `d.window(r, "New Collection", &[("Cancel", State::Normal)], ("Create", State::Normal))` |
| On-photo pick | `Icon::PhotoTarget` | with `parts::key(.., Mark::Icon(Icon::PhotoTarget, name), ..)` | Pick a point or area on the photo; white balance keeps `Icon::Picker` | `Mark::Icon(Icon::PhotoTarget, "Pick on photo")` |
| Window tabs (as wide as their names) | `forms::named_tabs` / `Draw::named_tab_cells` | `ui, [from, to], top, id, names, chosen` | Pages of a window (Settings) | `forms::named_tabs(ui, [x, x + w], y, "pages", &["Display", "Sync"], 0)` |
| Two-line device keys | `Draw::state_keys` | `rect, &[(name, now)], chosen, later, state_of` | A device and what it does now | `d.state_keys(r, &[("Keypad", "Offline")], 0, "Coming later", \|_\| State::Normal)` |
| Table head and row | `Draw::table_head` / `forms::table_row` | `at, &[Column]` / `ui, [x, w, from], [top, h], id, &[Column], cells, Is` | Controls, shortcuts, lists with columns | `forms::table_row(ui, list, [y, 20.0], "r1", &cols, &["a", "b"], PLAIN)` |
| Dragged row and drop line | `Draw::lifted` / `Draw::drop_line` | `at, w, &Row` / `x0, x1, y` | Reordering rows | `d.lifted(pos, 240.0, &Row { name: "B&W", ..Row::default() })` |
| Job row | `forms::job` / `Draw::job` | `ui, at, w, id, name, share, now` -> (bottom, Cancel response) | Export and other running jobs | `forms::job(ui, pos, 450.0, "job", "Exporting", 0.43, "177 of 412")` |
| Name blocks in a field | `Draw::blocks` | `rect, &[Part::Block / Part::Word], State` | File name templates | `d.blocks(r, &[Part::Block("Couple"), Part::Word("-")], State::Normal)` |
| Closed section with summary | `Draw::header` + `Draw::summary` | `bar, control_x, says` | Closed sections that say what is in them | `d.summary(bar, 245.0, "Off")` |
| Changed mark | `Draw::dot` | `centre, colour` | Setting changed since it was saved | `d.dot(pos, d.s.ink)` |
| More options row | `Draw::more` | `x, row, says` | A small row that opens more controls | `d.more(x, row, "File size limit")` |
| Menu with named groups | `Draw::menu` with `Item::Head(name)` | `at, width, &[Item]` | Menus grouped by a name | `d.menu(pos, 176.0, &[Item::Head("Favorites"), Item::Line])` |
| Window with keys as wide as the longest | `Draw::window_keys` | `rect, title, &Foot { apart, keys, go }` -> body | Dialogs with a key apart at the left | `d.window_keys(r, "Delete Photos", &foot)` |
| On the photo: guide, handle, pin | `Draw::guide` / `handle` / `pin`, `forms::pin` | `points, dashed` / `at` / `at, Icon, State` | Mask overlays on the photo (masks builder) | `d.guide(&pts, false); d.handle(p); forms::pin(ui, p, "m1", Icon::Linear, CHOSEN)` |

Existing app widgets keep their names, signatures and registered ids and call the look when it is on:
`widgets::{text_button, segments, segmented, icon_segmented, icon_button, section_header, divider, slider}`,
`button::Button` (Primary is the blue key, Secondary a key), `dialog_frame::{form_check, checkbox}` and
`panels::edit::sub_title`. Raw `ui.checkbox`, `selectable_label` and `ComboBox` take the look's faces through egui
visuals (`theme::apply_compact`).

Other themes: Midnight, Silver and Paper derive their faces from their tokens with the same rule (light from above:
raised parts light on top with a shadow under, sunken parts dark on top with a light lip). Ask `style.dark` when a
colour must differ.

## The filmstrip (package nui-filmstrip)

- **Cell** (`look/film.rs`, `Draw::film_cell`): the picture with the name and file type above it and the flag, stars and
  colour label in a strip under it; stack, virtual copy, crop, video length and "original away" marks sit on the cell.
  `Size::of(height, names)` gives the cell and the pitch for the strip's height; the same cells draw the Book strip.
- **Strip** (`panels/film.rs`): `film::show` replaces the old strip in the loupe and the other modules when the look is on
  (`detail.rs` calls it behind `look::dense`). Clicks, drags (Map geotagging, Custom Order), Tab focus, stack marks and the
  registered ids (`film:<id>`, `filmstack:<id>`, `filmmarks:<id>`, `badge:missing:<id>`) are the strip's old contract.
- **Speed**: `tests_film_strip.rs` pins the marks and has an ignored timing test (`OLD_STRIP` switches the old strip on
  in tests); with 1,640 photos a frame takes the same time as before (within 3 %).

## The window frame (package nui-frame)

- **Menu bar and top bar** (`panels/topbar.rs`): in the look the bar is `look::film::MENU_BAR` high with the menu titles on the left,
  the search field sunken in the middle with the AI key and the filter key beside it, and the cloud, help, share, import and
  appearance keys as one joined group at the right.
- **Module bar** (`module.rs`): one group of keys (`look::film::MODULE_W` each) with the open module lit; the quick bar keeps the
  room between the plate and the keys.
- **Bottom toolbar** (`panels/bottombar_dense.rs`): view modes, sort, stars, flags, labels, zoom and Auto Sync as keys in one
  bar; Print and Slideshow take the same bar height. Registered ids are as before (`icon:*`, `module:*`, `star:bottom:N`,
  `toggle:autoSync`).

## Settings pages and managers (package nui-settings)

- **Cards** (`panels/settings_cards.rs`): a page calls `Cards::begin`, then `card` / `card_help` once per group
  (`card_help` adds the `?` help link), then `end`. In the look a card is a sunken tray with its rows inside, in two columns
  from 760 points wide and one below; Classic and Modern keep the old heading and rows. Pages that are one stream of rows
  (and those of other panels) run in one card through `settings_cards::single`, where each `settings::heading` opens the next card.
- **Rows** inside a card use `dialog_frame::card_form`: labels right-aligned in a column that is a third of the card,
  controls and notes in the column beside it. A choice that fits one row is a row of joined keys, any other a drop-down
  (`dropdown:{id}`); `settings::leave_room_for_help` keeps a `?` after joined keys on their line.
- **Window**: `settings_screen::window` draws the shell of `dialog_look` (header bar with the title and a close key, then the body
  inside one gutter) and opens 1040 points wide; the Settings Categories choice (Left or Top) still applies.
- **Presets Manager** and **Profile Manager** (`presets_manager/dense.rs`, `profile_manager/dense.rs`): two panes, groups on the
  left and the items of the chosen group on the right, with the same drag and drop and the same registered ids as before.
- Pictures of every page: `SETTINGS_LOOK_DIR=<folder> cargo test -p lcc-ui-egui --lib tests_settings_look`
  (`SETTINGS_LOOK_LIGHT=1` for Silver).

## Dialogs (package nui-dialogs)

- **Shell** (`dialog_look.rs`): in the look every dialog opens in `look::rows::window_frame` with a header bar (`title_bar`: the
  title and a close key), the body inset by one gutter (`body_frame`) and the foot keys of one size (the widest name, never
  narrower than two number boxes). Classic and Modern keep their dialog frame.
- **Delete Photos**: three keys; Remove from Catalog is the blue default, Delete from Disk stands at the left of the row.
- **Forms**: kit slider rows (`dialog_look::slider_row`, used by `kit_gap`, `kit_linear`), number fields, joined Capture Time keys,
  two-column View Options, chevron sections in Advanced Search and the Copy/Paste Settings trees in a card of their own.
- Pictures of the dialogs: `NUI_SHOTS=<folder> cargo test -p lcc-ui-egui --lib small_dialogs_draw_in_the_compact_look`.

## Messages and Activity (package nui-dialogs, part 2)

- **Messages** take the kit's window face and list-size text (`toast::Look::dense`); sizes stay as they were, so the stack keeps its room for each. The Undo message's key is a kit key.
- **Activity**: a head ("Activity" and Stop All), and a Cancel key in place of the cross on each row; Pause and Settings keys stay where they were.
- **Notices** with one button show it as the default (blue) key; keys of one height.

## Library grid (package nui-grid)

- **Cells** (`panels/grid_look.rs`): the grey cell of the kit with the picture on it, the file name and type in a header, and the rating, flag, edit and label marks in a foot. Classic keeps its cell (`cell_classic`); the new look picks its cell when the Compact layout is on.
- **Compare and Survey** captions take the kit's text and marks; unnamed faces take the kit's face frame.
- Left for later: the filter bar rows and the People and person-page cards.

## Left panels (package nui-left)

- **Library, Develop and Import columns**: the kit's panel header, 20 px rows, a tray for each group of rows (closed groups next to each other share one), and the foot bar with its two keys (Import and Export, Copy and Paste).
- **Navigator**: the photo in a tray of its own at the full width of the column, with Fit, Fill, 1:1 and a custom level as one joined strip in the header.
- **Presets** and **Versions**: preset groups as trays; the version rows carry a small picture, the name and the time; Named and Auto as card tabs.
- **Publish services** and **Import sources** take the same rows. Classic draws as before.

## Library right panel and Import settings (package nui-libright)

- **Library right column**: Quick Develop, Keywording, Keyword List and Metadata as cards on the kit's form: a label column, 22 px rows, joined keys for the stepping buttons, tabs over the keyword chips, the keyword set drop-down and the sync bar at the foot.
- **Metadata**: its own dense form (`panels/metadata_dense.rs`), with the preset drop-down and Copy / Paste.
- **Import tab**: the settings column on the same form (Transfer, Into, folders, rename template, Apply cards), and the bottom bar with Show, Take and Import. Narrow columns read whole: Transfer and Previews take two rows, the Into path keeps its drive and its end.
- Classic and Modern draw as before.

## Develop panels (package nui-develop)

- **Top of the right column**: the histogram in a dark well with its reading row (Original Photo, the mode drop-down, the shot info), the joined tool strip (Edit, the tools, Reset), the Tools row (tool profile drop-down and its settings key), Auto / B&W / HDR as keys, and the white balance row.
- **Sections**: each group of sliders is a card with its name in the label column (Tone, Presence, Sharpening, Noise Reduction, Lens Corrections, Effects, Calibration and the rest); Primaries, HSL and the Tone Curve use card tabs and a footer row; Retouch, Lens Corrections, Transform, Point Color and Color Grading take the same cards.
- **Crop tool**: its own panel with Aspect, the rotate and flip keys, Angle, Straighten, Auto and Constrain to Image.
- Classic and Modern draw as before; the tool profiles, Contrast Mode, Lens Blur, Glow and Vignette style keep their places.

## Masks and Remove (package nui-masks)

- **Masks panel**: Create New Mask as a grid of keys in a card, the Masks list with pictures, eye, add and delete keys and sub-masks, the Add / Subtract / Intersect / Invert row, Refine Edges and Feather, the overlay card and the Effect and Amount rows.
- **Local adjustment sliders** sit in cards under section bars; Curve, Color Mixer and Point Color are section bars of their own.
- **Brush, Remove and Red Eye**: the brush settings, the selected spot, the Special card (Cables, Dust) and the Generative Fill keys use the same card rows.
- Classic and Modern draw as before; the detached mask list, Path and Lasso masks and the other mask tools keep their places.

## Filter bar, People cards and photo menu (package nui-followup)

- **Filter bar**: kit keys and drop-downs in aligned rows, five stars in a sunken field, Raw/Edited and Save/Clear/Presets at the right, including the no-label key and the type picker.
- **People and person pages**: face cards use the grey of a grid cell, the count badge and the name under the face, and a white border on the open person.
- **Photo menu**: the right-click menu lists the shortcut of each command in a column of its own.
- Classic and Modern draw as before.

## Export (package nui-export)

- **One Export popup** over whichever module shows: File > Export, Shift+Cmd/Ctrl+E, the Export commands and the Export key all open it, and Esc closes it. The photos stay where they are.
- **Preset groups** on the left: built-in and your own groups, drag a preset to move it, tick several presets and one press runs them all (the key reads "Export 412 x 2"). While an export runs the key reads "Add to queue".
- **Settings** on the right in cards: Save to, File name, File settings, Image sizing, Sharpening, Photo info, Watermark and After export. The bottom bar says what will be written and where.
- **File name** has name blocks as pills, a name preset menu, Start at N and the first file name as it will be written. Rename uses the same box and remembers it per library.
- The popup keeps its width while the pointer moves over it.
- Classic and Modern keep the Export module and the Export dialog as before.
