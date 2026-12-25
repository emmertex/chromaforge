# UI parity

Assessment of UI/UX vs Lightroom Classic / Lightroom desktop. Menu/shortcut rows live in [parity-checklist.md](parity-checklist.md) (sections Y, Z, Classic keys); visual references in `plan/lightroom/` (`10-observed-ui.md` + screenshots, gitignored).

## Counts (2026-10-10)

- Engine commands: 226 (`crates/engine/src/cmd/`, 30 modules).
- UI commands: 143 (`UI_COMMANDS`, `crates/ui-egui/src/menus.rs`, 73 shortcutted) + 10 language commands + 23 `ALIASES` (`crates/ui-egui/src/shortcuts.rs`) + keymap editor.
- Develop controls: 122 + 10 indexed templates (`crates/develop/src/controls.rs`).
- Checklist: menus 95.3% (86 rows), desktop shortcuts 94.4% (81 rows), Classic extras 48.2% (82 rows).
- Modules/sites: 31 panel modules (`crates/ui-egui/src/panels/`), 26+ context-menu sites.

## Area assessment

| Area | Target | App | Ready | Gaps |
|---|---|---|---:|---|
| Layout & views | Lr grid/detail/edit; Classic modules | Photo Grid, Square Grid, Detail, Compare, Survey (≤48), Before/After, People, quick slideshow, Secondary Display, filmstrip | 75% | no Classic module switcher (by design) or output modules; dark theme only |
| Develop panels & sliders | Light, Color, Effects, Detail, Optics, Geometry, Lens Blur, Calibration | all global sliders; scrub, double-click reset, Alt-drag previews | 80% | Lens Blur, Calibration depth; slider feel/Shift-drag unmeasured |
| Crop, Upright, handles | handles, aspect lock, angle, overlays (`O`/`⇧O`), guided Upright | all implemented; overlay cycle on `⇧O` | 85% | crop cutout opacity (15.5) |
| Masking tools | brush (A/B, flow, density, auto mask, pressure), linear/radial, range, AI, pins | brush, linear, radial, colour/luma range, add/subtract/intersect/invert, masks panel, pins | 65% | no pen pressure, depth range, AI masks |
| Remove / heal | content-aware, heal, clone, visualize spots | heal, clone, auto source, visualize spots, red/pet eye | 65% | generative remove, detect distractions |
| Zoom & navigation | Fit/Fill, 1:16..16:1 (6%–1600%), Navigator, Space pan | Fit/Fill, 6%–1600%, pinch, pan, Navigator-like, Space-held hand | 90% | `LR-VIEW-ZOOM` tiled zoom windows everywhere; diagnostic overlays (Visualize Spots, Point Color range, HDR range) still render whole frame |
| Library culling & metadata | ratings, flags, labels, painter, keywording, metadata, filter bar | ratings/flags/labels + advance, keyword list/sets/box, metadata, smart albums, filter bar | 85% | painter tool, quick collection, some Classic keys |
| Shortcuts | Lightroom desktop & Classic keymaps | desktop keymap + Classic additions, editable | 85% | deliberate conflicts below; no Classic keymap layer |
| Context menus | everywhere | 31 sites via `widgets::context_menu` (`crates/ui-egui/src/widgets.rs`); right-click while open closes & reopens at new spot incl. same widget (#1877 fixed) | 70% | unaudited item-by-item |
| Text fields | native editing | custom `TextField` (`LR-BEHAV-TEXTFIELD`) | 70% | IME & selection edge cases |
| Accessibility | VoiceOver/Narrator, keyboard nav | AccessKit audited across views/panels/dialogs; named controls, slider value/range/step, keyboard canvas handles | 75% | brush strokes & red-eye ellipses require pointer; untested with live screen reader |
| Feel & responsiveness | GPU sliders (15.3) | ≤16 ms GPU slider budget; background renders | 75% | half-res colour NR, 100k grid test |
| **Overall** | | | **~70%** | weighted: develop/library 60%, tools 25%, rest 15%; remaining **40–70 h** |

Remaining breakdown: zoom detail 8–15 h, brush pen pressure 3–6 h, accessibility 10–20 h, Classic keymap layer 4–8 h, context menus 4–8 h, text-field/IME 4–8 h.

## Shortcuts

- Verified against `plan/lightroom/06-shortcuts.md`; `no_conflicting_bindings` (`crates/ui-egui/src/shortcuts.rs`) enforces uniqueness.
- **M16.1 aliases**: `⌘D` Select None, `⇧E` Export, `Space` Toggle zoom, `⇧M` Create Version, `⇧X` Reject+advance, `⇧U` Unflag+advance; `⇧Y` kept on Before/After Split (removed from History); UI commands take precedence over underlying engine bindings for `W` and `⇧⌘I`.
- **Space hand (#1895, `crates/ui-egui/src/space_hand.rs`)**: holding Space over Crop/Masking/Remove/Red Eye/pickers activates temporary Hand/Zoom (click zooms, drag pans; tap toggles zoom on release; auto-repeat ignored).

### Deliberate binding differences

| Action | App | Lightroom desktop | Reason |
|---|---|---|---|
| Pick flag | `P` | `Z` | `Z` = zoom toggle (Classic) |
| Photos panel (left) | `⌘⇧L` | `P` | `P` = Pick |
| Expand/collapse edit sections | `⌘1–⌘9`, by position | `⌘1–6`, fixed | the keys follow your section order, in every module |
| Histogram | `⌘⇧H` | `⌘0` | `⌘0` = Fit |
| Square Grid | `⇧G` | — (`⇧G` = Guided Upright) | Guided Upright is a button in Crop |
| Tool Overlay cycle | `⇧H` (Auto/Always/Selected/Never) | `H` (Classic) | `H` = Remove |
| Export dialog | `⌘⇧E` (+ `⇧E`) | `⇧E` | no Edit in Photoshop |
| Crop overlay cycle | `⇧O` | `O` | `O` = mask overlay |
| Create Version | `⌘⇧S` (+ `⇧M`) | `⇧M` (Win `Ctrl+⇧S`) | — |
| Select None | `⌘⇧A` (+ `⌘D`) | `⌘D` | — |

### Library & navigation keys

- **Culling (`KEYC-RATING`)**: `0–5`, `6–9`, `P/X/U` reach egui on macOS despite native menu (PR #261, #283); `Shift+` applies and advances once (#1707); `[`/`]` rating in grids; `` ` `` flag cycle (`photo.cycleFlag`); `⌘↑`/`⌘↓` raise/lower flag; `\` filter bar; `⌘L` `library.toggleFilters` (G28). Details: [library-shortcuts.md](library-shortcuts.md).
- **Keywords (`KEYC-METADATA`)**: `⌘⇧K` (`Ctrl+Shift+K` Win/Linux) runs `panel.editKeywords` (opens Keywords panel/Keyword List and Edit Keyword Tag dialog for selected keyword; no-op if none). Tests: `crates/ui-egui/src/tests_keyword_list.rs`.
- **Grid thumbnail size (`KEYC-COMPARE`)**: `=`/`-`/`+` adjust thumbnail slider (90–480 pt; 1 col in Square Grid, next row-count step in Photo Grid, 30 pt in People; switches from Loupe to last grid). `Ctrl`/`⌘` + wheel and the slider go in fixed steps in the two library grids (20% in Photo Grid, 1 col in Square Grid) and keep one photo in place. `⌘=` opens active photo in Loupe at Fit (`⌘=`/`⌘-` stay Zoom In/Out in Loupe).
- **Grid navigation (`KEYC-COMPARE`)**: `Home`/`End` jump to first/last; `Shift+Arrow` / `Ctrl+Shift+Arrow` extend selection without deselecting (disabled outside grids, in fullscreen/text fields/dialogs, or if overridden). `Cmd+O`/`Ctrl+O` opens Catalog. `Shift+H` cycles Tool Overlay (#224); Histogram moved to `Cmd+Alt+Shift+H` in Alternative set (`Cmd+Shift+H` Always-show Tool Overlay, `Ctrl+Shift+H` HDR with Last Settings on Win/Linux). Tests: `crates/ui-egui/src/tests_keymap.rs` (macOS native `Cmd+O` untested headless).
- **Missing**: `Tab`/`⇧Tab` (Tab reserved for focus nav), `F5`, unverified platform defaults (`⌘M`/`⌘H`/`⌘Q`/`⌘W`).

## Accessibility audit

- Test: `crates/ui-egui/tests/it/accessibility.rs` validates AccessKit tree across Photo Grid, Square Grid, Detail, Compare, Survey, Reference, 10 right panels, and 13 dialogs (names on controls, slider min/max/step/value, dialog titles).
- Fixes (2026-10-12, 47 view/tool + 11 dialog issues): `TextField` auto-names from `.label`/hint, plain egui fields via `widgets::named`, slider Increment/Decrement + range metadata, Auto Stack time slider named, ~50 hand-drawn icons/tiles/rows exposed as named buttons, top-to-bottom Tab order verified.
- **Canvas keyboard control (`crates/ui-egui/src/canvas_keys.rs`, `tests_canvas_keys.rs`)**: invisible focusable stand-ins for Crop (4 corners, 4 edges, whole box via `crop.drag`, `Return` applies), Remove (target/source per spot, "New spot" at center, `Return` creates), Masking (radial edges + rotation, linear start/end, mask pins). Arrows move by 0.5% (Shift: 5%), 1 undo step/press.
- Remaining: pointer required for brush strokes & red-eye ellipses; untested with real screen reader.

## Reference view lifecycle

- `Escape` returns Reference → Detail (preserving edits/active photo) → Grid; dialogs/tools/Lights Out retain higher-priority `Escape`.
- Pin persists when leaving view; cleared on successful Open/New Catalog (IDs are catalog-local). Refused catalog switches keep pin.
- `photo.setReference` rejects missing/Recently Deleted photos without clearing pin. Deleting pinned photo stops rendering it and falls back to live active photo on re-entry; restoring allows re-pinning.
- Verified against upstream `76b5377` failures and Win x64 RTX 5080/DX12 (1400×900 native); control-channel tests do not cover OS-level keyboard routing.
