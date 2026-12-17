# Accessibility

egui publishes an [AccessKit](https://accesskit.dev) tree (VoiceOver/macOS, Narrator/Windows, Orca/AT-SPI Linux). Enabled in `apps/app/Cargo.toml` via eframe's `accesskit` feature; disabled on web (no egui web screen-reader bridge).

## Screen-Reader Coverage

- **Built-in egui widgets:** self-named from text; report value/state.
- **Custom widgets (`crates/ui-egui/src/widgets.rs`):** develop sliders (name + value), icon buttons (tooltip), section headers, grid thumbnails (filename, rating, flag, label), `widgets::stars` ("Rating N").
- **Hand-painted / hint-only widgets:** named via `crates/ui-egui/src/access.rs` (`button`, `choice`, `named`, `label`, localized). Covers module picker, identity plate, Map (canvas, pins, zoom, search/location), Book (templates, cells, filmstrip, text), Slideshow/Print/Web side panels (text, password, colour), Metadata (fields, stars, colour labels), Navigator.
- **Focus & keyboard (`shortcuts.rs`, `canvas_nudge`, `canvas_keys.rs`):**
  - Tab / Shift+Tab follows draw order (top-to-bottom, left-to-right).
  - Crop: arrows move frame, ⌥+arrows move right/bottom edge (1% per press, ⇧ ×10, 1 undo step).
  - Other tools: ←/→ step photos; handles (crop, spots, red-eye, gradient, mask pins) and brush have focusable stand-ins (`canvas_keys.rs`). Return toggles brush down; arrows paint while down (`tests_canvas_keys::the_brush_paints_by_keyboard`).

## Tests

- `crates/ui-egui/src/tests_access.rs`: runs demo library headless with AccessKit on, visits every module, fails on any interactive node without label, value, description, or `labelled_by`. Covers Map, Book, Slideshow, Print, Web, Library (module picker, Navigator, Metadata).
- `tests_access::library_and_develop_core_widgets_are_named`: checks Library grid cells, Develop sliders, panel headers, buttons.

## Upstream Candidates (untested / unnamed shared widgets)

- egui scroll bars (`Role::ScrollBar` without label)
- Filmstrip cells (`crates/ui-egui/src/panels/detail.rs`, `film` ids — should use filename)
- Top bar search (`panels/topbar.rs`, `field:search`)
- Keywording (`panels/keywording.rs`: entry, painter)
- Keyword List (`panels/keyword_list.rs`: filter, row checkbox, "show photos" arrow)
- Quick Develop (`panels/quick_develop.rs`: `qd-…-0..3` arrow steppers)
- `TextField` (`crates/ui-egui/src/text_field.rs`: takes no accessible label; callers must use `access::label(&response.response, …)`)
- `widgets::stars` (1-line `access::label` fix in Chromaforge)
