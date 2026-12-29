## Library

- **Metadata inside JPEG files:** control commands compare the metadata in JPEG originals with the catalog, say which side is newer, and copy the changes either way: into the catalog, or into the files. (#2258)
  - `photo.checkEmbeddedMetadata` compares category by category against the last time both sides agreed, never by file dates: in sync, catalog newer, file newer, conflict, or unknown. `photo.embeddedMetadataStatus`, `library.filterEmbeddedMetadata` and `library.embeddedMetadataPreferences` report it, show the photos in one state and choose the categories.
  - `photo.readMetadataFromImageFiles` previews, and with `confirm: true` reads what the file changed, removed values included, in one undo step. What the catalog changed, or both sides did, is replaced only with `overwrite: true`.
  - `photo.writeMetadataToImageFiles` previews, and with `confirm: true` writes what the catalog changed into the file's XMP packet. The picture, Exif, IPTC and the rest of the XMP stay as they are, and no develop settings are written. Undo does not take a written file back.
  - `photo.syncMetadataWithImageFiles` goes by which side is newer, and leaves conflicts unless told which side wins.
  - `library.writePendingMetadata` writes every photo whose catalog metadata changed since it last agreed with the file. Several edits count once, undoing them takes the photo off, and the list survives a restart. Conflicts are never written, missing files go on waiting, and a file that can't be written keeps its reason until the next edit. `library.toggleWriteMetadataOnClose` (off by default) also keeps track of edits to photos that were never checked.
  - A file the app can't rewrite safely is left untouched, with the reason: links and hard links, read-only files, files with more than one picture, signed content or data after the image, extended XMP, and metadata too large for a JPEG.
  - JPEG files only; sidecars take no part.
