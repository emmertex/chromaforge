### Face thumbnails reuse the cache across CLI, UI and smaller sizes
- `faces.buildThumbnails` now loads the active recognition model's on-disk face index before computing crop boxes, so thumbnails built from `chromaforge-cli --library` (or before opening People) share the exact same cache keys as the People view and are no longer rebuilt from scratch.
- Decreasing the face tile size (for example 256 px to 240 px) reuses a larger cached tile of the same face instead of re-rendering from source.
- `faces.buildThumbnails` skips cached tiles via a header lookup, reports `cached`, `reused`, `rendered` and `indexEntries` counts, and logs start/finish summaries.
- The desktop app now keeps 10 session logs (the current log plus 9 rotated logs) instead of 3.
