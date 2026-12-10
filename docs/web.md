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

- **Storage**: OPFS (`FileSystemFileHandle.createWritable`), fallback IndexedDB. Layout: `library/{catalog.snap,catalog.log}`, `{presets,view,prefs,ui}.json` (`apps/web/src/files.rs`, atomic flush in background; view/UI prefs saved every 1 s); `originals/<content hash>` (`web/<hash>/<file name>`, ≤768 MB RAM cache + active prefetch); `thumbs/<key>.jpg` + `thumbs/index.json` (2 GB LRU pruned to 80%). New library starts with procedural demo photos. URL flags: `?store=idb`, `?store=memory` (keeps nothing), `?reset` (confirms; deletes stored library and imported photos).
- **Persistence & locking**: requests `navigator.storage.persist()`; single-tab guard via `navigator.locks` (`lightcraft-library`).
- **Backup / Restore**: `file.backupLibrary` downloads uncompressed `.zip` (≤4 GB; blocked if saves are failing, #1508); `file.restoreLibrary` unpacks into `library-restored-<time>/`, verifies CRC + content hashes, updates `active-library`, reloads (keeps prior library).
- **Error handling**: failed save blocks writes (`saved in memory but not written`), sets top-bar warning, retries every 2 s (`web.stats` → `saveError`); non-`NotFoundError` startup read failures abort opening without overwriting storage (#1507); unreadable `thumbs/index.json` keeps stored thumbnails; panic (`panic = "abort"`) displays reload banner preserving stored library.
- **Import / Render / Export**: File picker (`⌘⇧I`) + drag-and-drop → storage → `lcc_engine::files::{probe_bytes, load_bytes}`. Up to 4 dedicated Web Workers (`hardwareConcurrency − 1`, `?workers=N`, `?workers=0` inline; `index.html` shares compiled `WebAssembly.Module` with `worker.js`, affinity per decoded photo). Export (`⌘⇧E`) downloads via browser.
- **Automation & title**: `await app.command(id, jsonParams)` (empty/null → `{}`; non-object rejects); `await app.request(method, params)` ([control-protocol.md](control-protocol.md)); `web.stats` reports storage/workers/queue. `LccApp::page_title` sets `<file name>: Chromaforge` (+ ` •` when unsaved, #2397).

## Limitations

- Exports and auto-adjustments run on main thread (immediate reload may return `"still loading"`).
- Durability is frame-deferred (not fsync-before-return).
- Open data-safety gaps (#107): decoder panics terminate page (no `?safe` boot flag); deleted photos retain `originals/<hash>`; restored-over libraries persist in origin storage; >4 GB backups need zip64.
- Preset `.json` file pickers unimplemented; no control socket / MCP (desktop-only); AVIF export untested in browser; JPEG XL export unsupported (`jixel` spawns threads; import works).

## Benchmarking

Open `http://127.0.0.1:8080/?bench` (uses demo photos in `?store=memory`), runs grid thumbnails → Detail → 8-step Exposure drag, logs:
```
app-bench {"first_frame_ms":…,"thumbs_done_ms":…,"slider_draft_ms":[…],"slider_draft_median_ms":…,"slider_job_ms":[…],"release_full_ms":…}
```
(`slider_draft_ms` = command→texture; `slider_job_ms` = pipeline portion; `release_full_ms` = post-drag full render).
