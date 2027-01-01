## Fixes

- **Locating an old copy of a photo's file no longer lets it replace your metadata:** the app knows the file as it was before it wrote metadata into it, and keeps your values and your waiting changes. (#2258)
  - Applies to Locate Missing File, Find Missing Photos, Synchronize Folder, Update Folder Location, renaming the library folder in Settings, restoring a photo, and Undo and Redo of these.
  - Known by content: the file from before the app first wrote into it, and the file as the app last wrote it.
  - Any other file is treated as before: a copy made between two writes, or one another program changed, can still show "File newer", and Synchronize Metadata with Image Files then takes its values.
  - Update Folder Location stays quick: it reads a file only when its length changed, so a copy from before a write that is exactly as long (as after a re-rating) is not recognized there.
