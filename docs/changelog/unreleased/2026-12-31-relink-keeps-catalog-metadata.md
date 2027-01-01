## Fixes

- **Locating a photo's file no longer lets an old copy replace your metadata:** another file's values are not treated as newer than the catalog's, and changes waiting to be written go on waiting. (#2258)
  - Applies to Locate Missing File, Find Missing Photos, Synchronize Folder and moving or renaming a folder.
  - Undo brings back how the photo stood to its old file, also after the other one was written.
