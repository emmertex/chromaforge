# Duplicate Finder

`Library ▸ Find Duplicates…` (#1107) groups duplicate photos across the library without deleting files from disk.

## Matching & Grouping

- **Best-copy ordering:** Each group places the keeper first by: (1) most pixels, (2) largest file, (3) known content hash, (4) earliest import. All other members start marked (click toggles mark).
- **`exact`:** Matched via catalog content hashes. Excludes Recently Deleted, virtual copies, and browse-only Local folder photos.
- **`similar`:** **Find Similar Copies** runs in the background (activity stack row with Stop), reading camera JPEGs for raws, image files directly, and poster frames for video.
  - Perceptual hash ([`crates/engine/src/phash.rs`](../crates/engine/src/phash.rs)): 32×32 luminance grid → DCT → low-frequency bits; groups within Hamming distance ≤ 10 of 64 bits.
  - Hashes are cached in the preview cache on disk; subsequent scans only read new/changed files.
  - Photos missing a catalog content hash (pre-hash or `.lrcat` imports) are read during the similar scan without modifying their catalog record.
- **`sameShot`:** Raw + JPEG pairs of the same shot; grouped for stacking, so no members start marked.

## UI & Actions

- **Card metadata (untruncated):** full filename, full folder path (wrapped + tooltip), capture date, pixel dimensions, file size, format.
- **Buttons:**
  - **Remove:** Moves marked photos to Recently Deleted (`photo.delete`, 1 undo step; purge remains in Recently Deleted).
  - **Reject:** Flags marked photos as rejected (`photo.reject`).
  - **Stack Groups:** Collapses each group into a stack (`stack.group`).
- **Compare Group in Survey** (`library.compareDuplicateGroup {group?}`): selects the group in Survey view and hides the finder while preserving marks; reopening `Find Duplicates…` restores state (dropping any photos removed meanwhile).

## Command & Scope

- **Command:** `library.findDuplicates {similar?: true}` returns groups with each photo's `id`, `name`, `path`, `resolution`, `file size`, and `import date` (control channel, MCP, `chromaforge-cli mcp`). Disabled in web builds (requires file reads).
- **Deliberate omissions:**
  - Rotation/crop-aware matching or ML similarity (hash is pure Rust, cheap, and explainable).
  - Persistent Duplicates view or smart album (transient review vs. persistent relinking state like Missing Photos).
  - **Delete from Disk** inside the window (destructive deletion stays in Recently Deleted, Delete Rejected, and the delete dialog).
