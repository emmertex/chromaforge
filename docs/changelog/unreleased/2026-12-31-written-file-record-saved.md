## Fixes

- **Writing metadata into image files records each file as it goes:** an interrupted write no longer leaves files that the catalog does not know it wrote. (#2258)
  - Each file's new size, content hash and comparison record are saved before the next file is replaced. No file is replaced while the catalog is known not to be saved, nor after a record that could not be saved.
  - Closing or switching the library, quitting, renaming or deleting files, and removing or relocating a photo first take in the result of a file that is being replaced, waiting a few seconds for a slow drive.
