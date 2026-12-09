# Catalog storage and scale

## Benchmark

`cargo xtask bench-catalog --photos 250000,1000000 [--backend v3|v4]` builds a synthetic library (camera, lens,
keywords, ratings, flags, labels, capture dates over 15 years; one photo in five edited with two History steps),
then reopens it **in a fresh process** so the peak RSS is the open's alone, and times the filter bar's queries on it
(all, rating ≥ 4, picks, camera, keyword, a year, free text; median of 3 runs, default sort by capture date).

Columns: *open* = load until the catalog is usable; *peak RSS* = the open process's high-water mark (Linux
`VmHWM`); *filter* = the slowest of the queries above; *snapshot* = one full compaction after the import; *import* =
photos applied and appended to the log per second, in batches of 1000; *disk* = the library folder after the
compaction.

### v3 (JSON snapshot + op log, everything in RAM) — baseline, 2026-10-10

Linux, 32 threads, NVMe.

| photos | open | peak RSS | filter (worst) | snapshot | import | disk |
|---|---|---|---|---|---|---|
| 250 000 | 3.9 s | 1 963 MB | 210 ms | 1.5 s | 138 k/s | 1.1 GB |
| 500 000 | 9.4 s | 3 926 MB | 1 157 ms | 3.1 s | 145 k/s | 2.2 GB |
| 1 000 000 | 16.5 s | 7 847 MB | 1 016 ms | 7.3 s | 94 k/s | 4.4 GB |

Where it goes: about 4.4 KB per photo on disk and 8 KB in RAM, most of it develop settings (every photo carries a
full `DevelopSettings`, edited ones three copies with their History). Opening parses the whole JSON snapshot on one
thread; every compaction rewrites all of it; every filter scans and sorts every photo.

### v4 (redb store + op log) — 2026-10-10

Same machine, but measured while other builds kept it busy (load average about 40 on 32 threads), so the times are
pessimistic; the parallel load and filter suffer most. *First snapshot* is the checkpoint that writes every photo
(an import of that size); *after 1000 edits* is the next one.

| photos | open | peak RSS | filter (worst) | first snapshot | after 1000 edits | import | disk |
|---|---|---|---|---|---|---|---|
| 250 000 | 0.37 s | 787 MB | 51 ms | 2.1 s | 82 ms | 124 k/s | 0.55 GB |
| 500 000 | 0.73 s | 1 294 MB | 110 ms | 4.1 s | 151 ms | 125 k/s | 1.1 GB |
| 1 000 000 | 1.6 s | 2 337 MB | 287 ms | 9.0 s | 333 ms | 128 k/s | 2.2 GB |

Earlier runs on a quieter machine: 500 000 photos filtered in 15–60 ms (except the unfiltered capture-date sort,
which dominates the worst case) and opened in 0.69–0.72 s with 1 050 MB peak RSS.

Migration v3 → v4 of 500 000 photos (`--backend v3 --migrate`, same load): 34 s on the first open (loading the JSON
snapshot is half of it), peak RSS that of a v3 open; the next open takes 1.0 s. It happens once.

### v4 with kept sort orders and compact records — 2026-10-10 (Phase 1.5 close)

Same machine, still busy (load average about 20 on 32 threads). New columns: *first view* = the first query of the
session (all photos by capture date), which builds the kept sort order; *RSS after open* and *peak RSS* (the peak
includes the first view and the filter runs).

| photos | open | first view | filter (worst, then) | RSS after open | peak RSS | first snapshot | after 1000 edits | disk |
|---|---|---|---|---|---|---|---|---|
| 250 000 | 1.1 s | 131 ms | 27 ms | 537 MB | 595 MB | 5.6 s | 599 ms | 0.55 GB |
| 500 000 | 0.75 s | 131 ms | 24 ms | 892 MB | 996 MB | 5.5 s | 193 ms | 1.1 GB |
| 1 000 000 | 1.5 s | 253 ms | 47 ms | 1 653 MB | 1 918 MB | 10.1 s | 436 ms | 2.2 GB |

What changed: queries keep whole-catalog sort orders instead of sorting on every call (below), which took the
unfiltered capture-date sort from 110–230 ms to 18–35 ms and removed about 400 MB of per-query garbage that stayed
resident at 1M photos; and the photo record shrank from 1 176 to 936 bytes (the rarely present embedded lens
corrections are boxed), 240 MB less at 1M photos. (The open and snapshot times vary with the machine's load: the
250k open above ran during a busier moment than the 500k one.)

Against the Phase 1 targets (500k photos: open < 2 s, filter < 100 ms, RSS < 2 GB): met — 500k opens in 0.75 s (0.9 s
with the first view), every filter including the unfiltered capture-date sort of all photos answers in under 25 ms,
and the process peaks under 1 GB. 1M photos opens in 1.5 s, filters in under 50 ms and peaks at 1.9 GB.

## Design (v4)

**Decision: redb.** A pure-Rust embedded key-value store (MIT OR Apache-2.0), ACID with copy-on-write B-trees and
checksummed pages, one file, no background threads. What decided it, from the v3 benchmark: the costs were parsing
one big JSON file on one thread, rewriting all of it on every compaction, and a full copy of the develop settings per
photo. A store with per-record writes and parallel decoding removes the first two; content-addressed settings remove
the third. redb gives the per-record transactions without a C dependency (SQLite) or a log-structured engine's
background compaction (fjall, sled), and its whole-store integrity check backs the backup's integrity test.

**What stays the same.** The `Catalog` / `Op` / `Journal` API: every change is still an op, applied in memory and
appended (fsynced) to `catalog.log` before a command returns; undo still uses inverse ops; the log is still the change
feed. One op is one log record, but a batch whose JSON passes about 4 MiB (a Lightroom catalog import is one
batch for all its photos) is written as several records of consecutive ops, each about 4 MiB at most, handed to the
log 32 MiB at a time; they replay one after the other to what the batch does, and a crash while they are written keeps
the records before it (`journal.rs`, `record_bodies`; issue #1361). The `Catalog` stays in memory (the engine reads `&Arc<Photo>`), so "lazy" loading is about what is loaded and how
fast (below), not about leaving photos on disk.

**What changes.** The snapshot is replaced by the store (`crates/catalog/src/db.rs`):

- a **checkpoint** writes, in one transaction, the photos whose `Arc` changed since the last one (an op that changes a
  photo replaces its `Arc`), the albums, stacks, remote links and previews entries that differ, and the `seq` of the
  last op it holds; the log is then reset. It runs on a worker thread like the JSON compaction did (the store travels
  with it). Loading = the store + the log records after its `seq`, with the same torn-tail / damage rules;
- **develop settings are content-addressed**: a photo record refers to its develop settings, History steps, Versions
  and import look by hash (`settings_ref.rs`); the `develop_settings` table holds each distinct value once, and loading
  shares one `Arc` per value (every unedited photo shares the defaults). This is most of the memory saved;
- loading decodes records on up to 16 threads, in batches (bounded extra memory);
- the store is opened for each load, checkpoint or read and closed after: a session never holds it, so one session
  per library stays `LibraryLock`'s job. A generation number catches a store another writer changed since it was
  loaded (it is then rewritten whole, not patched);
- **secondary indexes** (`folders`, `keywords`, `idx_camera`, `idx_captured_day`) serve lookups straight from the file
  (`CatalogDb::ids_where`), as do `read_photo` and `page_ids` (grid paging by id) — for tools and a future paging
  grid. Rating and flag have too few values for an index to beat a scan. The in-memory filter bar instead filters on
  several threads against **kept sort orders** (`query.rs`, `SortCache`): the first query by a sort key sorts the whole
  catalog once (keys held inline, on several threads) and keeps the order (ids by rank, and each photo's rank by its
  position: about 12 bytes a photo, at most two orders kept); every later query marks its matches by rank in a bitset
  and reads them off in order, so no query sorts. Ops that change a sort key bump an epoch that retires the stale
  orders; capture-date, import-date and random orders survive everything but added or removed photos and capture-time
  changes, so rating, flagging and editing never re-sort them;
- **no NaN or infinity is saved** (`finite.rs`): JSON has neither, and `serde_json` writes them as `null`, which a
  number field can't read back (the photo record would be skipped at the next open, a JSON snapshot wouldn't open).
  `Catalog::apply` refuses an op holding one before it changes anything; the checkpoint (each photo, each distinct
  develop settings value as `settings_ref` first writes it, the head record) and the JSON snapshot refuse to write one
  that got in another way, and nothing is written. A non-finite number directly in an optional field (an aperture of
  0/0) is let through: it is written as `null` and reads back as "not known", as before;
- redb panics on some damaged files: every call into it is wrapped (`guarded`), so a damaged store is an error
  ("restore it from a backup"), never a crash (`tests_v4::damaged_or_missing_store_is_an_error_not_a_crash` flips and
  truncates bytes). A store whose format or version value reads as another app's or a newer format is first checked for
  damage, on a private copy (redb checks page checksums only on a writable handle, which rewrites the file; opening must
  not): a copy that fails is reported as damaged, not as foreign or newer (`tests_damaged_format`).

The web build (OPFS) and in-memory libraries keep the JSON snapshot (`Store::dir` is `None` for them); both formats
carry the same catalog (format version 13, listed in `crates/catalog/src/journal.rs`; 5 adds the keyword list and folder records, kept in the `meta` table's head record; 6 adds saved map locations; 7 adds saved creations, a layout document on an album).

Opening a library an older build wrote upgrades it in both formats, before anything is appended to the log: the JSON
snapshot is rewritten in this build's format, and the store's `meta.version` is set to it (one small transaction; the
records stay as the older build wrote them, since newer builds read every older format). From then on the older build
refuses the library instead of opening it and dropping fields it doesn't know. If the store can't be marked (a full
disk, a store file that can't be written), the open is refused and the library left unchanged, as it is when the log
holds a record of a newer build; `LoadReport::upgraded_from` names the format it was upgraded from. The open keeps
what it loaded as the baseline the first checkpoint compares against (the store isn't reopened after the copy), so
photos, albums and stacks deleted after an upgrading open, or by the log it replays, are removed from the store like
any other deletion.

### Tables

| table | key → value |
|---|---|
| `meta` | `format`, `version`, `seq`, `generation`, `head` (id counters, colour label names, browse times) |
| `photos` | photo id → photo JSON (settings as references) |
| `develop_settings` | settings hash → settings JSON (develop, History, Versions, import look) |
| `collections` | album id → album (albums, smart albums, album folders) |
| `stacks` | stack id → stack |
| `previews` | photo id → previews index entry (size, 1:1, settings hash, built at) |
| `remote_identity` | (photo id, service, account) → link (remote id, remote checksum, remote updated at, last synced at, sync state) |
| `remote_identity_by_remote` | (service, account, remote id) → photo id |
| `folders`, `keywords`, `idx_camera`, `idx_captured_day` | value → photo ids |

### Format 4 additions

`Photo.sha1` (the original's SHA-1, as Immich identifies assets; `Op::SetSha1`, `Catalog::photos_with_sha1`),
`Photo.xmp` (an `XmpStamp`: what the photo's XMP-relevant state and the sidecar's mtime/size were at the last read or
write; `Photo::xmp_status` → in sync / changed in catalog / changed on disk / conflict; `Op::SetXmpStamp`), remote
links (`Op::SetRemote`, `Catalog::remote_of`, `Catalog::photo_of_remote`, `Catalog::link_remote_op`; one remote asset
links to one photo), and the previews index (`Op::SetPreview`, `Catalog::preview_entry`). Deleting a photo
permanently drops its links and preview entry in the same undo step.

## Catalog folder, migration, backup

A catalog is a folder (`crates/catalog/src/library.rs`):

```text
My Catalog/
  My Catalog.chromacat   entry point (JSON: magic, version, store)
  catalog.redb               the store
  catalog.log                the op log
  catalog.snap               stub that makes builds before v4 refuse the folder untouched
  catalog-settings.json      backup schedule, backup folder, backups kept, last backup
  backups/                   default backup folder; before-v<N> <time>/ keeps the library as it was before
                             an upgrade to catalog format N
```

- `library::create(parent, name)`, `library::open(path)` (entry point or folder), `library::resolve`,
  `RecentCatalogs` (Open Recent list, a startup default, the chooser when Alt is held or asked for).
- **Copy first, then upgrade** (`crates/catalog/src/upgrade_backup.rs`): before any format upgrade of a folder
  library (the v3 → v4 migration, or a v4 store an older build wrote, whose format version is raised), the files that
  build reads (store, log, stub or JSON snapshot, entry point, catalog settings) are copied into a hidden
  `backups/.before-v<N> <time>.partial/` folder, each synced and compared byte for byte with its source, a
  `README.txt` says how to go back, and only then is the folder renamed to `backups/before-v<N> <time>/` and the
  library itself upgraded. The older version opens that folder as a library; scheduled backups never prune it; it is
  the newest backup the "damaged store" errors point to. A full disk, an unwritable folder or a source that changed
  while it was copied removes the partial folder and refuses the open with an error that says the library was left
  unchanged and what to free or fix; a crash leaves only the partial folder, removed by the next upgrade. A damaged
  store is refused before anything is copied or written. The open's `LoadReport::upgrade_backup` names the copy; the
  app shows it once as a notice (from format vX to vY, where the copy is, how to go back) and `library.info` →
  `load.upgradedFrom` / `load.upgradeBackup` reports it. Idea from OneSlips' "upgraded copy"; Chromaforge keeps the
  library's path (Open Recent, scripts, the app store) and upgrades in place behind the verified copy.
- **Migration** happens in `Journal::open` for any folder library still in the JSON format: its `catalog.snap` and
  `catalog.log` are kept as above in `backups/before-v<N> <time>/`, the library is loaded, the store is written to a temporary
  file and renamed into place, then the stub replaces the snapshot and the log is reset. A crash at any point leaves
  the v3 library (migrated again on the next open) or the finished v4 one.
- **Backup**: `Journal::backup(catalog, root, keep)` checkpoints, copies the store, log, stub, settings and entry point
  into `root/<time>/`, opens the copy and runs redb's integrity check on it, then prunes to the newest `keep`.
  The settings copy carries the library's id (`ensure_library_id`, made if missing), and a new folder is always
  used (`<time>-2`, … when taken). `backup_folder` is the one test of what a folder in a backup root is to a
  library, used by both pruning and `latest_backup`: a scheduled backup (a real folder named by a backup's time,
  holding a store or a v3 snapshot, whose settings copy names this library; one naming no library only in the
  library's own `backups/`), a copy kept before an upgrade (`before-v<N> <time>`, never pruned), or nothing
  (never pruned, never offered to restore).
  `Journal::backup_if_due` applies `catalog-settings.json` (never / every exit / daily / weekly / monthly; integrity
  test before, optimise after). `Journal::check_integrity` (store pages, photo count, dangling album/stack
  references) and `Journal::optimize` (the store rewritten from the catalog: unused settings dropped, indexes rebuilt;
  then compacted).
- **Unreadable records**: a load skips any store record it can't decode (photo, settings, album, stack, preview,
  vignetting map, remote link) and counts it in `LoadReport::unreadable` (also folded into `failed`); the app says so
  at open and `library.info` → `load.unreadable` reports it. The record stays in the store (a checkpoint writes only
  what changed), and everything that rewrites the store whole from memory, which would delete it, is refused while
  `CatalogDb::unreadable` is non-zero: `CatalogDb::rewrite` (Optimise), and the full rewrite of a checkpoint that
  finds the store changed by another writer (its changes stay in the log). `backup_if_due` makes the backup and
  leaves out its optimise. Skipped photo records also fail the integrity test (`stored_photos != photos`); records of any
  kind are counted in `IntegrityReport::unreadable_records`, which `catalog.checkIntegrity` answers as `unreadableRecords`
  and fails on (`ok: false`), with a message of its own in the app. `IntegrityReport::ok()` is not changed by them: the
  backup's integrity test goes by it, and a library whose only damage is a collection it can't read is still backed up.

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
