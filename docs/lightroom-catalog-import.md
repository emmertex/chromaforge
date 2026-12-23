# Lightroom Classic & Capture One catalog import

`File → Import Lightroom or Capture One Catalog…` opens `.lrcat` and `.cocatalogdb` directly (no Lightroom, Python, DNG conversion, or C SQLite runtime). Source DB is read-only incl. committed `-wal` pages; observable concurrent writes are rejected via best-effort metadata/header/companion checks (not SQLite snapshot isolation—close Lightroom/writers first).

## Entry points & destination dialog

- `File → Open Catalog…` on a Lightroom folder, `.lrdata`, `.lrcat-data`, or `.lrcat` (`crates/engine/src/lightroom_folder.rs`, #891) redirects to import; `chromaforge-cli --library` refuses these paths.
- Destination prompt (#2672) unless `alwaysMerge`:
  - **Merge into the open library "<name>" (N photos)** (default when open library has 0 photos; `<name>` = folder name).
  - **Create a new library** (default when open library has >0 photos): defaults to catalog stem (`Travel.lrcat` → `Travel`, or `Travel 2`) in open library's parent folder; folder (`Choose…`) must be new/empty; refused while another import runs. Opens via `File → New Catalog…`; previous library stays in `File → Open Recent Catalog`.
  - **Cancel**: no-op.
- **Disable prompt:** `Settings → General → Library → When importing a Lightroom or Capture One catalog` (`Ask where to import it` | `Always merge into the open library`) or dialog checkbox *Don't ask again (always merge into the open library)*. Stored in `ui.json` `settings.lightroomImport` (`"ask"` | `"alwaysMerge"`, default `"ask"`).
- **In-memory session** (e.g. Continue Without Saving): merges without asking.

## Commands & result UI

- **App / control / MCP** (`chromaforge-cli mcp --connect`): `file.importLightroom {path?, into?, name?, location?}`
  - `into: "open"` merges; `into: "new"` creates `name` (default: catalog stem) in `location` (default: open library's parent folder, full path), opens, imports.
  - Missing `into` opens dialog (returns `{asking: true, path, into}`) or merges if `alwaysMerge`. Non-existent `path` fails before creating a library.
- **Engine / CLI:**
  ```text
  chromaforge-cli run --library "Chromaforge Library" library.inspectLightroom path="Lightroom Catalog.lrcat"
  chromaforge-cli run --library "Chromaforge Library" library.importLightroom path="Lightroom Catalog.lrcat"
  ```
- **Result & status:** `library.importLightroom {"status":true}` returns session result. Desktop result dialog stays open until dismissed (queued behind active dialogs); shows destination, added count, missing originals, warnings, errors; **Show in Library** opens All Photos, clears filters, selects an imported record.

## Incremental import & background original reading (#1303)

- **Desktop:** commits catalog records immediately without opening originals (no content hash yet). Background worker (**Reading originals** activity row, cancellable) probes 500 originals/batch, saving each batch with content hash, file size, dimensions, empty camera fields, embedded lens corrections, and as-shot WB (same as Reload from Disk; keeps ratings/keywords/develop/history; not an undo step). Interrupted/offline files retry on next library open (scans all library photos lacking a content hash).
- **Scripts:** `library.importLightroom {"readOriginalsLater": true}` then loop `library.readOriginals {limit?}` (default `1024`) while `remaining > 0` → `{checked, updated, unreadable, duplicates, remaining}`. Without `readOriginalsLater`, `library.importLightroom` reads all originals before commit.
- **Deduplication:** `readOriginalsLater` deduplicates pre-commit by path only; `readOriginals` logs `duplicates: [{id, sameAs}]` and keeps both records.
- **Catalog-only defaults:** missing or unread originals (both modes, incl. CLI/MCP) receive library import defaults (Constrain Crop, default preset, copyright) and upright pixel size at import.

## Import scope, reimport, undo & sidecars

- **Scope:** originals referenced in place. Imports ratings, picks/rejects, color labels, XMP metadata, hierarchical keywords, regular collections/sets, smart collections, saved prints, folder stacks, virtual copies, mapped develop settings. Caption and copyright prefer `AgLibraryIPTC` over cached XMP; creator prefers `AgHarvestedIptcMetadata.creatorDataRef` → `AgInternedIptcCreator.value` (table names as other catalog readers describe them, not checked against every Lightroom version; a catalog without them keeps the packet's creator). Non-empty tables of user data that aren't read (`AgLibraryFace`, `AgLibraryKeywordSynonym`, `AgLibraryPublishedCollection`, `AgPhotoProperty`, `AgPhotoComment`) are named in the warnings (#1591).
- **Missing & skipped records:** missing originals stay catalogued for relinking, count as added, and report separately from read failures on present files (known-missing not re-probed). Local-only records promote to All Photos even if offline (counted once, undone with import). Images with missing/NULL/non-integer/fractional file/folder/root refs or empty paths are skipped with their virtual copies; `skipped` lists `{id, reason}` (`missingFile`, `missingFolder`, `missingRoot`, `incompletePath`, `masterSkipped`).
- **Reimport & edits:** virtual copies count as added; reimport adds 0 if present (`Interop/lightroom-index.json` prevents duplicates). Existing edits are kept unless `updateExisting=true`: develop settings the library edited, and the rating, flag, colour label, keywords and caption of every photo the library already had (#1591); `preservedExistingEdits` counts the photos where something kept differs from the catalog's. Embedded/sidecar XMP on newly added or unchanged Local photos does not count as existing edits (omitted catalog settings start at camera defaults; any post-browse change marks Local photo as edited).
- **Undo & rollback:** 1 undo step reverses catalog changes (clears redo; recovery archives kept). Apply failure rolls back added records and restores Local status.
- **Video:** `VIDEO` records appear in **Videos** filter (incl. offline); reimport repairs old misclassified videos preserving IDs, edits, and album/stack membership. No playback, frame previews, or folder-sync discovery.
- **Sidecar conflict check (#1312):** post-catalog values compared to XMP sidecar (ignoring keyword order) → equal = in step; differing = conflict (badge, Metadata Status filter, skipped by auto-read, counted in `sidecarsDisagree` + warning). Catalog values win; Read Metadata takes sidecar, Save Metadata writes catalog.

## Recovery archives & import index

- **Archives (`Interop/lightroom-import-N.lca`):** best-effort write before mutating records (warnings on size/write failure, never blocks import; unchanged source reuses archive; legacy `.json` untouched). Header: 12-byte `LC-LRARCH\0\x01Z` + zlib JSON (reader decompression cap `32 MiB`).
- **Decode budget (LrC 13+ compressed history/snapshots):** per table `max(32 MiB, min(32 * catalog_bytes, 0.25 * total_RAM, 0.5 * free_RAM))`. Excess allocates breadth-first from every photo's newest steps; omitted steps warn once (`_overDecodeBudget`). Corrupt entries warn per photo; opaque SQL BLOBs skipped.
- **Archive retention:** per-archive limit `max(32 MiB, 0.25 * free_drive_bytes)` (JSON up to 64×); oversized archives retry dropping history/snapshot settings + warn, else skip. Retains max 8 archives and `128 MiB` total (newest kept even if larger); oldest retired. Cleanup failures warn without failing report; folder synced after save.
- **Index (`Interop/lightroom-index.json`):** read/written up to `1 GiB` (~45 B/photo). Source catalogs/originals never modified.

## SQLite reader, memory budgets & streaming (#1361)

- **Reader:** in-tree read-only Rust SQLite B-tree reader; MAIN pages read on demand.
- **Structural caps:** committed WAL page index capped at `1 GiB` / `4,000,000` frames; MAIN `16,777,216` pages (`1 TiB` @ 64 KiB pages); B-tree walk `4,000,000` visited pages; record `64 MiB`; XMP packet `16 MiB`. Exception `Adobe_AdditionalMetadata`: >64 MiB records read page-by-page; >16 MiB packets stream-inflate stripping `crs:Table_<digest>` (~120 MB each), dropped only if still >16 MiB. Other oversized/malformed records skip with table warning (`"N records could not be read and were left out"`); invalid UTF-8 uses replacement chars + warning.
- **Streaming & memory budget:** rows stream with no row-count cap, retaining mapped columns only (`AgLibraryFile` folder+filename; `Adobe_AdditionalMetadata` moves XMP packet ownership). Total budget: `max(1 GiB, 0.75 * free_RAM)` where free memory is known (Linux, Android), else `0.5 * total_RAM` (macOS, Windows), else a fixed figure; it is outside the job-memory pool (`engine::job_memory`), and what it charges is not what the process holds (the 680k-photo catalog peaked at 23 to 36 GB of footprint). Overridden by `CHROMAFORGE_LIGHTROOM_IMPORT_MEMORY=<GiB>`. Exceeding fails import cleanly with zero changes.
- **Commit chunks & errors:** commits/saves every `20,000` changes folded into 1 undo step (mid-commit crash preserves saved chunks; re-import adds rest, though pre-crash virtual copies may duplicate since index writes at end). Cancellable between pages; post-read file/path recheck. Unreadable develop settings fail import; unreadable optional tables warn & skip unless caused by file error/change. Non-integer `image` refs warn once/table & skip; orphaned integer `image` refs drop silently. A table whose definition the reader can't use (`WITHOUT ROWID`, unparsable, too many columns) is named, not read as absent: required tables and the develop table fail the import, optional ones warn & skip; virtual tables read as absent. `Adobe_variablesTable.Adobe_DBVersion` (major version in its first two digits) outside catalog versions 3–15, or unreadable, warns ("checked": a real catalog of that version imports with no missing-column warning; the version is the catalog's, not the app's: `0600008` is every Lightroom 6.3/6.6/6.14 tried, `1300000` Classic 13, `1500000` Classic 15.3, `1504001` Classic 16.0; the majors between are assumed to follow, and 14 has no catalog behind it); a catalog carrying it that lacks a column the import reads (per table, `READ_COLUMNS`) names the column (#1590).
- **Worker model:** worker prepares + writes index; owner thread commits; late results from closed/switched/reopened library rejected. Browser builds reject native catalog import.
- **Capture dates:** partial dates (`1983`, `1983-04`) kept; invalid dates (`2026-02-30`) omitted + warn (kept in archive); existing records with invalid dates keep old date + warn (not inherited by new virtual copies).

## Develop mapping, white balance, history & snapshots

- **Mapping:** reuses XMP/preset mapper (approximate vs Adobe AI/process versions; unmapped reported). Rejected settings leave photo unedited + warn; rejected history/snapshot skipped.
- **Profiles & process version:** `Look.Name` else `CameraProfile` → `profile.camera = "cal:<slug>"` ([xmp-interop.md](xmp-interop.md)); keeps default if missing or existing `.dcp`. `ProcessVersion` unmapped (new = latest process, existing = unchanged, [process-versions.md](process-versions.md)).
- **`crs:` coverage:** `105 / 113` flat public `crs:` fields map (`develop_field_coverage_over_public_crs_fields`). Unmapped & reported (8): `AutoWhiteVersion`, `LensProfileSetup`, `UprightPreview`, `UprightCenterMode`, `UprightFocalLength35mm`, pre-2012 `Defringe`, `HDRMaxValue`, `SDRBlend`.
- **Custom WB (#510, upstream #3906; #730):** on relative-WB raws (`ARW`, `NEF`, `RW2`, `RAF`, `CR3`, `CR2`, `PEF`, `SRW`), streams `Adobe_libraryImageDevelopHistoryStep` for last `As Shot` step with `Temperature`/`Tint` and applies mired shift (none found → stays As Shot + reports `Temperature, Tint`). DNG keeps Kelvin; XMP `crs:AsShotTemperature` uses mired shift ([xmp-interop.md](xmp-interop.md)). Cameras in `lcc_raw::spectral` or `lcc_raw::kelvin_presets` edit in Kelvin once file is probed (missing files stay relative until Reload).
- **Sentinels:** `-999999` omitted from mapping, reported, kept in archive, never clamped. Deferred Adobe Auto Tone not evaluated.
- **History & snapshots:** `Adobe_libraryImageDevelopHistoryStep` → History (oldest-first, max newest `200` incl. synthetic `"Lightroom catalog"` step if newest step ≠ current settings; Lr6 text + LrC 13+ 4-byte BE length + zlib; `historySteps`; skipped on reimport unless `updateExisting`). `Adobe_libraryImageDevelopSnapshot` → Versions (`snapshots`). A replaced History puts the photo at its newest step (`history_cursor` cleared); one the import leaves alone keeps its position. What a step or snapshot leaves out (Lightroom omits settings at zero) is the camera default plus the cached packet, on a reimport too, never the photo's current settings.
- **Commit memory optimizations:** moves new records (masters with virtual copies keep 1 owned copy); collects source-cache IDs before consuming ops; full-strength develop patches reuse JSON.

## Smart collections, albums, saved prints & stacks

- **Smart collection → smart album** (when all rules map): rating, pick flag, color label (1–5, none), label text (Red–Purple, empty, not empty), has-edits, has adjustments, develop preset (default/specified/custom via history), lens profile corrections, remove CA, has point color, HDR edit mode, has AI / has generative AI (denoise + gen fill), AI edit (denoise/none), masking (by type), manual remove (Remove / Content-Aware Fill), cropped, has snapshots, has smart preview, has-GPS, flash fired/not fired, treatment, aspect ratio, copyright status, ISO, focal length, aperture, shutter speed (inverted `log2(1/s)`), cropped long/short edge, megapixels; text rules (`contains all/any/none`, `begins/ends with`, `is`, `empty`) on keywords, filename, camera, serial, lens, title, caption, alt text, creator, copyright, sublocation (`location`), publish service/collection name, city, state, country, folder (`contains words`, `begins with` → `path contains /X`), extended description, any searchable text, searchable IPTC, searchable EXIF (camera, lens, serial), file format; dates (`captureTime`, `touchTime`, `lastExportTimestamp` → Last Exported: is/after/before/range, in/not in last N hours/days/weeks/months/years, today/yesterday/this week Mon–Sun/month/year); collection-name rules (`in album` resolved against same-import collections); nested match-all/any/none groups.
- **Fallback & reimport:** unmapped rules (unrecorded flash, custom label colours/text, likes/comments, Raw Details/Super Resolution/Lens Blur, needs-AI-update, other manual remove, depth map, proof copy, job ID, metadata status, plug-in metadata, DNG fast-load…) → regular album + warning naming rule. Reimport preserves existing album kind (smart keeps edits; regular stays regular + gains members + warning) and user hierarchy. Report counts: `smartAlbums`, `smartAsStatic`, `smartKept`, `stacks`.
- **Hierarchy & stacks:** albums under non-set parents (or system Quick Collection / missing parent) attach to nearest ancestor set or top level + warn. Books, slideshows, web galleries → regular albums. Folder stacks preserve order and collapsed state (existing stacks untouched).
- **Saved prints (`creationId` `com.adobe.ag.print`):** → Saved Print (`Print ▸ Saved Prints`; Lua layout in `AgLibraryCollectionContent`, `owningModule = com.adobe.ag.print`): page size/margins (pt), Custom Package (`bounds`, back-to-front), Picture Package, Single Image/Contact Sheet (rows/cols/gaps/margins; smaller fixed cell size reported), Zoom to Fill, Rotate to Fit, stroke, background, page numbers/info, crop marks/cut guides, printer/JPEG, resolution, sharpening, media, intent, Print Adjustment, 16-bit, draft. Unmapped (warn + kept in archive): identity plate, watermark, package photo border, named printer profile. Corrupt/missing layout → plain album + reason (upgraded once on reimport; existing Saved Print keeps edits). Count: `savedPrints`. Unsaved print ignored. Duplicate collection rows deduped; ID collisions warn & merge into first; non-integer `collection` member refs warn once & drop.

## Path resolution

- `crates/engine/src/doc_path.rs`: resolves paths relative to catalog. Missing root folder tries `relativePathFromCatalog` + warns.
- Mounted shares/mapped drives work; Windows follows UNC (`\server\share\…`, `file://server/…`) regardless of catalog drive/share.
- Device paths or absolute folder/filename columns warn & omit photo + virtual copies; foreign OS paths (Windows drive/UNC on macOS/Linux) stay catalogued as missing.

## Publish services (`library.importLightroomPublish`)

- Command: `library.importLightroomPublish {path, account?, name?, dryRun?}` (`crates/engine/src/lightroom_publish.rs`). Writes publish data only.
- **Tables:** `AgLibraryPublishedCollection` (`com.adobe.ag.export.service.connection`, cycle-safe `parent`, `remoteCollectionId`), `AgLibraryPublishedCollectionContent` (`exportServiceProvider` + Immich server URL only; other fields discarded to protect credentials; smart rules under `ag.library.smart_collection`), `AgRemotePhoto` (`remoteId`, `url`, `photoNeedsUpdating`, `developSettingsDigest`), `AgLibraryPublishedCollectionImage`, `Adobe_imageDevelopSettings.digest`.
- **Photo lookup:** `Interop/lightroom-index.json` → photo path → master original path.
- **Immich (`lrc-immich-plugin`):** creates rendered Immich publish service (`deleteRemoved` off), collections/sets, `r:<asset id>` links (Modified if `photoNeedsUpdating`, else Published), album state file with Immich album ID. Smart collections keep `lightroom_smart` rules if valid and matching ≥50% of published photos (`Catalog::smart_photos`), else static + warning.
- **Other / conflicts:** non-Immich services reported only; existing service name skipped; `dryRun` makes no changes.
- **Execution:** UI (`crates/ui-egui/src/lightroom_publish.rs`, `tasks::spawn_tracked`) runs worker `prepare` + owner `Session::execute_fn` `apply` under `"Importing Lightroom publish services"` (kind `lightroom`, cancellable), returning `{background: true}`; `wait: true`, CLI, MCP run inline. One Lightroom catalog task at a time. Mid-service failure rolls back created service/collections/sets/links/state (on rollback failure, delete via `Publish Services`; `publish.deleteService` removes sets deepest-first).

## Capture One catalogs

`<name>.cocatalogdb` (`crates/engine/src/capture_one_catalog.rs`, `capture_one_develop.rs`), checked against Capture One 16.9.0 Windows (format `160906`). Shares destination window, 1 undo step, reimport deduplication, and result window.

- **Photos & paths:** `ZVARIANT` (1st = photo, subsequent = `"Variant 2"`…). Paths: catalog-relative or `ZPATHLOCATION` (`ZWINROOT`/`ZMACROOT` + `ZRELATIVEPATH`). Trash and unsupported formats (e.g. `.ARQ`) skipped + warn. Shared-file images keep last image's settings + count others.
- **Offline originals:** take `ZEXP_DATE` (camera clock, no offset), make/model/lens (`"Tiff File"`/`"Jpeg File"` ignored).
- **Ratings, labels, keywords, IPTC, albums:** `ZVARIANTMETADATA` maps red/yellow/green/blue/purple (orange/pink warn & drop; on reimport kept as the library has them unless `updateExisting`). `ZCONTENT_KEYWORDS` drops redundant parent rows (`Animals|Birds|Owls||4`). IPTC merges as XMP. Keeps projects/groups (`VirtualFolderCollection`, Recent Imports/Captures); skips system folders and smart albums (+ warn).
- **Develop layers (`ZVARIANTLAYER`, `Z_ENT`/`ZENTITIES`):** *adjustment* > *style* > *default* on top of camera defaults:
  - `ZEXPOSURE` (EV): diff `> 0.001` EV from 0; raw 1:1; rendered ×`1.17` (measured `1.14–1.21`), clamped `±5 EV` (above `+0.5 EV` approximate + counted).
  - `ZROTATION`: clockwise deg incl. default layer → quarter turns beyond camera = orientation, remainder (`±45°`) = straighten.
  - `ZCROP` (`cx;cy;w;h`): center px (stored), size px (turned); `ZCROPASPECTRATIONAME` (`16x9`, `1x1 (Square)`; Original/Unconstrained = free). `ZFLIP`: `1`=H, `2`=V.
  - `ZWHITEBALANCE`: raw gains via camera matrices or relative scale (delta from as-shot; relative scale approximate + counted); rendered WB skipped.
  - `ZBRIGHTNESS` (`−50..50`): ×`2` unrounded (0.2 8-bit level match; diff `> 0.001`).
  - `ZHIGHLIGHTRECOVERY` / `ZSHADOWRECOVERY` (`−100..100`): neg Highlight 1:1 (approx + counted); neg Shadow ×`1.2` clamped `−100` (no warn); pos Shadow ×`2` clamped `100` (approx + counted); pos Highlight skipped (`"Highlight (positive values)"`).
  - `ZSATURATION` (`−100..100`): neg 1:1 (rendered approx); pos raw → Vibrance LUT (`+25→45`, `+50→80`, `+100→100`, piecewise linear from `0`; approx + counted); pos rendered skipped. Applied before Brightness, Levels, curves.
  - **Curves (`ZGRADATIONCURVE`):** `…RED`, `…GREEN`, `…BLUE` (`0..1` or `0..255`) → Tone Curve; `…Y` reported.
  - **Levels (`ZLEVELSSHADOW`, `ZLEVELSHIGHLIGHT`, `ZLEVELSTARGETSHADOW`, `ZLEVELSTARGETHIGHLIGHT`, `ZMIDTONE`, `ZLEVELSTARGETENABLE`):** `red;green;blue;master` (`0..1` of `0..255`, midtone `−1..1`, diff `> 0.0001`), unrounded, inverted channels kept, min 2-level black/white gap enforced (closer reported); local adjustment Levels reported `"Levels (local adjustments)"`. Invalid formats warn, never guess.
  - **Film curve (`ZFILMCURVE`, raw only):** `<Camera>-Auto.fcrv` → `base:<Camera>-Auto` (user-provided in base curve folder) + Built-in colour + DB-converted WB (ignores user camera profile). Missing `.fcrv` sets no id + warns (reimport applies only to unedited/camera-curve-only photos). Camera's own curve = baseline (Reset target); variant-chosen curve = edit. Unrendered/non-raw extension counted separately; invalid value warns `"base curve: values could not be read"`.
  - **Unimported tools:** Contrast (pivot ~sRGB `87` vs `118`), White/Black (local vs pixel), Clarity, Structure, Color Editor, Dehaze, LCC, local adjustment layers (reported per tool + `unmapped` per photo).
  - **Variants & sidecars:** variants start from camera defaults (no master edits/history/keywords/edit date). Sidecar/embedded XMP and ICC profiles are never read on Capture One import.
  - **Edit date:** `ZSETTINGSMODIFICATIONDATE` (empty in checked catalogs → import timestamp if edited, else preserved).
- **Calibration (`chromaforge-cli compare`, 1000 px aligned):**
  - Geometry (12 photos, `−18.9°..+13.9°` + turns): `0.968–1.003` scale, 10/12 zero shift, 2/12 ≤6 px of 512.
  - WB (8 photos): Kelvin-scale raw ΔE00 `14.2→7.3` (default colour); relative-scale `6.9–10.6→5.1–7.6` (4 photos; `5.6–10.4→1.9–5.0` with fitted profile) and `16.3–21.6→11.2–20.1` (3 photos).
  - Tone rule: `≤4` levels rms & `ΔE00 ≤3` → silent; else halves no-import error everywhere & never worse on luma masks → approximate + warn; else report only. Exceptions: pos Saturation → Vibrance LUT; pos Shadow ×2 clamped 100; Contrast excluded. Raw Exposure lacks highlight shoulder above `+1 EV`.

## Historical local validation

Linux snapshot post-upstream reconciliation: 47 catalog-focused tests, 9 pipeline spot tests, sparse-catalog regression, 8 `cargo xtask ci` stages (`3,166` passed, `0` failed, `28` ignored), synthetic `>1 GiB` sparse catalog headless import/selection retaining 5-star missing-original placeholder.
