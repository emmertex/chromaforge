## Library

- **Check JPEG files against the catalog:** a control command compares the metadata inside JPEG originals with the catalog and says which side is newer. (#2258)
  - `photo.checkEmbeddedMetadata` compares category by category against the last time both sides agreed, never by file dates: in sync, catalog newer, file newer, conflict, or unknown. `photo.embeddedMetadataStatus`, `library.filterEmbeddedMetadata` and `library.embeddedMetadataPreferences` report it, show the photos in one state and choose the categories. JPEG files only; sidecars take no part and nothing is changed.
