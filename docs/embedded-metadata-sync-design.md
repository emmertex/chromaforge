# Embedded metadata synchronization: design notes (issue #2258)

This is there for JPEG originals: how it works is below, and what it leaves out is at the end. The behavior reference is
the [digiKam metadata settings manual](https://docs.digikam.org/en/setup_application/metadata_settings.html), not its
implementation. Its lazy mode defers metadata writes until the user applies pending changes or exits. It separately
configures which fields to write, and whether to use the image, a sidecar, or both. DNG and other raw writes are
separately opt-in in that product. Issue #2258 additionally asks for explicit embedded-file comparison and two-way
reconciliation; a sidecar sync status alone does not satisfy that requirement.

## How it works

* `photo.checkEmbeddedMetadata` reads the header of
  JPEG originals (Exif, IPTC and XMP as an import reads them, sidecars ignored) and compares ten categories with the
  catalog: rating, label, pick, title, caption, keywords, named face regions, creator, copyright and GPS, deletions
  included. `photo.embeddedMetadataStatus`, `library.filterEmbeddedMetadata` and
  `library.embeddedMetadataPreferences` report, show and configure it (`docs/control-protocol.md`).
  `photo.readMetadataFromImageFiles` copies the file's side into the catalog, after a preview, as one undo step that
  carries the new baseline: the categories the file changed, deletions included, and, only with `overwrite`, those the
  catalog or both sides changed. `photo.writeMetadataToImageFiles` writes the catalog's side into the files, and
  `photo.syncMetadataWithImageFiles` copies whichever side the baseline says is newer; unknown photos are left, and
  conflicts too unless the call names the side that wins. `library.writePendingMetadata` writes everything that waits.
  With an option, quitting asks and writes them ("Quitting").
* In the app they are **Metadata ▸ Image File Metadata**, with one window for the check, the preview and the result
  (`crates/ui-egui/src/embedded_ui.rs`), and the categories are in Settings ▸ Import. The window never acts on numbers it
  does not show: another choice in it makes the preview anew, one that was stopped on its way can't be confirmed, and
  one that ends without a report takes the choice back. The app pumps the job once per frame; a script's pump does not
  touch a job the window waits for. Each number is the length of a list of photos (`groups` in the result), and **Show**
  hands that list to `library.filterEmbeddedMetadata`, which leaves a filter or a source that would hide some of them.
* The reasons a photo is left for are fixed English sentences in the results (`crates/engine/src/embedded_sync/reasons.rs`).
  The window translates them; every language has all of them, and what the system or a parser says after one stays as it is.
* All work on the files of a background job is done by a thread of its own, one photo at a time: the pump takes the
  photo's record and hands it over, and records what comes back only if the photo is still that record (else its file is
  looked at again) or its file was replaced (else the edit made meanwhile would read as a conflict). Stopping the job,
  quitting without writing and closing or changing the library never wait for that thread. They withdraw the photo's
  permit, which the thread asks for right before it renames the new file into place, and drop its answer. A file
  replaced all the same agrees with the catalog at the next check. Only one file is ever replaced at a time, also
  across jobs and libraries. A thread whose permit was withdrawn while it writes the new file beside the original stops at
  the next piece of it (1 MiB) and takes that file away. A call without `background` does the same work itself and returns when it is done.
* The app's own file operations come before the thread's. A rename, a move, an undo that moves files back and **Delete
  from Disk** first withdraw the permit of the photo in hand, which is looked at again afterwards, or wait a few seconds
  for a replace that has begun and move nothing if it does not end. No write is begun while files go to the trash. When
  another program moves the file, the check right before the rename finds that the name no longer leads to the file that
  was compared.
* A folder takes a new file beside an original along, out of the thread's reach. So a folder that is renamed or moved, by
  an undo too, and the catalog's own folder in Rename Catalog wait a few seconds until no such file is left, also one of
  work that was given up, and stay where they are if one is (`Session::settle_embedded_folders`).
* The pending queue is not a stored list: a photo is pending while its catalog values differ from its baseline, it is
  no conflict, and no write was refused for exactly these values (`EmbeddedStamp::pending`). Undo, redo, bulk edits,
  face names and label-set renames are covered by that, several edits count once, and the queue is as durable as the
  catalog. With the option on (`writeOnClose`, off by default), and always on Android, which does not offer it,
  photos without a baseline get a provisional one, the catalog's values alone, recorded in steps by
  `photo.embeddedMetadataPump` without reading a file; it becomes a real one only when the file is seen to say the
  same. An import made then gives its photos theirs at once, from what it read of the file and before it adds an XMP sidecar's values, a metadata preset or keywords, so these
  wait like edits. The file's own XMP packet counts as read only where no sidecar took its place: what it alone states is
  otherwise unknown, not cleared. A photo that comes with another app's catalog or from another device, or that was only
  browsed before such a catalog was imported, gets its baseline after the values from there are in, so they do not wait;
  a later change from either to a photo of the catalog does. A flush never writes over a
  conflict or a difference with no baseline.
* The writer handles JPEG only and changes nothing but the XMP packet: Exif and IPTC are left, so a value they state
  can't be cleared (it is held). A value the file states and the app can't read is replaced only by an explicit
  overwrite, not by giving a conflict to the catalog. It refuses links, hard links, read-only files, more than one
  picture, signed content, trailing data, extended XMP and packets that do not fit, reads the new bytes back before
  using them, and replaces the file only while it still is byte for byte what was read.
* The file is replaced by renaming a new one over it, which asks for no more than a folder that can be written. So the
  writer first opens the original for writing, without changing it, and refuses it as read-only when that is not
  allowed; and the new file is given the owner and group of the old one, or the file is refused when it can't be.
* The baseline is in the catalog: `Photo.embedded` (`EmbeddedStamp`, journaled by `Op::SetEmbeddedStamp`, catalog
  format 34) holds, per category, a print of each side from the last time both agreed or the category was copied from
  one to the other, and of the file as last read.
  Each side is compared only with its own baseline, so the states are in sync, catalog newer, file newer, conflict
  and unknown (a difference with no baseline); unsupported (not a JPEG original of the catalog, or extended XMP),
  missing and unreadable are states of their own. File dates are never used. Because the baseline is journaled with
  the photo, a restored backup can't leave a baseline that is newer than the catalog it describes.
* A write changes the file's content hash and not its picture. `Photo.rewritten` (`Op::SetRewritten`, catalog format 34)
  keeps the hash the file had before the first write beside the one it was given, and counts only while the catalog's
  content hash is the latter, so nothing has to clear it. What is made from the pixels is named by the first hash
  (`Photo::first_content_hash`, in `media::content_key`): smart previews, thumbnails, denoised copies, embeddings and
  face scans stay the photo's. An import's duplicate check knows both files, a photo that has the content itself
  first. A catalog import in one step, which gives such a copy a record of its own from that photo's, records the copy's
  own size and hash, which is the first hash. A copy made between two writes is neither, and imports as a new photo. No pair is kept when the replaced file was
  not the one the catalog describes.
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

## Quitting

With `writeOnClose` on, `panels::notices::may_close` asks before the app quits, after the question about running tasks
and before the one about a backup (which then holds what was written). The question, the wait and the retry are
`ask_before_quitting` and `quit_card` in `crates/ui-egui/src/embedded_ui.rs`.

* It asks only when a photo waits whose file is not known to be gone. **Write and Quit** starts the same background job
  as Write Pending Metadata Now, and the prompt stays up with its progress until the job ends. A second quit request
  meanwhile changes nothing. The prompt never waits for a drive: **Quit Without Writing** works while a file hangs.
* When the job has ended and nothing is left that could be tried, the quit goes on. Refused photos and conflicts do not
  hold it up: they keep their reason or state and do not wait any more. Files that are missing or failed for the moment
  do: the prompt says so and offers Try Again, Quit Anyway or Cancel.
* Photos whose file was known to be gone when it asked are left out by photo, not by number, for as long as the file is
  gone. One of them that came back and was written therefore never hides another whose file went missing since.
* **Quit Without Writing** stops the job before its next photo. Files already replaced are already recorded, and the rest
  goes on waiting in the catalog. **Cancel** calls the quit off; a write it began goes on as an activity row, and the
  next quit asks again.
* When the app ends, a thread that still has a new file beside an original gets what is left of the two seconds that
  running renders get, to take it away (`Session::embedded_files_done`). On a drive that does not answer the temporary
  file (`.<app>-<process>-<number>.tmp`) stays there; the original is as it was.
* The option is offered only where a quit can write (`embedded_sync::Host`): not on the web, which has no image files, and
  not on Android, which can end the app without a quit. Settings says so on Android, where Write Pending Metadata Now works
  and finds edits to photos never checked without the option.
* `Session::close_library` writes no original. A catalog switch, a headless session (MCP, the command line) and Android
  close the library without anyone to ask, so what waits stays in the catalog. A crash loses nothing either: the queue
  follows from the journaled baseline, and a file is recorded as written right after it was replaced.

## What it does not do

* **TIFF, DNG, PNG, HEIF, WebP, raw files, the JPEG beside a raw, video**: there is no writer. They are `unsupported` in
  every check, preview, result and filter, and are never taken for files without metadata. TIFF and DNG offsets and the
  makers' raw structures each need a proven writer of their own; reading a format's metadata does not make it writable.
* **Exif and IPTC**: never changed. Values go into XMP, which this app and other XMP readers prefer; a program that
  prefers Exif or IPTC may go on showing the old value. Clearing a value those blocks still state is held.
* **JPEGs with several pictures, a gain map, a motion photo, content credentials or data after the image; extended,
  duplicate or late XMP; a packet over the segment's limit; links, hard links, read-only files and files of another
  user or group**: refused per photo with the reason, never written in part.
* **A live filter, a smart-collection rule or a grid badge**: `library.filterEmbeddedMetadata` shows a fixed list: the
  photos a call names, or those in a state as of the last check.
* **Merging a photo both sides changed in different categories**: it is a conflict. The explicit write and read act on
  the categories that are not in conflict.
* **The geometry of face boxes**: only the names and kinds of named regions are compared, so moving a box alone is no
  change. Writing people replaces the file's region list with the catalog's.
* **Titles and captions in other languages**: replaced by the catalog's one text when that category is written.
* **The file's modification time and `Photo.sha1`**: the time changes with a write, and the SHA-1 stays, as it is the
  photo's identity on other devices. It is no longer the checksum of the file, so device sync sends a written original
  with one of its own ([`sync.md`](sync.md), *Exchange protocol*). A device that already holds the original keeps its
  file as it is; the values reach it as catalog records.
