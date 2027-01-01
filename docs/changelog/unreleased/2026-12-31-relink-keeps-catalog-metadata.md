## Fixes

- **Locating a photo's file no longer lets an old copy replace your metadata:** another file's values are not taken as newer than yours, and changes wait to be written only into a file recognized as the photo's own. (#2258)
  - Applies to Locate Missing File, Find Missing Photos, Synchronize Folder, Update Folder Location, renaming the library folder in Settings and restoring a photo.
  - Into any other file nothing is written on its own, also not later edits. The app says how many photos had changes that no longer wait. Write Metadata into Image Files still writes them, with "Also replace" for what the file states.
  - Update Folder Location takes a file of the recorded size for the photo's, and compares the metadata at its start only where the app has written it.
  - Undo brings back how the photo stood to its old file, also after the other one was written.
