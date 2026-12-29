# Control protocol

Loopback JSON-lines TCP server (`127.0.0.1:PORT`, default `7980`): `chromaforge --control 7980` or `CHROMAFORGE_CONTROL_PORT=7980`. One request/reply per line, ordered. First message must authenticate. Implementation: `crates/ui-egui/src/control.rs` (methods), `apps/app/src/control_server.rs` (transport), `crates/engine/src/control_auth.rs` (auth).

```text
→ {"id": 0, "method": "auth", "params": {"token": "<64 hex digits>"}}
← {"id": 0, "ok": true, "result": {"authenticated": true}}
→ {"id": 1, "method": "engine.execute", "params": {"command": "photo.rate", "params": {"rating": 4}}}
← {"id": 1, "ok": true, "result": {"changed": 1}}
```

## Metadata in image files (JPEG)

Commands that set the catalog against the metadata inside the image files themselves, never against sidecars. Only JPEG originals of the catalog take part; every other photo is reported as `unsupported` with the reason in `why` (`format`, `virtualCopy`, `browsed`, `previewOnly`, `notAFile`, `deleted`).

- **`photo.checkEmbeddedMetadata`** `{ids? | scope?: selection|view|all | folder? | album?, background?: false}`: reads each JPEG's header (Exif, IPTC and the XMP packet, as an import reads them), compares it with the catalog per category and records what it saw in the catalog. It changes no metadata and writes no file. Result: `{command, preview, total, done, cancelled, ids, counts, photos: [{id, state, changed: [category], why?, error?}], truncated}`; `photos` lists at most 500 photos, `counts` and `ids` cover them all. With `background: true` it returns `{started, total}` and `photo.embeddedMetadataPump {budgetMs?: 10}` does the work a few milliseconds per call (`{running: true, done, total}`, then `{running: false, result}`), with an `embeddedCheck` row in the activity stack that can be stopped. One such job runs at a time.
- **`photo.embeddedMetadataStatus`** `{ids? | scope?}` → `{photos: [{id, state, pending, problem?}], counts, pending, truncated}`: the state as of the last check, with the catalog's side as it is now. No file is read.
- **`library.filterEmbeddedMetadata`** `{state}` shows the catalog photos in one state (`catalogNewer`, `fileNewer`, `conflict`, `unknown`, `inSync`, `unsupported`, `missing`, `unreadable`), or `mismatch` (one side or both changed, or they differ with no baseline), `pending` (a catalog change that is not in the file) or `problem` (the last read of the photo's own file was refused; a photo that takes no part, such as a virtual copy of one, is not shown and reports no `problem`). The list is fixed: run it again after a check.
- **`library.embeddedMetadataPreferences`** `{writeOnClose?, rating?, label?, pick?, title?, caption?, keywords?, people?, creator?, copyright?, gps?}` → the preferences, kept with the library. A category that is off is neither compared nor listed in `changed`. `pick` and `gps` are off by default. `writeOnClose` is stored for the writer, which does not exist yet.

States: `inSync`, `catalogNewer`, `fileNewer`, `conflict` (both sides changed, or one category changed here and another in the file), `unknown`, `unsupported`, `missing` (the file is gone or offline) and `unreadable` (the header or its XMP packet can't be read). Which side is newer comes from the baseline recorded in the catalog (catalog format 30) the last time both sides agreed on a category, never from file dates: a difference found without a baseline is `unknown`, not a guess. A JPEG whose XMP continues in an extended packet is `unsupported`.

Categories: `rating`, `label`, `pick`, `title`, `caption`, `keywords`, `people` (named face regions), `creator`, `copyright`, `gps`. A label name the catalog's label set does not know reads as no label.

### Embedded JPEG XMP import (partial)

`engine.execute` can first run `photo.previewEmbeddedJpegMetadata` with `{ "ids": [<photo id>], "onlyChanged": true }` to list catalog fields that an import would change. This is not a complete mismatch check: unstated fields are not compared and the newer side is unknown. Preview does not lock the file or the catalog, so they may change before import.

`engine.execute` can run `photo.readEmbeddedJpegMetadata` with `{"ids": [<photo id>], "confirm": true}`.
It imports stated XMP fields from the JPEG header into the catalog in one undo step, ignoring any
sidecar and leaving unstated values and develop settings alone. It does not read Exif/IPTC-only
fields, write the original, establish an embedded sync baseline, or implement lazy sync. Review
catalog metadata before confirming: stated fields can overwrite catalog values.

## Transport, auth & timeouts

- **Auth**: 32-byte (64-hex) token via `--control-token HEX` / `CHROMAFORGE_CONTROL_TOKEN`, or generated into `<config>/control-token-<port>` (0600 on Unix; printed to stderr if `CHROMAFORGE_CONFIG_DIR=""`). Non-`auth` first line or bad token replies error and closes socket. Clients: `lcc-cli run --connect`, `lcc-cli mcp --connect`, `docs/showcase/run.py`.
- **Limits**: max 16 concurrent clients; line ≤4 MiB; every line must be a UTF-8 JSON object with string `method` (rejects HTTP requests immediately and closes socket).
- **Timeouts**:
  - **UI-thread dispatch**: 60 s total; aborted & never run if unstarted for 5 s with no frame (e.g. minimized/occluded Wayland; use headless snapshots or `mcp` without `--connect`).
  - **Idle read timeout**: 5 min without incoming bytes while waiting for next request → sends `{"ok": false, "error": "control connection idle too long; closing the connection", "closed": "idle"}` and closes. Safe to reconnect and resend once if `"closed": "idle"` crossed an outgoing request; other disconnects leave state unknown.

## Automation profiles & acceptance rules

- Isolate via `CHROMAFORGE_CONFIG_DIR=<dir>` + `--library <dir>` (never `--memory` or `CHROMAFORGE_NO_PREFS` for persistence tests).
- Native acceptance must reject stderr `rendering headlessly` (triggered automatically if `ui.screenshot` gets no presented frame within 2 s).
- macOS native menu shortcuts bypass egui: use `ui.menu.invoke` (not `ui.key`) for command testing.
- Settling Detail view: poll `ui.inspect` until target `loupe.photo`, `loupe.source` is `render` or `cached`, `loupe.pending == false`, and render queues empty (or `loupe.failed != null`).
- Synthetic input caps: pointer/scroll coords in `[-1_000_000, 1_000_000]`; max 4096 queued synthetic events (exception: lone `up` release for `ui.pointer` / `ui.key`).

## Methods

| Method | Params | Result / Notes |
|---|---|---|
| `engine.execute` (`ui.menu.invoke`) | `{command, params?}` | Execute engine/UI command |
| `engine.commands` | — | List `{id, label, menu, shortcut, params, enabled}` |
| `ui.menu.list` / `ui.menu.tree` | — | Flat menu list / hierarchical menu bar (`{id, params?, label, shortcut?, enabled, checked?}`) |
| `ui.inspect` | — | Window, `loupe` (`source`, `pending`, `failed`, `region`, `regionBefore`), `scroll: {grid, filmstrip}`, active/selection, `perf` (`frameMs`, `logicMs`, `updateMs`, `maxUpdateMs`, `frameGaps`, `fps`, `gpu`, `gpuReason`, `gpuFallback`, `gpuWindowDevice`, `screenTextures`, `mainOnGpu`, `adjustQuality`, `loupeSteps`), `memory`, `export`, `notices`, `quitPrompt`, `import`, `tasks`, `activity`, `activityList`, `fileDialogs`, `copied`, `toasts`, `toastAction`, `osd`, `stack` |
| `ui.widgets` | `{filter?}` | Visible `{id, rect: [x, y, w, h]}` |
| `ui.clickWidget` / `ui.dragWidget` / `ui.hoverWidget` | `{id, count?, button?, fx?, fy?}` / `{id, toX?, toY?, dx?, dy?, steps?}` / `{id, fx?, fy?}` | Targeted widget input (`button: "right"` supported) |
| `ui.move` / `ui.click` / `ui.drag` | `{x, y, count?, button?}` / `{x, y, toX, toY, steps?}` | Raw screen-point input |
| `ui.pointer` | `{events: [{kind: down\|drag\|up, x, y}], alt?, shift?, cmd?}` | Normalized image-coord gesture (Detail) |
| `ui.key` / `ui.text` | `{key, action?: press\|down\|repeat\|up, cmd?, shift?, alt?, ctrl?}` / `{text}` | Keyboard / text (`Space` ignores `repeat`) |
| `ui.scroll` / `ui.zoom` | `{dx, dy, cmd?, ctrl?, shift?, alt?}` / `{factor}` | Scroll pan/zoom; pinch zoom at pointer |
| `ui.toast` | `{text, kind?: message\|error\|action\|sticky, key?, clear?, seconds?, button?, command?, params?}` | Toast control (text ≤500 chars, button ≤40, `seconds` 0.1–600) |
| `messages.settings` / `notifications.testFire` | `{size?, opacity?, displayMs?, position?, background?}` / `{kind}` | Message styling (`size` 0.5–2, `opacity` 0.1–1, `displayMs` 500–10000); test notification |
| `ui.clipboard` | `{action: cut\|copy\|paste, text?}` | Focused `TextField` clipboard |
| `ui.set` / `ui.resize` / `ui.zoomFactor` | partial state / `{width?, height?}` / `{factor}` | Defaults 1600×1000; UI scale 0.5–3 |
| `ui.dialog.confirm` / `ui.dialog.cancel` | — | Confirm/cancel open dialog |
| `ui.dropFiles` | `{paths: [...], hover?}` | Simulate OS drag hover (`dropOverlay`) or file drop |
| `ui.screenshot` / `ui.render` | `{path?, headless?}` / `{id?, size?, path?, inline?}` | Screenshot (CPU fallback after 2 s); photo PNG to file or base64 `png` |
| `activity.list` / `activity.cancel` | — / `{id}` or `{all: true}` | Inspect/cancel background tasks |
| `app.export` | `{preset?, dir?, path?, ids?, destinationMode?, subfolder?, background?, ...}` | Sync or background (`{background: true, total}`) export |
| `slideshow.get` / `set` / `renderSlide` | — / settings patch (`options`, `layout`, `overlays`, `backdrop`, `titles`, `playback`, `music`, `usePhotos`) / `{id? \| title?, size? \| width + height, template?, settings?, path?}` | Slideshow module settings; one slide as PNG (`docs/slideshow.md`) |
| `slideshow.applyTemplate` / `saveTemplate` / `renameTemplate` / `deleteTemplate` / `importTemplate` / `exportTemplate` | `{name}` / `{name, folder?, replace?}` / `{name, to}` / `{name}` / `{path}` / `{name, path}` | Module templates (user templates in the UI state, at most 1000; files ≤256 KB). One name rule and one lookup (exact name, else any case; two of a name are refused): `saveTemplate` refuses a name that is a built-in's, or one of yours, in any case, unless `replace: true` (then the stored name's case stays) |
| `view.slideshow` / `slideshow.play` / `preview` / `pause` / `next` / `previous` / `stop` | `{interval?, seed?, ids?}` / — | Impromptu show (photos in view, any module) / module playback |
| `slideshow.export` / `exportStatus` / `app.slideshowExport` / `dialog.slideshowExport` | `{format: pdf\|jpeg\|video, path \| dir + name?, size? \| width + height (not both), quality?, fps?, codec?: h264\|prores, container?: mp4\|mov, ids?, template?, settings?, wait?}` / — / same / `{format}` | PDF, JPEG seq, or H.264+AAC MP4 / ProRes MOV with music (16–8192 px; a movie 64–4096 px a side, at most 4096×2304, ≤3 h); background with `taskId` unless `wait`. A parameter it does not take, a `path` whose extension is not exactly the format's, a name the file system would change, a `settings` change past a limit (32 text lines, 64 tracks, 2000 characters a text) or a template named twice is refused; the reply's `replaced` / `stale` list files an earlier export left; `warning` says what went wrong without stopping it (unreadable music: a silent movie) and is in the message the background export ends with |
| `slideshow.exportJpeg` / `exportPdf` / `exportVideo` | as `slideshow.export` without `format`; `dir` (a folder dialog asks when neither `dir` nor `path` is given) | `slideshow.export` with the format fixed; `format?` only repeats it, except `exportVideo {format: h264\|prores}` which is the codec (a `format` that conflicts, or a `codec` that differs, is refused) |
| `surface.*` | `hello`, `pair`, `icons`, `catalog`, `subscribe`, `unsubscribe`, `layout`, `watch`, `input` | Control surface protocol (`docs/control-surfaces.md`) |
| `app.quit` | — | Quit app |

### Key command notes

- **White balance** (`develop.set`, `develop.wb`, `develop.wbPick`): Kelvin (`"scale": "kelvin"`) on DNGs, `lcc_raw::spectral`, `lcc_raw::kelvin_presets`, and `dcraw` camdb bodies; relative (`6500/0` = As Shot) elsewhere. Partial `develop.merge` / `preset.apply` without `scale` resolves relative vs photo's scale (`#2910`).
- **Navigation & metadata**: `view.navigate {zoom, pan}` (`percent` ≤1100), `view.zoomLevel` (`fit`, `fill`, `1:4`..`11:1`), `view.focusPoint`, `view.zoomToFocus`, `photo.readFocusPoints`, `photo.readSourceColour`, `view.appearance` (`auto`/`light`/`dark`), `view.theme` (`charcoal`/`midnight`/`silver`/`paper`), `tool.brush {new?, op?: add|subtract}`.
- **Collection aliases**: `collection.*` → `album.*`, `collections.list` → `albums.list`, `dialog.*Collection` → `dialog.*Album` (journal/scripts keep `album.*`).
- **Import album picker**: widgets `albumPicker:import-album`, `albumPickerFolder:<id>:import-album`, `albumPickerItem:<id>:import-album`, `albumPickerSearch:import-album`, `importAlbum:none|new`, `field:importAlbumName`.
- **Docking** (`ui.dock`, `ui.dock.reset`): panels `library`, `tools`, `presets` around protected `canvas`. Ops: `open`, `close`, `activate`, `float` (`rect`), `move` (`target`, `zone: center|tab|left|right|top|bottom|above|below`, `before?`), `moveFloating`, `resizeSplit`, `setStackOpen`, `resizeStack`, or raw `{"action": ...}`.
- **Unsaved / problem / chooser / Lightroom import**:
  - Failed journal fsync → `ok: false` (in-memory change kept & retried), `ui.inspect` → `unsaved`, `indicator:unsaved`.
  - Unopenable library → in-memory empty session, `libraryProblem` (`button:libraryRetry|Choose|Temporary|Quit`), `pendingImport`. Opening runs async (`libraryProblem.opening`/`upgrading`).
  - Launch chooser (`atLaunch: "ask"` or Alt at startup) → `libraryProblem.chooser` (`libraryRecent:<idx>`, `app.recentLibraries`).
  - `app.openLibrary` on `.lrcat` / `.lrdata` refuses (`EngineError::LightroomCatalog`) and offers `file.importLightroom {path?, into?: open|new, name?, location?}` (`settings.lightroomImport`: `"ask"` | `"alwaysMerge"`).

## External controller polling pattern

Discover via `engine.commands` and `develop.controls {section?}`. Do not infer state from prior `develop.controls` across selection changes; read `photo.inspect {}` (or `library.state {}`) as atomic snapshot. Group continuous edits with `develop.beginInteraction {label}` / `develop.endInteraction {}`. Photo IDs are session-local (re-check `library.info` `path` on reconnect). Same access via `lcc-cli run --connect 127.0.0.1:7980 ...` or `lcc-cli mcp --connect 127.0.0.1:7980`.

## Headless rendering

- CPU egui rasterizer (`crates/ui-egui/src/softpaint.rs`, `headless.rs`): used by `ui.screenshot {headless: true}` (and windowed screenshot 2 s fallback) and `chromaforge-cli snapshot --demo|--library DIR --script tour.jsonl -o out.png --size 1600x1000 [--scale 2]`.
- Snapshots always use CPU photo pipeline (`CHROMAFORGE_GPU=1` ignored) and never modify `ui.json`.
- Dimension bounds: ≥1 logical pt, finite positive scale, rounded pixels ≥1/edge, ≤16,384 px/edge, ≤64 MP total. `ui.settle {timeoutMs?}` awaits idle renders; script exits non-zero if any line returns `"ok": false`.
