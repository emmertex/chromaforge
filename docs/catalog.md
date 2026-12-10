# Catalog storage & scale

## Benchmark (`cargo xtask bench-catalog --photos 250000,1000000 [--backend v3|v4]`)

Linux, 32 threads, NVMe. Synthetic library (camera, lens, keywords, ratings, flags, labels, 15y dates; 20% edited with 2 History steps), reopened in fresh process. Filter = worst of (all, rating ≥4, picks, camera, keyword, year, free text), sorted by capture date.

### v3 baseline (JSON snapshot + op log, 2026-10-10)

| Photos | Open | Peak RSS | Worst filter | Snapshot | Import | Disk |
|---|---|---|---|---|---|---|
| 250k | 3.9 s | 1,963 MB | 210 ms | 1.5 s | 138 k/s | 1.1 GB |
| 500k | 9.4 s | 3,926 MB | 1,157 ms | 3.1 s | 145 k/s | 2.2 GB |
| 1M | 16.5 s | 7,847 MB | 1,016 ms | 7.3 s | 94 k/s | 4.4 GB |

### v4 (`redb` + op log, 2026-10-10, busy machine load ~40)

| Photos | Open | Peak RSS | Worst filter | 1st snapshot | +1k edits | Import | Disk |
|---|---|---|---|---|---|---|---|
| 250k | 0.37 s | 787 MB | 51 ms | 2.1 s | 82 ms | 124 k/s | 0.55 GB |
| 500k | 0.73 s | 1,294 MB | 110 ms | 4.1 s | 151 ms | 125 k/s | 1.1 GB |
| 1M | 1.6 s | 2,337 MB | 287 ms | 9.0 s | 333 ms | 128 k/s | 2.2 GB |

v3 → v4 migration (500k, `--backend v3 --migrate`): 34 s first open, v3 RSS; 1.0 s thereafter.

### v4 + kept sort orders + 936 B records (2026-10-10, Phase 1.5 close, load ~20)

| Photos | Open | 1st view | Filter (after) | Open RSS | Peak RSS | 1st snapshot | +1k edits | Disk |
|---|---|---|---|---|---|---|---|---|
| 250k | 1.1 s | 131 ms | 27 ms | 537 MB | 595 MB | 5.6 s | 599 ms | 0.55 GB |
| 500k | 0.75 s | 131 ms | 24 ms | 892 MB | 996 MB | 5.5 s | 193 ms | 1.1 GB |
| 1M | 1.5 s | 253 ms | 47 ms | 1,653 MB | 1,918 MB | 10.1 s | 436 ms | 2.2 GB |

Phase 1 targets (500k: open <2 s, filter <100 ms, RSS <2 GB) met: 0.75 s open, <25 ms filter, <1 GB peak RSS.

## Design (v4)

- **Backend**: `redb` (pure Rust, MIT/Apache-2.0, CoW B-trees, checksummed pages, single file, no background threads). Web (OPFS) and in-memory (`Store::dir == None`) retain JSON snapshots; both share catalog format v13 (`crates/catalog/src/journal.rs`: v5 keywords/folders, v6 map locations, v7 creations).
- **Journal & API**: `Catalog`/`Op`/`Journal` unchanged. Every op applies in RAM and fsyncs to `catalog.log`; batches >4 MiB JSON split into ≤4 MiB sequential records (`journal.rs`, `record_bodies`, handed 32 MiB at a time, #1361). `Catalog` stays in RAM (`&Arc<Photo>`).
- **Checkpoints & store (`crates/catalog/src/db.rs`)**:
  - Background checkpoint writes dirty `Arc<Photo>`s, changed collections/stacks/remote links/previews, and `seq`, then resets log. Store opens per load/checkpoint/read and closes immediately (`LibraryLock` enforces single writer; `generation` detects external changes → full rewrite).
  - **Content-addressed settings** (`settings_ref.rs`): `develop_settings` table stores each distinct `DevelopSettings`/History/Version/look once by hash; shared `Arc` on load (parallel decode ≤16 threads).
  - **Indexes & sort cache**: `CatalogDb::ids_where`, `read_photo`, `page_ids` use secondary tables. In-memory filter bar uses `query.rs`/`SortCache` (≤2 kept orders, ~12 B/photo bitset lookup; capture/import/random orders survive rating/flag/edit).
  - **Finite guard** (`finite.rs`): `Catalog::apply`, checkpoints, and JSON snapshots reject NaN/Inf in required numeric fields (optional fields like `0/0` aperture serialize as `null`).
  - **Damage handling**: every `redb` call wrapped in `guarded`; foreign/newer-version stores verified on a private writable copy first so damaged stores aren't misclassified (`tests_v4`, `tests_damaged_format`).
  - **Upgrades**: opens from older format bump `meta.version` (after copy-first backup); refuses if unwritable or log has newer records (`LoadReport::upgraded_from`).

### `redb` tables

| Table | Key → Value |
|---|---|
| `meta` | `format`, `version`, `seq`, `generation`, `head` (id counters, label names, browse times) |
| `photos` | photo id → photo JSON (settings hashes) |
| `develop_settings` | settings hash → settings JSON |
| `collections`, `stacks`, `previews` | id → album/smart album/folder; stack; preview index (`size`, `1:1`, `settings_hash`, `built_at`) |
| `remote_identity`, `remote_identity_by_remote` | `(photo_id, service, account)` ↔ `(service, account, remote_id)` |
| `folders`, `keywords`, `idx_camera`, `idx_captured_day` | value → photo ids |

Format 4 fields: `Photo.sha1` (`Op::SetSha1`, `photos_with_sha1`), `Photo.xmp` (`XmpStamp`, `Op::SetXmpStamp`, `Photo::xmp_status`), `Op::SetRemote` / `link_remote_op`, `Op::SetPreview`.

## Folder layout, backups, integrity

`crates/catalog/src/library.rs`:
- `My Catalog.chromacat` (JSON entry: magic, version, store), `catalog.redb`, `catalog.log`, `catalog.snap` (v4 stub blocking pre-v4 builds), `catalog-settings.json` (backup schedule/folder/keep + `previews`), `backups/`.
- **Copy-before-upgrade** (`upgrade_backup.rs`): copies store, log, stub/snapshot, entry, settings to `backups/.before-v<N> <time>.partial/`, fsyncs & byte-compares, writes `README.txt`, renames to `backups/before-v<N> <time>/`, then upgrades in place (`LoadReport::upgrade_backup`, `library.info` → `load.upgradedFrom`/`load.upgradeBackup`). Scheduled pruning never deletes `before-v*`.
- **v3 → v4 migration** (`Journal::open`): backs up `catalog.snap`/`catalog.log`, writes `catalog.redb` via temp+rename, writes stub, resets log.
- **Backups**: `Journal::backup` checkpoints, copies files to `root/<time>/`, runs redb integrity check on copy, prunes to `keep` (`backup_folder` classifies backups; `ensure_library_id` binds settings). `Journal::backup_if_due` enforces schedule (never/exit/daily/weekly/monthly).
- **Unreadable records**: skipped & kept in store (`LoadReport::unreadable`, `library.info` → `load.unreadable`); blocks full rewrites (`CatalogDb::rewrite` / Optimize / gen-mismatch checkpoint). `IntegrityReport::unreadable_records` fails `catalog.checkIntegrity` (`ok: false`), while `IntegrityReport::ok()` still allows backups.
- **Damaged log / stale counters**: bad checksum with valid record after → stops replay, saves `catalog.log.damaged-<seq>` (`LoadReport::damaged`, `damaged_log_notice`). Bad tail alone = torn end (dropped). `CatalogDb::counters_lifted` raises id counters above max keys (`head_behind` writes on next dirty checkpoint).

## Export, import & app integration

- **Transfer** (`crates/catalog/src/transfer.rs`): `export_catalog`, `load_readonly`, `plan_import`, `ImportPlan::ops` (single undo step; matches by file path + virtual-copy name). Commands: `catalog.export`, `catalog.import`.
- **UI & commands** (`crates/ui-egui/src/catalog_ui.rs`, `panels/library_problem.rs`): `catalog.new`, `catalog.open`, `catalog.openRecent`, `catalog.promptAtStartup` (`ask`/`last`), `catalog.chooser`, `catalog.welcome` (`checkAtStartup` → `update.prefs`), `catalog.backup`, `catalog.checkIntegrity`, `catalog.optimize`, `catalog.backupIfDue`, `catalog.settings`. Legacy `recent-catalogs.json` migrates once to `recent-catalogs.json.carried-over`. Foreign libraries (`Foreign`) never upgrade.
- **Close behavior**: unchanged libraries write nothing; short sessions only flush `catalog.log` (checkpointed at close only if log ≥2,000 records or 16 MiB, non-log changes exist, or log write failed). **Manual backups must copy both `catalog.redb` and `catalog.log`.**
- **XMP / Previous Export**: `photo.xmpStatus` badges; `library.source {kind: previousExport}` (`view.json`).
- **Paging & migration UI**: `Session::visible_page`, `Session::visible_shared` (`Arc<[PhotoId]>`, 8 MB/1M); `lcc_catalog::progress::migration()`, `library::needs_migration`, `library::migrate_library` (`progress:libraryUpgrade`).

## Open gaps

- **Damaged log**: a record that fails its checksum with a good record after it ends the replay there (a record can't
  follow a missing one); the whole log is kept as `catalog.log.damaged-<seq>` and the library carries on from the last
  good record (`LoadReport::damaged`). A log can hold many sessions' edits (the close no longer compacts it), so the
  engine says so at every such open (`damaged_log_notice` in `crates/engine/src/library.rs`, shown through
  `Library::settings_warnings` like the torn-tail and unreadable-record notices), naming the file, and `library.info` →
  `load.damaged` reports it. A bad record with nothing good after it is a torn end, not damage: dropped, and not
  counted as left out by the reader an import uses (`transfer::load_readonly_with_report`).
- **Stale head record**: the load lifts the id counters past every key in the store (`CatalogDb::counters_lifted`); the
  lifted counters live in memory, and the first checkpoint that writes anything also writes the head (`head_behind`),
  so a photo removed meanwhile does not give its id to the next one after a reopen. A checkpoint that would write
  nothing stays a no-op, so a library opened and closed with no edit is still not written.

## Export as library / import from another library

`crates/catalog/src/transfer.rs`: `export_catalog(catalog, ExportOptions { photos, include_originals,
include_previews }, parent, name)` writes a new catalog folder with those photos, the albums that hold them (only
them), every smart album, the album folders above, stacks (two or more exported members), remote links and optionally
the previews entries; with originals, the files are copied to `Originals/` and the photos point there.
`load_readonly(path)` reads another catalog without changing it; `plan_import(here, other)` is the change preview
(new photos, changed photos with whether settings and/or metadata differ, unchanged, new and extended albums);
`ImportPlan::ops(here, other, ConflictRule)` builds one undoable op (keep / replace settings / replace metadata /
both). Photos match by file path and virtual-copy name, so a photo whose original moved imports as a new photo.

## In the app

- **File** starts with New Catalog…, Open Catalog…, **Open Recent ▸** (the recent catalogs, Remove from List and
  Clear Recent Catalogs) and **Catalog ▸**: Export as Catalog…, Back Up Catalog (`catalog.backup`; the browser
  version has its own Back Up Catalog… and Restore Catalog from Backup… there instead), Test Catalog Integrity,
  Optimize Catalog and Rename Catalog…. The UI commands `catalog.new`, `catalog.open` and
  `catalog.openRecent {path?}` (`crates/ui-egui/src/catalog_ui.rs`; the ids keep their older name) open libraries
  like `app.newLibrary` and `app.openLibrary`. Open validates the folder or entry point (`library::resolve`), so a
  folder that is no library is refused instead of becoming an empty one. Every way of opening a library puts it
  first in one recent list, the settings' `recent_libraries` (issue #871); `catalog.openRecent` without a path
  returns the ones that still exist.
- **At launch** (Settings ▸ General): open the last library, or ask with the launch list
  (`panels/library_problem.rs`). `catalog.promptAtStartup {on?}` sets it (*Ask me* / *Last*) and returns it;
  `catalog.chooser` opens the launch list in a running app, as holding Alt while the window appears does (once).
- **The old recent list** (`recent-catalogs.json` in the config folder, `RecentCatalogs`): the first desktop start
  after issue #871 appends its libraries that still exist to the recent list, turns its "always show at startup"
  into At launch: *Ask me*, writes the settings, and only then renames the file to
  `recent-catalogs.json.carried-over` (a start that ends before the write carries it over again, adding nothing
  twice). Its startup default (`default`) is not carried over: At launch decides. A file it can't parse is skipped
  with a log line and set aside; one it can't read is logged and kept for the next start.
- **First start** (`catalog.welcome`): when there is no catalog of this app to open (no `--library` /
  `CHROMAFORGE_LIBRARY`, nothing remembered, no catalog at the default location) the welcome dialog asks: create a
  library (name, location — default `~/Pictures/Chromaforge Library` — and sample photos only if ticked; `catalog.new
  {parent, name, demo}`) or open one. Its "Check for updates when the app starts" box (unticked at first) travels with the
  action as `checkAtStartup: true` when ticked (`catalog.new`, `catalog.open`, `catalog.openRecent`), and turns the
  start-up check on through `update.prefs` only once that action has opened a library; while Open Catalog…'s folder
  dialog is up the welcome dialog waits, and cancelling it returns there. Another app's library (e.g. the upstream app's, named by settings copied from a
  previous name) is never opened as this app's own: its format is refused as `Foreign`, never upgraded in place, and
  the dialog names it. The problem window words each failure by its cause (damaged only after a failed integrity
  check; in use, newer, another app's, missing, permission).
- **Backup**: engine commands `catalog.backup {dir?}`, `catalog.checkIntegrity`, `catalog.optimize` and
  `catalog.backupIfDue`, which the desktop app runs on exit before the closing step. **What close does:** a library that was not
  changed is left exactly as it is (no file is written, so a file-level backup copies nothing); after a short session the close only
  makes `catalog.log` durable and the next open replays it, and the store (`catalog.redb`) is checkpointed at close only when the
  log has reached the size that compacts it during a session (2,000 records or 16 MiB), when a change isn't in the log (it is
  saved), or after a failed log write. The catalog is therefore **`catalog.redb` plus `catalog.log`**: copy the folder (or both
  files together) by hand; `catalog.redb` alone can lag the log by up to that size, and restoring only an older `catalog.redb` over
  the folder's log keeps the log as `catalog.log.damaged-<seq>`. The backup, the integrity test and Optimise save everything first.
- **Catalog Settings…** (Edit menu, `dialog.catalogSettings` → `catalog.settings`): backup schedule, folder, integrity
  test, optimise after backup; standard preview size, 1:1 discard, previews at import. The preview settings live in
  `catalog-settings.json` (`previews`), no longer in the library's `prefs.json` (read from there once, moved on the next
  save). Browser and in-memory libraries keep them in `prefs.json`.
- **File ▸ Catalog ▸ Export as Catalog…** (`catalog.export {parent, name, ids? | scope, originals, previews}`) and **File ▸
  More Imports ▸ Import from Another Catalog…** (`catalog.import {path, rule, preview}`): the dialog shows the change preview and the rule for
  changed photos; the import is one undo step.
- **Metadata vs XMP**: every XMP write (Save Metadata to File, auto-write) and read (Read Metadata from File, import
  of a photo with a sidecar) records an `XmpStamp` (journaled, not an undo step). `photo.xmpStatus` reports in sync /
  changed in catalog / changed on disk / conflict; the grid draws the badge; Read / Save Metadata ask first when they
  would overwrite changes on the other side (`confirmed: true` skips the question).
- **Previous Export** source (`library.source {kind: previousExport}`): the photos of the last export, kept with the
  view (`view.json`).

## Paging and migration progress

- **Paging the view**: `Session::visible_page(offset, limit)` (and `visible_position`) hand out a window of the
  visible photos; `catalog.query` without a filter pages the current view that way instead of copying the whole list.
  The grid reads the shared `Arc<[PhotoId]>` (`Session::visible_shared`) and draws only the rows on screen; a million
  ids are 8 MB.
- **Migration progress**: `lcc_catalog::progress::migration()` reports the running v3 → v4 migration (backup,
  reading, encoding, writing *n* of *total* photos, finishing; process-wide, so another thread can show it).
  `library::needs_migration(dir)` tells whether an open will migrate, `library::migrate(dir)` (the engine's
  `library::migrate_library`, under the library lock) migrates without loading. The desktop app migrates an older
  library on a worker task after its window shows, behind an "Upgrading your library" progress window
  (`progress:libraryUpgrade`; `ui.inspect` → `libraryProblem.upgrade`), then opens it; the CLI prints the phases to
  stderr before `run`, `mcp` and `snapshot` open the library.

## Not done yet

- Photo records all stay in memory (compact, with shared develop settings): about 1.65 KB a photo with the
  benchmark's metadata. Evicting cold records to the store (a bounded cache over `CatalogDb::read_photo`) would need
  the engine to read photos as owned `Arc<Photo>`s through a cache instead of `&Arc<Photo>` (about 575 call sites)
  and a compact in-memory index of every field filters and smart-album rules read; it is not needed for the Phase 1
  targets. Libraries with long History on many photos cost more (each distinct History state is kept once).
- Migration of a 500k-photo v3 library still takes tens of seconds and the RAM of a v3 open, once.
