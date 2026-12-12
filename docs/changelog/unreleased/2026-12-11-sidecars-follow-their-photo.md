## Fixes

- **Sidecars follow the right photo (#1588):** one rule decides whose sidecar is whose for Move, Delete from Disk and metadata reads and saves: letter case is ignored unless it names another file, and a sidecar a raw and its JPEG share is the raw's. Move no longer leaves a differently-cased sidecar on the card or clones a shared one with a renaming import; the JPEG of a pair no longer reads the raw's sidecar. Delete from Disk waits for queued XMP writes and reports files it couldn't trash. The restore hint names the newest backup by date, not the pre-upgrade copy.
