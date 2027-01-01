# MCP server

`chromaforge-cli mcp` (`crates/mcp`, `lcc-mcp`, L5) serves newline-delimited JSON-RPC 2.0 over stdio (revisions `2025-06-18`, `2025-03-26`, `2024-11-05`). Pure Rust, no async runtime, logs to stderr only.

| Mode | Command | Target |
|---|---|---|
| **Headless** (default) | `chromaforge-cli mcp [--demo] [FILES/FOLDERS…]` | In-process engine `Session` (no UI) |
| **Connect** | `chromaforge-cli mcp --connect [127.0.0.1:7980]` | Running `chromaforge --control 7980` via loopback JSON-lines ([control-protocol.md](control-protocol.md)); auth via port token or `CHROMAFORGE_CONTROL_TOKEN`; adds UI tools |

- **Flags:** `--library DIR` (persistent library; `catalog.lock` prevents sharing with open desktop app — use `--connect` instead; with `--demo`, seeds demo photos), `--demo` (procedural demo library), `--compact` (helpers only, omits `cmd_*` tools).
- **Connect transport:** Connects lazily on first call and reconnects on restart. Retries once only if request never reached app (send error or idle-close notice); mid-reply drops/malformed/oversized (> 64 MiB) replies close socket and fail with `"the outcome is unknown"` without retry. Idless `ok: false` pre-dispatch refusals trigger reconnect on next call.
- **Leaving:** headless, a quality scan, Assisted Culling or burst-stacking run still going when the server ends is cancelled first, so what it measured is written (a stopped stacking run changes no stacks).
- **Stdio:** a request line holds at most 16 MiB; a longer line, or one that is not UTF-8, gets a JSON-RPC error with a `null` id and the session goes on. Calls run one at a time, in order; `notifications/cancelled` also withdraws a call still waiting (it is not run and gets no reply). While a call runs stdin is read only so far ahead; during an export, requests beyond 1024 waiting lines or 32 MiB are refused with error `-32000` and can be sent again. A client has to read its replies: unread ones hold back further requests.

## Client wiring

Build binary: `cargo build --release -p lcc-cli` (`target/release/app-cli`), or use release-installed `chromaforge-cli`:

| Install | CLI path |
|---|---|
| Windows (MSI) | `C:\Program Files\Chromaforge\chromaforge-cli.exe` (not on `PATH`) |
| Linux (deb, rpm) | `/usr/bin/chromaforge-cli` |
| macOS | `/Applications/Chromaforge.app/Contents/MacOS/chromaforge-cli` |

```sh
# Claude Code (headless / connect)
claude mcp add <mcp_server> -- /path/to/app-cli mcp ~/Pictures/shoot
claude mcp add <mcp_server>-app -- /path/to/app-cli mcp --connect 127.0.0.1:7980

# Codex (requires absolute path; verify via `doc_inspect` or `query_photos` after restarting client)
codex mcp add chromaforge -- "/abs/chromaforge-cli" mcp --library "/abs/library"
codex mcp add chromaforge -- "/abs/chromaforge-cli" mcp --connect 127.0.0.1:7980
```

- **`.mcp.json` / `claude_desktop_config.json`:** `{"mcpServers":{"<name>":{"command":"...","args":["mcp","--connect","127.0.0.1:7980"]}}}` (or `["mcp","--demo"]`; dev alternative: `cargo run --release -p lcc-cli -- mcp` with `cwd` = repo).

## Core & helper tools

All tools include title + all 4 MCP hints. `export`, `render_photo`, `screenshot` have `readOnlyHint: false`, `destructiveHint: true` (`render_preview`, `ui_screenshot` are read-only/non-destructive). Unknown helper keys return `-32602`. Escaped tool panics return `isError: true` and keep serving; resource/list panics return internal error. `chromaforge://document` and `chromaforge://commands` mirror `doc_inspect` and `command_list`. Requests with `_meta` protocol `2026-07-28` receive `resultType: complete` and list/read cache hints.

| Shared core tool | Arguments | Result |
|---|---|---|
| `command_list` | `filter?`, `enabled_only?` | Command catalog |
| `command_run` | `id`, `params?` | Command result |
| `command_batch` | `steps: [{id, params?}]`, `stop_on_error?` | Counts + per-step results (each edit = 1 undo step; stops on error by default) |
| `doc_inspect` | none | Library state & catalog counts |
| `render_preview` | `id?`, `max_side?`, `format?` | Image (no selection/file changes) |
| `ui_inspect`, `ui_screenshot` | (connect mode only; no `path` on `ui_screenshot`) | UI state / window image |

| Helper | Semantics |
|---|---|
| `list_commands {filter?}` / `run_command {command, params?}` | List or run any command by ID |
| `import {paths, album?, mode?, destination?, organize?, rename?}` | Recursive scan; validates all `paths` up front (non-string fails with `paths[i]`). With `--connect`, a file list too long for one control request (4 MiB) is sent as the given folders for the app to scan; that many files named one by one are refused, not sent. `mode: "copy"\|"move"` (`destination` default `Originals/`; `move` removes source+XMP only after verified copy/catalog, reports `moved`/`kept`, undo leaves files). `organize`: `date` (`YYYY/YYYY-MM-DD`), `month`, `flat`, or template e.g. `{date:%Y}/{date:%Y%m%d}`. `rename` tags via `photo.renameTokens`. |
| `query_photos {filter?, sort?, offset?, limit?}` | Query current view or `Filter` |
| `select_photos {ids, active?, mode?}` | All IDs + `active` must exist (else tool error, selection unchanged) |
| `list_controls {section?}` / `get_develop {id?}` | Slider specs/values; full develop JSON incl. `process` ([process-versions.md](process-versions.md)) |
| `set_develop {id?, values?, settings?, label?}` | Undoable. `values` `{id: num}`; `settings` deep-merged. `crop.angle` refits crop inside bounds. `wb.temp`/`wb.tint` in `values` is Kelvin on colour-matrix raws, relative (`6500` = As Shot) elsewhere; `settings.wb` without `"scale":"kelvin"` is relative on all raws, resolving omitted `temp`/`tint` and materializing As Shot / presets to Custom first (`apply_preset` too; [control-protocol.md](control-protocol.md)) |
| `apply_preset {preset, amount?, ids?}` | Apply preset (`cmd_presets_list`) |
| `crop {id?, rect?, angle?, reset?}` | Normalized `[x0,y0,x1,y1]` / angle; refits inside photo |
| `render_photo {id?, size?, format?, path?}` | PNG/JPEG (`size` default 1024 long edge) returned as image content (`path` saves locally too) |
| `export {path \| dir, id? \| ids?, format?, longEdge? \| shortEdge? \| width?/height? \| megapixels? \| percent?, dontEnlarge?, ppi?, quality?, colorSpace?, bitDepth?, …}` | `.png`/`.jpg`/`.tif`/`.webp`/`.avif`/`.jxl` (`jxlLossless`, `jxlEffort`, `jxlProgressive`)/`.exr` (`bitDepth` 16/32, `exrPrimaries`: `rec2020`\|`acescg`)/`"original"` (copy+XMP)/`"dng"`. Refuses `preset` format mismatching `path` ext. Default `longEdge`: `3000` for a rendered picture (`0` = native); never for a video clip's movie (`.mp4`/`.mov`), which `videoMaxSide` sizes; `width`+`height` fits either orientation (`fit:"widthHeight"` bounds as-oriented); `dontEnlarge` default `true`. |

- Selection rules: `get_develop {id}` / `render_photo {id}` leave selection intact; `set_develop` / `crop` / `export` with `id` replace selection. Without `id`, `render_photo` falls back to first selected, `export` batches selection. `prefs.setBackgroundPrep` rejects unknown keys and `settings` with `reset: true` (reset requires open library).

| Connect-mode helper | Does |
|---|---|
| `screenshot {maxSize?, format?, path?}` / `inspect_ui` / `set_ui {state}` | Window capture (post-render), UI state inspect/merge |
| `list_widgets {filter?}` / `click {widget \| x,y, count?, button?}` | Widget list & real egui clicks (`button: "right"`) |
| `press_key {key, cmd?, shift?, alt?}` / `type_text {text}` | Keyboard & text input |
| `clipboard {action, text?}` | Cut/copy/paste in focused `TextField` (`inspect_ui` → `copied`) |
| `pointer_gesture {events}` | Normalized-image pointer gestures |

- **Per-command tools (`cmd_*`):** `.` → `_` (`photo.rate` → `cmd_photo_rate`). Omitted with `--compact`.
  - Slideshow examples: `cmd_slideshow_export {format: "pdf"|"jpeg"|"video", path | dir, size? | width + height, quality?, fps?, codec?: "h264"|"prores", container?: "mp4"|"mov", ids?, template?, settings?, wait?}`, `cmd_slideshow_exportStatus`, `cmd_slideshow_renderSlide {id? | title?, size?, template?, settings?, path?}`. Headless they use the default settings, a `template` (a built-in one, or one of the retired templates folder the CLI names, which `earlierTemplates` in the reply describes: the notes of the template used and what the folder left out) and `settings` changes, refuse a parameter they do not take and a `settings` change past a limit, accept `container: "mp4"|"mov"` and `wait` (a movie is limited to 64–4096 px a side and 4096×2304 pixels), and finish before replying; with `--connect` the Slideshow module's settings and photos, and every module command (`cmd_slideshow_set`, `cmd_slideshow_applyTemplate`, `cmd_slideshow_play`, …; `docs/slideshow.md`).
  - Recheck/import helpers: `cmd_library_recheckPreviewOnly {all?: true}` → `{checked, updated, cleared}`; `cmd_library_readOriginals {limit?}` (default 1024) → `{checked, updated, unreadable, duplicates, remaining}`.

## Resources (`resources/list`, `resources/read`, snapshot-only)

| URI | Content |
|---|---|
| `chromaforge://library` | `library.state` |
| `chromaforge://photos` | `catalog.query` (includes `path`, `null` for demo) |
| `chromaforge://photo/active` | `photo.inspect` incl. `meta.focus` (`photo.readFocusPoints`, `photo.readSourceColour`) |
| `chromaforge://develop/active` | `develop.get` |
| `chromaforge://controls` | `develop.controls` |

(`resources.subscribe: false`. See [External controllers](control-protocol.md#external-controllers).)

## Example session & error codes

```text
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"me","version":"1"}}}
← {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{…},"resources":{…}},"serverInfo":{"name":"<mcp_server>",…},"instructions":"…"}}
→ {"jsonrpc":"2.0","method":"notifications/initialized"}
→ {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"set_develop","arguments":{"values":{"light.exposure":0.7}}}}
← {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{…}"}],"isError":false,"structuredContent":{"ok":true,"controls":[{"id":"light.exposure","value":0.7}]}}}
→ {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"render_photo","arguments":{"size":768}}}
← {"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"image","data":"iVBORw0…","mimeType":"image/png"},{"type":"text","text":"{\"id\":21,\"width\":512,\"height\":768}"}],"isError":false}}
```

- Typed errors (`cancelled`, `modelMissing`, `resourceLimit`, `needsConfirmation`, `importStopped`, `photosImportFailed`, `libraryTorn`; `docs/control-protocol.md` → Error replies) also set `structuredContent: {error, errorKind, errorData?}`; `command_batch` step results and `chromaforge-cli run` output lines carry `errorKind`/`errorData` beside `error`. Other errors are the message alone.
- A large print, `print.render` or contact sheet returns `needsConfirmation`: call it again with `confirmReview` set to the returned `errorData`. A `resourceLimit` whose `advice` holds `useDisk` can be run again with `spill: true`.
- A catalog import's `needsConfirmation` has a `question` in its `errorData` (`docs/control-protocol.md` → Error replies). Taking an unfinished import back or giving it up is a person's decision: `library.startOverImport`, `library.forgetImport` and `onInterrupted: "startOver"` are always refused over MCP, whatever the variables below say, and a played action refuses them too. That is a refusal of the commands: an agent that drives the window (`--connect`, with `click`, `press_key` or `pointer_gesture`) presses its buttons as a person does, those of the unfinished-import dialog included. Set `CHROMAFORGE_MCP_DENY=click,press_key,pointer_gesture` to rule that out.
- Command errors → `isError: true` (incl. `--library` write errors: `"saved in memory but not written to disk: <reason>; the app will retry"`). JSON-RPC errors: `-32700` parse, `-32600` invalid request, `-32601` method not found, `-32602` invalid params, `-32002` resource not found.

## CLI one-shots & subcommands

```sh
chromaforge-cli run --import ~/Pictures/a.dng develop.set control=light.exposure value=0.7 \
    develop.auto app.export path=/tmp/a.jpg shortEdge=1080 colorSpace=displayP3
chromaforge-cli run --library ~/lc-lib --import ~/Pictures/shoot library.info
chromaforge-cli run --library ~/lc-lib library.select ids=[3] develop.get
chromaforge-cli run --connect ui.set view=detail ui.screenshot path=/tmp/ui.png
chromaforge-cli run --demo --script steps.jsonl --keep-going

chromaforge-cli render in.dng -o out.tif --opt colorSpace=displayP3 --opt bitDepth=16 --opt percent=50
chromaforge-cli render in.dng -o out.jpg --set light.exposure=0.5 --set light.contrast=20 --size 2048
chromaforge-cli render in.jpg -o out.png --settings look.json --preset <presetId>
chromaforge-cli render in.dng -o out.jpg --opt addToPhotos=true --opt photosAlbum=Trip
chromaforge-cli commands [--json]
chromaforge-cli controls [--json]
chromaforge-cli calibrate --max 300 ~/Pictures/2026
```

- **Tests:** `crates/mcp/tests/it/e2e.rs` (stdio & TCP `Remote`, export); `apps/cli/tests/cli.rs`.

## Apple Photos, trash, export progress, and agent guardrails

- **Apple Photos (macOS):** `addToPhotos: true` + `photosAlbum` in `app.export`, or `export.addToPhotos {paths, album?, wait?}` (`wait` true headless, false/refused in desktop app). Serialized (1 active import; export reserves before write); refused on non-macOS before writing. See [apple-photos.md](apple-photos.md#how-it-works).
- **Delete from Disk:** `photo.deleteFromDisk {ids?, confirm, wait?}` trashes files + XMP sidecars in 1 undo step; requires `confirm: true`; refused headless without FS or on web. In the desktop app it (and `library.deleteRejected {files: "recycle"}`) answers `{background: true, files}` at once and moves the files on a cancellable activity row (`deleteFromDisk`), 50 per trash call; the photos leave when it ends. Pass `wait: true` for the full report (`deleted`, `trashed`, `kept`, `failed`, `cancelled`, `message`) in place. A second delete while one runs is refused.
- **Headless export progress & cancellation:** Direct `export`, `command_run`/`run_command` `app.export`, and `cmd_app_export` emit strictly increasing photo-count notifications (≤ 10 Hz + final) when `_meta.progressToken` is set. `ping` runs at photo boundaries; `notifications/cancelled` (`params.requestId`) stops before next photo (`stopped: "cancelled"`, completed files kept & passed to export hooks, not Apple Photos). Batch failures record `{photo, file, error}` in `files` + `kept` and continue; single-photo failure = `isError`. Write/flush errors exit cleanly at next photo boundary. Use `Server::serve_stdio(stdout())` once per process or `Server::serve(input, output)` with caller-managed EOF. Connect mode & `command_batch` exports are synchronous without progress/cancellation.

**Paid generative fill:** no tool or command sends to an online fill service, accepts its terms or saves its API key: that needs the user's own press in the app. The model on this computer works from tools.

| Variable | Effect |
|---|---|
| `CHROMAFORGE_MCP_SAFE=1` | Refuses `export.addToPhotos`, `ui.clipboard`, `ui.dropFiles`, `app.quit`, `folder.move`, `app.jobMemoryOverride`, `app.printConfirmArea`, `photo.writeMetadataToImageFiles`, `photo.syncMetadataWithImageFiles`, `library.writePendingMetadata`, `clipboard`, `import` `move`, export `addToPhotos`, `genfill.plan` `previewPath` (unless `CHROMAFORGE_MCP_EXPORT_ROOT` is set) |
| `CHROMAFORGE_MCP_DENY=a.b,c.*` | Refuses listed command IDs (exact / `prefix.*`) & tool names |
| `CHROMAFORGE_MCP_ALLOW_TOOLS=x,y` | Allowlist for `tools/list` and `tools/call` |
| `CHROMAFORGE_MCP_EXPORT_ROOT=DIR` | Forces export `path`/`dir` and `genfill.plan` `previewPath` to resolve inside `DIR` (blocks `..`, symlinks out, `sameAsOriginal`; checked at export start) |

Safe mode does not make a person confirm a large print. The `needsConfirmation` reply is a prompt for the agent to tell its user, not a lock: an agent that read the reply can send it back as `confirmReview`, with or without `CHROMAFORGE_MCP_SAFE=1`. Safe mode does refuse `app.printConfirmArea`, so an agent cannot raise the size at which a print asks. To keep large prints from an agent, refuse the print commands with `CHROMAFORGE_MCP_DENY` (for example `print.render,export.contactSheet,printui.print,printui.printOne,app.print,app.contactSheet`) or leave the printer to the person.
