## Fixes

- **Damaged collection folders:** the repair that runs on opening a damaged or foreign-written JSON snapshot, and on a catalog read for import, left folder loops and folders inside a missing folder in place when its walk started at a collection with a lower number than its folder, so those collections stayed hidden from the sidebar. Every folder on a loop, and every folder whose own folder is gone, now moves to the top level whatever the numbering; no photo was ever lost.
