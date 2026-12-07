# Lightroom Classic catalog import

File → Import Lightroom or Capture One Catalog… opens `.lrcat` directly. Lightroom, Python, DNG conversion
and a C SQLite runtime are not required. The source database is read-only, including committed
`-wal` pages; a catalog that changes during the read is rejected when the change is
observable. Close Lightroom and every other catalog writer before inspection or import:
the metadata, header and companion checks are best-effort change detection, not a
transactional SQLite snapshot. The app owns subsequent edits.

The same command also opens a Capture One catalog (`.cocatalogdb`, see *Capture One catalogs* below); the file
dialog offers both kinds together and each on its own.

File → Open Catalog… given a Lightroom catalog folder (or an `.lrdata` / `.lrcat-data` folder, or the `.lrcat`)
doesn't make a library of the app there: it offers this import instead, with the catalog found
(`crates/engine/src/lightroom_folder.rs`, issue #891), and then asks where the catalog goes as described next
(unless the question is turned off, below).
`chromaforge-cli --library` refuses those places too.

**Where the catalog goes.** Before the import starts, the desktop app asks where the catalog goes (issue #2672),
unless Settings says to always merge (*Turning the question off*, below):

- **Merge into the open library "<name>" (N photos)**: the catalog's photos, collections and edits join the ones
  already in the library open now (the library's name is its folder's name).
- **Create a new library**: named after the catalog file (`Travel.lrcat` → "Travel", or "Travel 2" when a
  "Travel" folder is already there) and placed next to the open library (in its parent folder); both can be
  changed (Choose… picks the folder). The app creates and opens it as File → New Catalog… does (the folder
  must be new or empty; it is refused while another import runs), then imports the catalog into it. The library
  left behind stays in File → Open Recent Catalog.
- **Cancel** does nothing.

The window opens on *Merge* when the open library has no photos (there is nothing to merge with) and on *Create a
new library* when it has some.

**Turning the question off.** Settings → General → Library → *When importing a Lightroom or Capture One catalog*: *Ask where to
import it* (the default) or *Always merge into the open library* (how imports always worked before). The window's
*Don't ask again (always merge into the open library)* checkbox, offered with *Merge*, picks the second; the window
says where to turn the question back on. The choice is an app setting (`ui.json`, `settings.lightroomImport`:
`"ask"` or `"alwaysMerge"`); a settings file without it asks.

A session with no library on disk (in memory, e.g. after Continue Without Saving) has nothing to put a new library
next to: the catalog merges into it without asking, as before.

**Scripts and agents.** The app command `file.importLightroom {path?, into?, name?, location?}` (control channel,
`chromaforge-cli mcp --connect`) chooses without the window: `into: "open"` merges, `into: "new"` creates the library
`name` (default: the catalog's name) in the folder `location` (default: the open library's parent folder; a full
path), opens it and imports. Without `into` it shows the window (and returns `{asking: true, path, into}`, `into`
being the choice the window opens with) or merges when the setting says so. A catalog path that doesn't exist is
refused before a new library is made. The engine command `library.importLightroom` always imports into the library
open now.

Equivalent commands:

```text
chromaforge-cli run --library "Chromaforge Library" library.inspectLightroom path="Lightroom Catalog.lrcat"
chromaforge-cli run --library "Chromaforge Library" library.importLightroom path="Lightroom Catalog.lrcat"
```

The import itself (`library.importLightroom`, `chromaforge-cli run`) adds records to the currently open
library; only the desktop window above can make a new library for it first. The desktop result stays open until dismissed and
shows the destination library, the number of records added, missing originals and warnings.
**Show in Library** opens All Photos, clears filters and selects an imported record. Errors stay
readable in the same result window. If another dialog is open, the result waits until that dialog closes. The result
is also available through `library.importLightroom {"status":true}` during that session.

**Photos first, originals afterwards (issue #1303).** The desktop import commits the catalog's photos as soon as the
catalog is read, without opening their original files: ratings, flags, labels, keywords, collections, capture
times, pixel sizes and mapped edits all come from the catalog, so the library is browsable within minutes even when
the originals are on slow or external drives. Each photo starts "original not yet read" (it has no content hash).
The app then reads the originals in the background, 500 at a time, as one **Reading originals** row on the activity
stack that can be stopped; each batch is saved as soon as it is read, filling in only what needs the file (content
hash, file size and dimensions, empty camera fields, embedded lens corrections, as-shot white balance), as Reload
from Disk would. Ratings, keywords, develop settings and history are kept, and none of it is an undo step. A stopped,
interrupted or crashed run resumes the next time the library opens; a file that can't be read (an offline drive) is
tried again then. Scripts get the same with `library.importLightroom {"readOriginalsLater": true}` followed by
`library.readOriginals {limit?}` (default 1024 per call; repeat while `remaining` > 0) → `{checked, updated,
unreadable, duplicates, remaining}`; without `readOriginalsLater`, the engine command still reads every original
before it commits. Because originals aren't read before the commit, duplicates are matched by path only during the
import: a file already in the library under another path gets its own record, and two catalog entries with
identical bytes both stay. Reading the originals reports each such pair (`duplicates: [{id, sameAs}]`, logged by the
app) and keeps both, since the new record carries the catalog's edits.

The background reading looks at every library photo that has no content hash, not only photos from this import: a
missing original from an older import (or one whose drive is offline) is tried once each time the library opens,
so a **Reading originals** row can appear at open even without a new import; it touches only those files and can be
stopped. Records made from the catalog alone (missing or not yet read originals, in either import mode) now get the
library's import defaults (Constrain Crop, default preset, copyright) and the upright pixel size, as a read photo
would, so reading the original later changes nothing the catalog set; this also applies to the CLI/MCP import.

Original files are referenced in place. Ratings, picks/rejects, color labels, XMP metadata,
hierarchical keywords, regular collections/collection sets, smart collections, saved prints, folder stacks,
virtual copies and mapped develop settings are imported. An image's caption is taken from Lightroom's own IPTC table (`AgLibraryIPTC`) when it has one
there, since the XMP packet Lightroom caches for the image can lack it. Missing originals remain catalogued for relinking, count as added records and are reported
separately from failures reading files that are present. Known-missing originals are not probed
again. Previously browsed Local records join All Photos even when their originals are offline;
their promotion is counted once and undone together with the catalog import.
An image whose file, folder or root folder record is gone from the catalog, whose reference to one is not a whole
number (missing, NULL, text or a fraction: it names no record, not record 0), or whose original path
is empty (Lightroom leaves these behind and ignores them), is skipped together with its virtual
copies instead of failing the whole import. The result lists them as data (`skipped`: each
image id with its reason, `missingFile`, `missingFolder`, `missingRoot`, `incompletePath` or
`masterSkipped`), also in `library.inspectLightroom`, and the desktop result window says how many in the UI language.
Virtual copies count as added records too; reimport reports zero additions when all
records already exist. Existing
edits are preserved by default; `updateExisting=true` explicitly replaces them. Ratings, flags and colour labels are
not edits in this sense: importing a catalog again takes them from the catalog again, replacing changes made in
Chromaforge since the first import. Settings read from an
original's own XMP (embedded or a sidecar) while the import adds it, or while it was browsed, are not
existing edits: a photo the import adds, or a Local one unchanged since browsing, takes the
catalog's settings, history and snapshots, and a setting the catalog leaves out (Lightroom omits
some at zero) starts from the camera's defaults. Any change after browsing, a rating or keyword
included, makes a Local photo's settings count as existing. Persistent import
identity prevents reimport from duplicating virtual copies and collections. One undo step reverses
catalog changes; any saved recovery archives remain available. When the catalog's data can't be
applied, the import stops with that error and adds no photos: the records it had already made for the
catalog's originals are removed, and photos browsed in Local are Local again. The redo history is
cleared, as by any change.

Records marked `VIDEO` in the source catalog appear in the **Videos** type filter, including
offline originals. Reimport also repairs the classification of videos imported as images by
older builds, preserving their IDs, edits and album/stack membership. This does not add video
playback, frame previews or video discovery through folder synchronization.

Before changing records, the importer attempts to save source image records, decoded XMP,
verbatim develop settings, history, snapshots and collection content to compressed
`Interop/lightroom-import-N.lca` recovery archives in the app's library. Archiving is
best-effort: a size limit or write failure produces a warning and does not prevent photo import.
Unchanged source data reuses its existing archive. History-step and snapshot settings that Lightroom
Classic 13 and later store compressed are decoded into it. Each table may decode up to a budget derived
from the catalog and the computer: 32 times the catalog's size on disk, no more than a quarter of the
computer's memory or half of what is free, and never less than 32 MiB. A table past that budget is
spent on every photo's newest steps first, then every photo's second newest and so on, so each photo
keeps its latest history instead of the first photos in the table taking all of it; the rest are
left out with one warning (marked `_overDecodeBudget`). A value that can't be decoded is left out
with a warning naming the photo. Other opaque SQL BLOBs are skipped. Each archive may take up to a
quarter of the free space on the library's drive (at least 32 MiB; its JSON up to 64 times that);
one past that with its history-step and snapshot settings is saved without them, with a warning,
and skipped only when still too big. At most eight archives and 128 MiB total are retained, and the
newest is kept even when it alone is bigger. Oldest managed archives are retired; legacy `.json` archives remain
untouched. When an archive is saved but cleanup afterwards fails (a temporary file or an old archive that
can't be removed), the report still names the archive and a separate warning names what was left
behind; the folder is synced once the archive is saved.
`Interop/lightroom-index.json` records imported identities (read and written up to 1 GiB, about 45 bytes a photo, so a re-import of a large catalog finds what it made before). Source catalogs and originals are
never overwritten.

Photos whose originals have an XMP sidecar get their metadata status from comparing it with the
catalog once the catalog's values are applied: a sidecar that Read Metadata from File would change
nothing from (keyword order aside) starts in step; one that says something else (a keyword, rating,
copyright or edit the catalog doesn't have) starts as a conflict, so the badge and the Metadata
Status filter show it, automatic reading leaves it alone, and the result counts them
(`sidecarsDisagree`, with a warning). The catalog's values are what is imported either way; Read
Metadata from File takes the sidecar's, Save Metadata to File writes the catalog's (issue #1312).
Before, every imported photo read "changed in the catalog".

Native import reads MAIN database pages on demand; no whole-file size cutoff or MAIN-file read
allocation is used. Committed WAL validation is streamed into a compact page index; WAL remains
capped at 1 GiB and 4,000,000 frames. MAIN is structurally bounded to 16,777,216 pages (up to
1 TiB logical size with 64 KiB pages); each table B-tree walk is bounded to 4,000,000 visited
pages. A record is capped at 64 MiB and XMP packets at 16 MiB, except in `Adobe_AdditionalMetadata`:
a record there past the cap is read a page at a time, and a packet past 16 MiB (compressed or not)
is inflated as a stream with its `crs:Table_<digest>` attributes (a camera profile's table data,
up to about 120 MB each) left out, so the photo keeps its creator, copyright and other fields; only
a packet still over 16 MiB without them is dropped. Any other record past the cap, or one that
is malformed, is left out on its own and counted in a warning naming the table ("N records could not
be read and were left out"); the rest of the table imports. Text that is not valid UTF-8 is read with
replacement characters and counted in a warning. The in-tree, read-only Rust SQLite
B-tree reader follows SQLite’s public file-format specification; it introduces no dependency or C
runtime. Tables are streamed to the importer one row at a time, so memory follows what the
importer keeps (mapped columns, never BLOBs), not the table's size: the large develop settings,
history, snapshot, metadata and keyword-assignment tables have no row or payload cap. No table has a
row count limit (#1361): what the read keeps (the image rows, each original's folder and file name,
develop settings, XMP packets, keyword paths, history and snapshot rows, collections, stacks) is
charged as it is kept against one memory budget for the whole read, three quarters of the memory
free when the import starts (half the computer's memory when that can't be told, never less than
1 GiB). A catalog that needs more stops with an error saying how much was read and what the limit
was, and nothing is imported; it is never skipped table by table, so no photo comes in without what
a table holds. `CHROMAFORGE_LIGHTROOM_IMPORT_MEMORY=<GiB>` sets the budget instead (more on a computer
whose other apps can wait, less to keep room for them). Of each `AgLibraryFile` row only its folder
and file name are kept, and of `Adobe_AdditionalMetadata` only the XMP packet, which each photo then
takes over rather than copies. The import is committed and saved 20,000 changes at a time and the parts fold into one undo step, so the session never holds a second copy of the whole import waiting to be saved; a failure takes every part back. If the app stops partway (a crash, power loss), the parts already saved stay in the library and importing the catalog again adds the rest, though virtual copies saved before the stop may come in twice, because the import index is written when the import ends. These bounds limit work and decoded data: a catalog within the
page-count cap may still exceed a record limit. Inspection and import can be cancelled between pages.
The open file and source path are checked again after all tables are read. Close Lightroom before
importing: metadata checks detect ordinary concurrent changes, but are not SQLite snapshot isolation.
Develop settings that can't be read fail the import with a clear error (otherwise every photo
would arrive unedited). Optional history, snapshot, metadata, keyword and collection tables that
can't be read are skipped with warnings, unless the read failed because the catalog file itself
failed or changed, which fails the import; required photo tables still report errors. A develop
settings, metadata, keyword, history, snapshot or collection member record whose `image` is not a whole
number (missing, NULL, text or a fraction) belongs to no photo: it is left out, with one warning per
table; a collection member stays in the recovery archive but joins no album. A record whose `image` is
a whole number naming no photo in the catalog is still dropped without a warning. Unrelated
unsupported schemas are ignored. A needed
WITHOUT ROWID or virtual table produces an explicit error, handled as a warning when optional.

A capture time of a year or a month alone (`1983`, `1983-04`: Lightroom keeps a scanned print's date that way) is
imported as stated. A capture time that isn't a date (including an impossible one such as 2026-02-30) is left out
with a warning naming the image, which imports without it; the catalog's value stays in the import archive. A record
an earlier version stored with such a time keeps it, with a warning, rather than take Lightroom's (undoing the import
could not restore it), and a new virtual copy of it doesn't inherit it.

Develop settings reuse the existing XMP/preset mapper. Supported sliders, curves and supported
mask structures remain editable, but this is approximate rendering: Adobe AI
models, some masking/retouch fields and process-version algorithms are not reproduced. Unmapped
fields are reported. Settings the develop engine rejects after mapping leave the photo unedited (not
marked edited) with a warning naming why; a history step or snapshot rejected that way is skipped and
counted like an unreadable one. The profile the person picked (the `Look` table's `Name` when there is one, else `CameraProfile`) selects the camera's Lightroom-matched calibrated look of that
name (`profile.camera = "cal:<slug>"`, see [xmp-interop.md](xmp-interop.md)); a camera without one
keeps its default colour, and a photo already on an imported `.dcp` keeps it. Lightroom's `ProcessVersion` is not mapped: newly imported photos are on
the app's latest rendering process, and photos already in the library keep theirs
([process-versions.md](process-versions.md)). When a recovery archive is saved, it retains source settings/history/snapshots
and original smart-collection rules. Smart collections become smart albums when every rule has an exact equivalent: rating, pick
flag, color label (the five colours Lightroom stores as 1–5, and none), label text (the standard names Red to Purple, empty, not empty), has-edits, has adjustments (settings that differ from the camera default), develop preset (default, specified or custom, read from the history), lens profile corrections, remove chromatic aberration, has point color, HDR edit mode, has AI and has generative AI (denoise and generative fill, the AI edits recorded on the photo), AI edit (denoise or none), masking (by mask type), manual remove (content-aware remove, matched as Remove or Content-Aware Fill; Lightroom's Has AI also counts Enhance results and AI masks, which the photo does not record, so these fields match fewer photos), cropped, has snapshots (versions a person saved), has smart preview, has-GPS, flash fired / not fired, treatment, aspect ratio, copyright status
(copyrighted), ISO, focal length, aperture and shutter speed comparisons (Lightroom stores shutter speed as log2 of 1/seconds,
so the comparisons flip), cropped long edge, short edge and megapixels; text rules on
keywords, filename, camera, camera serial number, lens, title, caption, alt text, creator, copyright, sublocation
(Lightroom's `location`), publish service name and published collection name (matched against the photo's publish links by name), city, state, country, folder (contains words, and begins with as "the path contains /X": Lightroom tests the names of the folders a photo is in,
subfolders included, and ours holds the whole path), extended description, any searchable text, searchable IPTC and EXIF text (over a fixed list of fields: camera, lens and serial number for EXIF, so an exposure value is not found) and file
format (contains all / any / none, begins/ends with, is, empty); capture date and edit date
(`captureTime` / `touchTime` / `lastExportTimestamp`, which becomes Last Exported: is, after, before, in range, in / not in the last N hours, days,
weeks, months or years; is today, yesterday, in this week (Monday to Sunday), month or year); collection-name rules (contains all / any, begins/ends with, is), which
become "in album" rules for the collections imported with it whose names match (resolved at import:
a collection made later isn't picked up by name); and nested match-all / any /
none groups. Any other rule (flash with no recorded state; custom label colours and label text that isn't a standard name; likes and comments; AI edits of Raw Details, Super Resolution, Lens Blur and the other values the app records nowhere on the photo, needs-AI-update and AI-edit-requiring-update, other manual remove kinds, depth map, proof copy and other develop states; job identifier, metadata status, plug-in metadata, DNG fast-load data, …) keeps the collection as a
regular album with its current membership, and the report names the rule. On reimport an album keeps
its kind: an existing smart album keeps its current (possibly edited) rules, and a regular album
made by an earlier import stays regular and gains new members, with a warning (delete it and
reimport to get a smart album). The report counts albums by their resulting kind:
`smartAlbums`, `smartAsStatic`, `smartKept` (existing smart albums left as they were) and `stacks`. Folder stacks become stacks in Lightroom's order
and collapsed state; photos already in a stack keep it, so reimport doesn't duplicate them.

A Chromaforge album nests only inside a folder (a Lightroom collection set), but Lightroom also
keeps a saved print, book, slideshow or web gallery (and, in some catalogs, a collection) inside a
plain or smart collection, and a parent can be system-only (Quick Collection, an unsaved creation:
not imported) or gone from the catalog. Such an album joins the nearest collection set above it, or
the top level, and the result names it under warnings; books, slideshows and web galleries import as
regular albums with the photos they hold. On reimport an album keeps the place the user gave it.

A saved print (`creationId` `com.adobe.ag.print`) becomes a Saved Print: the album holds the
collection's photos and the print layout, and Print ▸ Saved Prints (or a double-click in Collections)
opens it. Its layout is the Lua table in `AgLibraryCollectionContent` (`owningModule`
`com.adobe.ag.print`): the page size and margins (points), the layout style, and the Print Job.
A Custom Package keeps every cell where Lightroom placed it (`bounds`, points from the page's top
left, in catalog order, back to front) with the photo it names; a cell whose photo isn't imported
stays empty. A Picture Package keeps its cells and repeats each photo in them; a Single Image /
Contact Sheet keeps its rows, columns, gaps and margins (cells fill the margins, so a fixed cell
size Lightroom kept smaller is reported). Zoom to Fill, Rotate to Fit, the stroke (a package's
Inner Stroke, a grid's Stroke Border), page background, page numbers, page info, crop marks / cut
guides, destination (printer or JPEG), resolution, print sharpening, media, rendering intent, Print
Adjustment, 16-bit output and draft mode carry over. The identity plate, watermark, a package's
photo border and a named printer profile have no equivalent here and are listed under warnings; the
original layout stays in the recovery archive. A layout that can't be read (or a saved print the
catalog keeps no layout for) imports as a plain album with the reason. Reimport gives an earlier
import's plain album of a saved print its layout once; a Saved Print keeps its layout, so changes
made since stay. The report counts them as `savedPrints`. An unsaved print is system-only and not
imported. A collection the catalog lists twice imports once; a different collection with
the id of an earlier one is left out with a warning naming both, and the photos listed under that
id go to the first. A collection member whose `collection` is not a whole
number (missing, NULL, text or a fraction) joins no album, with one warning; it does not join collection 0.

Lightroom's develop history (`Adobe_libraryImageDevelopHistoryStep`) becomes the photo's History,
oldest first, each step named as in Lightroom and mapped like the current settings (so a step shows
what the app can reproduce of it). When the newest step differs from the photo's settings, a final
"Lightroom catalog" entry holds them, so History ends where the photo is. Steps that can't be read
are skipped with a warning; at most the newest 200 are kept (the final "Lightroom catalog" entry
included), and a photo that had more gets a warning saying how many of its oldest steps were left out. Lightroom 6 stores each step's
settings as text, Lightroom Classic 13 and later compressed (a 4-byte big-endian length, then zlib,
as for XMP); both are read, and a compressed one that is damaged is skipped with a warning naming
the step. The report counts them as
`historySteps`. A photo whose edits are preserved (reimport without `updateExisting`) keeps its
History. Lightroom snapshots (`Adobe_libraryImageDevelopSnapshot`) become the photo's Versions, in
Lightroom's order and under their names, mapped the same way; unreadable ones are skipped with a
warning and the report counts them as `snapshots`. Of the 113 flat `crs:` develop fields in Adobe's
public XMP documentation, 105 map (test `develop_field_coverage_over_public_crs_fields`); the other
eight have no equivalent and are reported: `AutoWhiteVersion`, `LensProfileSetup`, `UprightPreview`,
`UprightCenterMode`, `UprightFocalLength35mm`, the pre-2012 `Defringe`, `HDRMaxValue` and `SDRBlend`.
A Custom white balance on a raw the app develops relative to its as-shot look (ARW, NEF, RW2,
RAF, CR3, CR2, PEF, SRW; Lightroom names them all `RAW`) can't be taken as Kelvin on its own. A Custom
photo's develop settings keep no as-shot white, but its history does: the last
`Adobe_libraryImageDevelopHistoryStep` that says As Shot with a `Temperature` and `Tint` gives the white
the edit is the same mired shift from (read row by row, none kept, so a history table of any size gives it; a
read that fails warns and keeps the whites found so far). With no such step the photo stays As Shot and
`Temperature, Tint` are reported
(issue #510, upstream #3906; a DNG keeps the Kelvin value, and an XMP packet with `crs:AsShotTemperature` is
shifted by the same mired difference, see [xmp-interop.md](xmp-interop.md)). A raw whose camera has
measured colour matrices (`lcc_raw::spectral`: ILCE-7M3, D850, EOS 5D Mark III…), or whose white-balance
presets give a Kelvin scale (`lcc_raw::kelvin_presets`: ILCA-99M2, ILCA-77M2…), edits in Kelvin
and keeps the Kelvin value too (issue #730) — when its file was found and probed, since the camera is
read from the file, not from the Lightroom catalog; a missing file is treated as a relative-scale raw
until Reload reads it.
Lightroom's `-999999` deferred-adjustment sentinel is omitted from both catalog and XMP mappings;
it is reported, included in any saved archive, and never clamped into a real slider value. Deferred Adobe Auto Tone
is not evaluated by the importer; the app's Auto control remains available after migration.

New photo records are moved into staged operations; only masters needed for virtual copies
retain a second owned record while the import commits.
Applying catalog operations collects affected source-cache IDs before consuming the operations,
avoiding another full operation copy. Full-strength develop patches reuse their JSON without
serializing an unused copy of the current settings.

Native desktop inspection/import runs on a cancellable background worker with progress. Only
prepared catalog operations commit on the owner thread; archive index writing stays on a worker.
Late results from a closed or switched library are rejected, including reopening the same path.
Ordinary edits during preparation remain intact. CLI commands complete synchronously using the
same preparation/commit pipeline; browser builds reject native catalog import.

Archive version 1 begins with the 12 bytes `LC-LRARCH\0\x01Z`, followed by zlib-compressed JSON.
Recovery readers must cap decompression at 32 MiB. JSON retains source identities, photo paths,
settings, decoded XMP, keywords, history, snapshots, collection definitions and membership.

The importer uses shared Rust code on macOS, Windows and Linux. When a root folder's recorded
path isn't a folder on this computer (a catalog copied from another machine), the importer uses
the path relative to the catalog that Lightroom records for root folders on the catalog's volume
(`relativePathFromCatalog`), when that is a folder, and reports the remapping as a warning. Copying
a project folder with its catalog inside it therefore keeps its originals linked. Other moved
originals stay missing; use the app's missing-photo relinking tools to update their paths.

Original and root folder paths are resolved with the catalog as the document
(`crates/engine/src/doc_path.rs`). Originals on this computer and on network drives and shares are looked at
wherever the catalog is: a mapped drive or mounted share is an ordinary path, and a UNC path (`\server\share\…`,
`file://server/…`) is followed on Windows even when the catalog is on another drive or share. (Upstream follows a
share only when the catalog itself is on it; Chromaforge does not, see the README.) A device path, or an original whose
folder or file name in the catalog is an absolute path, is not looked at: the import lists it as missing with a
warning and leaves the photo and its virtual copies out of the library. A path that is not a path on this computer
(a Windows drive or UNC path read on macOS or Linux) is not looked at either and stays catalogued as missing.

## Publish services (`library.importLightroomPublish`)

The catalog import leaves publish services out. `library.importLightroomPublish {path, account?, name?, dryRun?}`
(`crates/engine/src/lightroom_publish.rs`) brings them into a library that already holds the catalog's photos,
without importing the catalog again: only publish data is written, never a photo's metadata or develop settings.

- Read: `AgLibraryPublishedCollection` (services: `creationId` `com.adobe.ag.export.service.connection`; collections
  and sets below them by `parent`, bounded and cycle-safe; `remoteCollectionId`), `AgLibraryPublishedCollectionContent`
  (a service's settings, Lua, for `exportServiceProvider` and the Immich plug-in's server address only: the rest can
  hold the plug-in's credentials and is never kept, logged or reported; a smart collection's rules under
  `ag.library.smart_collection`), `AgRemotePhoto` (photo, collection, `remoteId`, `url`, `photoNeedsUpdating`,
  `developSettingsDigest`), `AgLibraryPublishedCollectionImage` (regular collections' members) and
  `Adobe_imageDevelopSettings.digest` (to count the photos to re-publish whose develop settings are unchanged).
- Photos are found as a re-import finds them: the import index (`Interop/lightroom-index.json`), checked against the
  photo's path, else a master's original path. Photos not in the library are counted and left out.
- A service published through the Immich plug-in (`lrc-immich-plugin`) becomes an Immich publish service (rendered,
  `deleteRemoved` off) on the connected account at the plug-in's server (or `account`). Each published collection
  becomes a published collection, inside its collection sets; each published photo gets a publish link with its
  asset as the render (`r:<asset id>`). A photo Lightroom lists under Modified Photos to Re-Publish has no
  fingerprint, so it is Modified; the others are Published. A regular collection keeps Lightroom's members (a
  photo published and taken out since is to remove). A smart collection keeps its rules (`lightroom_smart`) when they
  convert and find at least half of the photos published in it, tried first without making the album
  (`Catalog::smart_photos`); otherwise it holds the photos published in it, with a warning, so a rule that matches
  differently here can't take them off the service. The collection's Immich album id goes to its album state file, so the first run uses that album.
- Other services (Flickr, folder publishers, …) are reported (photos, collections, servers), not imported. A service
  whose name is already a library's publish service is skipped, so a second run makes no second service.
- `dryRun` reports the same numbers and changes nothing.
- Running: the catalog is opened once, read-only. `prepare` reads the publish tables and then what the catalog import
  reads to find each image, with no session, so the app runs it on a worker thread
  (`crates/ui-egui/src/lightroom_publish.rs`, `tasks::spawn_tracked`) under an activity row ("Importing Lightroom
  publish services", kind `lightroom`) that counts the tables and whose ✕ stops the read; `apply` then makes the
  services on the owner thread through `Session::execute_fn`. In the app the command returns `{background: true}`
  and says how it went in a toast (warnings go to the log); without `path` it asks for the catalog. `wait: true`,
  the CLI and MCP run it in place, holding the same row. One Lightroom catalog task runs at a time.
- A service that fails partway (after it was made) is taken away again with its collections, collection sets,
  links and album state files, and the error says so; if that fails too, it says to delete the service in the
  Publish Services panel and run the import again. Services imported before it in the same run stay.
  `publish.deleteService` removes the collection sets inside a service (deepest first) with it.

## Capture One catalogs

A Capture One catalog keeps its library in `<name>.cocatalogdb`, an SQLite database, which the same read-only
reader opens (`crates/engine/src/capture_one_catalog.rs`) into the same import model, so the destination window,
one undo step, reimport without duplicates and the result window are shared. Checked against catalogs written by
Capture One 16.9.0 on Windows (catalog format 160906).

- **Photos:** one per variant (`ZVARIANT`); the first variant of an image is the photo, later ones become virtual
  copies ("Variant 2", …). Originals inside the catalog are found relative to the folder holding the database,
  referenced ones by `ZPATHLOCATION` (`ZWINROOT` / `ZMACROOT` + `ZRELATIVEPATH`). Images in Capture One's trash
  are left out, with a warning, and so is any image whose original is a file type the app doesn't read (a Sony
  `.ARQ` pixel-shift raw, say): it is named in the warnings and its file is never added.
- **Offline originals** (a drive that isn't connected, a file that is gone) take the capture time (`ZEXP_DATE`, the
  camera's clock, no offset), camera make, model and lens from the catalog; a file that is there keeps its own.
  Capture One's stand-ins for a file without a camera ("Tiff File", "Jpeg File") are no camera.
- **Ratings and colour tags** (`ZVARIANTMETADATA`): red, yellow, green, blue and purple become labels; orange and
  pink have no label here and come in without one, with a warning. Importing the catalog again takes ratings, flags and
  colour labels from the catalog again, replacing changes made in Chromaforge since the first import.
- **Keywords:** `ZCONTENT_KEYWORDS` lists each keyword as its full path with an order suffix
  (`Animals|Birds|Owls||4`) and the parents of an assigned keyword as entries of their own; the parents are
  dropped, as the path implies them.
- **IPTC fields** become an XMP packet merged like a sidecar.
- **Albums** keep their projects and groups (a group is a `VirtualFolderCollection`, as are Recent Imports and
  Recent Captures; the folders the catalog itself names are system folders and stay out, with the albums under
  them). Smart albums are not imported yet (a warning names each one).
- **Develop settings** (`crates/engine/src/capture_one_develop.rs`): a variant's layers in `ZVARIANTLAYER`, told
  apart by `Z_ENT` (`ZENTITIES` names them): the *adjustment* layer holds what the user set (NULL where untouched),
  *style* layers what applied styles set, the *default* layer the camera's defaults. A setting is the variant's when
  the adjustment layer (else a style) sets it to something other than the default. Imported so far, on top of the
  photo's camera defaults:
  - **Exposure** (`ZEXPOSURE`, EV): the variant's effective value (the adjustment layer's, else a style's, else the
    camera default layer's), written when it differs from 0 by more than 0.001 EV (finer than the slider's step, so
    float noise left by a reset doesn't count as an edit). A raw's exposure is taken as it is. On a rendered file (TIFF,
    JPEG, …) Capture One's exposure acts on the file's encoded values, so it is multiplied by 1.17 (measured against
    Capture One's exports; the best factor was 1.14 to 1.21 over the range) and held to the app's range of ±5 EV. Above
    +0.5 EV Capture One's highlight shoulder is not reproduced, so the result is approximate: the result window counts
    those rendered files. (On a raw the remaining difference is small and not reported.)
  - **Orientation and straighten** (`ZROTATION`): the whole turn in degrees, clockwise as shown, including the
    camera's own orientation (the default layer's value, which the file's orientation already shows). The quarter
    turns beyond the camera's become the photo's orientation, the rest (±45°) the straighten angle.
  - **Crop** (`ZCROP` `cx;cy;w;h`): the centre in pixels of the stored image, the size in pixels of the turned frame;
    its aspect (`ZCROPASPECTRATIONAME`, `16x9`, `1x1 (Square)`; Original and Unconstrained stay free) turned to the
    crop's shape. **Flips** (`ZFLIP` 1 horizontal, 2 vertical).
  - **White balance** (`ZWHITEBALANCE`, gains on the raw channels): read as the app reads a raw's own gains (through
    the camera's matrices when it has them, else as a raw without colour tags), and applied as Capture One's change
    from as shot on the app's own as-shot white, so a white left as shot stays exactly as shot. A raw edited on the
    relative scale (no matrices for its camera) gets the same change through that scale, which on those cameras
    only approximates Capture One's (the result window says so, with the photo count); a rendered file's white
    balance is not imported.
  - **Brightness** (`ZBRIGHTNESS`, −50..50, often fractional) → Brightness doubled, not rounded: the app's slider has
    Capture One's effect on twice the range (checked against Capture One's exports to 0.2 of an 8-bit level).
  - **Highlight, Shadow** (`ZHIGHLIGHTRECOVERY`, `ZSHADOWRECOVERY`, −100..100, the sliders' own numbers; the variant's
    effective value, as for Brightness). A *negative* Highlight → Highlights one to one; the result window counts these
    photos as approximate (strong values stay lighter than in Capture One in very bright areas). A *negative* Shadow →
    Shadows times 1.2, held to −100, with no warning. A *positive* Shadow → Shadows times 2, held to 100: Capture One's
    reaches about twice as far as the app's slider, so strong lifts (from +50 up) are held at the app's limit and stay
    darker than in Capture One; the result window counts these photos as approximate. A positive Highlight is not
    imported (Capture One's reaches further than the app's slider can follow); the window names it ("Highlight
    (positive values)") with its photo count.
  - **Saturation** (`ZSATURATION`, −100..100). A *negative* value → Saturation one to one (a rendered file is counted as
    approximate: the most saturated colours don't darken as much as in Capture One). A *positive* value on a raw →
    Vibrance, because Capture One's positive Saturation leaves strongly saturated colours alone and lifts the rest, as
    Vibrance does and Saturation does not: +25 → 45, +50 → 80, +100 → 100, linear between these and from 0 at 0. That is
    approximate (the result window counts the photos): skin tones stay less saturated than in Capture One, and strongly
    saturated colours are boosted a little less. A positive value on a rendered file is not imported and is named with
    its photo count. Capture One and the app both apply Saturation before Brightness, Levels and the curve, so
    combinations keep Capture One's order.
  - Not imported yet, named in the result window: Contrast (Capture One's curve pivots around a much darker level than
    the app's, so no factor reproduces it), White and Black (they act locally in Capture One, per pixel in the app),
    Clarity and Structure, and the settings listed at the end of this section.
  - **Curves** (`ZGRADATIONCURVE`, `…RED`, `…GREEN`, `…BLUE`, `x,y;x,y;…` in 0..1 or 0..255) → the Tone Curve's
    point curves; the luma curve (`…Y`) is reported.
  - **Levels** (`ZLEVELSSHADOW` and `ZLEVELSHIGHLIGHT`: the black and white points; `ZLEVELSTARGETSHADOW` and
    `ZLEVELSTARGETHIGHLIGHT`: the output levels; `ZMIDTONE`): each is four numbers, `red;green;blue;master`, the points
    in 0..1 of the 0..255 scale and the midtone as the tool's own signed value (−1..1, 0 neutral). They become the
    Levels of the red, green and blue channels and of the master. The values are stored to three decimals and
    Capture One renders a reopened catalog from them, so they are read as stored, not rounded to whole levels; a
    black point above the white point (an inverted channel) is kept. Output levels count while `ZLEVELSTARGETENABLE`
    isn't 0. Brightness and Levels are the variant's *effective* value (the adjustment layer's, else a style's, else the
    camera default layer's, since Capture One can save them as camera defaults) and are written when they differ from
    neutral by more than float noise (under 0.001 for Brightness, 0.0001 for each Levels value). Levels on a local
    adjustment layer are named in the result window ("Levels (local adjustments)"); the Levels tool keeps its black and
    white points at least 2 levels apart, and the window says how many photos had them closer.
  - A value that doesn't read as described (wrong count, out of range, not a number) is reported, never guessed.
  - **Film curve** (`ZFILMCURVE`, the variant's effective value, raw files only): the catalog holds a file name
    (`<Camera>-Auto.fcrv`); the import uses only that name. Its stem names a base curve file in the app's own format:
    `<Camera>-Auto.fcrv` becomes the base curve `base:<Camera>-Auto`. Curve files are user-provided, in the base curve
    folder; nothing is bundled, and no file of Capture One's is read. A photo that gets a curve is also set to the
    app's own colour (Built-in), and its white balance is converted for that colour, through the camera database alone
    (a camera profile of the user's, which would otherwise be that camera's default, is not used for these photos).
    The import checks that the curve
    file is installed (it scans the folder once more when a missing curve's file is there): a curve whose file isn't
    installed sets no id, the photo keeps the default base tone and colour, and the result window names the missing
    curves with the photo count. After adding the file, import the catalog again: photos with nothing else imported
    (only the camera's own curve) pick the curve up; photos that got other Capture One settings count as edited and keep
    theirs. To give them the curve, import into a new library with the file in place.
    The camera's own curve is what Capture One gives an unedited raw, so it is not an edit: the curve, the app's colour
    and the as-shot white balance are the photo's baseline (Reset returns to them), and a photo with nothing else
    imported stays unedited. A curve the variant chose itself goes on top of that baseline (the camera's own curve, when
    it is installed) as an edit, and so does any other imported setting (a non-as-shot white balance, Exposure,
    Brightness, Levels, …). A rendered file has no base tone, so its film curve is not imported. A record made from the
    catalog alone counts as a raw when the variant has a camera model and a film curve that is not a rendered format's,
    whatever its extension; a photo with a film curve that the app does not develop as a raw (a file it cannot develop
    yet, or one that could not be read) gets no curve or colour and is counted on its own line of the result window. A
    value that is not a file name is reported ("base curve: values could not be read") and sets no curve.
  - **Variants:** an image's first variant is its photo, each further variant a virtual copy ("Variant N") of it. Every
    variant has settings, rating, colour label and keywords of its own, and a copy starts from the camera's defaults
    (with the camera's own curve and the app's colour as its baseline, like any photo), never from its master's edits,
    edit date, history or keywords; only its own variant's settings go on top. Catalog images that point to the same
    original file share that file's one record: the record keeps the settings of the last of them, and the result window
    counts the others.
  - **XMP sidecars and embedded XMP are not read** by a Capture One import, in the window or by any other way of
    importing (script, CLI, MCP): the catalog is the only source of the photo's settings, rating, flag, label, keywords
    and metadata, so nothing a sidecar says, another editor's settings included, reaches an imported photo. (A Lightroom
    import reads them first and puts the catalog's values over them.)
  - The rest of the ICC profile choice is left out on purpose: photos get the app's camera colour.

  Every other setting a photo uses is named in the result window, by Capture One tool (Color Editor, Dehaze, Luma
  curve, LCC, Local adjustment layers, …, with how many photos use it), and per photo in the report's
  `unmapped`. **Edit date:** a Capture One catalog keeps no edit date per variant that the catalogs checked fill in
  (`ZSETTINGSMODIFICATIONDATE` and the variant's metadata dates are empty; the image's import date is not an edit date),
  so a photo that gets settings from the catalog is dated at the import, one without keeps any edit date it already had,
  and the result window says nothing about it (a date the column does hold is used). Lightroom keeps a touch time for
  every image, and its catalogs report the images where it is missing or not a date.

  Checked against Capture One's own exports of the same raws (`chromaforge-cli compare`, aligned, 1000 px renders; 12 photos
  for geometry, 8 for white balance): straightened and turned photos (−18.9° to +2.4°, camera portraits at +2° and
  +13.9°, user quarter and half turns) aligned at 0.968–1.003 scale, 10 of 12 with no shift and 2 within 6 px of
  512. White balance is an approximation. With the app's standard colour (no camera profile installed) it lowered
  ΔE00 to the export from 14.2 to 7.3 on a raw with a Kelvin scale (a camera with measured matrices), and on raws
  edited on the relative scale from 6.9–10.6 to 5.1–7.6 (a camera without an entry yet, 4 photos) and from
  16.3–21.6 to 11.2–20.1 (another, 3 photos). With a camera profile fitted to Capture One's colours, the same 4
  photos went from 5.6–10.4 to 1.9–5.0. The rest of the difference includes settings not imported yet and the
  camera colour. A camera that gets an entry in the camera database moves to the Kelvin scale; the import reads
  the same database, so it follows.
  - **How the tone mappings were decided, and what is left.** Each slider was measured on Capture One's own exports of
    raws, one slider per export from a fresh variant, against what the app renders with exactly what the import gives
    the photo plus that one slider, as a change from each image's own baseline (so the two renderers' baseline colour
    gap drops out), on luminance masks. A rule fixed in advance decided each slider and sign: a mapping that stays
    within 4 levels (rms, 8-bit) and ΔE00 3 on every measured raw imports without a warning; one that fails that but
    halves the "not imported" error on every raw and is never worse on any mask imports as approximate with a
    result-window line; anything else is reported only. Two outcomes are decisions that depart from the rule: a
    positive Saturation on a raw is imported as Vibrance by a table (it halves the error on the real scenes but not on
    the colour chart, where skin tones are worst, because the app's Vibrance protects them and Capture One's
    Saturation does not), and a positive Shadow is imported at twice its value held to 100 (at +100 it misses the
    halving). Contrast stays not imported by decision: Capture One's curve pivots near sRGB 87, the app's near 118.
  - **Known limits and follow-ups.** Raw Exposure has no highlight shoulder like Capture One's (above about +1 EV the
    highlights differ; the value itself is carried over). Positive Highlight, White, Black, Clarity and Structure are
    not imported (not reproducible or not measured). Possible later: skin protection in Vibrance as an option; a
    negative Saturation that darkens the most saturated colours; a second positive-Shadow point below +50. A re-import
    cannot give a curve added later to photos that got other settings, because the import cannot tell its own earlier
    settings from the user's; storing a fingerprint of what the import wrote on the photo (a catalog format change)
    would allow a safe rebuild.
- The import's activity row, messages, result window, destination window and undo step say Capture One.

## Historical local validation

Validated in a local Linux environment after upstream reconciliation: 47 catalog-focused tests, nine pipeline spot tests, the exact sparse-catalog regression, and all eight `cargo xtask ci` stages passed. The full gate recorded 3,166 passing test executions, zero failures, and 28 ignored tests. An original synthetic sparse catalog with a required image-table page beyond 1 GiB also passed headless application import and selection; its expected missing-original placeholder retained its five-star rating. This snapshot check does not establish native-window coverage or dense-catalog performance.
