## Fixes

- **Copies made before metadata was written are still recognized:** Find Missing Photos and Synchronize Folder relink a photo to its file as it was before the app wrote into it, instead of reporting it missing. (#2258)
  - A file goes first to the photo whose content it has now.
  - A photo relinked to such a copy is still matched with the file the app had written.
  - Synchronize Folder with "remove missing" no longer moves such a photo to Recently Deleted. Reading originals reports such a copy as a duplicate.
