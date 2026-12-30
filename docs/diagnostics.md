# Diagnostics recorder

`crates/diag` (`lcc-diag`, L0) records in-flight/recent steps to local disk to diagnose hangs, OOM kills, and panics (#1363). Off by default unless `CHROMAFORGE_DIAG` is set; transmits nothing.

## Configuration

| Env | Meaning |
|---|---|
| `CHROMAFORGE_DIAG` | Levels (`critical`, `normal`, `detail`, `trace`, or `sub=level` overrides; case-insensitive; `1/on/true/yes`=`normal`, `0/off/false/no`=`off`; last wins; invalid entries counted in `config_rejected`). |
| `CHROMAFORGE_DIAG_DIR` | Output dir (default: `<config>/diag/`; empty string = disabled). Required when `--memory`/`--demo`/`CHROMAFORGE_NO_PREFS`. |

- **Levels**: `critical` (per-user-action + panics, fsynced immediately), `normal` (stages/batches), `detail` (per-command persistence), `trace` (per-file/photo).
- **Subsystems**: `app`, `import`, `probe`, `commit`, `catalog`, `reader` (another app's catalog read), `ui` (frames), `control` (control-server requests). `--version`/`--help` record nothing.

## Output files (`<kind>-<pid>-<start_ms>.json`)

- `inflight-…`: active spans/progress + clean-exit flag.
- `ring-…`: newest 512 finished events (evicts ≥verbosity, routine successes first, else oldest; counts drops).
- `stats-…`: per-name count, failures, min/max/total duration, recorder overhead.
- **Pruning**: on startup keeps newest 12 clean runs + newest 24 unclean runs (ignores unrelated files).
- **Privacy**: closed enums, IDs, counts, short names, panic `file:line:col` (filename only, no paths/tag values).
- **Reader**: `cargo run -p lcc-diag --example report -- <dir>` (`ps` checks liveness on Unix).

## Mechanics & call sites

- Off / below threshold = single atomic load. Non-critical writes batched on background thread ≤every 250 ms via temp-file + atomic rename (sequence-guarded against overwriting newer critical writes).
- `lcc_diag::finish` marks clean exit on shutdown (incl. macOS `process::exit`); panic hook runs after existing hooks (skips if lock contended).
- Overhead (`cargo run --release -p lcc-diag --example bench` on M4 Max): ~50 ns/item, ~0.2 µs/step; 1M-photo import added 51 ms worker / 0.73 s writer time.
- **Sites**: `probe_all` / `probe_file` (`engine/src/import.rs`), `import_commit` (`import::commit_prepared`), `lightroom_commit` (`critical`; a Lightroom catalog into a library in a folder: one `import_turn` per part that lands, `engine/src/import_turn.rs`, and `lightroom_take_back`, `critical`, for taking an import back; every other catalog import: `apply_photos`/`apply_collections`/`index_json`/`apply_photo`), `persist`/`flush_catalog` (`engine/src/library.rs`, `detail`), `logging::start_diagnostics` + `lcc_diag::finish` (`apps/app/src/main.rs`, `apps/cli/src/lib.rs`).
- **Later sites**: `read_catalog` (`normal`, `lightroom_catalog::read_with_progress`) and `read_table` (`normal`, one per table with `table` and `rows`, `Reader::each_row_with`; Capture One's tables too); `frame_logic`/`frame_layout` (`trace`, `App::logic`/`App::ui` in `ui-egui`; `ui=trace` shows which half of a hung frame was running) and `slow_frame` events (`normal`, `ms`/`logic_ms`/`layout_ms`; what ran stays in the log only); `request` (`detail`, `apps/app/src/control_server.rs`, arrival to reply, `method` kept only when it is a protocol name, else `other`; a reply with `ok: false` ends `failed`).
- **Helpers**: `lcc_diag::traced` (maps `EngineError::Cancelled` → `cancelled`), `Span::finish` (else `abandoned`), `lcc_diag::item_timer`.
