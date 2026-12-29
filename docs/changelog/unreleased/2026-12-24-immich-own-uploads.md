## Fixes

- **Publishing a photo again to Immich 3.0 or later trashes the old version again** (#2552).
  - The app now remembers which Immich assets it uploaded itself, since Immich 3.0 stopped saying which device uploaded an asset. Re-publishing a photo sends its old render to the Immich trash again, and so do removing a photo with *Delete removed* on and saving a version with *Replace*. Renders published before this release, Lightroom's imported uploads and assets matched by checksum are still never trashed.
