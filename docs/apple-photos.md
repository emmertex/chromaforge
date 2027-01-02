# Add to Apple Photos (macOS)

Exported files can be added to Apple Photos, optionally into a top-level album (`LR-EXP-PHOTOS`, #236). macOS only (hidden in UI and refused by `app.export` elsewhere; excluded from web).

## Interfaces

- **UI:** Export dialog ▸ *Add to Apple Photos* + *Album* (saved in presets / *Export with Previous*).
- **Control / MCP / CLI:**
  - `app.export {…, addToPhotos: true, photosAlbum?: "Name"}` (`applePhotos` field in result; failed Photos step does not fail `app.export`).
  - `lcc-cli render in.dng -o out.jpg --opt addToPhotos=true --opt photosAlbum=Name` (exits with error if Photos fails).
  - `export.addToPhotos {paths: [abs_paths], album?, wait?}` (waiting, a failure is the error `photosImportFailed` with the job in `errorData`: [control-protocol.md](control-protocol.md) → Error replies).
  - `export.photosImports` / `export.photosImports {job}`

## Execution & Concurrency

- **Job states:** `{job, running, requested, album}` + `{imported, ids, warning?}` | `{error, imported?, ids?, filesSent?}` | `{skipped, cancelled?}` (`exporting: true` while writing).
- **Partial failure:** with more than 200 files, a failure of a later batch gives `error` with `imported` and `ids` (what the finished batches added) and `filesSent` (the files in those batches, in request order). Photos may also have some or all of the batch that failed: check there before adding those again.
- **Desktop:** Never blocks UI thread (`wait: true` refused). Returns `{running: true}` immediately; shows toast on completion.
- **Headless (CLI/MCP/snapshot):** Waits by default (`wait: false` returns running job, but process exit still waits for active imports up to 3 h 1 m total).
- **Single-import lock:** Only one import runs or is reserved by an export at a time; concurrent requests fail immediately with the blocking job id.
- **Activity stack:** `applePhotos` row (or export row reading "Adding to Apple Photos…"), no ✕ (Photos cannot be cancelled once invoked). Session retains last 32 jobs.
- **Album matching:** Exact case-sensitive match among **top-level** albums only (ignores albums in folders; creates top-level album if missing; errors if > 1 top-level album matches).

## Implementation (`crates/engine/src/apple_photos.rs`)

- Runs `/usr/bin/osascript` with constant `SCRIPT` (`import … into album … skip check duplicates false`), batching 200 paths per invocation (`on run argv` with leading constant arg so `-` names aren't parsed as flags).
- **Permissions:** Requires `com.apple.security.automation.apple-events` (`packaging/macos/entitlements.plist`) and `NSAppleEventsUsageDescription` (`packaging/macos/Info.plist.in`). Without them, hardened runtime fails with `-1743`. `cargo run` attributes permission to the terminal app.
- **Security:** `export.addToPhotos` accepts any readable path; control port (`127.0.0.1`, unauthenticated) or MCP grants Photos import access.

## Errors & Timeouts

- `-1743`: Automation permission denied (System Settings ▸ Privacy & Security ▸ Automation).
- `-600` / `-10810` / `-10814`: Photos missing or failed to launch.
- `-128`: User cancelled in Photos.
- **Timeout:** `10 min + 5 s/file` (max 2 h), then kills `osascript` (Photos may still finish in background).

## Manual Verification

Tested end-to-end on macOS 26.6.2 / Photos 11.0 (ad-hoc packaged app). Re-verify after changing `apple_photos.rs` or macOS packaging:
1. `packaging/macos/package.sh --arch arm64` → check `codesign -d --entitlements - target/macos-package/Chromaforge.app`.
2. Launch via `open target/macos-package/Chromaforge.app --args --demo`.
3. Test: export 3 photos to new album `Trip test "1"`; re-export (duplicates); nested vs duplicate top-level album; revoked Automation permission; empty album; hostile names (`-e`, `a\b`, newlines); control port async (`--control 18999`); `lcc-cli run` (`app.export` and `export.addToPhotos`).
