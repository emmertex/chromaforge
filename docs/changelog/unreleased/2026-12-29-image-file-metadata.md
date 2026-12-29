## Library

- **Check and read metadata in JPEG files:** control commands compare the metadata inside JPEG originals with the catalog, say which side is newer, and read the file's changes into the catalog. (#2258)
  - `photo.checkEmbeddedMetadata` compares category by category against the last time both sides agreed, never by file dates: in sync, catalog newer, file newer, conflict, or unknown. `photo.embeddedMetadataStatus`, `library.filterEmbeddedMetadata` and `library.embeddedMetadataPreferences` report it, show the photos in one state and choose the categories.
  - `photo.readMetadataFromImageFiles` previews, and with `confirm: true` reads what the file changed, removed values included, in one undo step. What the catalog changed, or both sides did, is replaced only with `overwrite: true`.
  - JPEG files only; sidecars take no part, and no image file is changed.
