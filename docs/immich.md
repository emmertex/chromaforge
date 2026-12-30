# Immich

Integrates with one or more [Immich](https://immich.app) servers (`v3.0+`). Local research note: `plan/immich.md` (gitignored).
Code: `crates/immich` (`lcc-immich`, client + pure matching/mapping), `crates/engine/src/cmd/immich.rs`, `crates/engine/src/remote.rs`, `crates/ui-egui/src/panels/connections.rs`.

## Connect (`IMM-CONNECT`)

**Settings → Connections → Add Immich server**: server URL + API key.
- **Key storage:** System keychain (`lcc-credentials`: Secret Service on Linux/BSD; macOS/Windows lack safe backend yet; passphrase file unwired). Never written to catalog, `connections.json`, logs, journal, or command outputs.
- **Account state:** Stored in `Chromaforge/connections.json` (URL, user, version, permissions, pinned cert fingerprint, path maps, link cursor).
- **Validation & TLS:** Rejects servers `< v3.0`. Self-signed certs prompt TOFU SHA-256 fingerprint pinning (*Trust This Certificate*); changed certs fail. Idempotent calls retry twice on offline / 5xx.
- **Commands:** `immich.test`, `immich.connect`, `immich.disconnect`, `immich.status {check?: true}`. `immich.test` and `immich.connect` are never journaled.

### Locked Folders
- `immich.authStatus {account}` / `immich.unlockSession` (4–6 digit `pinCode` or password, never journaled): Immich (`v3.3.1` source check) restricts `GET /auth/status` elevation and `POST /auth/session/unlock` to login session tokens, returning `400` / `error.kind: "sessionRequired"` for API keys. Locked-folder assets stay invisible to link, import, and sync unless login-session auth is added.

## Link (`IMM-LINK`)

- **Command:** `immich.link {full?: true}` (background activity row, cancellable) pages server images incrementally by `updatedAt` (cursor in `<library>/Immich/link/<account>.json`; only advanced on complete pass).
- **Matching order:**
  1. **SHA-1** against catalog original checksum (computed on import; backfilled by `remote.pump`).
  2. **Probable:** exact single match on case-insensitive filename + capture time (1 s) + file size (dashed badge; Info *Confirm* via `immich.confirmLink`).
- **Late imports:** Newly imported or backfilled SHA-1s check server via `POST /assets/bulk-upload-check` (`remote.pump`). Scheduled sync (`intervalMinutes`) also runs incremental link.
- **Catalog integration:** Remote identity `immich`, account `<url>#<user id>` ([catalog.md](catalog.md)). Exposes grid badge, `library.filter {immich: linked|notLinked|probable}`, `immich.links`, smart-collection field `immich`, `immich.unlink`.

## Import (`IMM-IMPORT`) & Albums

- **UI / Commands:** **File → Import from Immich…** (`file.importImmich`), `immich.import`:
  - **Copy:** downloads originals to dated folder and imports.
  - **Link only:** catalogs server preview; `immich.fetchOriginal` downloads original when opened in Develop. Disk import of matching SHA-1 merges into existing link-only entry (`cmd::immich::merge_into_link_only`).
  - Maps 1-way: rating (`1–5`, `−1` reject), favourite (pick), caption, hierarchical tags, GPS, place names, album → catalog album. Existing SHA-1s link without re-downloading (`remote.pump` → `import.present`).
- **Device-sync albums:** `immich.collections {account, on}` exposes albums in device sync (None / Previews / Full Quality per album; see [sync.md](sync.md)). Background workers: `cmd::immich::collections`.

## External Libraries (`IMM-EXTLIB`)

- **Path linking:** Immich hashes external-library files as `SHA1("path:" + containerPath)` (checked v3.3.1), so linking uses `originalPath` translated via account path maps (`immich.libraries`, `immich.setPathMaps`).
- **Sidecar refresh:** *Write XMP Sidecars* (`immich.writeSidecars` / `immich.pushSidecars {externalOnly: true}`) writes sidecars then triggers Immich sidecar discovery (admin key) + `refresh-metadata`. *Rescan in Immich* (`immich.scanLibraries`) scans mapped libraries for new files.

## XMP Sidecars (`IMM-SIDECARS`, Immich ≥ v3.2.0)

- **Pull (`immich.pullSidecars {account?, ids?, all?, overwrite?, writeFiles?, dryRun?, background?}`):** Fetches sidecars via `GET /asset-files` (`assetFile.read` perm), applies metadata/GPS/keywords/`lc:settings` in 1 undo step, writes beside original (`writeFiles` default true). Skips locally modified photos (`skipped[].reason`: `changedInCatalog | conflict | editedLocally`) unless `overwrite`. Caps at 5,000/call if unscoped (`truncated: true`).
- **Push (`immich.pushSidecars {account?, ids?, externalOnly?, full?, refresh?, dryRun?, background?}`):**
  - Mapped external libraries: writes local `.xmp` + triggers Immich re-read.
  - Managed assets (default): pushes non-empty rating, favourite, description, capture time (preserving asset TZ), location, and additive tags respecting per-field sync direction (never clears values or removes tags).
  - `full: true`: downloads current sidecar, merges app properties (keeping foreign `crs:`/namespaces), uploads tiny temp asset, copies sidecar via `PUT /assets/copy`, deletes temp asset (needs `assetFile.read`, `asset.upload`, `asset.copy`, `asset.delete`, `job.create`).
  - Publishing originals (`send: original|both`) also embeds full XMP on upload.

## Sync (`IMM-SYNC`)

`immich.sync {dryRun?, full?, background?}` performs 3-way sync against last-synced base in `<library>/Immich/sync/<account>.json`:
- **Field pairs:** stars ↔ rating, pick (or 5★) ↔ favourite, reject ↔ archived (off by default), caption (or title) ↔ description, keywords ↔ tags (delta-only sets; export-excluded omitted), GPS ↔ location, capture time ↔ date (ask by default).
- **Conflict policies:** `catalog | immich | newest (default) | ask` via `immich.setSync {config}` (`direction`, `policy`, `favorite`, `description`, `intervalMinutes`). Unresolved: `immich.syncConflicts`, `immich.resolveConflict {keep}`.
- **Invariants:**
  - Aborted runs or photos edited mid-flight do not advance base.
  - Cleared catalog GPS/date stays a local non-conflicting choice until Immich changes it.
  - `newest` compares Immich `updatedAt` against XMP write timestamp (when XMP is in sync) else sync discovery time.
  - Deletions queue (`immich.syncStatus` → `deletions`, `immich.resolveDeletion {action: apply|keep, assets?}`) rather than auto-deleting; restores detected as `restored`. Assets move to Immich trash.
- **Async RPCs:** `immich.libraries`, `immich.authStatus`, `immich.unlockSession`, `immich.scanLibraries`, `immich.importPeople`, `immich.pushPeople` accept `background: true` → `{started, key}` polled via `remote.pump` (`answers`) + `immich.answer {key}`.

## People, Search, Edit-In Stacks & Publish

- **People & Search (`IMM-PEOPLE`, `IMM-SEARCH`):** `immich.importPeople` (`immich:<personId>` regions; with `background` every linked photo, written in parts of 5,000, each an undo step; else at most 5,000 and `more`), `immich.confirmFaces`, `immich.pushPeople {merge?}`, `immich.smartSearch {query, mode: smart|ocr|description|place, show?, saveAs?}`.
- **Edit In versions & stacks (`RT.C`):**
  - `immich.uploadVersion`: uploads Edit In output, stacks as primary (`POST /stacks`, since `PUT /assets/{id}/original` was removed in v3.3.1). Re-save policy (`immich.versionSettings {resave: ask|keepBoth|replace}` in `<library>/Immich/versions.json`): `replace` copies albums then trashes prior upload.
  - Stack sync (in `immich.sync`, `lcc_immich::stacks`): 3-way sync (catalog wins on conflict; unlinked positions preserved; requires `stack.read/create/delete`; avoids deprecated `PUT /stacks/{id}`).
- **Publish (`IMM-PUBLISH`):** `publish.createService {kind: "immich", settings: {account, send: rendered|original|both, deleteRemoved}}`. Deduplicates uploads by SHA-1; tracks album IDs in `<library>/Immich/publish/<service>-<collection>.album` (collection sets map to `"Set / Album"` prefix); retries 3× with backoff. Imports Lightroom Immich Publisher records via `library.importLightroomPublish` (never trashes plug-in-uploaded assets). Legacy `immich.linkAlbum`/`syncAlbums`/`resolveAlbumDeletion` removed and migrated on `connections.json` read.

## Tests

- Unit/fixture (v3.3.1): `cargo test -p lcc-immich` (`crates/immich/tests/fixtures`), `cargo test -p lcc-immich sidecar`, `cargo test -p lcc-engine tests_immich`.
- Live Docker (`.github/workflows/immich.yml` runs `min` v3.0.0 & `latest`, pinned = v3.3.1):
  ```sh
  cargo xtask immich up --version min|pinned|latest|vX.Y.Z [--port N]
  cargo xtask immich seed
  cargo test -p lcc-immich --test live -- --ignored
  cargo test -p lcc-engine live_external -- --ignored   # mounts target/immich/extlib -> /mnt/extlib (IMMICH_EXTLIB_DIR)
  ```
