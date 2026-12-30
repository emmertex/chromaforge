# Library ratings, labels and flags

Shortcuts for Photo Grid and Square Grid (public Lightroom Classic reference behaviors checked 2026-10-08 / 10-13 / 10-24; no Adobe data).

| Key | Action | Notes |
|---|---|---|
| `Enter` | Open active photo in Detail | Preserves selection; no extra Detail action |
| `Cmd/Ctrl+Shift+D` | Select Only Active Photo | Edit menu; works in any view with active photo |
| `Cmd/Ctrl+Shift+K` | Edit Keywords | Opens Keywords panel & Edit Keyword Tag for active list keyword |
| `0` / `1`–`5` | Clear / set star rating | `Shift+0..5` sets + advances |
| `[` / `]` | Decrease / increase rating (±1, clamped 0–5) | 1 undo step/selection; in Detail/Masking/Remove resizes brush (`Shift` = feather) |
| `6`, `7`, `8`, `9` | Set red / yellow / green / blue label | `Shift+6..9` sets + advances; Purple & Clear Color Label have no default key |
| `P` / `X` / `U` | Pick / Reject / Unflag | `X` swaps aspect in Crop panel; `Shift+P/X/U` (also `Shift+Z` pick) flags & advances in all photo views (`Shift+P` unbound from Presets) |
| `` ` `` (grave) | Cycle flag (`unflagged → pick → reject → unflagged`) | Logical grave key (`photo.cycleFlag`); per-photo step in mixed selections |
| `Cmd/Ctrl + ↑ / ↓` | Raise / lower flag (`reject < unflagged < pick`) | Per-photo step, clamped at ends |
| `\` (backslash) | Toggle Filter Bar (Grid) / Show Original (Detail, Full-screen `F`) | View → Filter Bar (`Shift+F`) works everywhere |
| `Cmd/Ctrl+L` | Enable Filters toggle | |
| `Cmd/Ctrl+Alt+Shift+C / V` | Copy / Paste Metadata | |
| `Home` / `End` | Select first / last photo | Grid only; listed under Fixed keys |
| `Shift` / `Ctrl+Shift` + arrows | Extend selection to prev/next cell or row above/below | Grid only; never deselects; stops at top/bottom row |

Enter opens the active photo without changing the selection. Text fields, dialogs and open popups keep the key; a custom Enter binding takes precedence. In Detail, Enter is a tool's Done (Crop, Remove, Red Eye, Masking); on a video clip with no tool open it gives the clip's playback controls Space and the arrow keys, and takes them back ([video.md](video.md)).

- **Scope & modifiers:** Grid keys act on all selected photos (1 Undo/Redo step); Compare & Survey act on active photo. Auto Advance advances once (even with `Shift` held) and stops on last photo. Shifted number keys use physical digit key (`!` → `Shift+1`); letters follow layout. Text fields, dialogs, and popups consume input first; custom bindings in **Help → Keyboard Shortcuts** take precedence.
- **Colour labels:** Overlay notification (*Settings → Notifications → Image and Library edits*) reports label/custom name (no toast). Shown on square-grid surround, photo-grid footer, and Detail filmstrip surround (keeps white active outline).
- **macOS native menus:** Display plain-key hints while egui executes unmodified keys; AppKit only intercepts Command/Control/function-key shortcuts (adapted from upstream PR #261 `4e012a59` / issue #283).

## Grid Thumbnail Size

- `=` / `+` enlarges, `-` shrinks within `90–480 pt` (commands `view.thumbSizeUp` / `view.thumbSizeDown`, returning `{"size"}`, persisted):
  - **Square Grid:** ±1 column; **Photo Grid:** next size changing a row count (excluding final orphan row); **People:** ±30 pt.
  - **Detail (loupe):** switches to last-shown grid and resizes. Inactive in Compare, Survey, Reference, and text fields.
- `Cmd/Ctrl + wheel` (Photo Grid, Square Grid, the Import tab's grid): larger or smaller, one notch per step. Steps are 20% apart in Photo Grid and one column in Square Grid. The size slider uses the same steps; the keys keep theirs.
- **The photo that stays in place:** under the pointer for the wheel; for the slider and the keys the active photo if on screen, else the middle one. In Square Grid with date headings it keeps its height and moves to its new column. At the top or end of the library it may move.
- Photos glide to their new places (150 ms; not with **Reduce motion**).
- `Cmd/Ctrl + =` / `Cmd/Ctrl + -`: Zoom In / Out in loupe; in Grid, `Cmd/Ctrl + =` opens active photo at Fit (`Cmd/Ctrl + -` no-op).
- **Export module:** `Z`, `Space`, `Cmd/Ctrl + =`, `Cmd/Ctrl + -` and `Cmd/Ctrl + Alt + 0` zoom its preview, not the loupe; `Cmd/Ctrl + 0` fits it (there only).

## Keyword Sets

- `Alt+1`–`Alt+9`: toggle keyword 1–9 of active set on selected photos.
- `Alt+0` / `Alt+Shift+0` (`keyword.nextSet` / `keyword.previousSet`, returning `keyword.sets`): cycle sets (`Recent Keywords` ↔ saved sets, wrapping at ends; reassignable).
