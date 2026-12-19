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
- **Journal & API**: `Catalog`/`Op`/`Journal` unchanged. Every op applies in RAM and fsyncs to `catalog.log`; batches >4 MiB JSON split into ≤4 MiB sequential records (`journal.rs`, `record_bodies`, handed 32 MiB at a time, #1361). `Catalog` stays in RAM (`&Arc<Photo>`). Natively the log is written on its own thread (`log_writer.rs`): an op is acknowledged once that thread's synced length covers it. A cut or rewrite the caller stopped waiting for (120 s) is abandoned if the thread hasn't started it, and waited for to the end if it has; a thread that stops keeps reporting its last progress, as failed, until the log is cut back or rewritten, so nothing it never wrote is acknowledged; a cut past the log's end never pads it and is logged (#1638).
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
- **Backups**: `Journal::backup` checkpoints, copies files to `root/<time>/`, runs redb integrity check on copy, prunes to `keep` (`backup_folder` classifies backups; `ensure_library_id` binds settings). `Journal::backup_if_due` enforces schedule (never/exit/daily/weekly/monthly). A backup and the copy kept before an upgrade each end with `backup.json` (`manifest.rs`: written last, after the integrity test; the library, `seq`, generation, `next_photo` and whether that is exact or the head record's lower bound, the reason `manual`/`exit`/`beforeUpgrade`, the lineage, and per name its class, size and SHA-256, a folder store as one entry with its file count and a hash over its sorted `name:size:hash` lines; a v3 library is not parsed before its copy, so its counter is recorded as unknown, never 0) and hold `lineage.json` (`lineage.rs`: a chain of random epochs and a `highWater`, its own file because an older build rewrites the settings and drops keys it does not know; minted at the first backup or upgrade, raised only when the id counter rises, never overwritten when damaged; what a restore does with two chains is the restore's). `manifest::read` is `None` for a backup from before manifests. A backup is built in three parts so the copy can run on a thread of its own: `Journal::backup_prepare` (checkpoint, id and lineage, the file list, the hidden folder; on the journal's thread), `BackupJob::run(&CopyControl)` (copy, sync and read back each file, integrity test, `backup.json`, rename; reads and writes only files, stops at once when the control's flag is set and then leaves nothing, reports `(phase, done, total)` for the copy and for the checksum pass that follows) and `Journal::backup_finish` (prune older backups, record the time and mark). `Journal::backup` is the three in a row. The engine's task (`backup_task.rs`: `Session::start_backup`, `poll_backup` once a frame, `cancel_backup`, `backup_status`) prepares on the session's thread, runs the job on a thread of its own with a row in the activity stack in bytes, and finishes on the session's thread when the thread is done; while it runs the session refuses commands that change the library (`execute`, `execute_fn`: every journaled command and the `catalog.*` ones but `catalog.info`) and the desktop app skips its frame logic (`backup_ui::hold`); closing the library stops it. The quit prompt's Back Up and Quit uses it (`crates/ui-egui/src/backup_ui.rs`), and the app quits when it is made. CLI, MCP and the Library Settings button keep the synchronous `catalog.backup`. The library must not change between prepare and the end of run: a file that changes fails the read-back and the backup is discarded. All three copies (scheduled backup, copy-before-upgrade, v3 migration copy) hold the store files, entry and settings plus the user's own work (`prefs`, `presets`, `folder-stamps`, `people`, `concepts`, `publish` `.json`, `Profiles/`, the face training choices `face-prototypes-<model>.json`, the Lightroom import index `Interop/lightroom-index.json` and the two scanned sets `face-scanned.bin` and `focus-scanned.bin` (class `Paired`; appended to in place by a scan, so `Session::quiesce_for_backup` saves what a scan holds, and finishes a `presets.json` save, before any backup is copied; they are in the mark by size and modification time, `stamped_files()`, never read for it); a backup, not the copy before an upgrade, also takes `genfill/` whole unless `backupGenfill` is off); everything else the app writes into a library folder is an entry of the one table `LIBRARY_FILES` (`crates/catalog/src/library_files.rs`: each name has a class and either is kept or says why not: caches, `view.json`, `import-finishing.json`, the photo folders, locks, staging names; `sync/` is "not decided"; the rest of `Interop/` is left out because nothing reads it, #2329), and `library_entry()` says which a name is (an engine test fails on a file nobody classified). The list of every name, and what a backup does with it, is generated from the tables into [`backup-contents.md`](backup-contents.md) (a test fails when it is stale). The entries with a mark (`marked_files()`: the five of those JSON files other than `folder-stamps.json`; not `Profiles/`) make up the backup mark.
- **Record checksums** (format 28, `crates/catalog/src/sealed.rs`, #1903): every JSON value (`photos`, `develop_settings`, `collections`, `stacks`, `previews`, `vignetting_maps`, `remote_identity`, `meta.head`) is stored as `0xC5`, CRC32 (LE) over table name, redb key bytes and JSON, then the JSON. redb's page checksums run only in `check_integrity` (writable handle; rewrites the file), so open and import never checked them. A mismatch, or a plain record in a store at format ≥28, counts as unreadable (`LoadReport::checksum_failed`, `ReadReport::damaged_records`, `catalog.import` → `readDamaged`) with its own notice (damaged on disk; restore or import into a new library). Upgrading to 28 (`mark_version`) seals older records in the same transaction (passes of 32 MiB). Not covered: redb's tree structure (its open and Test Integrity), other `meta` values, a whole store that reverted to an older consistent state.
- **Unreadable records**: skipped & kept in store (`LoadReport::unreadable`, `library.info` → `load.unreadable`); blocks full rewrites (`CatalogDb::rewrite` / Optimize / gen-mismatch checkpoint). `IntegrityReport::unreadable_records` fails `catalog.checkIntegrity` (`ok: false`), while `IntegrityReport::ok()` still allows backups.
- **Damaged log / stale counters**: bad checksum with valid record after → stops replay, saves `catalog.log.damaged-<seq>` (`LoadReport::damaged`, `damaged_log_notice`). Notice at every such open (log may span many sessions; names the file; `Library::settings_warnings`, `library.info` → `load.damaged`). Bad tail alone = torn end (dropped; not counted as left out by `transfer::load_readonly_with_report`). **Stale head**: `CatalogDb::counters_lifted` raises id counters above max keys in memory; `head_behind` writes the head on the first checkpoint that writes anything (so a removed photo's id isn't reused after reopen); a no-op checkpoint stays a no-op.

## Export, import & app integration

- **Transfer** (`crates/catalog/src/transfer.rs`): `export_catalog`, `load_readonly`, `plan_import`, `ImportPlan::ops(here, other, ConflictRule)` (single undo step: keep/replace settings/replace metadata/both; matches by file path + virtual-copy name, so a moved original imports as new). Export writes the photos, albums holding them, smart albums, album folders above, stacks (≥2 exported members), remote links, optionally previews; with originals, copied to `Originals/`. `plan_import` previews new/changed (settings and/or metadata)/unchanged photos and new/extended albums. Commands: `catalog.export`, `catalog.import`.
- **UI & commands** (`crates/ui-egui/src/catalog_ui.rs`, `panels/library_problem.rs`): `catalog.new`, `catalog.open`, `catalog.openRecent`, `catalog.promptAtStartup` (`ask`/`last`), `catalog.chooser`, `catalog.welcome` (`checkAtStartup` → `update.prefs`), `catalog.backup`, `catalog.checkIntegrity`, `catalog.optimize`, `catalog.backupIfDue`, `catalog.settings`. File ▸ Catalog ▸ Export as Catalog… / More Imports ▸ Import from Another Catalog… (preview + conflict rule). Open validates the folder/entry (`library::resolve`; a non-library is refused). Every open feeds settings `recent_libraries` (#871); `catalog.openRecent` without path lists existing ones. Settings ▸ General At launch (*Ask me*/*Last*); `catalog.chooser` (or Alt at window show, once). Legacy `recent-catalogs.json` is carried over once (settings written first, then renamed `.carried-over`; its `default` is dropped; unparsable file skipped + set aside, unreadable kept). `catalog.welcome` (no catalog to open) creates (default `~/Pictures/Chromaforge Library`, sample photos only if ticked) or opens; `checkAtStartup` applies via `update.prefs` only after the library opens; the problem window words each failure by cause. Catalog Settings (`dialog.catalogSettings`): previews live in `catalog-settings.json` (`previews`; read once from `prefs.json`; browser/in-memory libraries keep `prefs.json`). Backup/integrity/Optimize save everything first; `catalog.backupIfDue` runs on exit before closing; browser has its own Back Up/Restore. Foreign libraries (`Foreign`) are refused, never upgraded.
- **Close behavior**: unchanged libraries write nothing; short sessions only flush `catalog.log` (checkpointed at close only if log ≥2,000 records or 16 MiB, non-log changes exist, or log write failed). **Manual backups must copy both `catalog.redb` and `catalog.log`** (`catalog.redb` alone can lag the log; restoring an older one over the log keeps it as `catalog.log.damaged-<seq>`).
- **XMP / Previous Export**: every XMP write/read records a journaled `XmpStamp` (not an undo step); `photo.xmpStatus` (in sync/changed in catalog/changed on disk/conflict) badges; Read/Save Metadata ask first when overwriting (`confirmed: true` skips); `library.source {kind: previousExport}` (`view.json`).
- **Paging & migration UI**: `Session::visible_page`/`visible_position` (`catalog.query` without filter pages the view), `Session::visible_shared` (`Arc<[PhotoId]>`, 8 MB/1M); `lcc_catalog::progress::migration()`, `library::needs_migration`, `library::migrate_library` (`progress:libraryUpgrade`, `ui.inspect` → `libraryProblem.upgrade`; worker task after window shows, CLI prints phases to stderr).

## Open gaps

- All `Photo` records stay in RAM (~1.65 KB/photo with benchmark metadata; History multiplies distinct states). Evicting cold records needs a bounded cache over `CatalogDb::read_photo` with owned `Arc<Photo>` (~575 call sites) + compact filter/smart-album index; not needed for Phase 1 targets.
- 500k v3 migration still takes tens of seconds + v3 RAM once.
