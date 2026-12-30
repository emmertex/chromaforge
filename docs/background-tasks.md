# Long-running tasks & activity stack

Off-UI-thread work >a moment registers in **one** place: `lcc_engine::activity` (`crates/engine/src/activity.rs`, `Session::activity`). UI stack: `crates/ui-egui/src/panels/activity.rs` (called from `module.rs`). Never add custom progress windows/panels/toasts (inline dialog scan counters, completion toasts, and `loupe:rendering` stand-in pill are distinct).

## Behavior & UI layouts

- Task appears after 0.5 s: name, progress bar (sweeps if `total == 0`), count/item, `✕` if cancellable.
- **Quit behavior**: prompts if cancellable or `Cancel::MustFinish` tasks exist. *Quit Anyway* cancels cancellable tasks (`StopReason::Shutdown` vs `StopReason::User`) and waits up to `lcc_engine::activity::QUIT_DRAIN` (5 s) via `Activity::quit_waits_for`; after 0.5 s shows spinner, blocks clicks/keys/control/CLI/MCP ("the app is shutting down"). Plugin tasks (`TaskGuard::wind_down`) get `PLUGIN_QUIT_WINDOW` (2 s) before `Activity::abandon_lapsed`. Remaining tasks at close/timeout are logged (`quit: <label> was still running …`). A write of pending image-file metadata that the quit itself started (Write and Quit, `embedded_ui::quit_card`) is waited for by its own prompt, not asked about.
- **Agent API**: `activity.list`, `activity.cancel`, `activity.pause {id, paused?}`, `ui.inspect` → `activity`, `activityList`.
- **Layouts**:
  - **Classic**: replaces module-bar identity plate (`activity:plate`). 1 task: name, bar, `activity:cancel:<id>`; multiple: `"N operations in progress…"` + thin `activity:bar:<id>` (no `✕`, batches = 1 row). Click or `view.activityList {open?}` opens `activity:list` (`activity:row:<id>`). Hidden if module bar or Identity Plate Status/Activity is off.
  - **Compact** (`view.compactLayout`): same module bar; keeps `Tokens::radius`; list stays open across Classic↔Compact toggle.
  - **Modern**: floating card under Library/Develop switch, 3 rows + `activity:more` (`+N more`).
  - **Full-screen preview (`F`)**: top-right card (`activity:fullscreen`, `activity:fullscreen:bar:<id>`), suppressed during slideshow.

## Adding a task

```rust
use lcc_engine::activity::{Cancel, Unit};

let guard = app.session.activity.start("export", "Exporting", Cancel::Flag(cancel.clone()));
guard.progress(0, total as u64);
guard.detail(&file_name);
```

- **Guard lifetime**: hold in UI-polled struct or worker thread; drop removes row (even on panic). Workers needing progress-only use `guard.handle()` (`TaskHandle: Clone + Send`).
- **`kind`**: stable camelCase (`export`, `import`, `scan`, `sync`, `previews`, `download`, `faces`, `cache`, `focus`, `fill`, `sidecars`, `saveMetadata`, `readMetadata`, `embeddedCheck`, `embeddedRead`, `embeddedWrite`, `embeddedSync`, `mlIndex`, `immich`, `credentials`, `denoiseInstall`…).
- **`label` & i18n**: sentence-case English, present in all `crates/ui-egui/locales/` catalogs. Never `format!` un-translatable names into `label`; use `{key}` placeholders + `guard.name(key, value)` (`TaskInfo::templates`, `activity::fill`). Once names are set, detail is translated too (use `{key}` templates, not raw filenames).
- **`progress(done, total)` & units**: `total == 0` sweeps. `set_unit`: `Unit::Count` (default, `"3 of 25"`), `Unit::Bytes` (`"12 of 340 MB"`), `Unit::Percent` (`"40 %"`).
- **Cancellation**:
  - `Cancel::Flag(Arc<AtomicBool>)` / `Cancel::Yes` (`guard.is_cancelled()`): always prefer cancellable between steps. Call `set_cancellable(false)` during uninterruptible commit phases (treated as `MustFinish` at Quit).
  - `Cancel::MustFinish(why)`: data-loss risk if cut off (moves, sidecars, catalog rename/open/upgrade); prompts at Quit, waits up to `QUIT_DRAIN`.
  - `Cancel::Drop(why)`: safe to cut off (read-only, atomic write, redone on restart); no Quit prompt/wait, still logged on exit.
  - `guard.warn_on_stop(text)`: external wait losing work if stopped (e.g. plugin wait); replaces `✕` with *"Stop Waiting…"* prompt (`stopWarning` in `activity.list`; `activity.cancel`/Quit Anyway still stop immediately).
- **Pause & settings**: `guard.set_controls(Some(Controls { paused, pause, resume, settings_tab, settings_section }))` adds `activity:pause:<id>`/`activity:resume:<id>` and `activity:settings:<id>` (reported as `controls`). Keep row alive with detail `"Paused"`.
- **Every raw thread start is listed** in `crates/engine/threads.json` (`cargo xtask threads`, in `ci --fast`): `row` for work that holds its own row, `caller` when the caller's row covers it, `scoped`, `infra` or `test` with a one-line reason. A new `thread::spawn` or `Builder::spawn` outside test code fails the check until it is listed; work a person starts or waits for gets a row, not an `infra` entry. The check reads source text: a spawn made inside a macro, through a `Builder` kept in a variable, or on a scope handle passed in as a parameter is not seen, and it does not check that a `row` entry really holds a row.
- **Quiet periodic work**: `tasks::spawn(.., Row::None("why"), ..)` vs `Row::Show(kind, cancel)`. Only production `Row::None` is auto-import folder listing.

## Batches

```rust
let batch = session.activity.start_batch("denoise", "AI Denoise", Cancel::Yes);
batch.progress(0, photos as u64);
batch.item_done();
batch.item_failed("IMG_2.CR3: why");
let photo = batch.child("denoise", "AI Denoise"); // or Activity::start_child(parent_id, ..)
```

- `item_done` / `item_failed` increment `done`; manual `progress()` uses `count_failed(why)` (doesn't increment `done`).
- `firstFailure` shown on hover; `etaMs` computed from per-item time after first item finishes (excludes startup/model load).
- Dropping batch emits `BatchSummary` (`activity.list` → `finished`) shown once unless `reports_itself()`.

## Per-photo analyses queue behind one row (`analysis_pool`)

Imports/presets ask for one analysis per photo (Smooth Skin's skin finder, Retouch's teeth finder). No thread + row
each: `Session::segment_skin_later` / `segment_parts_later` submit to `crates/engine/src/analysis_pool.rs`, ≤2 workers
per analysis, **one** activity row ("Finding skin · 120 of 748"; not cancellable: writes nothing, the UI thread applies
results). The on-screen photo jumps the queue; workers and row go when the queue empties. A per-photo analysis that can
be asked for hundreds of photos uses a `Pool`, not `std::thread::spawn` + `activity.start`.

## Stop all

The activity stack ends with **Stop all** (`activity.cancel {all: true}`, `Session::stop_background`): forgets the
import finish (memory + `import-finishing.json`, so a restart doesn't resume it), drops every queued analysis, pauses
scans that keep their queue (faces, search indexing; Resume continues), asks every other cancellable row to stop.
Only sets flags/empties queues, so the window never waits. A row that can't be stopped says why
(`Cancel::MustFinish` / `Cancel::Drop`) and has no ✕. A finish also counts as stopped when ✕ is pressed on one of its
rows (previews', AI masks', skin queue's).

## Who goes first

1. **On-screen**: selected photo & neighbors (loupe, grid, filmstrip).
2. **User batches** (`sched::USER_BATCH_KINDS`, e.g. export, import, merge, AI Denoise) & user-requested preview builds (start from active photo, wait on export, yield ≤0.6 s per photo to rank 1).
3. **Spare capacity**: face scan, indexing, focus-point scan, source-colour scan, background Auto Orient (`ml.pump`), background Image Quality Scan (`photo.qualityScanPump` → `heldBy`), background prep. Check `Session::spare_held()` / `Session::spare_pace()`.

## Reference call sites

| Job | Location | Pattern |
|---|---|---|
| Export / contact sheet | `crates/ui-egui/src/export_task.rs` | Adopt flag, per-frame poll, `reports_itself()` batch |
| Build Previews | `crates/engine/src/cmd/previews.rs` | Guard moved to worker; `Session::preview_queue`; `library.cancelPreviews` |
| Background prep | `crates/engine/src/prep.rs`, `cmd/previews.rs` | Yields to screen/user work (`Activity::user_work`) |
| Presets / contact sheet cmd | `run_presets.rs`, `creations.rs` (`contact_sheet_cmd`) | Sync execution with `export::ensure_none_running`; UI uses `app.*` |
| Slideshow export | `crates/ui-egui/src/slideshow_show.rs`, `crates/classic-slideshow/src/request.rs` | `tasks::spawn_tracked_id` + `Cancel::Flag`; `ExportRun` for `slideshow.exportStatus` |
| Metadata in image files | `crates/engine/src/embedded_sync.rs`, `crates/ui-egui/src/embedded_ui.rs` | Per-frame pump that hands one file at a time to the job's thread and records what comes back; stopping or dropping the job never waits for the thread |
| Folder metadata / missing / reload / recheck | `cmd/folder_metadata.rs`, `cmd/missing.rs`, `cmd/reload.rs`, `cmd/recheck.rs` | Per-frame pump or `tasks::spawn_tracked` + `Cancel::Flag` |
| Model downloads / Lightroom import / face scan | `face_download.rs`, `lightroom_import.rs`, `cmd/face_recognize.rs` | `TaskHandle`; `set_cancellable(false)` on commit; `set_controls`. A Lightroom catalog into a library in a folder (`lightroom_streamed.rs`) runs in steps between frames, 8 ms a frame, and can be cancelled at any time |
| Fills / AI Denoise / sidecars / scans / ML / dust | `render.rs`, `denoise.rs`, `sidecar_writer.rs`, `focus_scan.rs`, `source_colour_scan.rs`, `ml/src/queue.rs`, `cmd/sensor.rs` | `Cancel::Drop`; continuous batch+child; 0.5 s delay; `spare_pace` pumps |

## The library under a task

A task that holds a library, or a result made for it, takes `Session::library_generation()` when it starts and compares it
before it commits or applies anything (or resets with the stores' `library_changed`). The engine opens the library again by
itself after an internal error left the catalog in memory half changed (`crates/engine/src/torn.rs`), and a switch of
catalogs cannot wait for a task as the user's switch does: the eager import, a folder scan and the Lightroom import are
stopped by the window (`crates/ui-egui/src/torn_notice.rs`), and a result for an older generation is dropped. A new task of
this kind does the same; `tests_torn_notice.rs` is the pattern.

## Testing

Assert via `session.activity.list()` (`kind`, `label`, `total`, `cancellable`), `activity.cancel(id)`, and row removal on finish. Patterns: `crates/ui-egui/src/tests_activity.rs`, `tests_sync.rs`, `export_task.rs`, `tests_denoise.rs`. Wait for `activity:cancel:<id>` (0.5 s display delay) before clicking `✕`.
