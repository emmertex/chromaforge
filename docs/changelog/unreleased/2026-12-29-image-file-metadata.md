## Library

- **Metadata inside JPEG files:** Metadata ▸ Image File Metadata checks it against the catalog, shows which side is newer, and copies the changes either way after a preview: read, write, or let the newer side win. (#2258)
  - Which side is newer comes from what the catalog recorded the last time both agreed, never from file dates. Photos changed on both sides are left until you choose which side wins.
  - It works on the selected photos, the photos in view or the whole catalog, and Show beside a number shows exactly the photos it counts.
  - Write Pending Metadata Now writes every photo whose metadata changed in the catalog. Several edits count once, and the list survives a restart.
  - Write Pending Metadata When Quitting, off by default, also keeps track of photos that were never checked and of what an import adds (sidecar values, a metadata preset, keywords), and asks before the app quits: Write and Quit, Quit Without Writing, or Cancel. Files that could not be written can be tried again. Closing or changing the library writes nothing. Not on Android, which can end the app without asking: there Write Pending Metadata Now covers photos that were never checked without it.
  - Files are checked and written in the background: a slow or disconnected drive holds up neither the app nor quitting without writing.
  - Settings ▸ Import chooses the categories: rating, label, flag, title, caption, keywords, people, creator, copyright and GPS.
  - Only the file's XMP is changed: the picture, Exif and IPTC stay as they are. A read is one undo step; Undo does not take a written file back.
  - A file the app can't rewrite safely is left untouched, with the reason: links and hard links, files that are read-only or belong to someone else, files with more than one picture, signed content or data after the image, extended XMP, and metadata too large for a JPEG.
  - A JPEG with metadata written into it keeps its smart preview and AI results, and its original on the card is still a duplicate when you import again.
  - It also stays the same photo on your other devices, and device sync still sends it. A file that arrives damaged, or can't be read or written, no longer keeps the files after it from being fetched.
  - JPEG files only; sidecars take no part. The same is there for scripts, from `photo.checkEmbeddedMetadata` on.
