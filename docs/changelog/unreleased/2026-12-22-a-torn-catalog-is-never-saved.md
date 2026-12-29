## Fixes

- **A catalog hurt by an internal error is never saved:** the app opens the last good one from disk and tells you. XMP sidecar changes still waiting are then written from it.
  - An edit that fails half way and cannot be taken back, or a panic while the catalog is changed, now keeps the catalog in memory away from the store, the log, the XMP sidecars and the device-sync copy; the app opens the catalog again from disk and says so in a window that must be dismissed, and a second error before that leaves the catalog closed. Running imports and scans stop instead of going on into the reopened catalog. A full drive is also told apart from other write failures.
