# Focus points

Reads camera AF focus point metadata and overlays/zooms to it for sharpness culling (beyond Lightroom parity: `LR-VIEW-FOCUSPOINT`).

## Behavior & API

- **View ▸ Loupe Info ▸ Show Focus Point** (`⌥F`; `view.focusPoint {on?}`): off by default, persisted in app settings. Draws green corner brackets in Detail, Compare, and Survey; follows rotation, flips, and crop (hidden if cropped out).
- **View ▸ Loupe Info ▸ Zoom to Focus Point** (`view.zoomToFocus {on?}`): on by default. `Z`/`Space` zoom centers on:
  1. AF focus point (active photo in Compare, which shares one pan), else
  2. Main subject's sharpest open eye (from culling eye strip) or largest detected face, else
  3. Last zoom position. Clicking the image still zooms to the clicked point.
- **Info panel:** *Focus* row formats `mode · area · tracking` (e.g. `AF-C · Wide · Animal Eye Tracking`).
- **Command / MCP schema:** `photo.inspect` and `chromaforge://photo/active` expose `meta.focus`:
  `{rect: {x0, y0, x1, y1}, mode?, area?, tracking?}` (normalized upright/EXIF-oriented coordinates, y down; key omitted when absent). `view.zoomToggle` returns `{focus: [x, y]}` when centered on a focus point.
- **Storage:** Read-only camera metadata; never written to XMP; omitted from catalog JSON when unknown (backward-compatible).

## Background Backfill (`focus.pump` / `photo.readFocusPoints`)

Reads focus data for previously imported libraries on launch without full-file reads:
- **Eligibility:** Catalog photos with no `meta.focus`, not in `focus-scanned.bin`, supported camera (the Sony bodies in `SONY_MODELS`, any Canon, the Nikon bodies in `NIKON_MODELS`), extension ARW/CR3/CR2/NEF/JPEG. A photo imported from a Lightroom catalog whose original was not read yet is left out unless named in `ids`: reading the original brings its focus point.
- **Header-only read (`lcc_meta::focus::read_header`):** Walks TIFF/IFD0 → Exif IFD → MakerNote IFD (or JPEG EXIF segments; CR3 `moov` box ≈ 35 KB on EOS R5 C) via ranged byte requests. Bounded to 12 rounds and 2 MB total (exceeding treats as no point). α1 / A7S III metadata sits in first 16 KB (one 32 KB read vs. 50–120 MB). Verified identical to whole-file reads on 109 α1 / A7S III ARWs (83 with points).
- **Pacing & UI:** Single worker thread in path order; pauses during UI drag/type/scroll and yields to preview renders. Activity row **Reading focus points** (`n of N`, `✕` cancels). Manual trigger: **Metadata ▸ Read Focus Points** (`photo.readFocusPoints`). Measured on 5400 rpm USB disk (cold cache, 200 α1/A7S III ARWs): `1.9 s` (~100 photos/s, 32 KB each).
- **Persistence:** Commits every 200 photos or 3 s without undo step or XMP write, guarded against deleted/moved/relinked files. Photos with no focus point are recorded in `<library>/focus-scanned.bin` keyed by decoder version tag (resets when new camera support is added); offline/unreadable files are retried next launch.
- **Command:** `photo.readFocusPoints {ids?, wait?}` (`ids` forces re-read even if scanned; `wait: true` returns `{last: {total, done, found, none, unavailable, bytesRead, seconds, cancelled}}`). CLI: `lcc-cli run --library DIR photo.readFocusPoints wait=true`. Frame loop calls `focus.pump {pace}`.

## Camera Formats & Validation

### Canon (`crates/meta/src/focus_canon.rs`)
- **Bodies:** Any CR3/CR2/JPEG with `AFInfo2` or `AFInfo3` (verified on EOS R5 C CR3s from 2 bodies).
- **Container:** CR3 stores MakerNote in `CMT3` inside Canon `uuid` box; CR2/JPEG use headerless MakerNote IFD.
- **Layout:** `int16` fields (public ExifTool `AFInfo2` tag names): size, `AFAreaMode`, `NumAFPoints`, `ValidAFPoints`, Canon image size, AF image size, then per-valid-point widths, heights, x, y from frame center (**x right, y up**), then in-focus bitmask. `AFAreaMode == 0` (manual) or zero/invalid frame yields no point. Unmapped area modes format as `AF area <n>`.

### Sony (`lcc_meta::focus::SONY_MODELS`)
- **Bodies:** `ILCE-1` (α1) and `ILCE-7SM3` (A7S III) only (unchecked bodies omitted rather than showing wrong boxes). Verified against black-box ExifTool output on 333 ARWs (180 α1, 153 A7S III; 12 portrait/upside-down, 54 APS-C/reduced): 0 mismatches.

| MakerNote tag | Layout | Notes |
|---|---|---|
| `0x2027` `FocusLocation` | `4 × int16u`: frame W, frame H, x, y | Sensor landscape coordinates (e.g., 8640×5760 portrait, 5616×3744 α1 APS-C) |
| `0x2037` `FocusFrameSize` | `int16u` W, `int16u` H, 2 zero bytes when none | 0 in MF; AF-C fallback when missing: 3% of short edge |
| `0x201b` `FocusMode` | `int8u`: 0 Manual, 2 AF-S, 3 AF-C, 4 AF-A, 6 DMF, 7 AF-D | |
| `0x201c` `AFAreaModeSetting` | `int8u`: 0 Wide, 1 Center, 3 Flexible Spot, 11 Zone, 12 Expanded Flexible Spot, 13 Custom AF Area | |
| `0x2021` `AFTracking` | `int8u`: 0 Off, 1 Face tracking, 2 Lock On AF | |
| `0x9402` bytes `0x16`/`0x17` | Enciphered: focus mode (low 7 bits) + AF area mode (0 Multi, 2 Spot, 3 Flexible Spot, 11 Zone, 14 Tracking, 15 Face Tracking, 20 Animal Eye, 21 Human Eye, 255 Manual…) | Read only when `0x9402` focus mode matches `0x201b` |

- **Cipher (`0x94xx`):** Bytes `p < 249` encode as `p³ mod 249` (249–255 unchanged); bijective mod `249 = 3 × 83`, inverted via lookup table.

### Nikon Z (`crates/meta/src/focus_nikon.rs`)
- **Bodies:** `Z 5`, `Z 6`, `Z 6_2`, `Z 7`, `Z 7_2`, `Z 8`, `Z 9`, `Z6_3`, `Z f`, `Z fc`, `Z 30`, `Z 50` (`NIKON_MODELS`). Every record version read (`0300`, `0301`, `0400`, `0401`) has an off-centre box checked on a picture. The samples of `Z 6_2`, `Z f` and `Z 50` (CC0, raw.pixls.us) focus on the centre, so for those three the position read is checked against ExifTool and not an off-centre box. `Z 6` samples are Medium and Small raws; no raw taken in a DX crop on a full-frame body has been checked. `ZR` (version `0402`, only manual-focus files seen), `Z50_2`, `Z5_2` and the rest are omitted until their files are checked.
- **Record:** maker-note `0x00b7` AFInfo2, versions `0300`/`0301` and `0400`/`0401`, not enciphered; offsets in the module docs. `0x0007` FocusMode gives the mode.
- **No point:** manual focus (`MANUAL`: the camera still records a parked frame), no coordinates (nothing focused on, or only a set of grid points), zero size, centre outside the image.
- **Not covered:** DX crop mode on a full-frame Z body has not been checked against a file.

### Nikon DSLRs (`crates/meta/src/focus_nikon_dslr.rs`)
- **Bodies:** `D300`, `D3`, `D3S`, `D3X`, `D4S`, `D5`, `D500`, `D7200`, `D810`, `D850`. Boxes drawn on pictures for each; every DSLR file of the sample that records a point gets a box. The `D7200` files all use the centre point, so its map is checked there only. Other bodies with a map available (`D4`, `D700`, `D800` and more) stay off until files are checked. `D100`, `D1` and `D2` bodies record the older AFInfo (`0x0088`) and have no map.
- **Record:** `0x00b7` AFInfo2 `0100`/`0101`: the module's points by number, not positions. The box covers the points in focus, else the primary point. Live view records its own coordinates.
- **Positions:** `crates/meta/src/nikon_af_points.rs`, generated from the Focus-Points plug-in (Apache-2.0; see `NOTICE`). A crop (CropHiSpeed `0x001b`: DX, 1.3x, 3:2…) moves and scales them; a point outside the crop gives no box.

### Suppression Rules (No Focus Point Stored)
- Unsupported body, missing/malformed tags, zero frame size, or center outside frame.
- Manual focus (`0x201b == 0` or `0x9402` area == Manual; 83/91 sampled MF files had stale parked positions). DMF keeps its point.
- Exact frame center when AF area is `Multi` (Wide with no target; 7/34 sampled AF Multi files). Centered Spot/Zone/Flexible Spot is kept (49/111 sampled files).

## Code & Tests

- `crates/meta/src/focus.rs`: bounded decoder + `CHROMAFORGE_FOCUS_SAMPLES=<dir>` test.
- `crates/meta/src/focus_read.rs`: header-only reader + parity/byte-count tests on intact/truncated/corrupt files.
- `crates/engine/src/focus_scan.rs`, `crates/engine/src/tests_focus_scan.rs` (`CHROMAFORGE_FOCUS_FILES=<list>`), `crates/ui-egui/src/focus_scan.rs`.
- `crates/ui-egui/src/panels/detail.rs` (`focus_box`, `focus_pan`, `draw_focus_point`), `crates/ui-egui/src/tests_focus_point.rs`.
