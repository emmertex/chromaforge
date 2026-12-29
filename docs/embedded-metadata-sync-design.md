# Embedded metadata synchronization: design notes (issue #2258)

Part of this exists as control commands ("Current boundaries"); the rest is work still required. The behavior
reference is the [digiKam metadata settings manual](https://docs.digikam.org/en/setup_application/metadata_settings.html), not its
implementation. Its lazy mode defers metadata writes until the user applies pending changes or exits. It separately
configures which fields to write, and whether to use the image, a sidecar, or both. DNG and other raw writes are
separately opt-in in that product. Issue #2258 additionally asks for explicit embedded-file comparison and two-way
reconciliation; a sidecar sync status alone does not satisfy that requirement.

## Current boundaries

* What exists, as control commands only (no menu, no window): `photo.checkEmbeddedMetadata` reads the header of
  JPEG originals (Exif, IPTC and XMP as an import reads them, sidecars ignored) and compares ten categories with the
  catalog: rating, label, pick, title, caption, keywords, named face regions, creator, copyright and GPS, deletions
  included. `photo.embeddedMetadataStatus`, `library.filterEmbeddedMetadata` and
  `library.embeddedMetadataPreferences` report, show and configure it (`docs/control-protocol.md`).
  `photo.readMetadataFromImageFiles` copies the file's side into the catalog, after a preview, as one undo step that
  carries the new baseline: the categories the file changed, deletions included, and, only with `overwrite`, those the
  catalog or both sides changed. `photo.writeMetadataToImageFiles` writes the catalog's side into the files, and
  `photo.syncMetadataWithImageFiles` copies whichever side the baseline says is newer; unknown photos are left, and
  conflicts too unless the call names the side that wins. `library.writePendingMetadata` writes everything that waits.
  Nothing is written when quitting yet.
* The pending queue is not a stored list: a photo is pending while its catalog values differ from its baseline, it is
  no conflict, and no write was refused for exactly these values (`EmbeddedStamp::pending`). Undo, redo, bulk edits,
  face names and label-set renames are covered by that, several edits count once, and the queue is as durable as the
  catalog. With the option on (`writeOnClose`, off by default) photos without a baseline get a provisional one, the
  catalog's values alone, recorded in steps by `photo.embeddedMetadataPump` without reading a file; it becomes a real
  one only when the file is seen to say the same. A flush never writes over a conflict or a difference with no
  baseline.
* The writer handles JPEG only and changes nothing but the XMP packet: Exif and IPTC are left, so a value they state
  can't be cleared (it is held). It refuses links, hard links (not detectable on Windows), read-only files, more than
  one picture, signed content, trailing data, extended XMP and packets that do not fit, reads the new bytes back
  before using them, and replaces the file only while it still is byte for byte what was read.
* The baseline is in the catalog: `Photo.embedded` (`EmbeddedStamp`, journaled by `Op::SetEmbeddedStamp`, catalog
  format 34) holds, per category, a print of each side from the last time both agreed or the category was copied from
  one to the other, and of the file as last read.
  Each side is compared only with its own baseline, so the states are in sync, catalog newer, file newer, conflict
  and unknown (a difference with no baseline); unsupported (not a JPEG original of the catalog, or extended XMP),
  missing and unreadable are states of their own. File dates are never used. Because the baseline is journaled with
  the photo, a restored backup can't leave a baseline that is newer than the catalog it describes.
* The existing `XmpStamp`, `XmpStatus`, auto-write and conflict handling track **sidecars**, not embedded file
  metadata. Read Metadata from File gives a sidecar precedence when one exists. Neither should be relabeled as an
  embedded-file sync state.
* `lcc_meta::merge_jpeg_xmp` prepares an in-memory JPEG with merged XMP; it does not write files, reconcile Exif/IPTC,
  inspect metadata in trailing images, or guarantee that a JPEG is decodable. It refuses extended/duplicate packets
  and packets after the first scan. The writer uses its stricter form, `merge_original_jpeg_xmp`; the checks around the
  file are the writer's own (`crates/engine/src/embedded_sync.rs`).
* The control command `photo.previewEmbeddedJpegMetadata` previews changes from a JPEG XMP import and can return only
  affected photos. It does not compare unstated fields, lock data, or infer which side is newer.
* The control command `photo.readEmbeddedJpegMetadata` explicitly imports stated JPEG XMP fields into the catalog,
  bypassing sidecars, after `confirm: true`. It is undoable and does not write the file, but does not provide an app UI,
  import Exif/IPTC-only fields, clear unstated fields, or establish a sync baseline.
* Catalog photo fingerprints alone do not include all separately stored relationships, including keyword and face
  records. An embedded-sync fingerprint must reflect the actual selected serialized fields and face regions.
* File size and modification time alone cannot establish which metadata is newer, and can miss modifications. A
  first encounter without a common baseline is unknown, not automatically a catalog- or file-wins operation.

## Required implementation

1. Define selected field categories and canonical snapshots of the catalog and the **embedded** metadata. Include
   empty values/deletions, hierarchical and flat keywords, named face regions, title, caption, rating, label, pick,
   creator, copyright and GPS. Record per-item baselines and an original-file identity/content fingerprint separately
   from sidecar stamps. Treat missing, unsupported or unreadable originals as explicit states, not as empty metadata.
2. Compare each side with its last successful baseline: neither changed is in sync, one changed identifies the
   changed side, both changed is a conflict. With no trustworthy baseline use unknown/unsynced. Present differences and
   user-selected fields before a destructive transfer; newer-wins must skip unknown and conflicting items, not guess
   from filesystem timestamps. Index/cache comparisons and allow filtering without blocking the UI.
3. Provide separate explicit catalog-to-embedded and embedded-to-catalog commands for selections, collections,
   folders and filtered results. Embedded reads must bypass sidecar precedence and catalog changes must be undoable.
   Write selected fields without erasing unselected or foreign metadata. Account for conflicting XMP, Exif and IPTC
   values on read and write. Do not claim a format is supported merely because its metadata can be read.
4. Implement safe writers per format, with preservation tests for original pixels and unrelated metadata. Refuse
   ambiguous/malformed packets, unsupported extended XMP, symlinks/hard links or other cases where safe replacement
   cannot be guaranteed. Preserve required permissions and filesystem metadata; use same-directory temporary files,
   durable writes and atomic replacement, revalidate source immediately before replacement, and report failures.
   TIFF/DNG offsets and proprietary raw structures need their own proven writer; never treat them as JPEGs.
5. Persist a deduplicated pending queue in the catalog/journal, with enough baseline information to detect external
   changes after a crash or restart. Queue all relevant metadata and relationship edits, including undo/redo and bulk
   actions, only when the option is enabled. A successful write removes only the generation actually written; failures,
   offline files and conflicts stay pending and visible. Avoid writing unchanged files.
6. Add a manual background flush with progress and cancellation using the activity stack, and an orderly close flow
   that waits for the flush or offers a clear retry/cancel/exit decision while retaining pending work. Handle catalog
   switching, application shutdown, crashes, simultaneous edits, background completion and preferences independently
   of sidecar auto-write. Expose pending count and per-item errors; do not silently replace external changes.
7. Cover real round trips, all categories, deletion, multiple edit coalescing, external modifications, conflicts,
   failures, recovery, cancellation, concurrent changes, shutdown, sidecar precedence and format safety with tests.
   Run the applicable Rust, command and UI tests before enabling the feature.
