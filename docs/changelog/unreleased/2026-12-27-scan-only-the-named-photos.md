## Fixes

- **A command line quality scan of named photos scans, flags and rates only those**, not the whole library.
  - `quality-scan --ids` now scans, flags and rates only the photos you name. It could take in the whole library.
  - `photo.qualityScan` with `ids` no longer adds other photos when the scope is a folder or the whole catalog.
