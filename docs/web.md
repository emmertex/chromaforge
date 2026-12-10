# Chromaforge in the browser

`apps/web` compiles `crates/ui-egui` to `wasm32-unknown-unknown` rendered via WebGL2 (eframe `glow`).

## Build & serve

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <Cargo.lock version> --locked
cargo xtask web            # → <target>/web-site/{index.html, worker.js, lcc_web.js, lcc_web_bg.wasm}
cargo xtask web --serve    # http://127.0.0.1:8080/ (or --serve 9000)
cargo xtask web --dev      # unoptimized debug build
```

- Requires HTTP(S) origin (`localhost`/`127.0.0.1` ok; `file://` fails for module workers/OPFS) and `application/wasm` MIME type.
- Release runs `wasm-opt` if on `PATH` and writes pure-Rust `.gz` (`-9`) and `.br` (`-11`) precompressed assets (`gzip_static`/`brotli_static` in prod).

## Bundle size & fonts

Measured full bundle (all codecs/raw decoders, without `wasm-opt`):

| `web` profile | `.wasm` bytes | gzip -9 | brotli -11 | slider job* |
|---|---:|---:|---:|---:|
| release, thin LTO | 15,742,091 | 5,251,664 | 3,473,726 | 3.8 ms |
| fat LTO, 1 CGU, strip, `panic=abort`, opt 3 | 12,924,849 | 4,779,686 | 3,210,246 | 3.9 ms |
| same, `opt-level = "s"` | 13,056,715 | 4,362,536 | 2,959,126 | 6.1 ms |
| same, `opt-level = "z"` | 12,648,958 | 4,152,661 | 2,860,173 | 9.0 ms |
| **current**: `"s"` + pixel crates at `opt-level = 3` | 13,533,126 | 4,583,465 | 3,093,780 | 4.0 ms |

\* Median `?bench` loupe Exposure draft render in worker, headless Chrome. Pixel crates kept at `opt 3`: pipeline, raster, color, develop, geom, raw, codecs, scenes, preview, JPEG/PNG codecs.

- **Fonts** (`CRAFT_FONTS_DIR=../craft-fonts cargo xtask web`, always set in releases): `crates/engine/build.rs` embeds BIZ UDPGothic Regular + Noto Sans Thai Regular (~214 KiB) in wasm; Noto Sans CJK SC Regular ships separately as `app_zh_hans.otf` to stay under Cloudflare's 25 MiB file limit.

## Hosting headers

`cargo xtask web --serve` sends (required only for future `SharedArrayBuffer` / wasm-threads and high-res `performance.now()`, optional today):
```
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
Cross-Origin-Resource-Policy: same-origin
```
Serve with `Cache-Control: no-cache` (filenames unhashed). See `packaging/web/README.md` (`HOSTING.md`).

## Implemented features & data safety

- **Storage**: OPFS (`FileSystemFileHandle.createWritable`), fallback IndexedDB. Layout: `library/{catalog.snap,catalog.log}`, `{presets,view,prefs,ui}.json` (`apps/web/src/files.rs`, atomic flush in background; view/UI prefs saved every 1 s); `originals/<content hash>` (`web/<hash>/<file name>`, ≤768 MB RAM cache + active prefetch); `thumbs/<key>.jpg` + `thumbs/index.json` (2 GB LRU pruned to 80%). URL flags: `?store=idb`, `?store=memory`, `?reset`.
- **Persistence & locking**: requests `navigator.storage.persist()`; single-tab guard via `navigator.locks` (`lightcraft-library`).
- **Backup / Restore**: `file.backupLibrary` downloads uncompressed `.zip` (≤4 GB; blocked if saves are failing, #1508); `file.restoreLibrary` unpacks into `library-restored-<time>/`, verifies CRC + content hashes, updates `active-library`, reloads (keeps prior library).
- **Error handling**: failed save blocks writes (`saved in memory but not written`), sets top-bar warning, retries every 2 s (`web.stats` → `saveError`); non-`NotFoundError` startup read failures abort opening without overwriting storage (#1507); unreadable `thumbs/index.json` keeps stored thumbnails; panic (`panic = "abort"`) displays reload banner preserving stored library.
- **Import / Render / Export**: File picker (`⌘⇧I`) + drag-and-drop → storage → `lcc_engine::files::{probe_bytes, load_bytes}`. Up to 4 dedicated Web Workers (`hardwareConcurrency − 1`, `?workers=N`, `?workers=0` inline; `index.html` shares compiled `WebAssembly.Module` with `worker.js`, affinity per decoded photo). Export (`⌘⇧E`) downloads via browser.
- **Automation & title**: `await app.command(id, jsonParams)` (empty/null → `{}`; non-object rejects); `await app.request(method, params)` ([control-protocol.md](control-protocol.md)); `web.stats` reports storage/workers/queue. `LccApp::page_title` sets `<file name>: Chromaforge` (+ ` •` when unsaved, #2397).

## Limitations

  A new library starts with the procedural demo photos. URL options: `?store=idb` forces
  IndexedDB, `?store=memory` keeps nothing, `?reset` deletes the stored library first (after a
  confirmation: it deletes every imported photo too).
- **Keeping the library safe** (experimental: the library lives only in this browser):
  - The app asks for persistent storage (`navigator.storage.persist()`); when the browser doesn't
    grant it, a notice says the library may be evicted under storage pressure.
  - **File ▸ Catalog ▸ Back Up Catalog…** downloads a zip of the library files and every stored original
    (`originals/<hash>/<file name>`, so an unzipped backup is browsable; entries are stored, not
    compressed; at most 4 GB). While a save is failing it refuses to start and says how many
    changes are unsaved and why: the zip copies the stored library files, so it would miss them
    (issue #1508). **File ▸ Catalog ▸ Restore Catalog from Backup…** reads such a zip into a
    new library folder (`library-restored-<time>/`; originals already stored are skipped, every
    entry's checksum is verified, and each restored original must match its content hash) and
    only then switches to it (`active-library` names the folder in use) and reloads: the previous
    library stays in storage. Both are web-only (`file.backupLibrary`, `file.restoreLibrary`; the
    desktop library is a folder).
  - A failed save (quota exceeded, storage cleared) is not silent: the catalog then refuses new
    writes, so commands report `saved in memory but not written`, the top bar shows the unsaved
    warning (as on the desktop, see `docs/control-protocol.md`), and saving is retried every
    2 s until it works (`web.stats` → `saveError`).
  - A failed read at start-up is not taken for a missing file: only `NotFoundError` means absent.
    When a stored library file (or the `active-library` pointer) exists but can't be read, the
    library isn't opened and nothing is saved, so the stored copy stays as it was; the window says
    which file failed (issue #1507). A thumbnail index that can't be read keeps the stored
    thumbnails instead of deleting them as unindexed.
  - A picked or dropped photo whose bytes can't be stored is not added (it would be gone after
    a reload); a notice says why.
  - One tab at a time: the page holds a Web Lock (`navigator.locks`, `lightcraft-library`); a
    second tab or window shows "the app is already open in another tab" instead of loading
    its own copy (two copies would overwrite each other's saves). Browsers without Web Locks, or
    that refuse the lock request, aren't protected: the app starts without the guard.
  - If the stored library can't be opened, a notice says the session is temporary and nothing
    is saved; the stored library is left as it was.
  - A panic (wasm is built with `panic = "abort"`) replaces the page with a message saying the
    stored library is kept and to reload, instead of a frozen canvas.
- **Importing photos with no filesystem.** *File ▸ Import Photos…* (<kbd>⌘⇧I</kbd>) opens the
  browser's file picker. You can also drop files anywhere on the page. The bytes are written to
  storage, then imported and decoded by the same engine code as the desktop app
  (`lcc_engine::files::{probe_bytes, load_bytes}`): JPEG/PNG/TIFF/WebP and the supported
  raw formats. "Copy into library" is the same as "Add" here.
- **Rendering in Web Workers.** Renders don't run on the main thread: up to four dedicated
  workers (`hardwareConcurrency − 1`, `?workers=N` to override, `?workers=0` for the old inline
  path) each run a second instance of the same wasm module. `index.html` compiles the module once
  and posts the compiled `WebAssembly.Module` to `worker.js`. A job crosses as JSON (the photo's
  source, develop settings, request); the worker reads the original or the cached thumbnail from
  storage itself, keeps decoded sources and the loupe's stage cache, renders, and transfers the
  RGBA bytes back. Jobs for a photo go back to the worker that decoded it. This needs no wasm
  threads or `SharedArrayBuffer`. If no worker starts, rendering falls back to the main thread.
- **Every develop control** (sliders, curves, mixer, grading, masking, crop…) works as it does
  on the desktop, since it's the same crate.
- **Export downloads the file.** *Export…* (<kbd>⌘⇧E</kbd>) runs the same `app.export` path as
  the desktop app (`lcc_engine::export`: JPEG/PNG/TIFF/WebP, sizing, naming). The host's
  `write` service hands each file to the browser as a download instead of writing it to disk.
- **Automation.** `await app.command("library.info", "{}")` runs any engine or UI command
  by id on the next frame and resolves to the JSON result (`web.stats` reports storage, workers
  and the render queue). The params are a JSON object; empty text and JSON `null` mean `{}`
  (no params: a command that takes photo ids then acts on the selection). Any other text that
  isn't an object rejects the promise and runs nothing, as the control channel and MCP do, so a
  typo can't run a command on the selection. This is how the headless-Chrome checks drive the page.
  `await app.request("ui.inspect", {})` calls any method of the control channel
  (`docs/control-protocol.md`: `engine.execute`, `ui.inspect`, `ui.menu.invoke`, …) and resolves to
  its result as a JSON value (an object, an array, `null`, …), as VectorCraft's `window.vectorcraft` and PhotoCraft's
  `window.photocraft` do, so an agent or a host app drives the page with the commands it sends the
  desktop app. Errors reject with an `Error`.
- **The page title names the open photo**: `<file name>: Chromaforge`, with ` •` after the name while
  changes are not yet written to browser storage (`LccApp::page_title`). eframe's web runner
  ignores the window title the desktop app sets, and a host that embeds the page reads this title to
  tell which photo a drop opened and whether it is saved (issue #2397).

## Benchmarking

Open `http://127.0.0.1:8080/?bench` (uses demo photos in `?store=memory`), runs grid thumbnails → Detail → 8-step Exposure drag, logs:
```
app-bench {"first_frame_ms":…,"thumbs_done_ms":…,"slider_draft_ms":[…],"slider_draft_median_ms":…,"slider_job_ms":[…],"release_full_ms":…}
```
(`slider_draft_ms` = command→texture; `slider_job_ms` = pipeline portion; `release_full_ms` = post-drag full render).
