# Plug-ins: SDK, ABI v1

Sandboxed WebAssembly modules executed via `wasmi` (`crates/plugins`, `lcc-plugins`). Lightroom Lua plug-ins are unsupported.

## Contributions & Manifest Capabilities

| Contribution | Manifest | Hook request / behaviour |
|---|---|---|
| Menu commands | `commands: [{id, label, menu?, dialog?, dialogKeeps?, prepare?, job?, quickAction?}]` | `{"hook":"command","command","args","selection","source"}`; with `prepare: true`, first `{"hook":"command.prepare","command","selection","source"}` |
| Quick settings bar (gone) | `quickAction: true` (max 4/plug-in, `MAX_QUICK_ACTIONS`; feature `quickActions`) | The bar this button sat in was removed when the footer toolbar took over the view switches; the field is still accepted and listed by `plugin.commands`, and shows nowhere until the footer takes plug-in buttons |
| Settings | `settings: [{key, label, type, …, prepare?}]` (max 32; feature `settings`) | `{"hook":"settings.prepare"}` if `prepare: true`; read via `settings.get` |
| Export hook | `hooks.export: true` | `{"hook":"export","files":[{path, photo}]}`; files lent read/write; at most 10,000 (the app says how many more there were) |
| Metadata suggestions | `hooks.metadata: true` | `{"hook":"metadata","photos":[photo.inspect JSON]}` → `{"suggestions":[{photo, fields?, keywords?}]}` |
| Import hooks | `hooks.beforeImport: true`, `hooks.afterImport: true` | See [Import hooks](#import-hooks) |
| Queued work | `hooks.job: true` (feature `jobSpawn`) | `{"hook":"job","label","state"}`; reply `{"continue": state}` loops; see [Queued work](#queued-work-jobspawn) |
| Folder watch / timers | `hooks.watch: true` (`watch`), `hooks.timer: true` (`timers`) | `{"hook":"watch","watch","path","files":[{path, size}]}` (lent read-only); `{"hook":"timer","timer","everySeconds"}` |
| Publish service | `publish: {id, name, comments?, batch?}` | Kind `plugin:<id>` in `publish.addService`; `publish.upload`, `publish.delete`, optional `publish.comments` / `publish.begin` / `publish.end` |
| Export destinations | `exportDestinations: [{id, name, dialog?}]` (max 16) | `{"hook":"export.destination","destination","args","files":[{path, photo}]}` (lent read/write; `message` shown) |
| External programs | `permissions.programs: [{id, name, macBundleIds?, windowsExe?, linuxExe?, hooks?}]` | `{"hook":"program.end","run","program","status","code","tmpDir"}` for `program.start` |
| Custom metadata fields | `metadataFields: [{key, label, type, …, readOnly?}]` (max 32) | Backed by plug-in namespace (`ns.set {photo, key, value}`); UI edits via `plugin.setField {ids}` (`< mixed >` on conflict); in-memory `Photo.plugin_fields` index (rebuilt on open/command/export hook) supports `key:value` search & `plugin:<id>/<key>` rules; XMP sidecar `lcpf:fields` bag (`<homepage>/ns/plugin-fields/1.0/`) |

### Pictures & About Metadata
- **Pictures (feature `pictures`):** Optional `"icon"` (square SVG) and `"header"` (`"<svg…>"` or `{"dark":…,"light":…}`) ≤ 24 KiB each within 64 KiB manifest; untrusted SVG (own shapes only, no linked/embedded images). Invalid SVGs dropped and logged (`plugin.inspectFile` `dropped`; `plugin.list` `icon`/`header` booleans; `plugin.picture {id, picture?, theme?}`).
- **About (feature `about`):** Optional `"homepage"`, `"repository"`, `"changelog"` (`https://` plain host + optional port, no `@` userinfo, ≤ 2 KiB), `"license"` (SPDX text, ≤ 256 B); no control/invisible chars. GitHub `repository` adds `issues` (`/issues` link, *Report a Problem*). Invalid fields dropped (not install error) and listed in `dropped` / log; returned as `about: {homepage?, repository?, changelog?, license?, issues?}`.
- **Commands:** Run via `plugin.run {plugin, command, args?, ids?, source?, wait?}`; listed via `plugin.commands`. Dialog field types: `text` (`default`), `number` (`min`, `max`, `default`), `bool` (`default`), `choice` (`options`, `default`). Host validates and clamps numbers.
- **Names and labels:** the plug-in's `name` and the names and labels of commands, menus, dialog and setting fields, the publish service, export destinations, metadata fields and programs carry no control or invisible characters (zero-width joiners are allowed, for scripts and emoji that need them); a manifest that does is refused.

## Settings, Remembered Values & Prepare Steps (`settings`)

- **Settings:** App-global (`settings/<id>.json`). Max 32 fields (dialog types + `folder`, `host`, `secret`). `settings.get` returns all keys (defaults for unset/mismatched); `settings.set {key, value}` validates all-or-nothing (`null` resets to default). Engine: `plugin.settings {id}`, `plugin.setSettings {id, values}`. The Settings tab calls `plugin.setSettings` with the one key changed, as it is changed (choice/bool at once, text on focus loss, number when the drag ends); a refused value stays in its field with the reason.
- **Remembered dialogs:** Command & destination dialog values persist per field on any run with args (`values` in `plugin.commands` / `plugin.exportDestinations`); `"remember": false` resets to default each open.
- **Dialog window (`dialogKeeps`):** Beside a command's `dialog`, how its window behaves, one of the app's own three ([`dialog-windows.md`](dialog-windows.md#the-three-behaviours)). Name one for every dialog; the plug-in gives no size or place.
  - `"fixed"`: the app decides both, the window can't be resized, and it opens in the middle. For a short question.
  - `"untilQuit"`: it keeps the size and place the user gives it until the app quits. For a form.
  - `"acrossRestarts"`: also after a restart. For a dialog that is used all day.
  - With none, or a value the app doesn't know, `"untilQuit"` is used, and the plug-in's log says so each time the plug-in is installed or loaded. An older app ignores the field, so don't list the feature in `requires`.
  - What is kept across restarts belongs to the plug-in and the command, and goes when the plug-in is removed; at most 64 plug-in windows are kept (one more, and another one's is forgotten).
  - It isn't `"remember"`, which is about the values in the fields. An export destination's fields are part of the Export dialog and have no window of their own. The app's own questions about a plug-in (install, permissions, updates) are always fixed.
- **Prepare (`prepare: true`):**
  - `command.prepare` → exactly one of `{"dialog": {<key>: {options?, default?}}}`, `{"run": {<key>: value}}`, or `{"message": "…"}` (≤ 4096 chars).
  - `settings.prepare` → `{"fields": {<key>: {options?, default?}}}`.
  - Choice with `"options": []` valid only with `prepare: true`.
  - **Read-only invariant:** Prepare steps fail with `"a prepare step can only read"` on: `metadata.setStandard`, `ns.set`, `settings.set`, `fs.writeText`, `fs.writeBytes`, `fs.remove`, `fs.mkdir`, `fs.rename`, `fs.writeBegin`, `fs.writeChunk`, `fs.writeEnd`, `fs.copy`, `secrets.set`, `secrets.delete`, `program.start`, `program.run`, `convert.toDng`, `job.spawn`, `library.add`, `library.remove`, `library.import`, `develop.setCrop`, `photo.virtualCopy`, `http.request` (`saveTo` or non-`GET`/`HEAD`), `sftp.mkdir`/`rename`/`remove`/`upload`/`download`, `print.send`, `watch.start`/`stop`, `timer.start`/`stop`.
  - Engine: `plugin.prepare {plugin, command, ids?}` → `{dialog, error}` | `{run}` | `{message}`. `plugin.run` re-runs prepare.

### Folder, Host & Secret Settings

Settings-only (no default, no `prepare`, ignored if schema type changes, user-only via Settings UI; `plugin.setSettings` / `settings.set` can only clear `folder`/`host` with `null` and refuse `secret`; control channel clicks cannot set; picker refuses non-dialog `plugins.chooseFolder`):

| Type | Requires | Behaviour |
|---|---|---|
| `{"type": "folder", "write"?: true}` | `folderSettings` | User picks folder (validated: abs, no `..`, excludes app settings/plugins); `settings.get` returns path (`""` unset) and grants `fs` root (read or write as declared when picked) |
| `{"type": "host"}` | `folderSettings` | User enters plain DNS name (lowercase, no wildcard/port/scheme); `settings.get` returns host (`""` unset) and grants `network` host |
| `{"type": "secret"}` | `secrets` + `permissions.secrets: true` | Stored in system keychain / encrypted credentials file (`Settings ▸ Connections`) under `plugin:<id>`, never in `settings.get` or `settings/<id>.json`; read via `secrets.get {name}` |

Chosen `folder`/`host` grants appear in `plugin.list` → `requests` (`setting: <key>`) and revoke via `plugin.revoke {id, group: "fs"|"network", value}` (which also clears the setting).

### Secrets (`secrets`)

Requires `"secrets"` in `requires` and `"secrets": true` in `permissions`:
- `secrets.get {name}` → string or `null`; `secrets.set {name, value}` (1 B–16 KiB UTF-8) → `null`; `secrets.delete {name}` → bool.
- `name`: 1–64 chars `[A-Za-z0-9._-]`. All read/written/typed secret values are redacted as `[secret]` in logs and errors for the session.
- Removing plug-in (without `keepData`) deletes all tracked secret names for `plugin:<id>` (if store locked, deferred until next store access for that id).
- SDK: `host::secret`, `host::secret_set`, `host::secret_delete`, `host::chosen_folder`, `host::chosen_host`.

## Permissions Model

Nothing is granted at install. First call needing an ungranted permission:
- **Interactive command (user-started, incl. prepare):** Fails & ends command, prompts user (*Allow* grants and retries command once; *Deny* persists with timestamp, future calls fail silently).
- **Non-interactive (CLI, headless MCP, agent `plugin.run`, jobs, all hooks, settings prepare):** Fails with `"needs X, not granted to this plug-in; allow it in the Plug-in Manager (File ▸ Plug-ins ▸ Plug-in Manager…)"`; no prompt/record.
- Only user grants (`plugin.install {grant}` and `plugin.grant` reject grants adding permissions; `ui.pointer`/`ui.clickWidget`/`ui.key` cannot click *Allow*). `plugin.revoke {id, group, value?}`, disable, and uninstall work from anywhere.
- Updates / `plugin.rollback` intersect prior grants with new manifest permissions and preserve denials.
- **Different code from a command keeps no grant.** A grant is the user's yes for the code they saw. `plugin.install` with a file whose module differs from the installed one (or over a module that stopped loading), and a `plugin.rollback` or control-channel *Update All*, which are not the user's own click, start the new code with nothing allowed, and clear the folders and hosts chosen in its `folder`/`host` settings; the plug-in's log says what was not kept and the user allows it again in the Plug-in Manager. The same module again (a repair), and every install, update, rollback and *Update All* the user starts in the Plug-in Manager (and the automatic update pass over a signed plug-in, whose file is signed by the pinned key and asks for nothing new), keep the grant as before. An unsigned plug-in has no key to tell its author by: an automatic update of one starts with nothing allowed, and a signed version of it is not installed automatically (it waits for the user). A signed file installed from a command over an unsigned plug-in is refused like a changed signer unless `acceptSigner` says yes to its signer.
- `fs` roots containing settings/plugins folders or inside plugins folder are permanently refused. A root in a manifest is at most 4,096 bytes; a path a call names is at most 32,768 bytes (longer: refused before anything looks at it); a root granted read-only stays so after an update asks for write (the Plug-in Manager shows the write as not allowed until the user allows it, says reading is still allowed, and offers **Revoke**).
- **When a change takes effect:** a revoke, deny, disable or cleared folder holds for the next call; a call already running (one slice of a job, up to its budget) keeps the permissions it started with, and an upload or copy in flight finishes. Revoking a `network` or `sftp` host, or clearing or changing a host chosen in a setting, also forgets the certificates and host keys trusted for it: allowing the host again asks again.
- **Own namespace (`ns.get {photo}`, `ns.set {photo, key, value}`, `ns.photos`):** Always allowed, stored per library (`libraryId` in `catalog-settings.json`; in-memory libraries share unnamed slot) in `data/<id>.json`.

| Permission | Allows |
|---|---|
| `catalog: true` | `catalog.query`, `photo.inspect`, `catalog.stats`, `keyword.list` |
| `metadataWrite: true` | `metadata.setStandard {ids, title?, caption?, keywords?, addKeywords?, …}` (text fields take a string, keyword fields a list of strings or a comma-separated string, `null` leaves a field as it is; anything else is an error. `gps` differs: `null` or `""` removes the location) |
| `libraryAdd: true` | `library.add {path, from, stack?, album?}` (requires `libraryAdd`) |
| `libraryRemove: true` | `library.remove {ids}` (requires `libraryRemove`) |
| `libraryImport: true` | `library.import {paths, mode?, album?}` (requires `libraryImport`) |
| `pixels: true` | `photo.pixels {photo, longEdge?}` (requires `pixels`) |
| `virtualCopy: true` | `photo.virtualCopy {photo, name?}` (requires `virtualCopy`) |
| `crop: true` | `develop.setCrop {photo, rect, angle?}` (requires `crop`) |
| `network: ["host", "*.dom"]` | `http.request` (no auto-redirects; `bodyBase64`+`contentType`; `httpFiles` adds streaming/forms/certs; runtime `certificate` permission) |
| `fs: [{path, write?}]` | `fs.readText`, `fs.readBytes`, `fs.list`, `fs.exists` (base64 bytes, no `..`, symlinks resolved inside root); writable adds `fs.writeText`, `fs.writeBytes`, `fs.remove` (files only); `fsFiles` adds `stat`/`read`/`freeSpace`/`mkdir`/`rename`/chunked/`copy`. Lent files: export hook/dest/publish upload (read/write, no remove); `beforeImport` file & `watch` files (read-only); `beforeImport` `tmpDir` (r/w below dir); `program.end` / `program.run` `tmpDir` (read-only) |
| `programs: [{id, name, macBundleIds?, windowsExe?, linuxExe?, hooks?}]` | `program.start` / `program.run` (`program.list` needs none; `hooks: true` + `programRun` allows hooks/jobs) |
| `secrets: true` | `secrets.get`/`set`/`delete` (requires `secrets`) |
| `sftp: ["host", "*.dom"]` | `sftp.*` (`sftp`); runtime `savedServer` & `hostKey` permissions |
| `print: true` | `print.*` (`print`) on local network port 631 or `network` hosts; runtime `certificate` permission |

## External Programs (`programs`, `programRun`)

- Manifest: max 8 entries in `permissions.programs` (`id`: 1–64 `[A-Za-z0-9._-]`, `name`, ≥ 1 of `macBundleIds` (≤ 8), `windowsExe` (`App Paths` registry + `PATH`), `linuxExe` (`PATH`), optional `hooks: true` requiring `programRun`). Executable names must be plain valid filenames (no paths/separators/device names/trailing dot or space). macOS uses Spotlight (3 s timeout; prioritizes `/Applications`, `~/Applications`, startup disk, external; ignores Trash) + `Info.plist` version.
- Update keeps program grant only if new entry narrows/renames without adding bundle IDs, changing executables, or adding `hooks: true`; module change via a command drops program grants (and every other grant, see Permissions Model).
- **`program.list`** → `[{program, name, granted, installed: [{bundleId?, path?, version?}]}]` (`path` omitted until granted).
- **`program.start {program, args?, files?, bundleId?}`** → `{run, tmpDir}`:
  - `files` (`{name: text}`, ≤ 64 plain names, ≤ 8 MiB total), `args` (≤ 256 strings × 4 KiB; `{tmpDir}` substituted). Sets `TMPDIR` (+ `TEMP`/`TMP` off macOS); macOS launches via `open -n -W -a` (300 ms immediate-exit check). Max 1 concurrent run per program per plug-in. Allowed only from user commands (unless `hooks: true`).
  - Activity row (`pluginProgram`, detail *"Stop Waiting…"* confirmation; `activity.cancel` sets `status: "cancelled"`, program keeps running).
  - **`program.end` hook:** `{"hook":"program.end","run","program","status":"exited|cancelled|quit|switch|failed","code":int|null,"tmpDir"}`. Worker thread; catalog calls relayed to UI thread (fail headless or if library closed). `tmpDir` lent read-only during hook, deleted after exit/hook (orphans > 24 h cleaned on next launch if lock file absent).
- **`program.run {program, args?, files?, bundleId?}`** (`programRun`) → `{code, tmpDir}`:
  - Synchronous wait; `tmpDir` lent read-only until call returns (use `fs.copy` inside call), then deleted. No `program.end` or separate activity row.
  - Allowed from commands (any granted program) or hooks/jobs (`hooks: true` only). In jobs, wait excluded from wall-clock budget and cancellable; elsewhere bounded by call budget (timeout leaves program running + locked until exit).
- Web build: `program.start` / `program.run` error.

## Quitting

Quit prompt names each plug-in and its work (job, queued work, background hook, program wait: "Go Far (Job Tools)", "queued work of Job Tools" (named once however many items), "Running a timer (Watch Tools)", "Waiting for DxO PureRAW to finish (Edit in DxO PureRAW)"); says quitting signals shutdown and gives a few seconds, queued work not yet started is lost, programs a plug-in opened keep running. Follows the work while open (ended work leaves at once; none left: prompt says so, Quit still quits). *Quit Anyway*:
- **Signal:** job `job.cancelled` → `true`, `job.stopReason` → `"shutdown"` (✕ gives `"user"`); next host call fails `"shutting down"`. `program.end` gets `status: "quit"` (✕: `cancelled`). Work that ended on its own gets its normal end.
- **Queued work (`job.spawn`):** running item gets job's signal + window; still-queued items dropped unrun, plug-in's log names each.
- **Background hooks (`watch`, `timer`):** no `job.*` calls; signal = next host call fails `"shutting down"`, and a waiting `program.run`/`fs.copy`/transfer ends; same window as jobs. Hook still waiting for its plug-in doesn't run; no new hook/timer call starts once quitting begins.
- **`program.run`** (job, queued work, background hook): wait ends at once; program keeps running + keeps run folder until exit.
- **Window** (`PLUGIN_QUIT_WINDOW`, 2 s, < the app's 5 s task wait): job/queued item replying in time (no `continue`/error) commits held writes as one undo step before the library closes; `program.end` hook's catalog requests made in time are answered.
- **After the window** the app stops waiting: held writes of jobs/queued items dropped (also if the reply comes later); `program.end`/background hook catalog requests refused (`"shutting down"`; one sent as the window ends may be answered); `program.end` hook still waiting for its plug-in never runs; app exits mid-call. Never ends a program a plug-in started.
- **Log:** each outcome (replied/stopped in window, didn't reply, left program running, queued items dropped) goes to the plug-in's log and the app log (`plug-in <id>: quit: …`, `logs/` in the settings folder; the plug-in's log dies with the app).
- **Catalog switch** (*Switch Anyway* when another catalog opens, New/Rename Catalog included): the same, with `job.stopReason` → `"switch"`, host calls failing `"switching catalogs"`, `program.end` `status: "switch"`, log lines `switch: …`. No background hook starts while the switch is under way; the switch waits for the same window, and if work hasn't stopped by the app's 5 s the catalog stays open.
- **Plug-in side:** check `job.cancelled`/`job.stopReason` between steps; on `"shutdown"` or `"switch"` stop at once, reply with what is safe to keep, start no host calls. Background hook: return when a host call fails `"shutting down"` or `"switching catalogs"`. `program.end` with `quit` or `switch`: read only finished output. Keep must-not-lose data in the namespace between calls (saved after each `continue`), not in a long final call.

## Adding Files to Library (`libraryAdd`)

- `command` & `command.prepare` include `source`: `{kind: "album", id, name, quick?}` | `{kind: "smartAlbum", id, name}` | `{kind: "folder", path}` | `{kind: "allPhotos"}` | `{kind: "other", name}` (`picks`, `recentlyAdded`, `previousImport`, `previousExport`, `missing`, `recentlyDeleted`, `albumFolder`). SDK: `req.source()`, `req.source_album()`.
- **`library.add {path, from, stack?, album?}`** (`host::library_add`) → `{photo, added, reloaded}`:
  - `from`: non-deleted library photo with file; `path`: file inside `from`'s folder subtree (symlinks resolved; not `from` itself). Imports in place without copying `from`'s develop settings.
  - `stack: true` stacks directly above `from`; `album` adds to regular album containing `from`. Existing library file returns `added: false` (reloads metadata/hash/previews if modified on disk → `reloaded: true`; restores if in Recently Deleted → `added: true`). Atomic check / undo `"Add from Plug-in"`. Refused in prepare; relayed to UI in `program.end`.

## Jobs (`jobs`) & Queued Work (`jobSpawn`)

- **Command jobs (`"job": true`, requires `jobs`):** Runs on worker with `pluginJob` activity row; `plugin.run` returns `{job, running: true, plugin, command}` immediately (use `wait: true` for headless CLI/MCP).
  - Host calls (job-only): `job.progress {done, total, unit?: "count"|"bytes"|"percent"}`, `job.detail {text}` (≤ 200 chars), `job.itemDone`, `job.itemFailed {why}`, `job.cancelled` → bool, `job.stopReason` → `"user"|"shutdown"|"switch"|null`.
  - **Slices:** Return `{"continue": state}` (`job::continue_with(state)`) to respawn fresh instance with fresh budget + `"state": state` (≤ 16 MiB message; namespace saved between slices).
  - **Held writes:** `metadata.setStandard` and `library.add` (`{held: true}`) buffer up to 10,000 items / 8 MiB params; applied as 1 undo step on clean finish (skipping photos modified concurrently; returning `held: {applied, skipped, failed, note}` or `held: {discarded, note}`). The writes are not all-or-nothing: one that fails is listed in `failed` and the others stay. `library.remove`, `library.import`, `develop.setCrop`, `photo.virtualCopy`, `program.start` are disallowed in jobs.
  - While command job runs, other calls to same plug-in fail as busy.
- **Queued work (`job.spawn`, requires `jobSpawn`, `hooks.job: true`):**
  - `job.spawn {label, state?}` → `{job, queued}` (max 256 queued; `label` 1–128 chars, no newlines; disallowed in prepare). Runs FIFO on worker (`{"hook":"job","label","state"}`).
  - Between `continue` slices, plug-in yields so incoming hooks wait (up to 10 min on worker, 15 s on session thread; after Quit Anyway only until the app gives up on it) instead of failing busy. Report carries `spawned: true` (no `command`). Quit Anyway stops the running item like a job and drops still-queued items unrun ([Quitting](#quitting)); plug-ins that must not lose them keep their own list (namespace/file) and re-queue on next call.

## Background Work: `watch` & `timers`

Persisted in `plugins.json`, resume on app start (desktop app only; headless CLI/MCP skips), listed under *In the background* in Plug-in Manager (`plugin.stopBackground {id, kind: watch|timer, name}`). Disabled plug-in or revoked root pauses watches.

| Call | Params | Notes |
|---|---|---|
| `watch.start` | `{id, path, recursive?: false, patterns?: []}` | Command-only; `hooks.watch`; `path` under granted root; `id` 1–64 `[A-Za-z0-9._-]`; ≤ 32 patterns (1–128 chars, `*`/`?`, no `/`/`\`); max 16 watches |
| `watch.stop` | `{id}` | Any call except prepare |
| `watch.list` | `{}` | Returns `{watches, timers}` |
| `timer.start` | `{id, everySeconds}` | Command-only; `hooks.timer`; `everySeconds` ∈ `(0, 604800]` rounded up, min 5 s; max 16 timers |
| `timer.stop` | `{id}` | Any call except prepare |

- **Watch mechanics:** OS notifications + 60 s fallback poll (10 s on network/unreadable shares); 32-level recursion. A file is handed over once it is non-empty, has had the same size and mtime at two looks 2 s apart (the shared watched-folder rule, `crates/watch`) and its mtime is at least 2 s from the clock (a file written in the last 2 s waits; a rewrite at the same size is news again). Left out: files already there at the baseline, empty files, hidden entries (a `.` name, or the OS hidden attribute: Windows, and macOS for folders and links; the rule Auto Import and tether use), symlinks, non-UTF-8 names. The baseline is the first look that can read the folder, so a folder away at app start (card out, share offline) is baselined when it first appears, and what it holds then is not handed over. A subfolder or entry that can't be read at a look is not taken for empty: files below it that were known stay known, and files first seen there when it is first read (including one unreadable at the baseline) are taken as already there; the plug-in log says once that part of the folder can't be read. A look stops at 50,000 matching files or 200,000 entries (the folder is then too big to follow: nothing is reported while it is, the log says so once, and what a later whole look shows for the first time is taken as already there). Batch at 1,000 files/call; at most 10,000 settled files wait for a busy hook (the rest are seen again by later looks, not dropped). A hook call that fails, is refused (quitting, folder moved, busy past 10 min) or never starts is logged in the plug-in's log with the number of files it held (they are not offered again unless written again); so is a plan change or stop that discards settled files still waiting for their hook. `pluginBackground` activity row (✕ stops a call still waiting for its plug-in; once running no ✕, but Quit Anyway reaches it); waits up to 10 min if plug-in busy (after Quit Anyway only until the app gives up). `program.end` hook waiting for a queued slice is dropped likewise.
- SDK: `background::{watch, stop_watch, timer, stop_timer, list}`.

## Import Hooks (`beforeImport`, `afterImport`, `importFiles`, `libraryRemove`, `libraryImport`)

- **`beforeImport`:** Runs per file in install order before reading. Payload: `path`, `size`, `source`, `mode` (`add`|`copy`|`move`); with `importFiles` adds `attended` (bool), `tmpDir` (shared per import, r/w below dir, plain paths, deleted after `afterImport`), `original`, `previous` (`{plugin, replace?, temporary?, failed?}`).
  - Reply: `{}` | `{"replace": "/abs/path", "temporary"?: bool}` | `{"skip": true}` (`library.import` reports `skippedByPlugin`).
  - `temporary: true` or `tmpDir` replacements require `copy`/`move` mode. Failed/missing replacement falls back to original (`replacementFailed`, logged in the Import Report). Sidecars & companion JPEGs stay paired with `original`. `program.start` allowed on attended imports (or `hooks: true` anywhere); `program.run` requires `hooks: true` in hooks. Errors never abort import. Plug-in imports (`library.add`/`library.import`) set `pluginHooks: false`.
- **`afterImport`:** Runs per committed batch on session thread with `photos` (`photo.inspect` JSON + `import: {from, replacedFrom?, replacementFailed?, sidecars, companion}` under `importFiles`) and `source`. Returns `pluginResults: [{plugin, ok | error}]`.
- **`library.remove {ids}`** (`libraryRemove`) → `{removed, skipped}`: Moves to Recently Deleted (1 undo step; disallowed in prepare/jobs).
- **`library.import {paths, mode?, album?}`** (`libraryImport`) → `{imported, restored, duplicates: [{path, existing}], failed: [{path, error}]}`: Max 1000 readable paths (writable for `move`), `pluginHooks: false`, disallowed in prepare/jobs.

## Pixels, Crop & Virtual Copy (`pixels`, `crop`, `virtualCopy`)

- **`photo.pixels {photo, longEdge?}`** → `{width, height, channels: 3, encoding: "srgb8", data}` (base64 interleaved RGB; post-lens/perspective, uncropped/unstraightened, linear raw w/ sRGB TRC; `longEdge` clamped `64..=1536`, default 1024). Allowed in prepare/jobs.
- **`develop.setCrop {photo, rect, angle?}`** → `{rect, angle}`: Normalized `[x0, y0, x1, y1]` in `photo.pixels` frame (rotated by `angle`, clamped `±45°`), 1 History step; disallowed in prepare/jobs.
- **`photo.virtualCopy {photo, name?}`** → `{photo}`: Stacks copy (max 256-char name, else `"Copy N"`), 1 History step; disallowed in prepare/jobs.

## Files (`fsFiles`)

Base `fs.*` caps inline payloads at 8 MiB. `fsFiles` adds (symlinks resolved, no `..`, non-negative integers):
- `fs.stat {path}` → `{size, mtime, dir}` | `null`
- `fs.read {path, offset?, length?}` → `{data, size, eof}` (base64, ≤ 8 MiB)
- `fs.freeSpace {path}` → bytes | `null`
- `fs.mkdir {path}` (recursive), `fs.rename {from, to, overwrite?}` (no overwriting folders, moving granted root, moving into self, or renaming lent files)
- Chunked writes (max 16 open, abandoned on call/slice return): `fs.writeBegin {path, overwrite?}` → `{handle}`, `fs.writeChunk {handle, base64}` (≤ 8 MiB) → `{written}`, `fs.writeEnd {handle}` (atomic sync+rename) → `{size}`
- `fs.copy {from, to, expectHash?, overwrite?}` → `{size}`: Uses app I/O scheduler, verifies `expectHash` (32 hex) or source bytes before atomic rename, prevents symlink swap races, excluded from job wall-clock budget + cancellable + byte progress (fails outside job if timeout; unavailable on web).

### Converting to DNG (`convert`)
- **`convert.toDng {path, out}`** → `{path, size}` (`host::convert_to_dng`): Lossless DNG written atomically and verified by decode-match; `out` must end in `.dng` and not exist. Waits ≤ 3 s for memory budget on session thread (spawn job for batch); excluded from job wall-clock budget; unavailable on web.

## Network (`httpFiles`)

Base `http.request` caps body/response at 8 MiB. `httpFiles` adds (no web support):
- `bodyFile: path` (streamed upload, default `application/octet-stream`), `multipart: [parts]` (≤ 64 parts `{name, text | file | base64}`, inline ≤ 8 MiB, names/types ≤ 256 chars), `saveTo: path, overwrite?` (atomic write on 2xx only; counts as write), `responseBase64: true`, `timeout: seconds` (`0 < t ≤ 3600`, default 30, connect 10).
- Response: `{status, contentType, location, headers, body | bodyBase64 | saved, size}` (≤ 128 lowercase headers). In jobs: excluded from wall-clock budget, reports byte progress, cancellable.
- **Self-signed certs (`certificate`):** Unknown/changed cert fails with SHA-256 fingerprint; interactive command prompts to trust `"<host> <fingerprint>"` in `plugins.json` (shared with `ipps://` in `print`). Revoke via `plugin.revoke {id, group: "certificate", value?}`.

## SFTP (`sftp`)

Pure-Rust SSH client (`sftp` feature + `sftp` host permission; no web support; optional `sftp` cargo feature):
- `server`: saved Web upload server name (case-insensitive; requires `savedServer` runtime grant, pinned host key, stays inside server folder) OR `{host, port?: 22, user, path?, passwordSecret? | keyFile?, passphraseSecret?}` (`keyFile` OpenSSH/PEM ≤ 64 KiB).
- Calls: `sftp.hostKey`, `sftp.stat`, `sftp.list` (≤ 10,000 entries, 60 s timeout), `sftp.mkdir {parents?}` (≤ 64 deep), `sftp.rename {overwrite?}` (non-atomic fallback move+delete), `sftp.remove`, `sftp.upload` (`.<name>.part-…` + rename; a source file that changes while it is sent fails the call before the rename), `sftp.download` (atomic local rename). Remote paths 1–4096 B, no NUL/newlines.
- **Host keys (`hostKey`):** Saved servers accept only app-pinned key (`web.trustServer`); plug-in servers prompt interactive commands to trust `"<host>:<port> SHA256:<b64>"` (`plugin.revoke {id, group: "hostKey", value?}`).
- Reuses up to 4 connections per call/slice (30 s connect, 60 s auth); excluded from job budget + byte progress + cancellable.

## Printing (`print`)

Pure-Rust IPP/IPPS client (`print` feature + `print` permission; no web support):
- Targets restricted to local port 631 (`localhost`, `.local`, `.home.arpa`, `.lan`, loopback/private/link-local IPs; no bare hostnames or hex IPs) or manifest `network` hosts. Windows spooler names unsupported. Self-signed `ipps://` uses `certificate` permission.
- Calls (30 s timeout; excluded from job budget): `print.printers {server?}` (default `localhost:631`), `print.info {printer}`, `print.send {printer, file, format?: pdf|jpeg, copies?: 1..999, name?, options?}` (file ≤ 256 MiB, checks `%PDF-`/JPEG SOI; counts as write), `print.status {printer, job}`.

## Sandbox Limits & Compatibility

- **Per-call limits:** paths ≤ 32 KiB, fresh WASM instance, fuel budget, wall-clock budget (excluding job `fs.copy`/`program.run`/`convert.toDng`/`http.request` transfers/`sftp.*`/`print.*`), 256 MiB RAM, call depth, 16 MiB message, 10,000 host calls, no WASI.
- **`requires` & `lcc_plugins::HOST_FEATURES` (`plugin.list` → `host: {abi, features}`):** `[A-Za-z0-9._-]{1,64}` (max 64). Current feature names: `programs`, `settings`, `libraryAdd`, `jobs`, `pixels`, `crop`, `virtualCopy`, `pictures`, `about`, `updates`, `quickActions`, `dialogKeeps`, `publishServices`, `libraryRemove`, `beforeImport`, `afterImport`, `importFiles`, `libraryImport`, `fsFiles`, `folderSettings`, `secrets`, `jobSpawn`, `programRun`, `convert`, `httpFiles`, `sftp`, `print`, `publishBatch`, `watch`, `timers`. Missing feature prevents install/load (preserves grants/data).
- **`version`:** Required semver `MAJOR.MINOR.PATCH[-pre][+build]`. Downgrade requires `allowDowngrade: true`.
- **Rollback:** Updates w/ changed code save `previous/<id>.wasm` & `previous/<id>.json` (`plugin.rollback {id}`).
- **Collisions & caps:** Plug-ins and pixel filters cannot share `id`. Loads up to 256 modules (plug-ins+filters) for plug-ins and 1,000 for filters (`skipped` count in `plugin.list`). Unknown manifest fields logged in `unknownFields`.

## ABI, Rust SDK & Examples

- **WASM ABI v1:** UTF-8 JSON; `i64` packs `len << 32 | ptr`. Exports: `memory`, `lcc_abi_version() -> i32` (`1`), `lcc_manifest() -> i64`, `lcc_alloc(len: i32) -> i32`, `lcc_handle(ptr: i32, len: i32) -> i64` (`{"ok":…}` | `{"error":…}`). Imports (`host`): `call(ptr, len) -> i32`, `response(ptr)`, `log(ptr, len)`. Optional custom section `photo-plugin.manifest` must match `lcc_manifest` when present.
- **Rust SDK (`sdk/plugin`, `lcc-plugin-sdk`):** `export_plugin!(MANIFEST, handle)` or `export_plugin!(package: MANIFEST, handle)` (fills `version`, `description`, `author`, `homepage`, `repository`, `license` from `Cargo.toml` via `package!()`/`with_package`).
- **Examples (`sdk/examples/*`, tested by `crates/plugins/tests/example.rs` on `wasm32-unknown-unknown`):** `catalog-tools`, `batch-metadata`, `export-tools`, `publish-folder`, `program-tools`, `import-tools`, `keyword-picker`, `job-tools`, `archive-tools`, `convert-tools`, `transfer-tools`, `watch-tools`, `custom-fields`.

## Publish Services (`publish`, `publishServices`, `publishBatch`)

- `publish: {id, name, comments?, batch?}`: `publishServices` adds `account: {id, name, settings}` (≤ 64 KiB), `collection: {album, name, folder}`, and `item` `title`/`caption`/`keywords`. `comments: true` adds `publish.comments {remoteId}` → `{comments: [{author, text, date?}]}` (≤ 1000 comments, text/author ≤ 8 KiB).
- `batch: true` (`publishBatch`) adds:
  - `publish.begin` (`counts: {new, update, remove}`) → `{context?}` (≤ 64 KiB; failure aborts whole run).
  - `publish.end` (`results` ≤ 10,000, `truncated`, `cancelled`, `context?`) → `{url?}` (1–2048 B; failure warns only).
- `remoteId`: 1–1024 B, no control chars.

## Stamping, Signing, Updates & Marketplace

- **Stamp (`sdk/stamp`, `plugin-stamp`):** `plugin-stamp in.wasm -o out.wasm` embeds `photo-plugin.manifest`; `plugin-stamp --check` verifies stamp & signature (exit 1 on mismatch). Stamp after `wasm-opt`/strip, before signing.
- **Sign:** `plugin-stamp keygen author.key`, `plugin-stamp sign --key author.key plugin.wasm` appends `photo-plugin.signature` (`{"v":1,"key","sig"}` ed25519 over preceding bytes, ≤ 1 KiB). First signed install pins `signer` in `plugins.json`; signer changes require `acceptSigner` / `acceptUnsigned: true`; invalid signatures always fail.
- **Update feeds (`updateUrl`, feature `updates`):** Checked on Plug-in Manager open and by the automatic pass (at most 1×/day each, one schedule for every plug-in that has a feed, no per-plug-in switch) via HTTPS (≤ 1 MB, 5 min timeout) for stamped + signed-by-pinned-key plug-ins. **One place for updates:** the Installed tab handles every update of an installed plug-in or filter. A plug-in's own feed is its source when it has one, else the marketplace index (a feed update shown with the index's newer version still offers the feed's). **Update** / **Update All** download and install on a worker; *Update automatically* is one boolean per plug-in (`plugin.setAutoUpdate {id, on}`, off by default, kept in its `plugins.json` entry; filters have none). The automatic pass installs a feed or index update only if its file asks for nothing the installed version didn't; one left over shows *Not updated automatically: why* on the page and is not retried until its source offers another version. The pass starts only where the host may do network work by itself and keeps its settings (`startup_update_check`: not a headless session, `--memory` or `<PREFIX>_NO_PREFS`). A plug-in with a call running is left for the next pass (`marketplace.autoUpdate` → `busy`), not recorded as waiting. Each install adds *updated automatically from X to Y* to the plug-in's log, returns the version it replaced (`was`) and shows a toast with a **Go Back** button (`plugin.rollback`; with several at once, a count: each page has its own **Go Back to Version X**). A rollback records the version it left (`declinedVersion` in the plug-in's `plugins.json` entry): the pass never installs that version again, a later one can be, and it stays on offer to the user. Unsigned JSON feed, top-level **`"format": 1`** required (missing/other number offers nothing; check says why, "update the app" for a later format); entries matched by `id` field, other keys are labels: `{"format": 1, <key>: {id, version, url, sha256, requires, permissions, changelog?, notes? (≤280 chars)}}`; download verified against `sha256`, `id`, `version`, `signer`, and undeclared permissions prompt the user (**Update Anyway**). The retired `plugin.setUpdateCheck`, `plugin.checkUpdates` and `plugin.update` have no alias; `marketplace.updateAll`, `marketplace.autoUpdate` and `marketplace.list` (`updates`, `feedOnly`) cover feed-only plug-ins too.
- **Marketplace (`plugins.marketplace` / `plugins.marketplace_index` in `brand.toml`, `CHROMAFORGE_MARKETPLACE` override):** Hourly unsigned JSON index with **Vetted** (maintainer-reviewed permission ceiling) and **Community** (automated checks, opt-in) tiers. Auto-update (per plug-in, opt-in, daily; see Update feeds above) applies only when `sha256`/id/kind/version match, no new permissions/roots/programs are requested, and signer matches pin (or both unsigned). Shown as the Plug-in Manager's Marketplace tab (window opens on Installed; list fetched once per opening, whichever tab shows, with no Refresh button, and not while recent requests of any feature (`lcc_net::reach`: request outcomes, nothing is sent to find out; 2 min) say the network is unreachable; the fetch has a 60 s deadline and a cancellable activity row; a fetch that never reached the host doesn't set `fetchedAt`; the Installed tab shows *Updates from the marketplace may be out of date: why* when `error` is set or the index is over 3 days old; the automatic pass installs index updates only from an index it fetched in that pass, and still runs the feeds); Install / Install Anyway (signer question) then opens the plug-in's page on the Installed tab; Update, *Update automatically*, Remove, version and settings live there, and the Marketplace tab draws no update control for an installed plug-in; `plugin.uninstall` removes. Engine: `marketplace.{list, refresh, install, updateAll, setCommunity, autoUpdate}`, UI: `plugins.marketplace {open?, query?, id?}` (opens Manager on Marketplace tab, closes if showing; optional search/entry), `plugins.marketplaceLink {id?, link}` (entry `homepage`/`repository`/`changelog`, or marketplace page). Persisted in `marketplace.json`.

## Engine & UI Commands, Storage

- **Engine:** `plugin.list`, `plugin.inspectFile {path, verify?}` (`source: "section"|"export"`), `plugin.install`, `plugin.uninstall {id|file, keepData?}`, `plugin.rollback`, `plugin.enable`, `plugin.grant`, `plugin.revoke`, `plugin.stopBackground`, `plugin.log {id}` (≤ 500 lines), `plugin.commands`, `plugin.prepare`, `plugin.run`, `plugin.settings`, `plugin.setSettings`, `plugin.suggestMetadata`, `plugin.postExport`, `plugin.publishServices`, `plugin.exportDestinations`, `plugin.exportTo`, `plugin.metadataFields`, `plugin.setField`, `plugin.setAutoUpdate {id, on}`.
- **UI (`plugins.*`):** `manager {open?, tab?: installed|marketplace}`, `install`, `page {id, tab?: settings|permissions|about|log, open?}`, `showFolder`, `openLink`, `runItem`.
- **Export integration:** `app.export` and `export.runPresets` run enabled export hooks + optional `pluginDestination` (worker thread with `plugins` activity row on background exports). A plug-in call takes at most 10,000 files or selected photos: an export of more marks each result `filesLeftOut`, `plugin.run` (and a `message` from `plugin.prepare`) replies `selectionLeftOut`, beside `result` when the plug-in's answer is no object; and `plugin.postExport`, `plugin.exportTo`, `plugin.setField` and `plugin.metadataFields` refuse a longer list (`plugin.suggestMetadata`: 1,000 photos).
- **Storage (`Chromaforge/plugins` or `CHROMAFORGE_PLUGINS`):** `marketplace.json`, `<id>.wasm`, `plugins.json`, `data/<id>.json` (`format: 2`), `settings/<id>.json` (`format: 1`), `previous/<id>.{wasm,json}`.

## Pixel Filters (PhotoCraft ABI v1 + v1.1 proposals)

Module with no imports exporting `memory`, `pc_abi_version`, `pc_manifest`, `pc_alloc`, `pc_filter` (`lcc-filters`, `crates/filters/README.md`). Stack commands: `develop.pluginFilter.{add, addTo, set, move, remove, list, analyze, applyTo}`. Always uses CPU pipeline; missing/failing filters skipped with warning.
- **Stages:** `source` (post-geometry, pre-WB/tone, linear sRGB, `"encoding":"linear"`; cached per photo/frame/stack; if `overlap > 0`, runs once at native source res ≤ 100 MP / 24 MP web, else 0.5 MP drag proxy) and `display` (post-develop, pre-quantisation, `"encoding":"srgb"` or linear HDR; supports `mask: {id, invert?}`, sidecar `lcpx:mask`).
- **`_image` payload:** `x`, `y`, `width`, `height`, `overlap`, `canvasWidth`, `canvasHeight`, `mode` (`"rgb"`), `depth` (`32`), `alpha` (`false`), `channels` (`3`), `draft`, `draftScale`/`nativeCanvasWidth`/`nativeCanvasHeight` (when `draft` on Source), `source: {origin, bitsPerSample, float?}`.
- **ABI v1.1 extensions:**
  - `pc_analyze(buf, len, w, h, ch, fmt, p, plen) -> i64`: whole-image analysis (1024 px long edge; `analyzeArea: "crop"|"frame"`, `"analyze": "auto"|"manual"`, `"analyzeParams": [...]`, `"_status"` ≤ 120 chars; passed back as `_analysis`).
  - `pc_merge(buf, len, count, 0, 0, 0, p, plen) -> i64`: roll-wide merge (`roll: true`, ≤ 1024 photos / 16 MiB, sets `_roll`).
  - `"bands": "tiles"|"rows"`, parameter `"groups"`, `"sections"` (≤ 16, `pluginFilterSection:<uid>:<label>`), `"shortcut"` (`pluginFilter.add:<id>`), `"remember": true` (`filter-remembered.json`), `"baseTone": "neutral"|"camera"`, `"icon"`/`"header"`, `"homepage"`/`"repository"`/`"changelog"`/`"license"`.

## Known Gaps

- Jobs cannot call `library.remove`/`develop.setCrop`/`photo.virtualCopy`; `job.progress` does not drive export/program rows; `continue` slices uncapped.
- `program.end` waits ≤ 10 min for busy job; Quit Anyway waits ≤ 2 s per active call; background hooks learn of quit only via failing host calls (no `job.stopReason` outside jobs).
- Active WASM calls cannot be interrupted mid-execution (except job `fs.copy` and `program.run` wait, and background hooks' at Quit Anyway); overlapping exports skip hooks.
- Background `watch`/`timer` inactive in headless CLI/MCP and misses offline events; `job.spawn` queued items dropped unrun at quit.
- `fs.writeBegin` cannot span `{continue}` slices; `sftp.*` connections close between slices; `sftp.upload` overwrite is non-atomic; `host` settings exclude `sftp`/ports/wildcards.
- `print.send` cannot cancel sent jobs or use Windows spooler names.
- Secrets are cleaned on uninstall (without `keepData`) by name: every secret the plug-in set is listed in the store and deleted with it, not only its `secret` settings; a store that is locked then is cleaned the next time it is used for that id.
- Author feeds require manual open/install; Marketplace index unsigned & GitHub-only; Display pixel filters with `overlap > 0` remain resolution-dependent.
