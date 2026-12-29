## Library

- **Metadata inside JPEG files:** Metadata ▸ Image File Metadata checks it against the catalog, shows which side is newer, and copies the changes either way after a preview: read, write, or let the newer side win. (#2258)
  - Which side is newer comes from what the catalog recorded the last time both agreed, never from file dates. Photos changed on both sides are left until you choose which side wins.
  - It works on the selected photos, the photos in view or the whole catalog, and Show filters the grid to the photos in one state.
  - Write Pending Metadata Now writes every photo whose metadata changed in the catalog. Several edits count once, and the list survives a restart.
  - Write Pending Metadata When Quitting, off by default, also keeps track of photos that were never checked, and asks before the app quits: Write and Quit, Quit Without Writing, or Cancel. Files that could not be written can be tried again. Closing or changing the library writes nothing.
  - Settings ▸ Import chooses the categories: rating, label, flag, title, caption, keywords, people, creator, copyright and GPS.
  - Only the file's XMP is changed: the picture, Exif and IPTC stay as they are. A read is one undo step; Undo does not take a written file back.
  - A file the app can't rewrite safely is left untouched, with the reason: links and hard links, read-only files, files with more than one picture, signed content or data after the image, extended XMP, and metadata too large for a JPEG.
  - JPEG files only; sidecars take no part. The same is there for scripts, from `photo.checkEmbeddedMetadata` on.
