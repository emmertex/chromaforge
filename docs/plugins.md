# Plug-ins (plugins): SDK, ABI v1

The app runs plug-ins as WebAssembly modules in a sandbox: `wasmi`, a pure-Rust interpreter (crate
`crates/plugins`, `lcc-plugins`). A plug-in can only do what the user grants it. Lightroom Lua
plug-ins are not supported.

## What a plug-in can add

| Contribution | Manifest | Request it receives |
|---|---|---|
| Menu commands, optionally with a dialog | `commands: [{id, label, menu, dialog, prepare?, job?}]` (`job: true`: see [Jobs](#jobs-long-commands-with-progress)) | `{"hook":"command","command","args","selection","source"}`; with `prepare: true`, first `{"hook":"command.prepare","command","selection","source"}` (`source`: see [Adding files to the library](#adding-files-to-the-library); see [Settings, remembered values and prepare steps](#settings-remembered-values-and-prepare-steps)) |
| Quick settings bar buttons | `quickAction: true` on a command (at most 4 a plug-in; host feature `quickActions`) | the command's own `{"hook":"command",…}` request, exactly as from its menu item (see [Quick actions](#quick-actions)) |
| Settings (the plug-in's page in the Plug-in Manager) | `settings: [{key, label, type, …, prepare?}]` | none, or `{"hook":"settings.prepare"}` when a field has `prepare: true`; the plug-in reads them with `settings.get` |
| Export post-processing | `hooks.export: true` | `{"hook":"export","files":[{path, photo}]}`; the exported files are lent to the call for reading and writing |
| Metadata and keyword suggestions | `hooks.metadata: true` | `{"hook":"metadata","photos":[photo.inspect JSON]}` → `{"suggestions":[{photo, fields?, keywords?}]}` |
| Import preparation (each file, before it is read) | `hooks.beforeImport: true` | `{"hook":"beforeImport","path","size","source"}`, with `importFiles` also `"mode"`, `"attended"`, `"tmpDir"`, `"original"?`, `"previous"?`; the reply may replace the file or skip it (see [Import hooks](#import-hooks)) |
| Queued work (a job handler) | `hooks.job: true` (host feature `jobSpawn`) | `{"hook":"job","label","state"}` for each item queued with `job.spawn`, run as a job; a reply `{"continue": state}` calls it again (see [Queued work](#queued-work-jobspawn)) |
| Watched folders (new files in a folder) | `hooks.watch: true` (host feature `watch`) | `{"hook":"watch","watch","path","files":[{path, size}]}` when files come in a folder a command started watching with `watch.start`; the files are lent for reading (see [Background work](#background-work-watch-and-timers)) |
| Timers | `hooks.timer: true` (host feature `timers`) | `{"hook":"timer","timer","everySeconds"}` every interval of a timer a command started with `timer.start` (see [Background work](#background-work-watch-and-timers)) |
| Imported batches | `hooks.afterImport: true` | `{"hook":"afterImport","photos":[photo.inspect JSON],"source"}`, each photo with `import {from, replacedFrom?, replacementFailed?, sidecars, companion}` (`importFiles`; see [Import hooks](#import-hooks)) |
| A publish service (kind `plugin:<id>` in `publish.addService`) | `publish: {id, name}` | `{"hook":"publish.upload","service","item":{path, photo, title, caption, keywords, remoteId?}}` → `{remoteId, url?}`; `{"hook":"publish.delete","service","remoteId"}`; with `batch: true` (host feature `publishBatch`) also `{"hook":"publish.begin","service","counts"}` → `{context?}` before a run and `{"hook":"publish.end","service","results","cancelled"}` → `{url?}` after it (see [Whole runs](#whole-runs-publishbatch)) |
| Export destinations ("Then send to" in the Export dialog) | `exportDestinations: [{id, name, dialog}]` | `{"hook":"export.destination","destination","args","files":[{path, photo}]}` after the files are written and the export hooks ran; the files are lent to the call; a `message` in the reply is shown |
| Programs it starts (an installed tool, such as a raw converter) | `permissions.programs: [{id, name, macBundleIds?, windowsExe?, linuxExe?, hooks?}]` | `{"hook":"program.end","run","program","status","code","tmpDir"}` when a run started with `program.start` ends; `program.run` waits for the run instead (see [Programs](#programs)) |
| Custom metadata fields (Metadata panel ▸ Plug-in fields) | `metadataFields: [{key, label, type, …, readOnly?}]` | none: the values are the plug-in's namespace entries under each field's `key` (`ns.set {photo, key, value}`); the user edits them in the panel on every selected photo (`plugin.setField {ids}`; differing values read `< mixed >`), read-only ones only the plug-in sets. The plug-in's data stays the source; the app keeps an in-memory index of it (`Photo.plugin_fields`, never saved with the catalog, so its format is unchanged: rebuilt when a library opens and after every plug-in command and export hook): Library filter text search finds the values (`key:value` for one field), smart-album and filter rules test them as `plugin:<id>/<key>` (Rules ▸ Plug-in Fields; text operators, number fields compare as numbers: is ≥, is between, …), and XMP sidecars carry them as `lcpf:fields` (a bag of `{lcpf:plugin, lcpf:key, lcpf:value}`, namespace `<homepage>/ns/plugin-fields/1.0/`, from `homepage` in `brand.toml`) when metadata is saved, and give them back to the plug-in's data on import, Synchronize Folder and Read Metadata from File (installed, enabled plug-ins only; read-only fields included; values the field doesn't take are skipped) |

**Its own pictures.** A plug-in's manifest may carry an `"icon"` and a `"header"`, as a pixel
filter's does ([A filter's own pictures](#pixel-filters-photocraft-abi)): the icon, a square SVG,
in place of the one the Plug-in Manager draws from the id; the header (`"<svg…>"`, or `{"dark":
"<svg…>", "light": "<svg…>"}`) in place of the plug-in's name on its page in the Plug-in Manager,
and above the title of its command dialogs. The same rules apply: at most 24 KiB each, within the
manifest's 64 KiB, drawn as untrusted documents (their own shapes only), and a picture that isn't
an SVG document is dropped, and named in a plug-in's log and in `plugin.inspectFile`'s `dropped` (`icon: not an SVG
document of at most 24 KiB`, `header.light: …`). `plugin.list` shows `icon` and `header` as booleans, and
`plugin.picture {id, picture?, theme?}` gives the SVG text of an installed one, for plug-ins and pixel filters alike.
`plugin.inspectFile` gives a file's pictures before it is installed, as `manifest.icon` (the SVG text or `null`) and
`manifest.header` (`{dark, light}`, each the SVG text or `null`; `null` for none).
The host feature `pictures` names them (a plug-in may require it; one that just looks better with
them needn't, as an older host ignores them).

**Where it comes from.** A manifest may carry `"homepage"`, `"repository"` and `"changelog"`
(`https://` links) and `"license"` (text, an SPDX expression such as `MIT OR Apache-2.0`), named as
in `Cargo.toml`. The Plug-in Manager's About tab shows each one present: Homepage, Source Code and
Changelog as links named by their host (`github.com`), so the user sees where a link goes before
clicking (the whole link shows on hover), and Licence as text. A `repository` on
`https://github.com/<owner>/<repo>`, or a page inside one (`…/tree/main/plugins/geo`), adds *Report
a Problem*, the repository's `/issues` page; any other host doesn't. Nothing is fetched to show the
tab: a link opens in the browser only when clicked, or through `plugins.openLink`. A value the host
can't use is dropped, never an install error: one that isn't a string, has control or invisible
characters (direction overrides, zero-width spaces), is over its cap (2 KiB a link, 256 bytes the
licence), or a link that isn't `https://` with a plain host (letters, digits, dots and dashes, an
optional port, no user name: `https://a.com@b.com/` is refused, as its real host is hidden). The
plug-in's log names each one dropped and why (`manifest value dropped: homepage: not an https://
link`), and so do the install dialog and `plugin.inspectFile` (`dropped`). `plugin.list` and
`plugin.inspectFile` (`manifest.about`) give them as `about: {homepage?, repository?, changelog?,
license?, issues?}`, `issues` being Report a Problem's page. The host feature `about` names them.
The SDK can fill them from the plug-in crate's `Cargo.toml` ([Writing one in
Rust](#2-declare-a-manifest-and-handle-requests)).

### Quick actions

A command with `"quickAction": true` also gets a button in the **quick settings bar**, the row of
switches that fades in when the pointer is in the blank stretch of the module bar between the
identity plate and the module names. Its buttons come after the app's own (info overlay,
on-screen overlay, eye focus strip, …), in install order, drawn with the plug-in's icon (its
`icon` picture, else the identicon the Plug-in Manager draws) and named by the command's `label`
on hover. A click runs the command as its File ▸ Plug-in Extras item does (`plugins.runItem
{plugin, command}`): a `prepare` step, a dialog and a job all work as from the menu. A plug-in
may flag at most 4 commands (`lcc_plugins::MAX_QUICK_ACTIONS`); more is a manifest error. Only
enabled plug-ins show; a bar too narrow for every button drops plug-ins' buttons first.
`view.quickSettings` lists the bar's entries, plug-ins' included (`plugin:<id>/<command>`), and
`plugin.commands` gives each command's `quickAction`.

The field is additive (ABI v1 is unchanged): a host without the bar ignores it as an unknown field,
and the command stays in the menu. A plug-in that needs the button to be useful says
`"requires": ["quickActions"]`.

```json
{"id": "org.example.tools", "name": "Tools", "version": "1.0.0",
 "commands": [{"id": "stamp", "label": "Stamp Copyright", "quickAction": true}]}
```

Commands appear under File ▸ Plug-ins and run as the engine command `plugin.run {plugin, command, args?, ids?, source?, wait?}`. The UI, CLI,
control channel and MCP all use this command. `plugin.commands` lists the commands so front
ends can build menus and dialogs. Dialog fields are `{key, label, type}`, where `type` is one of
`text` (`default`), `number` (`min`, `max`, `default`), `bool` (`default`) or `choice`
(`options`, `default`). The host checks the values against the fields and clamps numbers before
the plug-in sees them. A dialog opens with the values it last ran with (see below).

## Settings, remembered values and prepare steps

These need the host feature **`settings`**: a plug-in that uses any of them says
`"requires": ["settings"]` (see [Compatibility](#compatibility-requires-and-version)).

- **Settings** (`settings: [{key, label, type, …}]`, at most 32, the same field types as dialogs,
  plus `folder`, `host` and `secret`: [below](#folder-host-and-secret-settings))
  are the plug-in's own options, kept for the whole app (not per library). The plug-in's page in
  the Plug-in Manager has a Settings tab with the fields, *Save* and *Revert*; a save that fails
  keeps the values typed and says why. The plug-in reads them with `settings.get` (every key; the default
  for one never set or no longer fitting its field) and may change one with
  `settings.set {key, value}` (checked against its field; `null` goes back to the default).
  Engine commands: `plugin.settings {id}` and `plugin.setSettings {id, values}`. Saving is
  all-or-nothing: an unknown key or a value that doesn't fit changes nothing.
- **Remembered dialog values.** A command's or an export destination's dialog opens with the
  values it last ran with (`values` in `plugin.commands` and `plugin.exportDestinations`). A field
  with `"remember": false` always opens with its default (a "delete instead" switch, say). The
  values are remembered whenever the command is run with arguments, from the UI or not, and stored
  with the settings.
- **Prepare steps.** A command with `"prepare": true` is asked first, with
  `{"hook":"command.prepare","command","selection"}`, how to run on this selection. It answers
  with exactly one of:
  - `{"dialog": {<key>: {options?, default?}}}`: open the dialog with these options and defaults
    (only the keys given change);
  - `{"run": {<key>: value}}`: run at once with these arguments, no dialog (checked like dialog
    values);
  - `{"message": "…"}`: nothing to do; the text (at most 4096 characters) is shown and nothing
    runs.

  A prepare step **can only read**, whatever the plug-in is granted: there, `metadata.setStandard`,
  `ns.set`, `settings.set`, `fs.writeText`, `fs.writeBytes`, `fs.remove`, `fs.mkdir`, `fs.rename`,
  `fs.writeBegin`, `fs.writeChunk`, `fs.writeEnd`, `fs.copy`, `secrets.set`, `secrets.delete`, `program.start`,
  `program.run`, `convert.toDng`, `job.spawn` and any `http.request` other than `GET` or `HEAD` fail with "a prepare
  step can only read". The command
  itself may write as usual.

  A `choice` field with no `options` (`"options": []`) gets its options only from the prepare
  step; it is allowed only in a command with `prepare`. A settings field with `"prepare": true`
  is prepared the same way when the page opens: `{"hook":"settings.prepare"}` → `{"fields":
  {<key>: {options?, default?}}}`. A prepare step that fails (an error, a trap, a time-out, an
  answer that doesn't fit) is logged and the dialog opens as declared, with the reason shown; when
  a field's options can only come from it, the command doesn't run. At run time the command's
  arguments are checked against the prepared fields again. Engine command:
  `plugin.prepare {plugin, command, ids?}` → `{dialog: [field + value], error}` | `{run}` |
  `{message}`; it runs nothing. `plugin.run` asks the prepare step too: on a `message` answer it
  returns `{message, ran: false}` and runs nothing; on a `run` answer without `args` it runs with
  the plug-in's arguments; when the prepare step failed, it refuses to run without `args`;
  otherwise `args` are checked against the fields as prepared (as declared after a `run` answer).
  The UI asks the prepare step once to decide what to show, and `plugin.run` asks it again, so a
  prepare step should be cheap and give the same answer for the same selection.

### Folder, host and secret settings

Three more setting types let the user give a plug-in what its manifest can't name in advance: the
folder it archives to, the server it talks to, the password or API key it signs in with. They are
for `settings` only (never a command's or destination's dialog, nor a metadata field), have no
default, can't be `prepare`d, and only the user sets them, on the plug-in's Settings tab, each with
buttons of its own (Save and Revert leave them alone):

| Type | Needs | The user | The plug-in gets |
|---|---|---|---|
| `{"type": "folder", "write"?: true}` | `"folderSettings"` in `requires` | picks a folder in the folder picker (*Choose…*, *Clear*); the row and the picker's title say whether choosing gives read or read and write access | `settings.get` → the folder's path (`""` while none is chosen); the folder is **granted** as an `fs` root (written to with `write`) while it is chosen |
| `{"type": "host"}` | `"folderSettings"` in `requires` | types a host name and presses *Allow* (*Clear* takes it back) | `settings.get` → the host (`""` while none is set); the host is **granted** as a `network` host while it is set |
| `{"type": "secret"}` | `"secrets"` in `requires` and `"secrets": true` in the permissions | types the secret and presses *Save* (*Remove* deletes it); the tab shows only whether one is kept | nothing in `settings.get`; `secrets.get {name: <key>}` gives the value ([Secrets](#secrets)) |

What is chosen in a folder or host setting is the user's grant: the Permissions tab lists it after
the manifest's requests, marked "chosen in Settings", with *Revoke* (which clears the setting), and
`plugin.list` → `requests` gives it as `{group, value, write?, setting: <key>, state}`.
`plugin.revoke {id, group: "fs" | "network", value}` clears it too. A chosen folder is checked like a
manifest's root: absolute, no `..`, and never one holding the app's settings or plug-ins (refused
with the reason). A host is a plain DNS name (letters, digits, `-` and `.`, folded to lower case):
no wildcard, port or scheme. The folder is kept with the `write` its field had when it was picked:
if a later version asks to write where an earlier one only read, it is granted for reading until
the user picks it again. Neither the plug-in (`settings.set`) nor a command (`plugin.setSettings`,
whoever calls it) can choose one: both may only clear a folder or host (`null`), and refuse a
secret setting outright. The control channel's clicks on these buttons change nothing and say so,
and a folder reaches the plug-in only as the answer of the folder picker the setting opened (a
`path` sent with the window's internal `plugins.chooseFolder` from anywhere else is refused). A
value kept for a setting of another kind (a `text` setting a later version turns into a `host`) is
never taken for a choice: the user chooses again.

### Secrets

With `"secrets"` in `requires` and `"secrets": true` in the permissions (permission group
`secrets`, asked for and allowed like any other), a plug-in keeps API keys, passwords and tokens in
the app's secret store: the system keychain where there is one, else the encrypted credentials
file (Settings ▸ Connections), under the service `plugin:<id>`. Secrets never go in the plug-in's
settings file, its log, `settings.get` or `plugin.settings`.

| Call | Returns |
|---|---|
| `secrets.get {name}` | the value, or `null` when none is kept |
| `secrets.set {name, value}` | `null`; keeps `value` (1 byte to 16 KiB of text) under `name`, replacing one kept before |
| `secrets.delete {name}` | whether one was kept |

`name` is 1-64 characters of `A-Z a-z 0-9 . _ -`: a `secret` setting's key (what the user typed
there) or a name of the plug-in's own (a refreshed token, say). A plug-in reaches only its own
secrets. `secrets.set` and `secrets.delete` are writes, refused in a prepare step; all three work in
jobs and hooks. A store that is locked or not set up fails the call with what to do ("the system
keychain is locked; unlock it and try again", "unlock the encrypted key file with its passphrase
(Settings → Connections)"). Every value a plug-in reads or keeps (and every value the user types for
it) is hidden in its log as `[secret]` for the rest of the session, in the lines it logs and in the
error a call ends with. The app lists the names a plug-in keeps secrets under (in the store, out
of the plug-in's reach), so removing a plug-in with its data deletes every secret it kept: those
of its `secret` settings and those under names of its own. `keepData` keeps them. When the store is
locked at the removal, they are deleted the next time the store is used for that plug-in id, before
a plug-in installed again with the id can read them.

The SDK wraps them: `host::secret(name)` → `Option<String>`, `host::secret_set(name, value)`,
`host::secret_delete(name)`; and `host::chosen_folder(key)` / `host::chosen_host(key)` read a
folder or host setting (`None` while none is chosen).

## Permissions

A plug-in gets nothing it did not ask for in `permissions`, and nothing the user did not allow.
The manifest lists everything a plug-in may ask for; installing grants none of it. The install
dialog lists those requests for information, with nothing to tick. The first call that needs one
asks the user:

- **From a command the user started** (a menu item, a plug-in's dialog, the Plug-in Manager),
  its prepare step included, the call fails, the command ends, and a prompt names the plug-in and
  the permission: *Allow* grants it and runs the same command again, once (after a prepare step,
  the command starts again as from its menu, so its dialog may open); *Deny* is remembered with
  its date, and later calls that need it fail with "permission `X` not granted to this plug-in",
  asking nothing. A command that does something before the call that fails does it twice when
  the user allows: ask early (make the call that needs the permission first).
- **With nobody to ask** (the command line, `mcp` without `--connect`, an agent's `plugin.run`, a
  [job](#jobs-long-commands-with-progress) on a worker, and every hook: export hooks and
  destinations, publish services, metadata providers, `program.end`, the import hooks
  (`beforeImport`, `afterImport`), settings' prepare steps,
  even after an export the user started) the call fails with "needs `X`, not granted to this
  plug-in; allow it in the Plug-in Manager (File ▸ Plug-ins ▸ Plug-in Manager…)", and nothing is
  recorded as asked.

The Plug-in Manager's Permissions tab leads each request with an *Allowed* / *Forbidden* pair: the side
the state is in is raised (neither side while undecided; *Forbidden* shows the date it was denied
on; both are off for a request refused, below), *Allowed* grants, and *Forbidden* records the user's no (an allowed
permission is taken back first, `plugin.revoke`). Only the user allows: commands
(`plugin.install {grant}`, `plugin.grant`), whoever calls them (MCP, the control channel, an
action, the command line), may repeat or leave out what is granted, and refuse a grant that adds
anything, changing nothing; `plugin.revoke {id, group, value?}` takes one permission (or one
host, folder or program) away. The control channel's input requests (`ui.pointer`,
`ui.clickWidget`, `ui.key`) can't allow: *Allow* in the prompt or on the Permissions tab ignores
them and says so, and through them *Install* and *Go Back* act as `plugin.install` and
`plugin.rollback`. Revoking, disabling and removing work from anywhere, and a change applies from
the next call. An update or `plugin.rollback` keeps what was allowed for what the new version
still asks for, never more, and keeps the denials. `plugins.json` from before this model loads
unchanged, its grants as allowed.

A folder (`fs`) root that contains the settings folder or the plug-ins folder, or lies inside the
plug-ins folder, is never granted, by any path: the Permissions tab shows it as refused, with the
reason. A plug-in with such a root would be able to rewrite its own grant or another plug-in.

| Permission | Allows |
|---|---|
| `catalog: true` | `catalog.query`, `photo.inspect`, `catalog.stats`, `keyword.list` (read-only) |
| `metadataWrite: true` | `metadata.setStandard {ids, title?, caption?, keywords?, addKeywords?, …}` |
| `libraryAdd: true` | `library.add {path, from, stack?, album?}`: adds a file a tool made from a photo to the library, from that photo's folder only (see [Adding files to the library](#adding-files-to-the-library)). Requires `libraryAdd`. |
| `libraryRemove: true` | `library.remove {ids}`: moves photos to Recently Deleted; the files on disk are never touched (see [Import hooks](#import-hooks)). Requires `libraryRemove`. |
| `libraryImport: true` | `library.import {paths, mode?, album?}`: imports files or folders the plug-in may read (to move: write), as the user's own import does, without any plug-in's import hooks (see [Import hooks](#import-hooks)). Requires `libraryImport`. |
| `pixels: true` | `photo.pixels {photo, longEdge?}`: a downsized copy of a photo, the whole uncropped frame (see [Pixels and crop](#pixels-and-crop)). Requires `pixels`. |
| `virtualCopy: true` | `photo.virtualCopy {photo, name?}`: makes a virtual copy of a photo, stacked with it (see [Pixels and crop](#pixels-and-crop)). Requires `virtualCopy`. |
| `crop: true` | `develop.setCrop {photo, rect, angle?}`: sets a photo's crop, one History step, editable afterwards like any crop (see [Pixels and crop](#pixels-and-crop)). Requires `crop`. |
| `network: ["api.example.com", "*.example.org"]` | `http.request` to those hosts only. Redirects are not followed: the plug-in has to request the new URL itself, and that request is checked again. A binary body goes as `bodyBase64` (with `contentType`) instead of `body`. With the `httpFiles` host feature: files streamed up and down, forms, binary answers, response headers and a timeout ([Network](#network-httpfiles)); a server whose certificate no public authority vouches for is reached once the user trusts that certificate (permission group `certificate`, asked about when a request meets it; never in a manifest). |
| `fs: [{path: "/abs/dir", write?}]` | `fs.readText`, `fs.readBytes`, `fs.list`, `fs.exists` below each root, and `fs.writeText`, `fs.writeBytes`, `fs.remove` (files only) below writable roots. Bytes travel as base64 (`{path}` → base64 text; `{path, base64}`). `..` is rejected, and symbolic links are resolved so a link cannot lead out of a root. Files lent to a call (an export hook's or destination's exported files, a publish upload's rendered file) can be read and rewritten without any root, never removed; the file a `beforeImport` hook is asked about is lent for reading only, and its `tmpDir` for reading and writing below it. A program run's folder is lent to its `program.end` call for reading. With the `fsFiles` host feature, the same roots also allow `fs.stat`, `fs.read`, `fs.freeSpace`, `fs.mkdir`, `fs.rename`, chunked writes and `fs.copy` ([Files](#files-fsfiles)). |
| `programs: [{id, name, macBundleIds?, windowsExe?, linuxExe?, hooks?}]` | `program.start` and `program.run` of those programs, with the arguments the plug-in chooses on each run (see [Programs](#programs)); `program.list` needs nothing. Each program is allowed on its own, by the user, as any other permission; an entry with `hooks: true` (host feature `programRun`) may also run from hooks and jobs, and the permission row says so. |
| `secrets: true` | `secrets.get {name}`, `secrets.set {name, value}`, `secrets.delete {name}`: the plug-in's own secrets in the app's secret store (see [Secrets](#secrets)). Requires `secrets`. |
| `sftp: ["files.example.org", "*.example.net"]` | `sftp.hostKey`, `sftp.stat`, `sftp.list`, `sftp.mkdir`, `sftp.rename`, `sftp.remove`, `sftp.upload`, `sftp.download` on servers at those hosts only (named as `network` hosts are; each allowed on its own), logging in with one of the plug-in's secrets, a key file it may read, or an upload server the user saved and lent to the plug-in (permission group `savedServer`, asked about by name when a call names it; never in a manifest; see [SFTP](#sftp-sftp)). A server is logged in to only once its host key is trusted: pinned for the saved server in the app, or trusted by the user for this plug-in (permission group `hostKey`, asked about when a call meets the key; never in a manifest). Requires `sftp`. |
| `print: true` | `print.printers`, `print.info`, `print.send`, `print.status`: ready-made PDF and JPEG files the plug-in may read sent to IPP printers on the local network (at the IPP port 631), or on one of its `network` hosts (see [Printing](#printing-print)). An `ipps://` printer's certificate is trusted by the app's list (the Print module) or, once the user says so, for this plug-in (permission group `certificate`). Requires `print`. |

Besides what the manifest asks for, a plug-in gets the folders and hosts the user chose in its
`folder` and `host` settings ([Folder, host and secret settings](#folder-host-and-secret-settings)),
for as long as they are chosen.

Every plug-in can always use its own **metadata namespace** (`ns.get {photo}`,
`ns.set {photo, key, value}`, `ns.photos`). The namespace is stored next to the module, never in
the catalog. Photo ids are only unique within one library, so the namespace is kept per library:
a plug-in always sees the data of the library that is open (each library gets a stable
`libraryId` in its `catalog-settings.json` the first time; a library without a folder, e.g. one
held in memory, shares one unnamed namespace).

## Programs

A plug-in can hand photos to a program installed on the computer (a raw converter, a denoiser) and
pick up what it made when it ends. It requires the host feature `programs` (`"requires":
["programs"]`), and each program is an entry in `permissions.programs`:

| Field | |
|---|---|
| `id` | the program's id in this plug-in (1–64 of `A-Z a-z 0-9 . _ -`) |
| `name` | shown to the user (install dialog, Plug-in Manager, activity stack) |
| `macBundleIds` | macOS: the app's bundle ids, newest version first (at most 8); each is a version the user may have installed |
| `windowsExe` | Windows: the executable's file name, looked up under `App Paths` in the registry (per user, per machine, then the machine's 32-bit view), then in the absolute folders on `PATH` |
| `linuxExe` | Linux and the BSDs: the executable's file name, looked up in the absolute folders on `PATH` |
| `hooks` | `true`: the program may also run from hooks and jobs, with nobody there to choose it each time (host feature `programRun`, below) |

An entry names at least one of the three, and at most 8 programs per plug-in. Executable names are
plain file names that are valid on every system (no folder, none of `<>:"/\|?*`, no device name
such as `CON` or `NUL.txt`, no trailing dot or space). On macOS the app finds each bundle id with
Spotlight and reads its version from the app's `Info.plist`; elsewhere the version is not read.
When Spotlight knows several copies, the one in `/Applications` or `~/Applications` is used, then
one elsewhere on the startup disk, then one on another volume (a mounted disk image, an external
drive); a copy in the Trash never is. A
lookup that takes more than 3 seconds is stopped and finds nothing. The install dialog and the
Plug-in Manager show each entry as a permission row with what it names on this system (the bundle
ids, or the executable) and where it is installed ("not installed" if nowhere, "checking…" while
the app looks; the dialog never waits for a lookup). An update keeps an allowed entry when
it names no more than before: renaming it, reordering or removing bundle ids and dropping an
executable keep it. An update that adds a bundle id or changes an executable, or adds `hooks: true`, drops the entry, with
a line in the plug-in's log, until the user allows it again: the user allowed particular programs,
not whatever the entry names later. An install from a command (`plugin.install`) whose module
differs from the installed one keeps none of the plug-in's programs, with a line in its log: the
user allowed them for the code they had. Installing the same module again keeps them.

**What a grant covers:** the user allows a program, not a particular use of it. The plug-in chooses
the arguments and the files it hands the program on every run (`program.start {args, files}`); the
host checks only their names and sizes, never what they ask the program to do. So a grant gives the
plug-in whatever that program can do with the arguments it accepts, and the install dialog and the
Plug-in Manager show which program it is, not how the plug-in will use it.

- **`program.list`** → `[{program, name, granted, installed: [{bundleId?, path?, version?}]}]` for
  every declared program, in manifest order (on macOS, installs in the entry's order). It needs no
  permission, so a plug-in can tell the user what to install or allow; `path`, where the program
  is installed, comes only once the program is granted.
- **`program.start {program, args?, files?, bundleId?}`** → `{run, tmpDir}`:
  1. it checks everything first: the program is declared and granted; `files` (`{name: text}`, at
     most 64 plain file names, 8 MiB in all) and `args` (at most 256 strings of 4 KiB) are valid;
     `bundleId` (macOS only) is one of the entry's;
  2. it makes a new folder for the run (private to the user) and writes `files` into it; every
     `{tmpDir}` in `args` becomes that folder's path;
  3. it starts the program with `args`, `TMPDIR` set to the folder (elsewhere `TEMP` and `TMP`
     too) and its standard input and output discarded: on macOS the first installed bundle id in the entry's order (or `bundleId`),
     as a new instance (`open -n -W -a`, with `--env` for `TMPDIR`); elsewhere the executable
     directly (on Windows with no console window).

  Nothing is written or started when a check fails, and a program that exits with an error at once
  is reported as not started. One run per program and plug-in at a time: a second start while a
  run is active is refused. A failed start adds a line to the plug-in's log (at most 20 per call).

  Only a plug-in command (`plugin.run`, a menu item) starts programs: export hooks, export
  destinations, metadata providers and `program.end` can list programs but get an error from
  `program.start` ("start the program from a command"), and so do a command's and the settings'
  prepare steps ("a prepare step can only read"), and `beforeImport` on an unattended import
  (on one the user started, the hook may start programs, [Import hooks](#import-hooks)), unless
  the program's entry says `hooks: true` (below). Publish services have neither (no
  catalog, no programs). A command's lookups (at most 3 seconds per lookup) and the check that the
  program didn't fail at once (300 ms) run on the thread that runs the command, in the app the UI
  thread, so a start can hold the window that long.
- **`program.run {program, args?, files?, bundleId?}`** → `{code, tmpDir}` (host feature
  `programRun`): `program.start`'s checks, folder and start, then it waits for the program to
  exit, on the thread that runs the call, and answers with its exit code (null when the app can't
  tell, as on macOS, where `open` starts it) and the run's folder. The folder is lent for reading
  until the call ends, then deleted: copy what you need out of it (`fs.copy`) in the same call.
  There is no `program.end` for such a run and no row of its own: the call (a job's row, an
  import's) is what the user sees. Where it may run:
  - from a command, any granted program, as `program.start`;
  - from any hook (`beforeImport`, attended import or not, `afterImport`, export hooks,
    `program.end`) and from a [job](#jobs-long-commands-with-progress) (queued work included), only
    a program whose entry says **`hooks: true`**. That is a standing grant: the user allows it
    once, with a permission row that says the program also runs during imports and background jobs
    without asking, and an update that adds `hooks` to an allowed entry drops it until the user
    allows it again. `program.start` from those hooks works for such a program too.

  The wait has the call's budget: in a job its time doesn't count against the wall-clock budget
  ([Limits](#limits)) and a cancel stops it; elsewhere it stops when the budget runs out. A wait
  that stops ends the call's `program.run` with an error and leaves the program running: its
  folder stays until it exits, and the program can't be run again by the plug-in until then. One
  run per program and plug-in at a time, as for `program.start`. A failed run adds a line to the
  plug-in's log.
- **`program.end`**: when the program exits, the plug-in gets `{"hook":"program.end","run",
  "program","status","code","tmpDir"}` once, on a worker thread, with the run's folder lent for
  reading (`status`: `exited`, `cancelled` (the user stopped waiting), `quit` (the app is quitting:
  [Quitting](#quitting)) or `failed`; `code`: the program's exit code, or null on macOS, where
  `open` starts it, after a cancel or a quit, and for a program ended by a signal). Its catalog
  reads and writes are answered on the UI thread, as for export hooks; a session with no UI
  (headless MCP, the CLI) refuses them. Once another library has been opened since the call began,
  they are refused too ("the library this plug-in call started in has been closed"): photo ids are
  per library. The same holds for jobs and export hooks. `program.list` works there; `program.start` doesn't (start
  programs from a command, where the user is).
- **The activity stack** shows each run, named after the program and the plug-in ("Waiting for
  DxO PureRAW to finish (Edit in DxO PureRAW)", kind `pluginProgram`), with the detail "The results
  come back when DxO PureRAW closes". A run has no ✕: stopping the wait throws its results away, so
  the activity list (or the Modern layout's card) offers "Stop Waiting…", which asks first and says
  that what the program makes from then on won't come back and that the program keeps running.
  Confirming ends the run (`program.end` with `cancelled`) but leaves the program running: it
  belongs to the user now. `activity.list` reports the run's `stopWarning`; `activity.cancel` stops
  the wait without asking, and Quit Anyway with `quit` ([Quitting](#quitting)).
- **The run's folder** is deleted once `program.end` has returned and the program has exited, also
  when the hook fails. If the app quits first, the folder is left for the program; the next start
  of the app removes run folders more than a day old, except those of runs another copy of the app
  still watches (each run holds a lock file next to its folder).
- The web build has no programs: `program.start` and `program.run` return an error there.

## Quitting

When the user quits while a job, queued work, a background hook or a program wait runs, the quit
prompt names each plug-in and what it is doing ("Go Far (Job Tools)", "queued work of Job Tools",
"Running a timer (Watch Tools)", "Waiting for DxO PureRAW to finish (Edit in DxO PureRAW)") and says
that quitting tells it the app is shutting down and gives it a few seconds to finish, that queued
work not yet started is lost, and that a program a plug-in opened keeps running. A plug-in's queued
work is named once, however many items it has. The prompt follows the work while it is open: work
that ends leaves it at once, with its normal end; with none left the prompt says so, and Quit still
quits.

On Quit Anyway:

- **The shutdown signal.** A job's `job.cancelled` turns `true` and `job.stopReason` answers
  `"shutdown"` (✕ gives `"user"`); its next host call fails with "shutting down". A program wait's
  `program.end` runs with `status: "quit"` (✕ gives `cancelled`). A job or run that ended on its own
  before the signal reached it gets its normal end (its last reply, `program.end` with `exited`).
- **Queued work** (`job.spawn`): the item running gets a job's signal and window; the items still
  queued are dropped without running, and the plug-in's log names each.
- **Background hooks** (`watch`, `timer`): a hook that is running gets no `job.*` calls (they stay
  a job's), so its signal is that its next host call fails with "shutting down", and a
  `program.run`, `fs.copy` or transfer it is waiting in ends. It gets the window like a job. A hook
  still waiting for its plug-in doesn't run, and once quitting has begun no new hook or timer call
  starts.
- **`program.run`** (in a job, queued work or a background hook): the wait ends at once; the
  program keeps running and keeps its run folder until it exits, as after a stop.
- **The window.** Each gets 2 seconds (`PLUGIN_QUIT_WINDOW`, shorter than the 5 seconds the app
  waits for all its tasks) to reply. A job whose last reply comes in time (no `continue`, no error)
  keeps its held writes: they are applied as one undo step before the app closes the library. A `program.end`
  hook's catalog requests made in time are answered.
- **After the window** the app stops waiting: a job's or queued item's held writes are dropped
  (also when its reply comes later), a `program.end` or background hook's catalog requests are
  refused ("shutting down"; one already sent as the window ends may still be answered), a
  `program.end` hook still waiting for its plug-in never runs, and the app exits with the call still
  running.
  It never ends a program a plug-in started; the program keeps running, as after "Stop Waiting".
- **The log.** What happened to each (replied or stopped within its window, didn't reply, left a
  program running, queued items dropped) goes to the plug-in's log and the app's log (`plug-in <id>: quit: …`). The
  plug-in's log is gone once the app exits; the app's log file (`logs/` in the settings folder) keeps it.

What a plug-in should do with it: check `job.cancelled` (or `job.stopReason`) between steps, and on
`"shutdown"` stop at once and reply with what is safe to keep, without starting new host calls;
they fail. A background hook that sees a host call fail with "shutting down" returns at once. In `program.end` with `quit`, read only what the program has finished; don't wait for
it. Data the plug-in must not lose goes into its namespace between calls (saved after each
`continue`), not into a long final call.

## Adding files to the library

A tool such as a raw converter or a noise reducer makes new files from the photos it is sent. A
plug-in with the **`libraryAdd`** permission adds them to the library, stacked on the photo each
came from or in the album the user sent them from. It requires the host feature `libraryAdd`
(`"requires": ["libraryAdd"]`, see [Compatibility](#compatibility-requires-and-version)), which
covers the permission, `library.add` and `source`.

- **`source`**: the `command` and `command.prepare` requests say where the command was started:
  the Library source shown in the left panel, whatever search or filter is on top of it.

  | `source` | Started from |
  |---|---|
  | `{kind: "album", id, name, quick?}` | a regular album: also the Quick Collection (`quick: true`) and saved creations |
  | `{kind: "smartAlbum", id, name}` | a smart album |
  | `{kind: "folder", path}` | a folder of the library, or a folder on disk being browsed |
  | `{kind: "allPhotos"}` | All Photographs |
  | `{kind: "other", name}` | another view: `picks`, `recentlyAdded`, `previousImport`, `previousExport`, `missing`, `recentlyDeleted`, and `albumFolder` (an album folder, which holds albums, not photos) |

  It is the session's source, as the selection is the session's selection, so the menu, the
  control channel and MCP all send it; `plugin.run` and `plugin.prepare` take a `source` of their
  own to replace it. A plug-in that hands photos to a tool keeps it (in the run's files, say) to
  use when the results come back, as the user may have moved on by then. In Rust:
  `req.source()`, and `req.source_album()` for the id of an album that can hold photos.
- **`library.add {path, from, stack?, album?}`** (`host::library_add(path, from, stack, album)`)
  → `{photo, added, reloaded}`:
  - `from` is the photo the file was made from: a photo of the library (not in Recently Deleted)
    with a file. `path` is an absolute path to a file in the folder of `from`'s original or below
    it, after symbolic links are resolved; that is where such tools write by default. It can't
    be `from`'s original itself. A path reached through a link is added under the folder's own
    path, so the same file is never in the library twice.
  - The file is imported in place, as a new photo with its own settings: `from`'s develop
    settings are not copied. A copy of a file the library has elsewhere is added too.
  - `stack: true` stacks it directly above `from`, in `from`'s stack or a new one, as Edit In
    does. Without it, `library.add` doesn't stack it (the import may still stack a file by its
    own rules, such as a DNG's link to the file it was derived from).
  - `album` (an id from `source`) adds it to that album, which must be a regular album that
    holds `from`, so a plug-in can only file a result next to its source. A photo that left the
    album while the tool ran gives an error: try again without `album`.
  - A file the library has already returns that photo with `added: false`; `stack` and `album`
    still apply, and nothing is listed twice. If the file changed since the library read it (a
    tool wrote over its earlier result), it is read again as *Reload from Disk* (`photo.reload`)
    does, with `reloaded: true`: new size, dimensions and content hash, cached previews dropped;
    the photo keeps its id, settings, stack and albums. A photo the user had deleted comes back
    from Recently Deleted (`added: true`), read again the same way when the file changed.
  - Everything is checked before the library changes; an error adds nothing (should a later step
    fail after all, what was done is undone). What does change is one undo step ("Add from
    Plug-in"), and the user's selection stays as it was.
  - It is a write: prepare steps can't call it. In `program.end`, the call is answered on the UI
    thread, like the hook's catalog reads.

The `program-tools` example (below) does the whole round trip.

## Jobs: long commands with progress

A command that works through many photos, or waits on a server, runs as a **job**: on a worker of
its own, with a row in the activity stack, so the window stays responsive. This needs the host
feature **`jobs`**: a command with `"job": true` in a manifest without `"requires": ["jobs"]` is a
manifest error.

```json
"requires": ["jobs"],
"commands": [{"id": "check", "label": "Check Photos", "job": true}]
```

- **Starting:** from its menu item, a shortcut or `plugin.run`, a job returns at once. Its
  prepare step and dialog work as for any command. Its row is named after the command and the
  plug-in ("Check Photos (Job Tools)"), of kind `pluginJob`, and shows wherever the app shows
  activity (`activity.list` for agents). `plugin.run` answers
  `{job: <activity id>, running: true, plugin, command}`.
- **Progress:** the job reports through host calls that only a job may make (anything else gets an
  error saying so):

  | Host call | SDK | Effect |
  |---|---|---|
  | `job.progress {done, total, unit?}` | `job::progress(done, total)`, `job::progress_in(done, total, unit)` | the bar and its count; `total` 0 makes the bar sweep; `unit` is `count` (default), `bytes` or `percent` |
  | `job.detail {text}` | `job::detail(text)` | the detail line: what it is working on, a name, not a sentence (cut at 200 characters) |
  | `job.itemDone` | `job::item_done()` | one photo done |
  | `job.itemFailed {why}` | `job::item_failed(why)` | one photo failed; `why` names it and the reason |
  | `job.cancelled` | `job::cancelled()` | `true` once the job was stopped (✕ or Quit Anyway); never fails |
  | `job.stopReason` | `job::stop_reason()` | why it was stopped: `"user"` (✕, `activity.cancel`), `"shutdown"` (the app is quitting: [Quitting](#quitting)), or null while it runs; never fails |

  A job that counts photos (`itemDone`, `itemFailed`) gets a batch row: the time left, the
  failures, and a summary when it ends ("Check Photos (Job Tools): 24 done, 1 failed"), as the
  app's own batches do.
- **Continuing:** every call of a job has the per-call budget ([Limits](#limits)). A job that needs
  longer replies `{"continue": state}` (SDK: `job::continue_with(state)`): the host calls it again,
  in a fresh instance with a fresh budget, under the same row, with the same request plus
  `"state": state` (`req.state()`; null on the first call). The next request, state included, must
  fit in a message (16 MiB), or the job fails saying so. Between calls the plug-in's namespace data
  is saved, so a quit or a crash loses only what the call then running wrote.
- **Stopping:** the row's ✕, `activity.cancel {id}` and Quit Anyway stop a job between calls.
  From then on `job.cancelled` answers `true`, every other host call fails with "cancelled"
  ("shutting down" after Quit Anyway), and a reply asking to continue is not called again. A
  plug-in that checks `job.cancelled` can stop cleanly and say how far it got in its reply.
  `job.stopReason` tells a quit from the user's stop ([Quitting](#quitting)).
- **Ending:** the row goes. The last reply's `message` is shown (a toast in the desktop app); an
  error is shown and written to the plug-in's log, like any failed call. A stopped job shows
  nothing and logs "command cancelled".
- **Busy:** while a job runs, other calls of the same plug-in (its other commands, its hooks) are
  refused with an error that names the job. Work queued with `job.spawn` ([below](#queued-work-jobspawn))
  lets hooks in between its calls instead.
- **Reading, and holding writes:** a job may read the catalog (`catalog.query`, `photo.inspect`, …),
  and read and write its own namespace (`ns.set`) and settings, files and the network as granted.
  Its catalog writes are **held**: `metadata.setStandard` and `library.add` succeed at once
  (`library.add` returns `{held: true}` instead of the new photo's id: nothing exists yet) but
  change nothing until the job ends. When it ends with a reply, the host applies them together as
  **one undo step named after the command and the plug-in** ("Go Far (My Plug-in)"). A job that
  fails, or is stopped, applies none of them, and its report says how many were dropped.
  - A later call of the same job sees its held `metadata.setStandard` edits: `photo.inspect`
    shows the edited `meta`, and the `title` and `keywords` of a `catalog.query` row too. A query
    still matches on what the catalog holds, and a photo added by a held `library.add` can't be
    read until the job ends.
  - A photo the user changed after the job first wrote it (its metadata isn't what the job saw)
    is skipped when the writes are applied, and named in the summary; the rest still apply. A
    held `library.add` that fails at the end (a file that went away) is named too, and doesn't stop
    the other writes.
  - A job holds at most 10,000 photo edits and added files, and 8 MB of parameters, in all: a
    call that would pass that fails with an error that says so and holds nothing.
  - The end's summary is `held: {applied, skipped, failed, note}` in the job's last reply (with
    `wait`, and in the report of a background job), or `held: {discarded, note}` for a job that
    didn't apply. With `wait`, a failed or stopped job's error names them too.
  - `library.remove`, `library.import`, `develop.setCrop` and `photo.virtualCopy` still fail with
    "writes to the catalog aren't available in a job yet", and `program.start` fails too
    (`program.run` works for a program with `hooks: true`, [Programs](#programs)). The catalog reads are answered by the window between
    frames; a session with no window (headless CLI or MCP) refuses them, so run a job there with
    **`plugin.run {…, wait: true}`**: it runs to its end on the caller's thread and returns the
    job's last reply (a stopped job is an error, "cancelled"). Without `wait`, a one-shot CLI run
    returns the job's id and exits, which ends the job with it. Sent to the running app (its control
    channel, `mcp --connect`), `wait` holds the window until the job ends, and its ✕ can't be
    clicked meanwhile: leave `wait` out there and follow the row (`activity.list`).

The `job-tools` example works through the selected photos ten per call, reporting each one.

### Queued work: `job.spawn`

A hook must answer quickly (an import waits for its `beforeImport`, and every hook has the per-call
budget), but what it starts may take long: copying each imported raw to an archive drive,
converting it, uploading it. With the host feature **`jobSpawn`**, any call but a prepare step (a
command, any hook, a job) can hand that work to the plug-in's **job handler**, which runs it later
as a job, off the thread that asked:

```json
"requires": ["jobSpawn"],
"hooks": {"afterImport": true, "job": true}
```

- **`job.spawn {label, state?}`** → `{job, queued}` (SDK `job::spawn(label, state)` → the job's
  id): queues one item. `label` (1–128 characters, no line breaks) names its activity row, as a
  command's label does ("Archive 24 photos (Import Archive Copy)", kind `pluginJob`); `state` is
  any JSON the handler needs, within a message (16 MiB) together with the rest of the request.
  `job` is the row's id, `queued` how many of the plug-in's items are ahead of it (the one running
  included). A plug-in may have at most 256 items queued. A plug-in without `hooks.job` gets an
  error, and nothing is queued.
- **The handler** gets `{"hook": "job", "label", "state"}` for each item (`req.label()`,
  `req.state()`), as a job: the `job.*` calls work, its catalog writes are held like a job's
  (applied when the item ends, as one undo step named after its label and the plug-in), and its
  row's ✕ stops it. A plug-in's items run one after another, in the order they were queued, on a worker of their
  own; each item gets its row when it is queued, and ✕ on one still waiting drops it.
- **Slices:** a reply `{"continue": state}` calls the handler again with that `state`, as a job's
  does. Between two calls the plug-in is free: a hook that arrives while one runs (the next
  import's `beforeImport`, an `afterImport`, a `program.end`) waits for that call to end, then runs
  before the next one, instead of failing because the plug-in is busy. So keep each call short (a
  few files): a hook on a worker (an import's `beforeImport` in the app, a `program.end`) waits
  for at most 10 minutes; hooks on the session's thread (`afterImport`, the `library.import`
  command's `beforeImport`, an export's hooks run from a command) wait at most 15 seconds over the
  whole import or export, so the window never waits long, and then fail as busy (an import still
  goes on). A command the user runs meanwhile is still
  refused as busy while a call runs.
- **Ending:** as a job's: its row goes, the last reply's `message` is shown, and an error is
  shown and logged (the app's report of the ended job carries `spawned: true` and no `command`). Quit
  Anyway stops the item running as it stops a job, and drops the items still queued without
  running them ([Quitting](#quitting)); a plug-in that must not lose them keeps its own list (its
  namespace or a file) and queues again on its next call.
- Queued work reads the catalog as jobs do: answered by the window between frames, refused in a
  session with no window (headless CLI or MCP).

## Background work: `watch` and `timers`

A plug-in can keep working after its command ends: the app watches folders for it and calls it on
a timer. Both are started by one of its **commands** (the user chose to run it), never by a hook or
queued work; both are kept in `plugins.json` with the plug-in's entry and **resume when the app
starts**, as long as the plug-in is enabled (and, for a watch, may still read the folder); and both
are listed on the plug-in's page in the Plug-in Manager under **In the background**, each with
**Stop** (`plugin.stopBackground {id, kind, name}`), which ends it for good. Disabling the plug-in,
or revoking the folder, pauses its watches ("paused while the plug-in is off", "paused: it may no
longer read this folder") until it is enabled or granted again.

```json
"requires": ["watch", "timers"],
"hooks": {"watch": true, "timer": true}
```

| Call | Params | Answer | Notes |
|---|---|---|---|
| `watch.start` | `{id, path, recursive?: false, patterns?: []}` | `{id, path, recursive, patterns}` | a command's call only; `hooks.watch`; `path` a folder below one of the plug-in's readable roots (its manifest's or a chosen `folder` setting; lent files and folders don't count), answered resolved; `id` 1–64 characters of `A-Z a-z 0-9 . _ -` (one already in use is replaced); `patterns` at most 32 file-name patterns of 1–128 characters (`*`, `?`, letters in either case; no `/` or `\`), none: every file; at most 16 watches per plug-in |
| `watch.stop` | `{id}` | `{stopped}` | any call but a prepare step |
| `watch.list` | `{}` | `{watches: [{id, path, recursive, patterns}], timers: [{id, everySeconds}]}` | any call |
| `timer.start` | `{id, everySeconds}` | `{id, everySeconds}` | a command's call only; `hooks.timer`; `everySeconds` a number above 0 and at most 604800 (a week), rounded up to whole seconds and raised to at least 5; at most 16 timers per plug-in |
| `timer.stop` | `{id}` | `{stopped}` | any call but a prepare step |

From a hook or queued work `watch.start` and `timer.start` fail ("background work starts from a
command the user runs"), as does a plug-in without the matching hook.

**How a folder is watched.** The app's own service (not the window) looks at each watched folder
as Auto Import and tethered capture look at theirs: change notifications from the system say when
(a moment after a change), and the folder is also looked at every minute (every 10 seconds where
the system gives no notifications, such as many network shares). A file is handed over once two
looks two seconds apart find it with the same size and modification time, so a file still being
copied in waits; empty files, hidden names (a leading `.`, as many programs name their partial
files) and links are left out, and with `recursive` its subfolders are looked in too (32 levels
deep). Files already there when the watch starts, or when it resumes at the next start, are not
handed over; a file written again later is. Names that aren't UTF-8 are left out. A look lists at
most 50,000 files: in a folder holding more, a look that stops short reports nothing (the plug-in's
log says so once), so new files there may not be handed over. Each look runs on a thread of its
own, so a folder on a share that stopped answering holds up nothing else.

- **`{"hook": "watch", "watch", "path", "files": [{path, size}]}`** (SDK `req.watch_id()`,
  `req.path()`, `req.watched_files()`): the watch's id and folder, and up to 1,000 files (more come
  in the next call), each lent to the call for reading. When the call is made the folder must
  still be one the plug-in may read, where it leads now (else the call is not made), and only
  regular files whose real place is still inside it are handed over, by that real place: a file
  swapped for a link meanwhile is left out. One call per watch runs at a time: files
  that settle meanwhile wait for the next (up to 10,000 per watch; past that, new files are left
  out and the plug-in's log says how many). A failed call is logged in the plug-in's log; its files
  aren't offered again. Long work goes to the job handler with `job.spawn`.
- **`{"hook": "timer", "timer", "everySeconds"}`** (SDK `req.timer_id()`): one call per interval;
  a turn that comes while the last call still runs is skipped. The first call comes one interval
  after the timer starts (or the app starts).
- Each call shows a row in the activity stack while it runs ("Handling new files (Plug-in)",
  "Running a timer (Plug-in)", kind `pluginBackground`), and waits while the plug-in is busy (a
  slice of its queued work, another hook) for up to ten minutes. Its catalog requests are answered
  by the window, which a call wakes when it is idle, as a `program.end` hook's are; a session with no window (headless
  CLI or MCP) runs no background work. The row's ✕ stops a call still waiting for its plug-in; once
  it runs it has no ✕, but Quit Anyway still reaches it ([Quitting](#quitting)).
- A folder that can't be read (a disk unplugged) is noted once in the plug-in's log and looked at
  again every 10 seconds, and its watch is kept meanwhile; when it is back, the log says so and
  watching goes on, files new since then handed over. A watched folder swapped for a link to
  another is not looked in.

SDK: `background::watch(id, folder, recursive, patterns)`, `background::stop_watch(id)`,
`background::timer(id, every_seconds)` → the interval it runs at, `background::stop_timer(id)`,
`background::list()`. `sdk/examples/watch-tools` uses both: a command starts watching the inbox
chosen in its settings and a report timer, the `watch` hook reads each new file's first bytes and
notes it, the timer folds the notes into a report.

## Import hooks

Two hooks let a plug-in join an import, and host calls put photos into the library or take them
back out. The permissions and features: `beforeImport` and `afterImport` in `hooks` (host
features of the same names), `importFiles` for the parts that handle real files (a scratch folder,
temporary replacements, several plug-ins asked in turn, where each photo came from), the
`libraryRemove` permission (host feature `libraryRemove`) for `library.remove` and the
`libraryImport` permission (host feature `libraryImport`) for `library.import`
([Compatibility](#compatibility-requires-and-version)).

- **`beforeImport`** (`hooks.beforeImport: true`): asked about each file while an import prepares
  it, before the file is read or checked. Every enabled plug-in that declares the hook is asked,
  one after another (in install order: the plug-in installed first is asked first, and an update
  keeps a plug-in's place), each about the file the import would read by
  then. The request carries `path` (that file), `size` (its bytes, as the file system reports
  them), `source` (as `command.prepare` names it, [Adding files to the
  library](#adding-files-to-the-library)) and `mode` (`add`: the import adds files where they
  are; `copy` or `move`: into the library's folder; a library without a folder of its own adds),
  and with `importFiles`:
  - `attended`: `true` when someone started the import in the app and is there for it (a menu
    item, a drop), `false` for Auto Import, a watched folder, the camera roll, tethering, sync and
    imports that agents or plug-ins start (`library.import`): a plug-in with a setting such as
    "convert unattended imports too" reads it here (`req.attended()`; the SDK reads a host that
    doesn't send it as `true`);
  - `tmpDir`: the plug-in's scratch folder for this import, lent to the call for reading and
    writing below it (files and folders in it, never the folder itself). It is the same for every
    file of one import, so give each file a name of its own, and it is removed with everything in
    it when the import ends (after its `afterImport` hooks). Missing when the host couldn't make
    one. Join names to it with `/` (`{tmpDir}/IMG_1.dng`): on Windows it is a plain path
    (`C:\Users\…`), never a verbatim `\\?\` one, where `/` would not separate folders. The
    host takes a verbatim path back too (with `/` in it read as a separator), and every path it
    gives a plug-in (`tmpDir`, `program.*` run folders, `convert.toDng`'s `path`, error messages)
    is in the plain form;
  - `original`: the file the import found, once an earlier plug-in replaced it with `path`;
  - `previous`: what the plug-in asked before this one answered, `{plugin, replace?, temporary?}`
    (`{plugin, failed: true}` when it failed; why stays in the app's log, never another plug-in's
    business).

  The reply is exactly one of:
  - `{}`: import the file as it is;
  - `{"replace": "/abs/path"}`: import that file instead. The host checks it is absolute, a
    file of a supported kind that the plug-in may read (below its roots, in its `tmpDir`, or a file
    lent to the call), and not the file itself, nor another file the same import found (it
    would carry this file's sidecar and companion), nor a file that already stands in for
    another file of the import; an invalid answer is logged and the file the plug-in was asked
    about stays. Whether the replacement is in `tmpDir` is judged on the canonical paths, so a
    long name the plug-in chose (past Windows' classic 260-character limit) counts as in it too. An import that moves (`mode` `move`) takes the replacement away
    from where it is, so there it must be in `tmpDir` or in a folder the plug-in may write. A replacement in `tmpDir` only works in an import
    that copies (`mode` `copy` or `move`): in one that adds files where they are, it would be gone
    after the import, so the host refuses it; write such a file to a folder of your own;
  - `{"replace": "/abs/path", "temporary": true}` (`importFiles`): the same, and once the import
    has copied the replacement into the library and catalogued it, the host deletes it (after the
    `afterImport` hooks). Only in an import that copies, and only for a file in `tmpDir` or in a
    folder the plug-in may write, and never the file asked about or the one the import found;
    otherwise refused as above. A temporary replacement the import doesn't catalogue (a duplicate,
    a file that fails) is deleted when the import ends; one a later plug-in replaces, or one a
    later plug-in skips, is deleted at once (unless a later plug-in names it again);
  - `{"skip": true}`: the file is left out of the import (no later plug-in is asked);
    `library.import` reports the count in `skippedByPlugin`.

  A replacement that is gone by the time the last plug-in has answered (a later plug-in removed it,
  say) is passed over: the file the import found is imported. So is one that passed these checks
  but then fails to import (it can't be read as the photo it claims to be, its copy fails): the
  import logs it and imports the file it found instead, without asking the plug-ins again (with
  its sidecar and its companion JPEG, which a Move carries along with it); the import's warnings
  list the file (`replacementFailed`, shown in **Import Warnings…**), its `afterImport` photo has
  no `replacedFrom` but `replacementFailed` (the replacement's path), and a temporary replacement
  is deleted all the same.
  The XMP sidecar and the companion JPEG of a replaced file are the ones beside the file the import
  found, never beside the replacement (which may be in `tmpDir`): its metadata and settings are
  read from that sidecar, and a raw's JPEG companion is taken along with the replacement. The files are lent to the call for
  reading only: unlike an export hook's files, the hook can't rewrite them (`fs.writeText`,
  `fs.writeBegin`, `fs.copy` onto them fail). A trap, a time-out or any error keeps the file as it
  was: an import is never failed by its hooks. `program.start` works in this hook **when the
  import was started by the user** in the app (a menu item, a drop); on an unattended import (a
  watched folder, Auto Import, the camera roll, sync, the `library.import` command from the
  command line, MCP or the control channel, a plug-in's own `library.add` or `library.import`) it
  fails saying so, and the permission ask follows the usual rules
  ([Permissions](#permissions)): with nobody to ask on a worker, the call fails with "needs
  `programs`, not granted to this plug-in…". `program.run` never depends on who started the
  import. A program whose entry says `hooks: true` starts (or runs to its end with `program.run`)
  on any import, attended or not ([Programs](#programs)): a
  converter that must work for watched folders too declares it so, and the user allows that once.
  Long work after the import goes to the plug-in's job handler with `job.spawn`
  ([Queued work](#queued-work-jobspawn)). A plug-in's own imports never see either hook
  (`library.add` and `library.import` import with `pluginHooks: false`), so a plug-in that
  transcodes and replaces cannot be asked about its own result. A folder browsed in place (Local)
  is never asked about.

  **Where it runs:** the app's import (Auto Import and the camera roll too) prepares files on a
  worker, so the hook's catalog requests are relayed to the session's thread and answered there,
  as a `program.end` hook's are; in a session nobody answers for (a headless CLI or MCP run) they
  are refused at once, and every file imports as it is.

- **`afterImport`** (`hooks.afterImport: true`): called after each committed batch of an import
  (the app's imports commit in batches, so a large import may call it several times), on the
  session's thread, with `photos` (each photo as `photo.inspect` JSON, as the metadata hook's)
  and `source`. With `importFiles`, each photo the import read a file for carries
  `import: {from, replacedFrom?, replacementFailed?, sidecars, companion}`: `from` is the file
  the import read (in a copying import, the source it copied; a plug-in's replacement when there
  was one), `replacedFrom` the file the import found when a plug-in replaced it,
  `replacementFailed` a plug-in's replacement that failed to import (`from` was imported in its
  place; named only, not lent: a temporary one is gone by then), `sidecars` the XMP files
  the import took along (beside `replacedFrom` when there is one, else beside `from`),
  `companion` the companion JPEG it took along with a raw (or null). A photo
  brought back from Recently Deleted has no `import`. The photos' own files and the files `import`
  names are lent to the call for reading (a moved source is gone by then). Catalog writes work
  (`metadataWrite`); `program.start` does not (but for a program with `hooks: true`). Its result is reported in the import's output as
  `pluginResults: [{plugin, ok | error}]`; a failing plug-in never fails the import.

- **`library.remove {ids}`** (`libraryRemove`; `host::library_remove(ids)`) → `{removed,
  skipped}`: moves the photos to Recently Deleted, as the app's own delete does: one undo step
  ("Remove from Plug-in"), the files on disk are never touched, and the user's selection stays
  as it was. Ids already in Recently Deleted (or only browsed there) are skipped; an id the
  library doesn't know fails the call before anything changes. It writes to the catalog, so it
  is refused in a prepare step and in a job, like `library.add`.

- **`library.import {paths, mode?, album?}`** (`libraryImport`; `host::library_import(paths,
  mode, album)`) → `{imported, restored, duplicates: [{path, existing}], failed: [{path, error}]}`
  (photo ids as strings): imports files or folders (a folder with everything below it), unlike
  `library.add` without a photo to start from. `paths`: at most 1000 absolute paths, each one the
  plug-in may read (a granted or chosen folder, or a file lent to the call); `mode`: `add`
  (default, where they are), `copy` or `move` into the library's folder, as the Import dialog's
  modes are (to move, the plug-in must be able to write where the files are); `album`: a regular
  album the photos go in. Everything is checked before anything is imported. It is the user's
  own import otherwise (duplicates skipped, sidecars read, one undo step), with no plug-in's import
  hooks (`pluginHooks: false`), and the user's selection stays as it was. It writes to the
  catalog, so it is refused in a prepare step and in a job.

The `import-tools` example (below) does all of this.

## Pixels and crop

A plug-in can look at a photo and set its crop: find a film frame's picture area inside its
rebate, square up a scan, trim a border. The crop it sets is an ordinary one: one History step,
undone with Undo, and adjusted afterwards in the crop tool like any other. Two permissions, each
with a host feature of the same name (`"requires": ["pixels", "crop"]`):

- **`photo.pixels {photo, longEdge?}`** (`pixels`; `host::photo_pixels(photo, long_edge)`) →
  `{width, height, channels: 3, encoding: "srgb8", data}`: the photo as the crop tool shows it
  before cropping (orientation, flips, lens corrections and perspective applied; no crop, no
  straighten), downsized to a long edge of `longEdge` (default 1024, kept within 64..=1536, never
  larger than the photo), as 8-bit sRGB, `data` the interleaved RGB rows, top to bottom, as base64.
  The pixels are the decoded photo before tone and colour adjustments (a raw's are its linear
  values with the sRGB curve on top, so they may look dark): enough to find edges, not a render.
  It only reads, so a prepare step may call it.
- **`develop.setCrop {photo, rect, angle?}`** (`crop`; `host::set_crop(photo, rect, angle)`) →
  `{rect, angle}`: sets the crop as `crop.set` does. `rect` is `[x0, y0, x1, y1]`, normalized (0..1)
  in the frame `photo.pixels` gives, so a box found in those pixels is set as it is; `angle` is the
  straighten angle in degrees, clockwise (clamped to ±45°; left out, 0, whatever the photo was
  straightened by before). With an angle, `rect` is in that frame turned by `angle` about its
  centre: the frame `crop.set` reads, so a box found in the pixels after turning them level is set
  as found. The host fits the crop inside the photo (a straightened crop may come out smaller) and
  returns it as set; a rect smaller than the crop tool's smallest crop is refused. It writes, so
  prepare steps and jobs can't call it.

- **`photo.virtualCopy {photo, name?}`** (`virtualCopy`, with a host feature of the same name;
  `host::virtual_copy(photo, name)`) → `{photo}`: a virtual copy, as *Create Virtual Copy*
  makes one: a new catalog entry sharing the photo's file, with a copy of its settings and
  metadata, stacked right after it and added to the albums that hold it, named `name` (at most
  256 characters) or the next "Copy N". One History step; the user's selection stays as it was.
  A photo in Recently Deleted is refused. It writes, so prepare steps and jobs can't call it. With
  `develop.setCrop` it lets a plug-in split one capture into several photos: two half-frame
  exposures in one 35 mm scan, say, the original cropped to one and a copy to the other.

From a hook running on a worker (an export hook, `program.end`) all three are answered on the UI
thread, and from a job `photo.pixels` is, like the catalog reads. Each call loads the photo's
source at the smallest level that covers `longEdge` (the 512 px thumbnail level up to 520, the
preview level above), as the library grid and the loupe do.

## Files: `fsFiles`

The basic `fs` calls read and write whole files of at most 8 MiB. With `"fsFiles"` in `requires`
(host feature `fsFiles`), a plug-in can work with real files of any size: an archive copy of an
import, a converted raw, a folder tree. Every call is checked like the basic ones: paths absolute,
no `..`, symbolic links resolved so a link can't lead out of a root, reads below any granted root
(or a lent file or folder), writes below a writable root. Numbers must be whole numbers 0 or more;
anything else (negative, fractional, text) fails the call.

| Call | Needs | Returns |
|---|---|---|
| `fs.stat {path}` | readable | `{size, mtime, dir}` (`mtime` in seconds since 1970 UTC, null when unknown; `size` 0 for a folder), or `null` when nothing is there |
| `fs.read {path, offset?, length?}` | readable | `{data, size, eof}`: at most `length` bytes (default and most 8 MiB) from byte `offset` (default 0) as base64, the whole file's `size`, and whether this chunk reaches its end. Past the end: no data. |
| `fs.freeSpace {path}` | readable | bytes free for the user on the drive holding `path`, or `null` when the system can't tell |
| `fs.mkdir {path}` | writable root | `null`; makes the missing folders above it too. A file at `path` is an error. |
| `fs.rename {from, to, overwrite?}` | writable root, both | `null`; moves a file or folder. A file at `to` is replaced only with `overwrite: true`, a folder never; a granted folder itself can't be renamed, and a folder can't move into itself. Lent files can't be renamed. |
| `fs.writeBegin {path, overwrite?}` | writable (or a file lent read/write) | `{handle}`: starts writing `path` in pieces. The bytes go to a temp file beside it. Without `overwrite`, a file already at `path` is an error. |
| `fs.writeChunk {handle, base64}` | an open write | `{written}`: appends at most 8 MiB, the total so far. A failed chunk ends the write. |
| `fs.writeEnd {handle}` | an open write | `{size}`: the temp file is synced and renamed over `path` (checked again for `overwrite`), so `path` is never half-written. |
| `fs.copy {from, to, expectHash?, overwrite?}` | `from` readable, `to` writable (or lent read/write) | `{size}`: a verified copy made by the host, below |

**Chunked writes** live only as long as the call that opened them: at most 16 open at once, and
any write not ended when the call returns (a job's `{continue}` slice included) is dropped, its
temp file removed and `path` untouched. A write that ends normally is as safe as `fs.writeText`:
synced to disk, then put in place in one rename.

**`fs.copy`** copies a file of any size without passing its bytes through the plug-in. The copy
goes through the app's I/O scheduler with its own imports (a drive that stops responding fails the
copy instead of hanging it), is synced, then read back and checked: against `expectHash` when
given (a photo's `content_hash` from `photo.inspect`, 32 hex digits, so the copy is checked against
the photo as it was imported), else against the source byte for byte. Without `overwrite` (the default) a file already
at `to` fails the call and is never touched; with it, the copy is made beside `to` and renamed over
it only once verified. A failed copy leaves nothing at `to`. A symbolic link swapped in after the
paths were checked is never followed: the source is opened as the very file at `from`, and the
copy (or the temp file renamed over `to`) must land in `to`'s own folder before anything is written
or renamed. In a [job](#jobs-long-commands-with-progress) the time a copy takes does not count
against the call's wall-clock budget ([Limits](#limits)), so one call can copy a large raw or a
video; the copy shows its bytes on the job's row as it goes (`done` of the file's size, in bytes;
set the row's own progress again afterwards) and stops within a moment of a cancel, its partial
copy removed; the call then fails with "cancelled". Outside a job nothing can cancel it, so the
copy counts against the budget and stops when it runs out (the call fails, saying to make the
command a job). `fs.copy` is not available in the web build.

The SDK wraps each call: `host::stat`, `host::read`, `host::free_space`, `host::mkdir`,
`host::rename`, `host::write_begin` / `write_chunk` / `write_end` (and `host::write_large`, which
chunks a buffer for you), `host::copy`, and `host::list` for the basic `fs.list`.

### Converting to DNG: `convert.toDng`

With the host feature **`convert`**, a plug-in can have the app's own DNG converter (the one behind
Convert to DNG and an import's Copy as DNG) write a raw file as a lossless DNG:

- **`convert.toDng {path, out}`** → `{path, size}` (SDK `host::convert_to_dng(path, out)` → the
  size): `path` is a raw file the plug-in may read (a granted root, or a file or folder lent to the
  call, such as the file a `beforeImport` hook is asked about); `out` is a new file ending in
  `.dng` where it may write (a writable root, or a `beforeImport` hook's `tmpDir`), in a folder
  that exists. A file already at `out` is an error and is never touched.
- The DNG is checked before the call answers: it must decode to the same raw data as the file it
  was made from, and it is written beside `out`, synced, read back and only then given its name,
  so `out` is never half-written. A file that isn't a raw the app reads, or is cut short, is an
  error and leaves nothing behind. The raw is read as the very file at `path` (not through a link
  swapped in after the check), and `out`'s folder must still be the folder that was checked.
- No develop settings are embedded (the plug-in's file has none yet); the camera's colour is
  written as Convert to DNG writes it.
- The conversion waits for room under the app's memory budget (it needs several times the file's
  size), as an import's Copy as DNG does; on the session's thread (a command, an `afterImport`
  hook, the `library.import` command's `beforeImport`) it waits at most 3 seconds for that room,
  then fails saying the app is busy (queue the conversion with `job.spawn`, which waits its
  turn). It runs on the thread that made the call, so in a hook the import waits for it; in a [job](#jobs-long-commands-with-progress) its time doesn't count
  against the call's wall-clock budget ([Limits](#limits)), elsewhere it does. A conversion can't be
  stopped halfway. Not available in the web build.

## Network: `httpFiles`

The basic `http.request {url, method?, headers?, body? | bodyBase64?, contentType?}` sends at most
8 MiB and gives the answer back as text (bytes that aren't UTF-8 are replaced). With `"httpFiles"`
in `requires` (host feature `httpFiles`), a plug-in can upload and download real files, send
forms, read binary answers and their headers, and reach a home server with a self-signed
certificate. The URL's host must still be a granted `network` host (or one chosen in a `host`
setting), and every file is checked as the [`fs` calls](#files-fsfiles) check it.

| Parameter | What it does |
|---|---|
| `bodyFile: path` | sends that file as the body, streamed by the host (no size cap), `contentType` default `application/octet-stream`. A file the plug-in may read: below a root, or lent to the call (an exported file, the file a `beforeImport` hook is asked about). |
| `multipart: [parts]` | sends a `multipart/form-data` form, at most 64 parts: `{name, text}` (a field), `{name, file: path, filename?, contentType?}` (a file streamed by the host, sent under its own name unless `filename` says otherwise) or `{name, base64, filename?, contentType?}` (a file from memory). The text and base64 parts together are at most 8 MiB; names, file names and content types at most 256 characters each. |
| `saveTo: path, overwrite?` | streams a 2xx answer into that file (no size cap): written beside it, synced and put in place once whole, so `path` is never half-written. A file already there is replaced only with `overwrite: true`; the folder must exist. Any other status is not saved: its answer comes back in `body` as usual (the server's error message). Below a writable root, or in a folder lent read/write (a `beforeImport` hook's `tmpDir`). A request with `saveTo` counts as a write: a prepare step can't make one. |
| `responseBase64: true` | the answer comes back as `bodyBase64`, byte for byte, instead of `body` |
| `timeout: seconds` | how long the server may go without answering or moving data (connecting included), above 0 and at most 3600; default 30 (connecting: 10) |

Only one of `body`, `bodyBase64`, `bodyFile` and `multipart` may be given. The answer is
`{status, contentType, location, headers, body | bodyBase64}`, and with `saveTo` `{…, saved: the
path (null when nothing was saved), size}` instead of the body. `headers` is an object of the
response's headers: names in lower case, a repeated header's values joined by `, ` (`set-cookie`
by line breaks), at most 128. An inline answer is at most 8 MiB; larger ones go to a file with
`saveTo`. Everything is checked before anything is sent or written: a path outside the plug-in's
folders, a missing file, a `saveTo` file already there or a folder that doesn't exist, two bodies,
a bad `timeout` or `multipart` part fails the call, the server untouched.

**Time and cancel.** In a [job](#jobs-long-commands-with-progress) the time a request takes does
not count against the call's wall-clock budget ([Limits](#limits)), so one call can upload or
download a large file; the transfer shows its bytes on the job's row (`done` of the file's size, in
bytes; set the row's own progress again afterwards) and stops within a moment of a cancel, leaving
nothing at `saveTo`; the call then fails with "cancelled". Outside a job the transfer counts against
the budget and stops when it runs out.

**Server certificates.** HTTPS requests trust the public certificate authorities. A server whose
certificate none of them vouches for (a NAS or photo server at home with a self-signed
certificate) fails the request with the certificate's SHA-256 fingerprint, and the user is asked:

- From a command the user started, the prompt names the plug-in, the host and the fingerprint
  (*Trust the certificate of nas.local (SHA-256 AB:CD:…)*): *Allow* trusts that certificate for
  that host and runs the command again, as any permission ([Permissions](#permissions)); *Deny* is
  remembered and the request fails without asking.
- With nobody to ask (a hook, a job, the command line) the request fails, naming the fingerprint
  and saying the user is asked when a command they start meets it.

The trust is kept per plug-in and per host, in the plug-in's grant (`plugins.json`), as the
`certificate` permission `"<host> <fingerprint>"`; the Permissions tab lists each trusted
certificate with *Revoke*, and `plugin.revoke {id, group: "certificate", value?}` takes it back
(the plug-in is asked about it again). Only the user trusts a certificate: a manifest can't ask
for one, and a command's grant can't add one. A certificate the server changes (renewed,
replaced) is a new one, asked about again; one trusted for a host stays trusted while the plug-in
may reach that host. A certificate a public authority vouches for needs nothing. The same trust
covers an `ipps://` printer's certificate for the `print.*` calls ([Printing](#printing-print)).

The SDK wraps these: `host::http_request(params)` → `HttpResponse {status, content_type, location,
headers, body, saved, size}` for any parameters, `host::http_send_file`, `host::http_download`,
`host::http_get_bytes` and `host::http_form` with `form_text`, `form_file` and `form_bytes` parts.
Not available in the web build.

## SFTP: `sftp`

With `"sftp"` in `requires` (host feature `sftp`) and the server's host in the `sftp` permission,
a plug-in can put files on an SFTP server and fetch them back: an archive on a NAS, a gallery on a
web host, a print lab's drop folder. The host makes the connection (SSH with the app's own client,
pure Rust), checks the server's host key before anything is sent, streams files of any size, and
keeps one connection per server and login for the rest of the plug-in call.

Every call names its server in `server`, one of:

- **an upload server the user saved** in the app (the Web module's upload servers, or `web.saveServer`): its
  name, as a string (`"server": "Studio"`, names compare ignoring case). Its host, port, user,
  folder, pinned host key and login (the password or key passphrase in the keychain, or its key
  file) are the app's; the plug-in never sees them. Its host must be one of the plug-in's `sftp`
  hosts (when it isn't, the error doesn't say what it is), and the user must lend that server to
  the plug-in: the `savedServer` permission, by name, asked about like any permission when a
  command they started names it (*Log in to the saved upload server Studio with its saved
  password or key*, with a note that the plug-in can then read, change and delete what the account
  reaches); *Revoke* on the Permissions tab or `plugin.revoke {id, group: "savedServer", value?}`
  takes it back, and a manifest can't ask for one. Its login is read from the keychain only when a
  call logs in (never for `sftp.hostKey`). With a folder saved for it, every path stays inside
  that folder: a relative path starts there, an absolute one must be below it, and `..` is
  refused; without one the plug-in reaches what the account reaches.
- **`{host, port?, user, path?, passwordSecret? | keyFile?, passphraseSecret?}`**: `host` one of
  the plug-in's `sftp` hosts, `port` 1-65535 (default 22), `user` at most 256 characters, `path`
  the folder relative remote paths start from. The login is `passwordSecret`, the name of one of
  the plug-in's own [secrets](#secrets) holding the password, or `keyFile`, a private key file
  (OpenSSH or PEM, at most 64 KiB) the plug-in may read, with `passphraseSecret` naming the
  secret that holds its passphrase if it has one. Reading a secret this way needs the `secrets`
  permission; the value never comes back to the plug-in, and its log hides it.
  `sftp.hostKey` needs only `host` (and `port`).

| Call | Answer |
|---|---|
| `sftp.hostKey {server}` | `{host, port, fingerprint: "SHA256:…", trusted}`: the server's host key as OpenSSH prints it, without logging in; `trusted` when it is pinned for the saved server or trusted for this plug-in |
| `sftp.stat {server, path}` | `{size, mtime, dir}` (`mtime` in seconds since 1970, null when the server doesn't say), or null when nothing is there |
| `sftp.list {server, path}` | `[{name, dir, size, mtime}]`, sorted by name, without `.` and `..`, at most 10 000: a folder with more is cut short after the first 10 000 the server sends (its order, so not the first by name); a listing that takes longer than a minute fails |
| `sftp.mkdir {server, path, parents?}` | null; with `parents: true` each missing folder above it is made too, and a folder already there is fine (at most 64 deep) |
| `sftp.rename {server, from, to, overwrite?}` | null; a file at `to` is replaced only with `overwrite: true` (in one step where the server offers it, otherwise moved aside and deleted once `from` is in its place, so neither is lost), a folder never |
| `sftp.remove {server, path}` | null: deletes a file, or an empty folder; nothing there is an error |
| `sftp.upload {server, from, to, overwrite?}` | `{size}`: local file `from` (a readable root or a lent file) streamed to remote `to`. It goes to a temporary name beside `to` (`.<name>.part-…`) and is renamed once whole, so `to` never holds half a file; a failed or stopped upload removes the temporary file. Something already at `to` is replaced only with `overwrite: true`, as `sftp.rename` replaces it. When the whole upload can't be put at `to`, it is kept at its temporary name, which the error gives. |
| `sftp.download {server, from, to, overwrite?}` | `{size}`: remote file `from` streamed into local `to` (below a writable root, or in a folder lent read/write; its folder must exist), written beside it and put in place once whole; a file already at `to` is replaced only with `overwrite: true` |

Remote paths are the server's: absolute (`/srv/www/a.jpg`), or relative to `path` (a saved
server's folder) or else to the folder the login starts in. A remote path is 1-4096 bytes without
NUL or line breaks. `sftp.mkdir`, `sftp.rename`, `sftp.remove`, `sftp.upload` and
`sftp.download` count as writes: a prepare step can't make them. Everything the call can check
before connecting is checked first: a host the plug-in may not reach, a bad port or user, a
missing secret, a local path outside its folders, a `to` already there or a folder that doesn't
exist fails the call with nothing sent.

**Host keys.** The host logs in only when the server's host key is trusted. For a saved server
that is the key pinned for it in the app (confirmed in the Web module, or *Trust Upload Server
Host Key*, `web.trustServer`) and nothing else: any other key fails the call before the saved
login is sent, naming the server's fingerprint, and only the app's own command can trust it (the
user's login never goes to a key the app didn't pin, whatever the plug-in was trusted with). For
a login the plug-in gives, it is a key the user trusted for this plug-in. Any other key, unknown
or changed, fails the call before any credential is sent, naming the key's fingerprint (a changed
one names the trusted ones too), and the user is asked:

- From a command the user started, the prompt names the plug-in, the server and the fingerprint
  (*Trust the SSH host key of nas.local (SHA256:…)*), with a note to compare it with the one the
  server's administrator gives: *Allow* trusts that key for that host and port and runs the
  command again, as any permission ([Permissions](#permissions)); *Deny* is remembered and the call
  fails without asking.
- With nobody to ask (a hook, a job, the command line) the call fails, naming the fingerprint and
  saying the user is asked when a command they start meets it.

The trust is kept per plug-in in its grant (`plugins.json`), as the `hostKey` permission
`"<host>:<port> SHA256:<base64>"`; the Permissions tab lists each with *Revoke*, and
`plugin.revoke {id, group: "hostKey", value?}` takes it back. Only the user trusts a host key: a
manifest can't ask for one and a command's grant can't add one. One trusted for a host stays
trusted while the plug-in may reach that host over SFTP. A plug-in can show the key before it
needs it with `sftp.hostKey`.

**One connection per call.** The first call naming a server and login connects (at most 30
seconds to answer, 60 to log in); later `sftp.*` calls in the same plug-in call naming the same
server and login reuse it, and it closes when the plug-in call ends (or a job's slice, with
`{continue}`). A call keeps at most 4 connections; a fifth closes the oldest. A connection the
server dropped is made again on the next call.

**Time and cancel.** In a [job](#jobs-long-commands-with-progress) the time spent connecting and
transferring does not count against the call's wall-clock budget ([Limits](#limits)); an upload or
download shows its bytes on the job's row (`done` of the file's size, in bytes) and stops within a
moment of a cancel, leaving nothing behind at `to`; the call then fails with "cancelled". Outside
a job it counts against the budget, and a transfer stops when the budget runs out.

A build of the app without SFTP (the engine's `sftp` cargo feature off) still knows the calls:
each fails saying SFTP is not part of this build. Not available in the web build.

The SDK wraps these in `sftp`: `sftp::Server::saved(name)`, `Server::with_password(host, user,
secret)`, `Server::with_key(host, user, key_file, passphrase_secret)` and `Server::at(host)` (for
`host_key`), with `.port(p)` and `.path(folder)`; `sftp::host_key` → `HostKey`, `sftp::stat` /
`sftp::list` → `Entry {name, dir, size, mtime}`, `sftp::mkdir`, `sftp::rename(server, from, to,
overwrite)`, `sftp::remove`,
`sftp::upload` and `sftp::download` → the bytes moved.

## Printing: `print`

With `"print"` in `requires` (host feature `print`) and the `print` permission, a plug-in can
print a PDF or JPEG it made (a contact sheet, a proof, a label) on an IPP printer, with the app's
own IPP client (the one the Print module uses; pure Rust, no CUPS library): find the printers a
CUPS server shares, read what a printer offers, send the file with copies and the printer's own
options, and follow the job. The file goes to the printer as it is: the app doesn't render, scale
or colour-manage it (the Print module does that for its own prints).

| Call | Answer |
|---|---|
| `print.printers {server?}` | `[{name, uri, info}]`: the printers the CUPS server `server` (`host[:port]`, default `localhost:631`) shares, `uri` their `ipp://` address |
| `print.info {printer}` | `{name, state: idle\|processing\|stopped\|unknown, stateCode, formats: [MIME types], media: [{name, width, height, margins: [top, right, bottom, left]}] (points), mediaDefault, options: {mediaTypes, mediaTypeDefault, mediaSources, mediaSourceDefault, qualities, qualityDefault, sides, sidesDefault}}` |
| `print.send {printer, file, format?, copies?, name?, options?}` | `{job, format, copies, size, warnings}`: `file` (a readable root or a lent file, at most 256 MiB) sent as a `pdf` or `jpeg` (`format`; left out, the file's `.pdf` / `.jpg` / `.jpeg` extension says), and it must start as one (`%PDF-`, or a JPEG's start marker). `copies` 1-999 (default 1); `name` (1-256 characters, default the file's name) is what the printer's queue shows. `options`: `{mediaType?, mediaSource?, printQuality?: 3\|4\|5\|draft\|normal\|high, sides?}`, the printer's own keywords as `print.info` lists them. `job` is the printer's job number |
| `print.status {printer, job}` | `{job, state: pending\|held\|processing\|stopped\|canceled\|aborted\|completed, stateCode, final, reasons, message}` |

`printer` is the printer's address: `ipp://host[:port]/path` (port 631 when left out), `ipps://`
for IPP over TLS, or `http://` / `https://` as some printers give it; at most 1024 characters, no
spaces or user name. Before `print.send` sends anything, the host asks the printer what it takes:
a format it says it doesn't take fails the call, and an option it doesn't offer is left to its
default with a line in `warnings`; a printer that can't be asked is sent the file anyway, with a
warning. The job is sent as the person logged in to the computer, as the Print module sends it.
`print.send` counts as a write: a prepare step can't print. Each job sent is noted in the
plug-in's log.

**Which printers.** A printer is reached when it is on the local network at the IPP port 631:
`localhost`, a name ending in `.local`, `.home.arpa` or `.lan`, or a loopback, private or
link-local address written the usual way (`127.0.0.1`, `10.x`, `172.16-31.x`, `192.168.x`,
`169.254.x`, `::1`, `fc00::/7`, `fe80::/10`). A name without dots is not (the computer's search
domains may send it anywhere; use the printer's address or its `.local` name), nor is an address
written as a number (`0x7f000001`). A printer anywhere else, or on another port, must be on one of
the plug-in's `network` hosts: without that, a plug-in that may read your files could send them
anywhere as "print jobs", or to other services on your network. The same goes for the `server`
of `print.printers`. The address's host part runs to the first `/` and holds only letters,
digits, `-`, `.`, `:` and an IPv6 address's brackets, so the host checked is the host the printer
client contacts.

**Printer certificates.** Most printers that speak `ipps://` make their own certificate. It is
trusted when a public authority vouches for it, when the app trusts it (the Print module's
*Trust Certificate*, or its setting to trust printer certificates on first use), or when the user
trusted it for this plug-in. Any other certificate fails the call before anything is sent, naming
its SHA-256 fingerprint (compare it with the one on the printer's status page), and the user is
asked as for a server certificate ([Network](#network-httpfiles)): from a command they started
the prompt reads *Trust the certificate of <printer> (SHA-256 …)*; *Allow* trusts it for this
plug-in (the `certificate` permission `"<host> <fingerprint>"`, listed on the Permissions tab with
*Revoke*) and runs the command again; with nobody to ask, the error says how to trust it. A
certificate trusted for a plug-in is used for its own calls only, never added to the app's list.
A printer reached by its IPv6 address is trusted the same way (`"fe80::1 <fingerprint>"`).

In a [job](#jobs-long-commands-with-progress) the time spent with the printer does not count
against the call's wall-clock budget ([Limits](#limits)); elsewhere it does (each request to the
printer waits at most 30 seconds). Printers named by their Windows system name (the print
spooler) are not reachable this way: give the printer's `ipp://` address. Not available in the web
build.

The SDK wraps these in `print`: `print::printers(server)` → `Printer {name, uri, info}`,
`print::info(printer)` (the JSON above), `print::send(printer, file, Format::Pdf | Format::Jpeg,
copies, name, &Options {media_type, media_source, print_quality, sides})` → `Sent {job,
warnings}`, and `print::status(printer, job)` → `JobStatus {state, finished, reasons, message}`.

## Limits

Each call runs in a fresh instance. It has an instruction budget, a wall-clock budget (time spent
in host requests counts, except inside a job's `fs.copy`, `program.run`, `convert.toDng`,
`http.request` transfers, `sftp.*` and `print.*` calls), a memory cap of 256 MiB by default, a recursion cap, a 16 MiB cap on
each message, and at most 10 000 host calls. A module that breaks any of these, traps, or returns
bad JSON fails with an error and is logged; the app keeps running. A module can have no imports
other than the three below (no WASI).

## Compatibility: `requires` and `version`

The ABI version (below) only changes for a breaking change. Everything added to it since is
named, and a plug-in lists the names it uses in **`requires`**, so a version of the app that lacks
one refuses it clearly instead of failing in confusing ways (a permission that never appears, a
hook that's never called, a host call that fails as an unknown method).

- **The host's list** is `lcc_plugins::HOST_FEATURES`, and `plugin.list` returns it as
  `host: {abi, features}`. Everything the host had when `requires` arrived is the baseline and
  has no name. Names so far: `programs` ([Programs](#programs)), `settings` ([below](#settings-remembered-values-and-prepare-steps)), `libraryAdd` ([Adding files to the library](#adding-files-to-the-library)), `jobs` ([Jobs](#jobs-long-commands-with-progress)), `pixels`, `crop` and `virtualCopy` ([Pixels and crop](#pixels-and-crop)), `pictures` (`icon` and `header`) and `about` (`homepage`, `repository`, `changelog`, `license`; both in [What a plug-in can add](#what-a-plug-in-can-add)), `updates` (`updateUrl`, [Updates](#updates)), `quickActions` (`quickAction` on a command, [Quick actions](#quick-actions)), `publishServices` (`comments` on `publish`, the `publish.comments` hook, and the `account` and `collection` every publish request carries, [Publish services](#publish-services)), `libraryRemove` (the `library.remove` host call, [Import hooks](#import-hooks)), `beforeImport` (the hook; on an attended import its `program.start` works) and `afterImport` (the hook after each imported batch; both [Import hooks](#import-hooks)), `importFiles` (`tmpDir`, `mode`, `attended`, `original` and `previous` in `beforeImport`, temporary replacements, every plug-in asked in turn, and `import` on each `afterImport` photo) and `libraryImport` (the `library.import` host call; both [Import hooks](#import-hooks)), `fsFiles` (`fs.stat`, `fs.read`, `fs.freeSpace`, `fs.mkdir`, `fs.rename`, chunked writes and `fs.copy`, [Files](#files-fsfiles)), `folderSettings` (`folder` and `host` settings, granted while chosen) and `secrets` (`secret` settings, the `secrets` permission and the `secrets.*` calls; both in [Folder, host and secret settings](#folder-host-and-secret-settings)), `jobSpawn` (`hooks.job` and the `job.spawn` host call, [Queued work](#queued-work-jobspawn)), `programRun` (`hooks` on a program entry and the `program.run` host call, [Programs](#programs)), `convert` (the `convert.toDng` host call, [Converting to DNG](#converting-to-dng-converttodng)), `httpFiles` (`bodyFile`, `multipart`, `saveTo`, `responseBase64`, response `headers`, `timeout` and trusted server certificates on `http.request`, [Network](#network-httpfiles)), `sftp` (the `sftp` permission, trusted host keys and the `sftp.*` host calls, [SFTP](#sftp-sftp)) and `print` (the `print` permission, trusted printer certificates and the `print.*` host calls, [Printing](#printing-print)), `publishBatch` (`batch` on `publish`, the `publish.begin` and `publish.end` hooks and the run's `context`, [Whole runs](#whole-runs-publishbatch)), and `watch` (`hooks.watch`, the `watch` hook and the `watch.start` / `watch.stop` / `watch.list` host calls) and `timers` (`hooks.timer`, the `timer` hook and the `timer.start` / `timer.stop` host calls; both [Background work](#background-work-watch-and-timers)). Every manifest field, permission group or host call added
  from then on gets a name there in the change that adds it, and its documentation here says
  which name to require.
- **Names** are `[A-Za-z0-9._-]{1,64}`, at most 64, none repeated; anything else is a manifest
  error. A name is a minimum, never a maximum.
- **Installing** a plug-in that requires a name the host doesn't know is refused, naming each
  missing feature ("needs `cache`, which this version of the app doesn't have"), and nothing is
  written. `plugin.inspectFile` lists them as `missing`, and the install dialog shows them with
  no Install button.
- **An installed plug-in** that requires a name the host no longer knows (the app was
  downgraded) doesn't load: `plugin.list` lists it under `failed` with `missing`. Its entry in
  `plugins.json` (enabled state and grant) and its data are kept, so it loads as before once the
  app is updated again.
- **Removing** a plug-in that didn't load (it needs missing features, or its module can't be read)
  works like any other: each `failed` row gives its `id`, `plugin.uninstall {id}` deletes its
  module, its `plugins.json` entry and its data (`keepData: true` keeps its data and settings), and the Plug-in Manager lists it with a
  didn't-load mark (under Pixel Filters for a filter module) and a page that says why, with a
  Remove button.
- Versions of the app from before `requires` ignore it, like any field they don't know: the check
  protects from this version on.

**`version`** is required and is semver: `MAJOR.MINOR.PATCH`, optionally with a pre-release
(`2.0.0-beta.1`) and build metadata (`+build.7`). Installing refuses a missing or invalid one
(`plugin.inspectFile` gives the reason as `versionError`). A module installed before this rule
without a valid version still loads, and its log says so.

**Downgrades** need confirming. Versions compare by semver precedence: a pre-release comes before
its release, and build metadata is ignored. Installing a lower version than the installed one is
refused unless `plugin.install` gets `allowDowngrade: true`; `plugin.inspectFile` says
`downgrade: true`, and the install dialog shows both versions and an *Install Older Version*
button. The older version keeps the grant, cut back to what it asks for, and its log says
"downgraded from X to Y". The same version again is a repair and installs without asking.

**Going back.** An update with other code keeps the version it replaces, its module and its
settings as they were before the update, in `previous/<id>.wasm` and `previous/<id>.json` (one
level deep; nothing loads from that folder). `plugin.list` gives that version as
`previousVersion`, the plug-in's page offers *Go Back to Version X*, and `plugin.rollback {id}`
does the same. Going back restores the module and the settings, keeps the grant cut back to what
that version asks for, and logs "rolled back from Y to X". Programs the user granted stay when
the user goes back from the page; the command drops them, since that version's code is different
(as for an install). A job running meanwhile keeps its permissions, as through an update. When the
old module or its settings can't be staged and written, nothing changes and the error says why;
if only putting the staged settings in place fails afterwards, the old version runs with the
current settings, and its log says so.

**Unknown manifest fields** are ignored, but not silently: `plugin.inspectFile` lists them by path
(`commands[2].lable`) as `unknownFields`, the install dialog shows them, and installing writes
them to the plug-in's log (a pixel filter's to the app's log). The install still goes ahead.

**One id, one module.** A plug-in and a pixel filter can't share an id: installing one whose id a
module of the other kind has is refused (`plugin.inspectFile` gives why as `conflict`). Of the
modules in the folder with one id, the first by file name that loads is the one used (a module
that needs features this version lacks doesn't hold its id, and keeps that error); each other one
is listed under `failed` ("another module has this id"), and `plugin.uninstall {file}` deletes
only that file. Removing a plug-in by its id is refused while a pixel filter module that didn't
load sits at `<id>.wasm` (the file removing the plug-in would delete): remove that module first,
by its file or its row in the Plug-in Manager. Likewise installing a plug-in is refused while a
pixel filter module sits at its `<id>.wasm`, or a module with another plug-in id does (the error names
the file; nothing is written over it). When a pixel filter and a plug-in that didn't load share an
id, `plugin.uninstall {id}` removes neither and names both files: remove one by its `file` (a pixel
filter's module file works too).
Plug-ins load from the first 256 modules in the folder by file name, pixel filters' modules
counted too, and pixel filters from the first 1,000; `plugin.list` gives how many modules neither
loaded as `skipped` (counted only, not listed one by one), and the Plug-in Manager says so.

Pixel filters (below) have their own manifest, shared with PhotoCraft: `requires` and the semver
rule don't apply to them. Installing an older filter needs confirming as above (versions that
aren't semver compare as dotted numbers, `1.9` before `1.10`), and a filter keeps no version to go
back to.

## The ABI

All messages are UTF-8 JSON. An `i64` result packs `len << 32 | ptr`, pointing into the module's
memory.

Exports: `memory`, `lcc_abi_version() -> i32` (returns 1), `lcc_manifest() -> i64`,
`lcc_alloc(len: i32) -> i32`, `lcc_handle(ptr: i32, len: i32) -> i64`. `lcc_handle` replies
`{"ok": value}` or `{"error": "message"}`.

Imports (module `host`):

- `call(ptr, len) -> i32`: sends `{"method", "params"}` and returns the length of the reply,
  which is `{"ok": value}` or `{"error": "message"}`;
- `response(ptr)`: copies that reply into a buffer of that length;
- `log(ptr, len)`: adds one line to the plug-in's log, shown in the Plug-in Manager.

A module may also carry its manifest in a custom section named `photo-plugin.manifest`: the exact
bytes `lcc_manifest` returns, written by the SDK's stamp tool so a tool can read what a plug-in is
and asks for without running it (Stamping your plug-in, below). The section is optional and only a
copy: `lcc_manifest` stays the authority, a module without the section (absent means it wasn't
stamped) works as before, and the ABI version doesn't change. When a module has the section, the
app checks it against `lcc_manifest` every time it loads the plug-in (install, update, start-up)
and refuses a module whose section differs, naming the fields that do; so an installed plug-in's
section is always true, and only then.

## Writing one in Rust

The guest SDK is `sdk/plugin` (`lcc-plugin-sdk`). Twelve examples, each a complete plug-in:

| Example | Shows |
|---|---|
| `sdk/examples/catalog-tools` | every hook in one place: a menu command with a dialog, the plug-in's own namespace, a metadata provider, an export hook and a publish service |
| `sdk/examples/batch-metadata` | a small useful tool (`catalog` + `metadataWrite`): *Title / Caption from Template…* fills the title or caption of the selected photos from a template with tokens (`{name}`, `{file}`, `{date}`, `{year}`, `{camera}`, `{n}` with a start number); *Add Keywords…* adds comma-separated keywords. Every write goes through `metadata.setStandard` |
| `sdk/examples/export-tools` | **export hooks**: a post-process hook that reads each exported file (binary, `host::read_bytes`) and records its CRC-32; an **export destination** "WebDAV Upload" that `PUT`s the files to a server (`host::http_bytes`, basic auth, a dry-run switch) |
| `sdk/examples/publish-folder` | a **publish service** "Local Gallery" (`requires: ["settings", "fsFiles", "folderSettings", "publishBatch"]`): copies each rendered photo (`fs.copy`, any size) into the gallery folder the user chooses on its Settings tab, replaces on re-publish and deletes on removal; told about whole runs, it checks the folder once in `publish.begin` (a run with none chosen fails before anything is sent), passes it to the run's calls in the `context`, and writes its `index.json` once per run in `publish.end`, answering the index's address |
| `sdk/examples/program-tools` | **programs and adding files** (`requires: ["programs", "libraryAdd"]`): *Send to Converter* writes the selected photos' ids and originals, and the album it was started from, into the run's folder and starts a granted program on that list (`host::program_start`); its **`program.end`** hook reads the program's `result.txt` and adds each result to the library, stacked on its photo and in that album (`host::library_add`), or logs the exit code when the program failed |
| `sdk/examples/import-tools` | **the import hooks** (`requires: ["beforeImport", "afterImport", "libraryRemove", "settings"]`): *beforeImport* replaces a file with a twin of another extension (the host checks the twin) or skips it, by the rule its settings set; *afterImport* tags each imported photo with its import date in the plug-in's namespace; *Remove from Library…* moves the selection to Recently Deleted with `library.remove` |
| `sdk/examples/keyword-picker` | **settings, remembered values and a prepare step** (`requires: ["settings"]`): *Apply Keyword…* adds (or, with a switch that is never remembered, removes) one keyword on the selected photos, picked from the keywords in use. Its prepare step offers the keywords used on at least *n* photos (a setting), most used first or A to Z (another), runs at once when only one qualifies and explains when none does |
| `sdk/examples/job-tools` | **a job** (`requires: ["jobs"]`): *Check Photos* works through the selected photos ten per call on a worker, reads each from the catalog, counts it done or failed (`job::item_done`, `job::item_failed`), shows the photo it is on (`job::detail`) and its progress, goes on with `job::continue_with(next)`, and stops cleanly when the row's ✕ is clicked (`job::cancelled`) |
| `sdk/examples/archive-tools` | **large files, folder and host settings, secrets** (`requires: ["settings", "fsFiles", "folderSettings", "secrets"]`): its manifest names no folder or server; the user picks a photos folder, an archive folder, a server and an API token on its Settings tab. *Copy to Archive* checks the free space (`host::free_space`), makes year folders (`host::mkdir`), skips what is archived at the same size (`host::stat`), copies each original with `host::copy` checked against the photo's `content_hash`, keeps the previous index (`host::rename`) and writes the new one in pieces (`host::write_begin` / `write_chunk` / `write_end`); *Verify Archive* reads the index back in 64 KiB ranges (`host::read`) and checks each file; *Server Status* reads the token (`host::secret`) and keeps a session of its own (`host::secret_set`), which its log shows as `[secret]`; *Forget Session* deletes it (`host::secret_delete`) |
| `sdk/examples/convert-tools` | **converting on import, queued work, `library.import`** (`requires: ["settings", "programs", "beforeImport", "afterImport", "importFiles", "fsFiles", "folderSettings", "convert", "programRun", "jobSpawn", "libraryImport"]`): its *beforeImport* converts each raw whose extension its settings list into the import's scratch folder (`req.tmp_dir()`), with the app's converter (`host::convert_to_dng`) or with a program declared with `"hooks": true` run to its end (`host::program_run`, its result copied out of the run's folder with `host::copy`), and replies `replace_with(dng, true)`; an import that adds files where they are (`req.import_mode()`) and any failure keep the original. Its *afterImport* finds the converted photos (`imported_from(photo)` with `replaced_from`) and queues them for its job handler (`job::spawn`), which records each one's original in a read-only field, ten per call (`job::continue_with`); *Import Inbox…* imports the folder chosen in its settings with `host::library_import` |
| `sdk/examples/transfer-tools` | **files over HTTP, SFTP and printing** (`requires: ["settings", "jobs", "fsFiles", "folderSettings", "secrets", "httpFiles", "sftp", "print"]`): its manifest names no web server; the user allows one in a `host` setting and picks a photos folder and a downloads folder. *Send to Server* sends the selected originals as a form (`host::http_form` with `form_file`, `form_text` and `form_bytes` parts) or as the body of a `PUT` (`host::http_send_file`), streamed by the host, and logs each answer's `Location` header; *Fetch from Server…* downloads a file into the downloads folder (`host::http_download`; an error answer is reported, nothing saved); *Server Status* asks with a 5-second `timeout` and reads the answer as bytes (`host::http_request`). *Check SFTP Server* shows the host key (`sftp::host_key`) and logs in (`sftp::stat`), so the user is asked to trust the key from a command they started; *Back Up over SFTP*, a job, makes the remote folder (`sftp::mkdir` with parents), skips files there at the same size and uploads the rest (`sftp::upload`), ten per call, then lists the folder (`sftp::list`); *Restore from SFTP…* downloads one back (`sftp::download`). The SFTP login is a saved upload server (`Server::saved`) or a host on the local network with the password in a `secret` setting (`Server::with_password`). *List Printers* lists a CUPS server's printers (`print::printers`); *Print Selected JPEGs* checks what the printer takes (`print::info`), sends each JPEG original with copies and quality (`print::send`) and reports each job's state (`print::status`) |
| `sdk/examples/watch-tools` | **background work** (`requires: ["settings", "fsFiles", "folderSettings", "watch", "timers"]`): the user picks an inbox and a report folder on its Settings tab, with file patterns, *Look in subfolders* and a report interval. *Watch Inbox* starts watching the inbox (`background::watch`); its **`watch`** hook reads each new file's first bytes (`host::read`, the files are lent) to tell a raw from a JPEG or HEIF and notes it in `inbox-pending.tsv`. *Start Inbox Report* starts a timer (`background::timer`) whose **`timer`** hook folds the notes into `inbox-report.txt` ("Report 3: 4 files, 96.1 MB (raw 3, jpeg 1)") and clears them. *Background Status* lists what runs (`background::list`); *Stop Watching* stops both (`background::stop_watch`, `stop_timer`) |
| `sdk/examples/custom-fields` | **custom metadata fields** Client / Job / Usage (editable in the Metadata panel) and Delivered (read-only), a *Set Job Fields…* command for the selection, an export hook that marks exported photos delivered, and a metadata provider that suggests the client as a keyword |

```sh
rustup target add wasm32-unknown-unknown
cd sdk/examples/catalog-tools
cargo build --release --target wasm32-unknown-unknown
# install target/wasm32-unknown-unknown/release/catalog_tools.wasm:
#   File ▸ Plug-ins ▸ Plug-in Manager…, or  chromaforge-cli commands plugin.install '{"path": "…"}'
```

`lcc-plugins`' test suite (`crates/plugins/tests/example.rs`) builds every example to wasm32 and
runs each hook and command of them. Without the wasm32 target installed, those tests are skipped.

## Guide for plug-in authors

### 1. Start a crate

A plug-in is a `cdylib` of its own (outside the app's workspace) that depends on the SDK:

```toml
[package]
name = "hello"
edition = "2024"

[workspace]

[lib]
crate-type = ["cdylib", "rlib"]   # rlib: unit tests of your logic run natively

[dependencies]
lcc-plugin-sdk = { path = "…/sdk/plugin" }   # or a git dependency on this repository

[profile.release]
opt-level = "s"
panic = "abort"
lto = true
strip = true
```

### 2. Declare a manifest and handle requests

```rust
use lcc_plugin_sdk::{export_plugin, host, Request};
use lcc_plugin_sdk::serde_json::{json, Value};

const MANIFEST: &str = r#"{"id": "org.example.hello", "name": "Hello", "version": "1.0.0",
  "permissions": {"catalog": true}, "commands": [{"id": "count", "label": "Count Photos"}]}"#;

fn handle(req: &Request) -> Result<Value, String> {
    match req.hook() {
        "command" => {
            let stats = host::call("catalog.stats", json!({}))?;
            Ok(json!({"message": format!("{} photos", stats["photos"])}))
        }
        other => Err(format!("unsupported hook {other}")),
    }
}
export_plugin!(MANIFEST, handle);
```

`export_plugin!` exports the ABI; `handle` gets every request. `export_plugin!(package: MANIFEST,
handle)` also fills `version`, `description`, `author`, `homepage`, `repository` and `license`
from the crate's own `Cargo.toml` wherever the manifest JSON leaves them out (`author` joins
`authors` with ", "; a field `Cargo.toml` doesn't set stays out), so the plug-in's version can't
drift from its crate's. It reads them when the plug-in is compiled (`lcc_plugin_sdk::package!()`);
`lcc_plugin_sdk::with_package(json, &package)` does the same for a manifest built another way. The
examples use it. Reply with `Ok(value)` or
`Err(message)`: an error is shown to the user and written to the plug-in's log. A `message` in a
command's or destination's reply is shown as a notice.

The manifest fields:

| Field | Meaning |
|---|---|
| `id` | stable, `[A-Za-z0-9._-]{1,64}`, reverse-DNS style; an install with the same id is an update |
| `version` | required, semver `MAJOR.MINOR.PATCH` (see [Compatibility](#compatibility-requires-and-version)) |
| `requires` | `[names]`: the host features the plug-in uses beyond the baseline (see [Compatibility](#compatibility-requires-and-version)) |
| `name`, `description`, `author` | shown in the Plug-in Manager |
| `homepage`, `repository`, `changelog`, `license` | optional, shown on the About tab: `https://` links and the licence as text (see [Where it comes from](#what-a-plug-in-can-add)); host feature `about` |
| `updateUrl` | optional `https://` link to the plug-in's update feed ([Updates](#updates)); another value is dropped and named in `dropped`; host feature `updates` |
| `icon`, `header` | optional SVG pictures (see [Its own pictures](#what-a-plug-in-can-add)); host feature `pictures` |
| `permissions` | what the plug-in asks for (see [Permissions](#permissions)); ask for as little as possible |
| `commands` | `[{id, label, menu?, dialog?, prepare?, job?, quickAction?}]`, File ▸ Plug-ins ▸ `name` ▸ `menu` ▸ `label`; dialog fields may say `remember: false`; `quickAction: true` adds a quick settings bar button ([Quick actions](#quick-actions)) |
| `settings` | `[{key, label, type, …, prepare?}]`, at most 32; needs `requires: ["settings"]` |
| `hooks` | `{export?: true, metadata?: true, beforeImport?: true, afterImport?: true, job?: true}` (`job`: the handler for queued work, needs `requires: ["jobSpawn"]`, [Queued work](#queued-work-jobspawn)) |
| `publish` | `{id, name, comments?, batch?}`: one publish service; `comments: true` needs `requires: ["publishServices"]` ([Publish services](#publish-services)), `batch: true` needs `requires: ["publishBatch"]` ([Whole runs](#whole-runs-publishbatch)) |
| `exportDestinations` | `[{id, name, dialog?}]`, at most 16 |
| `metadataFields` | `[{key, label, type, …, readOnly?}]`, at most 32; `type` and its options as for dialog fields |

### 3. Requests by hook

| `req.hook()` | Fields (`req.get(…)`, helpers) | Reply |
|---|---|---|
| `command` | `req.command()`, `req.arg(key)`, `req.selection()` (photo ids as strings), `req.source()`; a job also `req.state()` | anything; `message` is shown; a job may reply `job::continue_with(state)` |
| `command.prepare` | `req.command()`, `req.selection()`, `req.source()` | exactly one of `{dialog: {<key>: {options?, default?}}}`, `{run: args}`, `{message}`; host calls may only read |
| `settings.prepare` | | `{fields: {<key>: {options?, default?}}}`, for fields with `prepare: true`; host calls may only read |
| `export` | `req.files()` → `(path, photo)` of the written files | anything |
| `export.destination` | `req.destination()`, `req.arg(key)`, `req.files()` | anything; `message` is shown |
| `metadata` | `photos`: `photo.inspect` JSON | `{suggestions: [{photo, fields?, keywords?}]}` |
| `beforeImport` | `req.path()`, `req.size()`, `req.source()`; with `importFiles` `req.import_mode()`, `req.attended()`, `req.tmp_dir()`, `req.original()`, `req.previous()` | exactly one of `{}` (import as is), `{"replace": "/abs/path"}` (`replace_with(path, temporary)`), `{"skip": true}`; a failure keeps the file |
| `afterImport` | `req.imported()` → photos (`photo.inspect` JSON), `req.source()`; `imported_from(photo)` → `ImportOrigin {from, replaced_from, replacement_failed, sidecars, companion}` (`importFiles`) | anything; `message` is shown |
| `publish.upload` | `item: {path, photo, title, caption, keywords, remoteId?}`; with `batch: true` `req.context()` | `{remoteId, url?}`; the same `remoteId` comes back on a re-publish and on removal |
| `publish.delete` | `remoteId`; with `batch: true` `req.context()` | anything |
| `publish.comments` | `remoteId` (only with `comments: true`) | `{comments: [{author, text, date?}]}` |
| `publish.begin` | `req.run_counts()` → `RunCounts {new, update, remove}` (only with `batch: true`, `publishBatch`) | `{}` or `publish_begun(context)` → `{context}`; a failure fails every photo of the run |
| `publish.end` | `req.run_results()` → `[RunResult {photo, remote_id, removed, error}]`, `req.cancelled()`, `req.truncated()` (the results were cut at 10,000), `req.context()` (only with `batch: true`) | `{}` or `publish_ended(Some(url))` → `{url}`; a failure is a warning, the photos stay published |
| `program.end` | `req.run()`, `req.program()`, `req.status()` (`exited`, `cancelled`, `failed`), `req.code()` (the exit code, when known), `req.tmp_dir()` (readable during the call) | anything; failures go to the log |
| `job` | `req.label()`, `req.state()` (`jobSpawn`, [Queued work](#queued-work-jobspawn)) | as a job's: anything (`message` is shown), or `job::continue_with(state)` |
| `watch` | `req.watch_id()`, `req.path()` (the watched folder), `req.watched_files()` → `[WatchedFile {path, size}]` (lent for reading; `watch`, [Background work](#background-work-watch-and-timers)) | anything; failures go to the log |
| `timer` | `req.timer_id()`, `everySeconds` (`timers`) | anything; failures go to the log |

### 4. Call the host

| SDK | Host method | Needs |
|---|---|---|
| `host::call(method, params)` | any of the below | |
| `host::query(params)` | `catalog.query` (also `photo.inspect`, `catalog.stats`, `keyword.list` via `call`) | `catalog` |
| `host::call("metadata.setStandard", {ids, title?, caption?, keywords?, addKeywords?, …})` | writes standard fields | `metadataWrite` |
| `host::library_add(path, from, stack, album)` | `library.add {path, from, stack?, album?}` → `{photo, added, reloaded}` | `libraryAdd` |
| `host::library_remove(ids)` | `library.remove {ids}` → `{removed, skipped}` | `libraryRemove` |
| `host::library_import(paths, mode, album)` | `library.import {paths, mode?, album?}` → `{imported, restored, duplicates, failed}` | `"libraryImport"` in `requires`; `libraryImport` |
| `host::photo_pixels(photo, long_edge)` → `Pixels {width, height, rgb}` | `photo.pixels {photo, longEdge?}` | `pixels` |
| `host::set_crop(photo, rect, angle)` | `develop.setCrop {photo, rect, angle?}` → `{rect, angle}` | `crop` |
| `host::virtual_copy(photo, name)` → the copy's id | `photo.virtualCopy {photo, name?}` → `{photo}` | `virtualCopy` |
| `host::ns_get(photo)`, `host::ns_set(photo, key, value)` | `ns.get`, `ns.set`, `ns.photos` | nothing (own namespace; also holds `metadataFields` values) |
| `host::read_text`, `host::write_text`, `host::read_bytes`, `host::write_bytes`, `host::remove`, `host::exists`, `host::list` | `fs.*` | an `fs` root (or a lent file) |
| `host::stat`, `host::read`, `host::free_space`, `host::mkdir`, `host::rename`, `host::write_begin`, `host::write_chunk`, `host::write_end`, `host::write_large`, `host::copy` | `fs.stat`, `fs.read`, `fs.freeSpace`, `fs.mkdir`, `fs.rename`, `fs.writeBegin`/`Chunk`/`End`, `fs.copy` ([Files](#files-fsfiles)) | `"fsFiles"` in `requires`; an `fs` root (or a lent file) |
| `host::http(method, url, headers, body)`, `host::http_bytes(…)` | `http.request` → `{status, contentType, location, body}` | the URL's host in `network` |
| `host::http_request(params)` → `HttpResponse`, `host::http_send_file`, `host::http_download`, `host::http_get_bytes`, `host::http_form` (`form_text`, `form_file`, `form_bytes`) | `http.request` with `bodyFile`, `saveTo`, `responseBase64`, `multipart`, `timeout` → `{…, headers, bodyBase64?, saved?, size?}` ([Network](#network-httpfiles)) | `"httpFiles"` in `requires`; the URL's host in `network`; files as the `fs` calls |
| `sftp::host_key`, `sftp::stat`, `sftp::list`, `sftp::mkdir`, `sftp::rename`, `sftp::remove`, `sftp::upload`, `sftp::download` with a `sftp::Server` (`saved`, `with_password`, `with_key`, `at`) | `sftp.hostKey`, `sftp.stat`, `sftp.list`, `sftp.mkdir`, `sftp.rename`, `sftp.remove`, `sftp.upload`, `sftp.download` ([SFTP](#sftp-sftp)) | `"sftp"` in `requires`; the server's host in `sftp`; its host key trusted; a secret login needs `secrets`; local files as the `fs` calls |
| `print::printers`, `print::info`, `print::send` (`Format`, `Options`), `print::status` | `print.printers`, `print.info`, `print.send`, `print.status` ([Printing](#printing-print)) | `"print"` in `requires`; `print`; a printer on the local network or a `network` host; the file as the `fs` calls |
| `host::program_list()` | `program.list` | nothing |
| `host::program_start(program, args, files, bundle_id)` | `program.start` → `{run, tmpDir}` | the program in `programs` (granted by the user) |
| `host::program_run(program, args, files, bundle_id)` | `program.run` → `{code, tmpDir}` ([Programs](#programs)) | `"programRun"` in `requires`; the program in `programs` (from a hook or a job: with `hooks: true`) |
| `host::convert_to_dng(path, out)` → the size | `convert.toDng {path, out}` → `{path, size}` ([Converting to DNG](#converting-to-dng-converttodng)) | `"convert"` in `requires`; `path` readable, `out` writable |
| `host::settings()`, `host::setting(key)`, `host::set_setting(key, value)` | `settings.get`, `settings.set {key, value}` | nothing (own settings) |
| `host::chosen_folder(key)`, `host::chosen_host(key)` | `settings.get` (a `folder` or `host` setting) | `"folderSettings"` in `requires`; the user chooses |
| `host::secret(name)`, `host::secret_set(name, value)`, `host::secret_delete(name)` | `secrets.get`, `secrets.set`, `secrets.delete` ([Secrets](#secrets)) | `"secrets"` in `requires`; `secrets` |
| `host::log(line)` | `host.log` | nothing; Plug-in Manager ▸ Log (shown as `plugin: …`, a line break becomes a space; the app's own notes there are `host: …`). The app doesn't log a command's returned `message`: log what you report |
| `job::progress`, `job::progress_in`, `job::detail`, `job::item_done`, `job::item_failed`, `job::cancelled` | `job.*` ([Jobs](#jobs-long-commands-with-progress)) | a command with `job: true`, or queued work |
| `job::spawn(label, state)` → the row's id | `job.spawn {label, state?}` → `{job, queued}` ([Queued work](#queued-work-jobspawn)) | `"jobSpawn"` in `requires`; `hooks.job` |
| `background::watch(id, folder, recursive, patterns)`, `background::stop_watch(id)`, `background::list()` | `watch.start`, `watch.stop`, `watch.list` ([Background work](#background-work-watch-and-timers)) | `"watch"` in `requires`; `hooks.watch`; the folder readable; starting from a command only |
| `background::timer(id, every_seconds)`, `background::stop_timer(id)` | `timer.start`, `timer.stop` | `"timers"` in `requires`; `hooks.timer`; starting from a command only |
| `lcc_plugin_sdk::base64::{encode, decode}` | | |

### 5. Rules the host enforces

- Every call runs in a **fresh instance**: keep state in the namespace, not in statics.
- **Budgets per call**: instructions (fuel), wall-clock time (network time counts), 256 MiB of
  memory, call depth, 16 MiB per message, 10 000 host calls, 8 MiB per file or HTTP body (larger files: `fs.read` in ranges, chunked
  writes and `fs.copy`, [Files](#files-fsfiles); `bodyFile` and `saveTo`, [Network](#network-httpfiles); `sftp.upload` and `sftp.download`, [SFTP](#sftp-sftp)). Long
  work is a [job](#jobs-long-commands-with-progress) that goes on with `{continue: state}`.
- Everything a plug-in returns is **checked**: dialog values are coerced to their fields before
  the plug-in sees them, `metadataFields` values that no longer fit the field show as empty, and a
  reply that is not JSON, too large or late is an error. Nothing a plug-in does can crash the app.
- **Permissions are the user's**: nothing is granted at install; the first call that needs one
  asks the user, from a command they started, and fails with nobody to ask. Make that call early
  (Allow runs the command again), and handle `not granted` errors with a clear message: the user
  may have said no, and may revoke any permission later.
- Paths must be **absolute** without `..`; links can't lead out of a root.
- **Programs** start only once the user has allowed them, one run per program at a time, and their
  folder lives only until the run is over: copy what you need out of it in `program.end` (after
  `program.run`, before the call returns). From hooks and jobs only programs with `hooks: true` run.

### 6. Test and ship

- Unit-test your logic natively (`cargo test`; the host calls answer "no host" off wasm).
- Build `--release --target wasm32-unknown-unknown`, then install from File ▸ Plug-ins ▸ Plug-in Manager…
  (*Install…* lists what it may ask for) or `chromaforge-cli commands plugin.install`.
- Drive it without the UI: `plugin.run`, `plugin.exportTo`, `plugin.setField`, `plugin.log` from
  the CLI, the control channel or MCP.
- Raise `version` with every release you hand out, and list in `requires` each host feature you
  use beyond the baseline.
- Stamp and sign the release build (Stamping your plug-in and Signing your plug-in, below) and
  distribute that `.wasm` file. There is no store yet: tell users what each permission is for.

## Publish services

A plug-in adds an online service (a photo site, a gallery, a client portal) to the Publish
Services panel with `publish: {id, name}`; the user sets it up there like a built-in one (kind
`plugin:<plug-in id>`), as often as they like (one per account), with its own export settings and
collections. The app renders new and modified photos and hands each to the plug-in; the plug-in
sends it and answers with the service's id for it.

With host feature **`publishServices`** (list it in `requires` when you rely on it), every
publish request also carries:

- `account: {id, name, settings}`: the user's service (`svc-3`, "My Gallery") and its settings
  (`publish.createService {kind, name, settings}`: any JSON object up to 64 KiB). Keep what a
  user types once (a user name, a token) in the plug-in's own `settings` instead; those have a
  page in the Plug-in Manager.
- `collection: {album, name, folder}`: the published collection (its catalog album, its name now,
  and the name it had when it was made), so the service can keep one remote album per collection.
- in `publish.upload`'s `item`: the photo's `title`, `caption` and `keywords`.

`publish: {id, name, comments: true}` says the service has remote comments: Library ▸ Review Comments
and `publish.comments` / `publish.reviewComments` ask the plug-in with `{"hook":
"publish.comments", remoteId}`, and it answers `{comments: [{author, text, date?}]}`.

### Whole runs (`publishBatch`)

`publish: {id, name, batch: true}` (with `"publishBatch"` in `requires`) tells the service about
each publish run as a whole, so it can set up once (open a remote album, log in, read an index)
and tidy up once (write the index, close the album) instead of on every photo:

- `{"hook": "publish.begin", "service", "account", "collection", "counts": {new, update,
  remove}}` comes once, after the service is opened and before its first photo. `new` photos are
  sent for the first time, `update` ones again (their `remoteId` is set), `remove` ones are taken
  off. The reply may give a `context` (any JSON up to 64 KiB, `publish_begun(context)` in the
  SDK): every `publish.upload`, `publish.delete` and `publish.end` of the run carries it back as
  `context` (`req.context()`), since each call runs in a fresh instance. A failed
  `publish.begin` fails every photo of the run with its message, and nothing is sent: no photo
  is uploaded and none is removed (removals stay queued for the next run).
- `{"hook": "publish.end", "service", "account", "collection", "context"?, "results": [{photo,
  remoteId?, removed?, error?}], "cancelled"}` comes once when the run ends, also when the user
  cancelled it (then `cancelled` is true and `results` lists only the photos it reached) or every
  photo failed. `results` lists failures, then removals, then publications, at most 10,000
  (`truncated: true` past that), each error cut at 1 KiB. The reply may give a `url` where the
  collection can be seen (`publish_ended(Some(url))`), returned as `url` in `publish.run`'s
  result. A failed `publish.end` is reported in `publish.run`'s `warnings` ("the service couldn't
  finish the run: …"); the photos it published stay published. `publish.end` follows only a `publish.begin` that succeeded.

Each hook is a call of its own, with its own time budget. The context is the plug-in's own
data, handed back as it was given: it grants nothing (a folder or host named in it is checked
against the plug-in's grants on every call like any other) and it is not kept after the run. A run
stopped from its activity row, by `activity.cancel` or by Quit Anyway still ends: `publish.end`
comes with `cancelled: true` and the photos reached (unless it outlasts Quit Anyway's wait, which cuts it off). If the app is killed outright or crashes, no
`publish.end` comes, so tidy up what an earlier run left behind in the next `publish.begin` or
`publish.end`. Built-in services and plug-in
services without `batch` publish as before.

`sdk/examples/publish-folder` uses it: `publish.begin` checks the gallery folder the user chose
(none chosen fails the run with "Choose the gallery folder…") and puts it in the context, each
upload copies its render there with `fs.copy` and leaves a note beside it, and `publish.end` folds
the notes into `index.json` once per run (notes an interrupted run left too) and answers the
index's address.

The host checks the replies: a `remoteId` is 1–1024 bytes without control characters; at most
1,000 comments are kept per photo, each text and author cut at 8 KiB, control characters
dropped, empty ones left out; a run's `context` is at most 64 KiB of JSON and its `url` 1–2048
bytes without control characters. The network hosts the service talks to are named in the manifest's
`network` permission, as for any plug-in.

The app ships no Flickr or SmugMug service of its own: those need an API key registered with
each site. A plug-in author who registers one can ship such a service as a plug-in; the key
then belongs to that plug-in (keep it out of public source, or have each user enter their own in
the plug-in's settings).

## Stamping your plug-in

`plugin-stamp` (`sdk/stamp`, a small program of its own) copies your plug-in's manifest into its
`.wasm` as a custom section, `photo-plugin.manifest`. It runs the module once in a sandbox of its
own (every import traps, fuel and memory are capped), calls `lcc_manifest` and writes what it
returns, byte for byte. So the section matches however you build the manifest: a literal, a string
filled in at run time, or `export_plugin!(package: …)`. It needs no Chromaforge install (its only
dependencies are `wasmi` and `serde_json`) and runs in any CI. Get it at the same `rev` as your
`lcc-plugin-sdk` dependency, so the tool and the SDK always match:

```sh
cargo install --locked --git <this repository's URL> --rev <the SDK's rev> plugin-stamp
```

1. **Build** as usual: `cargo build --release --target wasm32-unknown-unknown`. Nothing in your
   code or `Cargo.toml` changes, and a plug-in that is never stamped keeps working.
2. **Stamp** the built file:
   `plugin-stamp target/wasm32-unknown-unknown/release/my_plugin.wasm -o my_plugin.wasm` (in place
   without `-o`). It refuses a module the app wouldn't load (an import other than the host's three, a
   missing ABI export) or that can't answer (a trap, a call to a host import, out of fuel, an answer
   over 64 KiB or not a UTF-8 JSON object), and then leaves both files as they were. Stamp after
   every build that changes the manifest or the version; stamping again replaces the section, and
   the same input always gives the same bytes. Stamp after any `wasm-opt`
   or strip step, which may drop custom sections (the release profile's `strip = true` runs during
   the build, so it can't).
3. **Publish the stamped file**, not the raw build: it is the file you sign (Signing your plug-in,
   below), checksum and attach to the release.
4. **Check it in CI**: `plugin-stamp --check my_plugin.wasm` exits 0 when the file has exactly one
   section and it equals what `lcc_manifest` returns, and 1 when the section is missing, stale
   (naming the fields that differ) or duplicated. It writes nothing. Run it after the stamp, so a
   release can't go out unstamped.
5. **Install** it as before. The app checks the section against `lcc_manifest` when it loads the
   plug-in (install, update, every start) and refuses a stale stamp, naming the fields that differ:
   at start-up the plug-in is listed as failed with that reason. `plugin.inspectFile` reads a
   stamped file from the section without running it (Engine commands, below).

Plug-in updates from a feed ([Updates](#updates)) are offered only for stamped, signed plug-ins,
and the [marketplace](#marketplace) shows whether a listed file is stamped and signed: add step 2
to your release build.

## Signing your plug-in

`plugin-stamp` also signs a stamped plug-in with your own author key, so the app can tell that a
new version comes from whoever made the one installed. The signature is a custom section,
`photo-plugin.signature`, at the end of the `.wasm`: one file, so it survives a download, a copy
and a hand install. It holds `{"v": 1, "key", "sig"}`, an ed25519 public key and its signature
over every byte of the file before the section (the code and the stamped manifest), in standard
base64. No certificate or authority is involved: the key is the author's identity.

1. **Make a key, once:** `plugin-stamp keygen my-author.key`. It writes a new secret key (readable
   by you only on macOS and Linux; on Windows it takes the folder's permissions, so make it in a
   folder only you can read) and never overwrites a file. It prints the key's **fingerprint**, the first 16 hex digits
   of the public key's SHA-256 in groups of four (`3f2a 9c41 07be d5e8`). Users see that
   fingerprint in the install dialog; put it on your plug-in's page so they can compare.
2. **Keep the secret key out of the repository**: in a password manager, or your CI's secrets. A
   release tool can sign without writing it to disk: the `plugin-stamp` library's `sign` takes the
   key's 32 bytes, and `secret_key_from_text` reads the key file's text from a variable.
3. **Sign after stamping**, as the last step that changes the file:
   `plugin-stamp sign --key my-author.key my_plugin.wasm` (in place, or `-o signed.wasm`). It
   refuses a file whose stamp is missing or stale, and replaces an earlier signature. Stamping a
   signed file drops its signature and says so: sign it again after. Any later rewrite of the file
   (`wasm-opt`, a strip) breaks the signature, as it should.
4. **Check it:** `plugin-stamp --check my_plugin.wasm` also reports the signature (none, valid
   with its fingerprint, or invalid with why) and exits 1 on an invalid one.

What the app does with it:

- **The first signed install pins its key:** `plugins.json` keeps it as the plug-in's `signer`.
  An update or a rollback signed by the same key keeps the pin; uninstalling removes it.
- **Going back checks the kept file:** an update records the signer of the version it replaces
  beside it (`previous/<id>.json`), and `plugin.rollback` refuses that file if it is no longer
  signed that way, unless it gets the same `acceptSigner` / `acceptUnsigned` answer. A version kept
  before signers were recorded goes back as before.
- **Another key, or no signature, over a pinned plug-in asks the user first**, naming both
  signers; a yes pins the new key (or removes the pin, for an unsigned file). `plugin.install` takes
  that answer as `acceptSigner` (the file's full key, `signerKey` from `plugin.inspectFile`, or its
  fingerprint) or `acceptUnsigned: true`; the dialog passes the full key, so its yes covers exactly
  the key it showed, and without it refuses
  the install, saying which to pass. A pin the app can't read asks the same way.
- **An invalid signature is never "unsigned"**: a signature that doesn't match the bytes, a
  section that isn't last, two sections, one over 1 KiB, a key or signature of the wrong length,
  bad base64 or JSON, or another format version. The file isn't installed or loaded, and
  `plugin.inspectFile` says why.
- **At start-up** a plug-in whose file no longer matches its pin (the signature gone, invalid or by
  another key) isn't loaded: it is listed under `failed` with why, and keeps its grants, data and
  settings until it is reinstalled or removed. A plug-in installed before signatures existed pins
  its signer at the next start, written to `plugins.json` then.
- **An unsigned plug-in installs as before**; the dialog says nobody signed it.

**A lost or changed key** has no recovery step: sign the next version with the new key and tell
users to expect the question. They install it by hand, see both fingerprints, and say yes.

## Updates

A plug-in can name an **update feed** in its manifest, `"updateUrl": "https://…"` (host feature
`updates`). The app finds a newer version there (by the same precedence as installing: the
installed version with other build metadata is not newer) and shows it in the Plug-in Manager; the user
installs it. Nothing installs by itself from a feed. (A plug-in the
[marketplace](#marketplace) lists is also updated from there, whether or not it has a feed, and
can be set to update automatically.)

**Which plug-ins can have update checks:** a plug-in whose manifest names a feed, whose installed
file is stamped ([Stamping your plug-in](#stamping-your-plug-in)) and signed by its pinned key
([Signing your plug-in](#signing-your-plug-in)). The update's permissions are then read from the
downloaded file's section before anything runs, and its signature shows it comes from the same
author. An unstamped or unsigned plug-in installs and runs as before, with no update checks: its
first stamped, signed version is a hand install. Pixel filters get none.

**When the app checks:** only when the user turns a plug-in's check on (*Check for updates* on its
page; off by default), and then only **when the Plug-in Manager opens**, at most once a day per
plug-in. A result from within the day is shown as it was. Nothing contacts a feed while the
Plug-in Manager is closed; *Check Now* (or `plugin.checkUpdates {id}`) checks at once. Every check that
runs adds one line to the plug-in's log, also one that finds nothing (`update check: up to date (version
1.2.3)`), and the plug-in's page shows when the last one ran ("Last checked 12 minutes ago", as the app's own
update window does); `plugin.list` → `updates.checkedAgo` gives the same time in seconds. This is
separate from the app's own update check.

### The feed

One JSON file with an entry per plug-in, so one author's file can serve several plug-ins, each
released on its own. It must say **`"format": 1`** at the top level: a feed without it, or with
another number, offers nothing, and the check says why ("update the app" for a later format). An
entry is matched to a plug-in by its **`id` field** (the manifest `id`). Its key is only a label,
such as a folder name: the app doesn't check it or match plug-ins by it, so any key other than
`format` will do.

```json
{
  "format": 1,
  "geotag": {
    "id": "org.example.geotag",
    "version": "1.3.0",
    "url": "https://example.org/releases/geotag-1.3.0.wasm",
    "sha256": "<64 hex digits: the .wasm file's SHA-256>",
    "requires": ["settings", "updates"],
    "permissions": ["catalog", "network"],
    "changelog": "https://example.org/geotag/CHANGELOG.md",
    "notes": "Faster lookups; the cache now survives a restart."
  }
}
```

| Field | Meaning |
|---|---|
| `id` | the plug-in's manifest `id`; two entries with one id offer nothing for it |
| `version` | semver; offered only when above the installed version (a stale or replayed feed offers nothing), and an entry whose version can't be read is ignored |
| `url` | the `.wasm` to download, `https://` only |
| `sha256` | the file's SHA-256 in hex; a download that doesn't match isn't installed |
| `requires` | the host features that version needs, as its manifest names them (there is no separate minimum app version); an update needing one this app lacks is shown with what's missing, and can't be installed |
| `permissions` | the permission groups that version asks for (`catalog`, `metadataWrite`, `libraryAdd`, `libraryRemove`, `libraryImport`, `pixels`, `crop`, `virtualCopy`, `secrets`, `network`, `fs`, `programs`), shown before the download, marked as declared by the feed |
| `changelog` | optional `https://` link, shown next to the note |
| `notes` | optional short note on what's new: plain text, at most 280 characters (cut on a word boundary with "…"); markup and links show as the text they are |

Take `notes` from the changelog when the feed is built: the entry whose heading names the version
being published (never "Unreleased"), stripped to plain text and cut to the cap. With no such
entry, leave `notes` out. So there is one file to keep, and the app makes no request to the
changelog's host.

The feed is fetched over `https` only (a redirect to `http` is refused), and at most 1 MB is read;
a feed or a download that takes longer than 5 minutes in all is stopped.
A feed that can't be fetched or read offers nothing; why is shown on the plug-in's page and
written to its log, as is why an entry was ignored.

**The feed isn't signed**, so the app trusts nothing in it beyond what it shows: the version must
go up, the file must match the feed's SHA-256, be stamped, carry the offered id and version, and
be signed by the pinned key, and its own stamped manifest decides what it asks for. When that
asks for a permission group the feed didn't declare, the update stops and the user is asked
first (a taken-over feed would hide exactly that). New permissions aren't granted, as with any
update, and the version replaced is kept for *Go Back to Version X*.

## Marketplace

**File ▸ Plug-ins ▸ Plug-in Marketplace…** lists plug-ins and pixel filters to install without
finding a file first: search, install, update, remove, and automatic updates. The list lives in a
repository of its own (`plugins.marketplace` in `brand.toml`), which holds no plug-in code: each
entry points at a file in its author's own release, with that file's SHA-256.

**Always the newest, nothing pinned.** The app holds no list of plug-ins or versions. It fetches
the marketplace's index (`plugins.marketplace_index` in `brand.toml`, one JSON file) every time the
window opens and on **Refresh**; the index is rebuilt every hour from each plug-in's newest
release. So a new plug-in, or a new version of one, shows up without a new version of the app. The
last index fetched is kept, and shown until the next one arrives, or while the network is away.

**Two tiers**, chosen with *Show community plug-ins (higher risk)*:

| Tier | Who looked | Shown |
|---|---|---|
| **Vetted** | a marketplace maintainer read the source and recorded what the plug-in may ask for; a release that asks for more is held back until it is reviewed again | always |
| **Community** | automatic checks only (a well-formed module of a kind the app runs, a manifest that reads, a valid signature if it has one, a public repository with a licence): nobody vouches for what it does | only with the box ticked (off by default), with a warning above the list |

Each entry's page says which it is, and for a vetted one who reviewed it and when. Something
installed is listed whatever the box says, so it can always be updated and removed. Neither tier
changes what a plug-in may do: every one runs in the sandbox, and gets no permission the user
didn't allow ([Permissions](#permissions)).

**Platforms.** An entry names the systems it supports, and its page shows all four (macOS,
Windows, Linux, Android) as supported or not: a plug-in that drives a program exists only where
that program does. On a system an entry doesn't support, its row says *Not for this system* and
**Install** is off. The web build has no plug-ins and no marketplace.

**Before installing**, an entry's page shows what the index says about it, with nothing
downloaded: description, author, version and release date, the permissions it may ask for with
each host, folder and program behind them (a pixel filter asks for nothing: it only computes
pixels), who signed it (the author key's fingerprint, or that nobody did), its licence, and links
to its homepage, source and changelog, named by their host.

**Install** and **Update** download the file on a worker (a row in the activity stack) and install
it exactly as a hand install does ([Engine commands](#engine-commands)): nothing is granted, an
update keeps what the user allowed and the version it replaces (*Go Back to Version X*). The index
isn't signed, so the app trusts nothing in it beyond what it shows. A download is refused, with
nothing installed, when:

- its SHA-256 isn't the entry's (an author replaced a release file: the list catches up within
  the hour);
- it isn't the plug-in, the kind (plug-in or pixel filter) or the version the entry names;
- it needs host features this version of the app lacks, or the entry doesn't support this system;
- its author signature doesn't hold up, or it is older than what is installed;
- it isn't signed by the key pinned for the installed plug-in
  ([Signing your plug-in](#signing-your-plug-in)): the window then names both signers and asks,
  and **Install Anyway** is the user's yes (a click the control channel made isn't one).

**Update All** installs every update the list offers. A new plug-in installed from the
marketplace (by **Install**, or the signer question's **Install Anyway**) then shows on the Plug-in
Manager's Installed tab, its page open; an update leaves the tab as it is. An installed entry's
page has *Open installed plug-in*, which shows it there: its version, **Remove** and its settings
are on that page, not in the marketplace.

**Automatic updates** (*Update installed plug-ins automatically*, or *Update this one
automatically* on an entry's page; both off by default). With it on for anything installed, the
app fetches the index when it starts and once a day while it runs, and installs an update by
itself **only when all of these hold**:

- the file is the one the index names (its SHA-256, id, kind and version);
- it asks for nothing the installed version didn't: no new permission, host, folder (or write
  access to one) or program;
- it is signed as the installed version is (the pinned key, or unsigned over unsigned).

Anything else waits: the entry's page says *Not updated automatically:* and why, **Update**
installs it on the user's click, and the automatic pass doesn't try that version again. With
automatic updates off for everything installed, the app contacts the marketplace only while its
window is open. An update installed automatically keeps the programs the user allowed only when
the file is signed by the pinned key; an unsigned one drops them, as an install from a command
does.

**Listing a plug-in** is a pull request to the marketplace's repository adding one small record
(where the plug-in is released); its `CONTRIBUTING.md` has the rules, and its tool reads each
module in a sandbox before anything is listed. Releasing a new version needs nothing there: the
hourly build finds it.

Engine commands (they work headless too: the CLI, the control channel and MCP):

| Command | |
|---|---|
| `marketplace.list {query?, community?, installed?, updates?}` | the last index fetched, filtered; fetches nothing. Each entry has the index's fields plus `installed` (the version here, or `null`), `update`, `supported`, `missing` (host features), `installable`, `autoUpdate` and `waiting` (`{version, why}`: an update the automatic pass left) |
| `marketplace.refresh` | fetches the index now (https only, at most 8 MB), then as `marketplace.list` |
| `marketplace.install {id, acceptSigner?, acceptUnsigned?}` | downloads the listed version and installs or updates to it; `{installed: true, plugin, from}`, or `{installed: false, needs: "signer", reason, signer, pinned}` until called again with the answer |
| `marketplace.updateAll` | every update offered; `{updated: […], waiting: [{id, why}]}` |
| `marketplace.setCommunity {on}` | lists community entries too |
| `marketplace.setAutoUpdate {on, id?}` | automatic updates for everything installed, or for one plug-in |
| `marketplace.autoUpdate {refresh?}` | the automatic pass, run now |

The marketplace is the Plug-in Manager's Marketplace tab: the window opens on its Installed tab,
and the list is fetched the first time the Marketplace tab shows in each opening. Removing is
`plugin.uninstall`. The tab's own commands: `plugins.marketplace {open?, query?, id?}` (opens the
Plug-in Manager on the Marketplace tab, or closes it when it shows that tab, optionally with a
search typed and an entry selected), `plugins.manager {open?, tab?}` (`tab`: `installed`, the
default, or `marketplace`) and
`plugins.marketplaceLink {id?, link}` (opens an entry's `homepage`, `repository` or `changelog`,
or without `id` the marketplace's own page, in the browser). `CHROMAFORGE_MARKETPLACE` names another
`https://` index for one run, to try a fork of the marketplace.

The choices (community shown, automatic updates) and the last index are kept in
`marketplace.json` in the plug-ins folder. A file that can't be read starts empty, with a line in
the app's log.

## Engine commands

`plugin.list`, `plugin.inspectFile {path, verify?}`, `plugin.install {path, grant?, allowDowngrade?, acceptSigner?, acceptUnsigned?}`,
`plugin.uninstall {id | file, keepData?}`, `plugin.rollback {id, acceptSigner?, acceptUnsigned?}`, `plugin.enable {id, enabled}`, `plugin.grant {id, grant}` (revokes only), `plugin.revoke {id, group, value?}`, `plugin.stopBackground {id, kind: watch|timer, name}` (stops a watch or timer, [Background work](#background-work-watch-and-timers)),
`plugin.log {id}` (`[{source, text}]`: `host` for the app's own notes on the plug-in, `plugin` for what it wrote with `host.log`; at most 500 lines, oldest dropped first), `plugin.commands`, `plugin.prepare {plugin, command, ids?, source?}`,
`plugin.run {plugin, command, args?, ids?, source?, wait?}` (a job: `{job}` at once, or its result with `wait`), `plugin.settings {id}`, `plugin.setSettings {id, values}`,
`plugin.suggestMetadata {ids?}`, `plugin.postExport {files}`, `plugin.publishServices`,
`plugin.exportDestinations`, `plugin.exportTo {plugin, destination, files, args?}`,
`plugin.metadataFields {id?}`, `plugin.setField {plugin, field, value, id?}`,
`plugin.setUpdateCheck {id, on}`, `plugin.checkUpdates {id?, due?}`, `plugin.update {id, acceptUndeclared?}`.

`plugin.revoke {id, group: "certificate", value: "<host> <fingerprint>"}` takes back the user's trust
in a server certificate ([Network](#network-httpfiles)); `plugin.list` → `requests` lists each
trusted one as `{group: "certificate", value, host, fingerprint, state: "allowed"}`. Likewise
`plugin.revoke {id, group: "hostKey", value: "<host>:<port> SHA256:…"}` for an SSH host key
([SFTP](#sftp-sftp)), listed as `{group: "hostKey", value, host, port, fingerprint, state: "allowed"}`.

`plugin.settings` gives a `secret` setting only as `{stored}` (and `storeError` when the secret
store can't answer), never its value; `plugin.setSettings` can clear a `folder` or `host` setting
(`null`) but not choose one, and refuses a `secret` setting; `plugin.revoke` of a chosen folder or
host clears that setting ([Folder, host and secret settings](#folder-host-and-secret-settings)).

The update commands ([Updates](#updates)): `plugin.setUpdateCheck` turns a plug-in's check on or
off. `plugin.checkUpdates` checks plug-in `id` now (an error when it can't have checks), or without
`id` every plug-in whose check is on; with `due: true` only those whose last check is a day old
(what the Plug-in Manager runs when it opens). It returns `{checked: [ids], plugins: [{id, name,
version, updates}]}`. `plugin.update` downloads the version found and installs it through
`plugin.install`'s path; when the file asks for a permission group the feed didn't declare it
installs nothing and returns `{updated: false, reason, undeclared: [groups], requests: [{group,
value?}]}`, and installs only when called again with `acceptUndeclared: true`. Installed, it returns
`{updated: true, plugin}`. Both wait for the network (each fetch at most 5 minutes) before they
return; the Plug-in Manager runs them on a worker with a row in the activity stack.

`plugin.inspectFile {path, verify?}` says what a `.wasm` is and what installing it would do,
without installing it. Its result says where the manifest came from:

- `source: "section"`, `verified: false`: the file is stamped, and the manifest was read from its
  `photo-plugin.manifest` section without running the module (it is validated, its imports and
  ABI exports checked by name and type, but never instantiated; so the ABI version
  `lcc_abi_version` returns is checked only at install or with `verify: true`). That makes it safe on any file an agent or script
  was handed, but the section is only **the file's claim**: nothing has compared it with
  `lcc_manifest` yet. Installing does, and refuses the file if they differ.
- `source: "export"`, `verified: true`: the module was loaded in the sandbox and the manifest is
  `lcc_manifest`'s answer, as at install. That's how a file without the section is read, and any
  file with `verify: true`; a stamped file whose section differs is then an error naming the
  fields. The install dialog inspects with `verify: true`, so the permissions it lists are
  `lcc_manifest`'s.

Every other field (`installed`, `missing`, `versionError`, `downgrade`, `conflict`,
`unknownFields`, `dropped`) is the same either way. So is the author signature
([Signing your plug-in](#signing-your-plug-in)), read without running the module: `signature`
(`"none"`, `"valid"` or `"invalid"`), `signer` (its fingerprint, or `null`), `signerKey` (the full
key in base64, or `null`), `signatureError` (why an invalid one is, or `null`), `pinned` (the
installed plug-in's pin: `{signer, readable}`, `signer` being `null` when it was installed unsigned;
`null` when it isn't installed) and `matchesPin` (whether installing needs no `acceptSigner` /
`acceptUnsigned`: `true` over an unsigned install; `null` when it isn't installed). A pixel filter's result has neither field: its
manifest is always read from `pc_manifest`.

`plugin.list` gives `{dir, host, plugins, failed, skipped}`: `dir` is the plug-ins folder (`null`
when plug-ins are kept in memory), each plug-in has its module's `moduleHash` (sha256), a
`settingsRevision` that changes when one of its settings does, `previousVersion` (the version
`plugin.rollback` goes back to, or `null`), `signer` (the pinned signer's fingerprint, or
`null`) and `updates` (`{check, available, reason, checkedAt?, checkedAgo?, error?, offer?}`: whether the user
turned its check on, whether it can have one and why not, and the last check's time (and the seconds since it), error and
offer: `{version, url, sha256, requires, permissions, changelog?, notes?}` from the feed, with `adds`, the declared
groups the installed version doesn't have, and `missing`, the host features this app lacks), each `failed` row has `file`, `error`, `kind` (`plugin` or
`filter`) and, when the module named one, `id`, and `skipped` counts the modules past the most the
folder loads.

`plugin.uninstall {id}` removes a plug-in, its module, data and settings (and every secret it
kept, [Secrets](#secrets)); with `keepData: true` its data, settings and secrets stay (and its version to go back to), for a later install of the same id,
and a call still running can't write its settings back. Its grant goes either way. A pixel filter module the filter loader refuses
gives the loader's error, not the plug-in host's. `plugin.enable` refuses a pixel filter: filters can't be turned off,
only removed.

### The Plug-in Manager (Plugin Manager)

File ▸ Plug-ins ▸ Plug-in Manager… (Cmd+Alt+Shift+, on macOS, Ctrl+Alt+Shift+, elsewhere; it can
be rebound in Keyboard Shortcuts) lists the plug-ins on the left, in two sections, Plug-ins and
Pixel Filters, each with an icon drawn from its id (the same id always gets the same icon; the
plug-in's own icon when its manifest carries one), its name, version and a mark: enabled, disabled or didn't load. The selected entry's page is on the
right:

- **A plug-in:** Enabled, Remove, *Go Back to Version X* (after an update), *Check for updates*
  and *Check Now* (a plug-in that can have update checks, [Updates](#updates)) with when the last check ran and the update
  found: its version, note, changelog link and the permission groups its feed says it adds, and
  **Update**, which asks first when the file wants groups the feed didn't declare; *In the
  background* (when it watches folders or runs timers, [Background work](#background-work-watch-and-timers)):
  each folder or interval, running or why it is paused, with **Stop**; and tabs: Settings (when it declares settings), Permissions (each
  one it may ask for, each with an Allowed / Forbidden pair and the date it was denied or why it can't be granted; then
  the folders and hosts chosen in its settings, marked "chosen in Settings", with Revoke; then the server
  certificates and SSH host keys the user trusted for it, each with its host and fingerprint and Revoke), About (description, what it adds, its commands
  to run, where it comes from: Homepage, Source Code with *Report a Problem*, Changelog, Licence; the module's size) and Log.
- **A pixel filter:** Remove, its stage, whether it measures the photo (the cropped photo or the
  whole one), its base tone, parameters, the module's size and hash, and where it comes from (as a plug-in's About). Filters have no Enabled
  box.
- **A module that didn't load:** why, and Remove.

Remove asks first, on every page, and Cancel changes nothing; for a plug-in the question offers to
keep its data and settings for a later install. `plugin.uninstall` doesn't ask.

*Install from File…* opens the file picker for a `.wasm` module, and dropping one `.wasm` file on
the app while the window is open installs it too; either way the install dialog lists the
permissions it may ask for first. One install at a time: while the dialog waits, another module is refused with a
note to finish or cancel the first. A module that is exactly what is installed (the same id,
version and code) opens no dialog: its entry is selected, with a note that it is already
installed. Other code under the installed version (a repair) and a newer version open the dialog.
An open Settings tab follows its plug-in: after an update, or a value the plug-in or an agent set,
it shows the current fields and values, keeping what the user typed and hasn't saved. The window
can be dragged narrower or wider; a page's text wraps to it. The footer names the plug-ins folder,
with *Show Folder* to open it.

The window's own commands, for the control channel and `chromaforge-cli mcp --connect` (they exist only
while the app runs): `plugins.manager {open?}` (toggles the window), `plugins.install {path?}` (the
install dialog for `path`, or the file picker without one: `{pending: path}`, or `{installed: id,
message}` when that module is already installed; an error while another install waits), `plugins.page {id, tab?, open?}` (the
window with that entry selected, on `tab`: `settings`, `permissions`, `about` or `log`; it fails
for a tab the entry doesn't have), `plugins.showFolder` (the folder in the system file manager),
`plugins.openLink {id, link}` (opens `link`, one of `homepage`, `repository`, `issues` or
`changelog`, of that plug-in's or filter's About, or `updateChangelog`, the changelog of the update
found, in the browser, which opens only `https://`
links; an unknown id or link, or one the manifest doesn't have, is an error that opens nothing) and
`plugins.runItem {plugin, command}`.

`app.export` runs the enabled export hooks after every export (the Export dialog, Export with
Preset / Previous, the CLI, the control channel and MCP) and, with
`pluginDestination: {plugin, destination, args?}`, hands the written files to that destination;
the results come back as `plugins: [{plugin, destination?, ok | error}]`.

Export with Several Presets (`export.runPresets`, and File ▸ More Exports) runs the same hooks once, with the files of every
preset of the run, and takes the same `pluginDestination` (it applies to the whole run, not to one preset); a run from a
command caller (MCP, the CLI, the control channel) returns the results as `plugins`, and the app runs them on the worker
like a background export.

In the app, a background export (the Export dialog, Export with Preset / Previous) runs them on a
worker thread once the files are written, with a row in the activity stack ("Running plug-in
export hooks", kind `plugins`; detail: the plug-in in progress), so a long upload doesn't hold
the window. ✕ stops before the next plug-in: a call that has started (a plug-in's code) runs to
its end or its time limit. A plug-in's catalog reads and metadata writes are answered on the UI
thread, with the same permission checks. The Plug-in Manager stays usable meanwhile; a plug-in that
is still busy with the export refuses other calls until it's done ("busy"). The results go to the
toast and to `ui.inspect` → `export.last.plugins` when they finish. An export run synchronously
(`app.export` without `background`, the CLI, MCP) runs them before it returns, as before.

Plug-ins are installed per user in `Chromaforge/plugins`, or in `CHROMAFORGE_PLUGINS` if that
is set. That folder holds `marketplace.json` ([Marketplace](#marketplace)), `<id>.wasm`, `plugins.json` (enabled state, grants, the pinned signer, whether its update check is on and the last check's result) and
`data/<id>.json` (the plug-in's namespace: `{"format": 2, "libraries": {<library id>: {<photo id>:
{…}}}}`; a file written before namespaces were kept per library is claimed whole by the first
library opened from a folder, so no value is lost), and `settings/<id>.json` (its settings and
remembered dialog values: `{"format": 1, "settings": {…}, "dialogs": {"command/<id>" |
"destination/<id>": {…}}}`; a chosen folder is kept as `{path, write}`, a secret never: it is in
the app's secret store under `plugin:<id>`; a damaged file reads as empty, says so in the plug-in's log, and is
kept as `<id>.json.bad` when the next save replaces it; an update drops the keys the new version no
longer declares, and removing the plug-in deletes the file unless its data is kept), and
`previous/<id>.wasm` and `previous/<id>.json` (the version an update replaced, its settings and its signer,
[Going back](#compatibility-requires-and-version)). A module copied into the folder by hand loads
disabled and with no permissions granted.

## Pixel filters (PhotoCraft ABI)

Besides the plug-ins above, Chromaforge runs **pixel filters** written for PhotoCraft's plug-in ABI v1
(the `lcc-filters` crate, `crates/filters/README.md`): a module with no imports exporting
`memory`, `pc_abi_version`, `pc_manifest`, `pc_alloc` and `pc_filter`. They install the same way
(File ▸ Plug-ins ▸ Plug-in Manager…, or `chromaforge-cli commands plugin.install '{"path": "film.wasm"}'`): the host
sniffs the exports and keeps filter modules in the same folder, in a registry of their own.
`plugin.list` shows each as `{id, name, version, kind: "filter", params, moduleHash, size, analyze, merge, sections, shortcut, icon, header}`
(`params` is the manifest's spec); `plugin.uninstall` removes one. Filters ask for no permissions.

A photo's filter stack is part of its develop settings (`develop.pluginFilter.add {plugin,
stage?, params?}` — `params` are checked against the installed manifest and defaults filled in —
`.set`, `.move`, `.remove`, `.list`); every change is one History step, and the stack is copied,
synced and written to XMP with the other settings. Two stages:

| stage | runs | samples handed over |
| --- | --- | --- |
| `source` | after geometry (crop, lens, perspective), before white balance, tone and every other step | linear light, sRGB primaries, `"encoding": "linear"` |
| `display` (default) | after the develop adjustments, before quantisation | sRGB-curve encoded in the output's primaries, `"encoding": "srgb"`; linear for HDR renders |

Each filter gets its resolved parameters plus `encoding`, `_analysis` (below) and `_image`:

| `_image` field | meaning |
| --- | --- |
| `x`, `y`, `width`, `height`, `overlap` | the band's top-left and size in the whole output frame (overlap included) |
| `canvasWidth`, `canvasHeight` | the whole output frame's size (cropped frame bounds when cropped); scaled during a draft |
| `mode`, `depth`, `alpha`, `channels` | `"rgb"`, `32`, `false`, `3` |
| `draft` | `true` for interactive drafts (always `false` on `pc_analyze`, exports, 1:1 and native runs) |
| `draftScale` | present when `draft` is `true` on Source runs: downscale factor `<= 1.0` (`1.0` when not downsampled) |
| `nativeCanvasWidth`, `nativeCanvasHeight` | present alongside `draftScale`: the unscaled canvas size before draft downsampling |
| `source` | present when known, on both `pc_filter` and `pc_analyze`: `{origin, bitsPerSample, float?}` (`origin`: `"untagged"`, `"container"`, `"iccMatrixTrc"`, `"iccCms"`, `"iccUnsupported"`, `"naive"`, `"raw"`, or `"demo"`; `bitsPerSample`: `8`, `12`, `14`, `16`, or `32`; `float`: `true` when the source file held floating-point samples, omitted when `false`) |

**A mask (host only, no ABI change).** `develop.pluginFilter.set {uid, mask: {id, invert?}}` limits a Display
entry to one of the photo's masks (`mask: null` for the whole frame again): the module runs as before, on the whole
band, and the host blends its output with its input by the mask's coverage on the render's own grid (`invert`: where
the mask is not). `pc_analyze` still measures the whole frame. A Source entry can't take one (it runs before the masks
exist); an entry whose mask is gone (deleted, or a copy pasted onto a photo without it) runs on the whole frame with a
warning. Sidecars store it as `lcpx:mask` (JSON text).

Source results are cached: dragging other sliders doesn't re-run the filter; a draft while a filter's own
parameter changes runs it on a reduced copy (at most 0.5 MP), the full render after it is exact.
Renders with plug-in filters use the CPU pipeline. A filter that isn't installed or fails is
skipped: the render goes on and reports a warning (logged as `render: …`).

**Whole-image measurement (ABI v1.1 proposal).** A module may export
`pc_analyze(buf, len, w, h, channels, format, params, params_len) -> i64` returning
`len << 32 | ptr` of a JSON object (0 = nothing). `develop.pluginFilter.analyze {uid}` runs it
once on the whole uncropped photo (long edge 1024) and stores the result with the photo (`setAnalysis`).
What it measures follows the entry's stage: a `source` entry the source as that stage sees it (linear, sRGB
primaries, `"encoding": "linear"`), a `display` entry the photo developed as it will filter it (the plug-in
filters before it applied, it and the Display filters after it off; sRGB-encoded, `"encoding": "srgb"`). A
Display measurement is of the develop settings at the time: after changing White Balance or Exposure, say,
measure again. It runs in the background as an activity row (kind
`pluginAnalyze`, cancellable) and returns at once; `wait: true` runs it to the end and returns the
result. Every later `pc_filter` call gets it as `_analysis`, so crop and
zoom don't move the measurement. Modules without the export give an "unsupported" error.
With `ids: [photo, …]` it measures every photo named, one after the other, each getting its own
measurement; the entry is `uid` on the active photo and the first entry of the same plug-in on
the others, and a photo without one first gets a copy of the active entry (parameters, stage,
on/off; no measurement), in one History step for all of them. `develop.pluginFilter.applyTo
{uid, ids?, measurement?}` does that copy on its own, with the measurement unless `measurement:
false`, replacing an entry of the same plug-in; the panel's Measure… menu offers the batch for
the selection, and *Apply to N Selected* the copy. Copy / Paste, Sync and presets of the Plug-in
Filters group carry each entry without its measurement (the targets read "Not measured yet"; use
Measure N Selected), except a roll's (`_roll`), which is shared by design.

**Measuring on its own, and a status line (ABI v1.1 proposal).** A manifest with `pc_analyze` may say
`"analyze": "auto"` (default `"manual"`): each enabled entry of it on the open photo that has no measurement is
then measured in the background without a click (added, pasted, synced or applied to other photos alike), once
per entry until something drops its measurement; a failed run is reported in the panel and not retried by itself.
`"analyzeParams": ["name", …]` names parameters whose change makes the stored measurement stale
(a region, a sample point): changing one through `develop.pluginFilter.set` drops it, so an `auto` filter measures
again and a `manual` one shows *Not measured*. Names that aren't the filter's own parameters are ignored. A
measurement may carry `"_status"`: one line (at most 120 characters, printable, no line breaks) the panel shows
beside *Measured*, "Base 0.82 / 0.61 / 0.44", say; anything else there is not shown. Hosts without these fields
ignore them and measure only when asked.

**A roll (ABI v1.1 proposal).** A module may also export
`pc_merge(buf, len, count, 0, 0, 0, params, params_len) -> i64`, where `buf` holds `len` bytes of
UTF-8 JSON: a list of `count` objects its `pc_analyze` returned, one per photo. It returns, like
`pc_analyze`, one JSON object: the measurement of all of them together (a film converter takes
the roll's thinnest and densest points, say, so every frame is converted alike and keeps its own
exposure). `develop.pluginFilter.analyze {uid, ids, roll: true}` measures each photo, hands the
list to `pc_merge`, and stores the result on every photo with `_roll`: how many it came from
(the panel's *Measure N Selected as a Roll*; "Measured as part of a roll of N" under the tools).
A roll with one photo unmeasured has no measurement: the error is reported for all of them.
Modules without `pc_merge` give an "unsupported" error for `roll`; `plugin.list` shows the
export as `merge`. At most 1024 photos and 16 MiB of measurements go in one call.

A manifest may set `"analyzeArea": "crop"` (default `"frame"`; other values mean the frame) to be
measured on the photo as its develop geometry frames it instead: orientation, crop, straighten,
flips, lens profile and perspective, what the Source stage sees (a negative converter measuring
inside the user's crop, say). The measurement still doesn't move with later crops; measuring again
picks up a new one. Hosts without the field measure the frame. `plugin.list` shows it as
`analyzeArea`.

**Tiles (ABI v1.1 proposal).** A filter with an `overlap` is run in bands, each read with that many
pixels of margin on every side. By default a band is a strip as wide as the frame; a manifest may set
`"bands": "tiles"` (default `"rows"`; other values mean rows) to be run on near-square tiles instead,
which repeat less of the frame in their margins: with a 48 px margin, strips of a 2624 px-wide frame
read about four times what they keep, tiles under one and a half times. Every pixel still sees the
same neighbourhood, so the result is the same; only the work changes. A filter without an `overlap`
runs in strips whatever it asks (there is no margin to save). Hosts without the field cut strips.

**Menu groups (ABI v1.1 proposal).** A choice parameter may carry `"groups"`, one name per option
(`""` = not in a group): `{"type": "choice", "options": ["Generic", "Portra 400", "Superia 400"],
"groups": ["", "Kodak", "Fujifilm"]}`. Develop ▸ Plug-in Filters shows each group as a collapsible
section of the dropdown, in order of first appearance, the one holding the current choice open;
options without a group stay at the top level, in place. A list of another length, or with a name
that isn't 1-64 printable characters, is ignored (a flat menu), as hosts without the field do.
`plugin.list` gives each grouped parameter's `groups`. The dropdown is widget
`pluginFilterChoice:<uid>:<param>`.
**Sections (ABI v1.1 proposal).** A manifest may group its parameters under headings:
`"sections": [{"label": "Tone", "params": ["exposure", "contrast"], "collapsed": false}, …]`.
Develop ▸ Plug-in Filters shows each as a heading with a fold arrow (widget
`pluginFilterSection:<uid>:<label>`; the fold is remembered for the session), the parameters
under it in the section's order; parameters in no section come first, in the manifest's order.
A section without a printable 1-64 character label or without a parameter of the manifest is
dropped, a parameter named twice stays in the first section, and at most 16 sections are read.
Hosts without the field show a flat list. `plugin.list` gives them as `sections`.

**A key to add the filter (ABI v1.1 proposal).** A manifest may name a shortcut, `"shortcut":
"Ctrl+Alt+N"` (`Cmd`, `Ctrl`, `Alt`, `Shift` and a key, joined with `+`; `Cmd` is ⌘ on macOS and
Ctrl elsewhere, `Ctrl` the Control key everywhere). Every installed filter is a command *Add
<name>* in Help ▸ Keyboard Shortcuts (id `pluginFilter.add:<plug-in id>`), with the manifest's
key as its default when the key is free on this platform's keyboard, else none (on Windows and
Linux `Ctrl` is `Cmd`, so a key another command has as `Cmd+…` is taken there); the user binds or
changes it like any other, and giving the filter a taken key moves the key to it.
The key runs `develop.pluginFilter.addTo {plugin, ids?}`: a new entry of the plug-in (its
defaults, its stage) on every selected photo that has none, in one History step, then opens
Develop ▸ Plug-in Filters and says what it did. `plugin.list` shows the manifest's key as
`shortcut`.

**Parameters that remember (ABI v1.1 proposal).** A parameter may carry `"remember": true` (a film
type, a border width: what a user sets the same way on photo after photo). A newly added copy of
the filter (`develop.pluginFilter.add`, `addTo`, the filter's key) then starts with the value
last set for it, by `develop.pluginFilter.set` or given to `add`, instead of its default; values
given to `add` still win, and the other parameters start at their defaults. The values are kept
per plug-in for the whole app (`filter-remembered.json` in the settings folder) and survive a
restart; one the manifest no longer takes (a plug-in update changed the parameter) leaves the
remembered values out for that copy. Hosts without the field ignore it.

**Base tone (ABI v1.1 proposal).** A raw is toned after the Source stage: by its camera's own
curve when the file has one, else by the default raw curve. A Source filter whose output is
already a finished picture (a negative conversion with its own tone curve) may set
`"baseTone": "neutral"` (default `"camera"`; other values mean the camera's): the photo is then
shown as it is, as a JPEG would be, so the filter's tones aren't toned a second time. Contrast,
Whites and Blacks still apply. Hosts without the field use their base tone. `plugin.list` shows it as
`baseTone`.

**A filter's own pictures (ABI v1.1 proposal).** A manifest may carry `"icon"`, a square SVG
document the Plug-in Manager shows in place of the icon it draws from the id, and `"header"`, an
SVG the Develop panel shows at the top of the filter's controls in place of its name (`"header":
"<svg…>"`, or `{"dark": "<svg…>", "light": "<svg…>"}` for the dark and light interface themes;
with one of the two the other theme gets it as well). Each is at most 24 KiB and is drawn as an
untrusted document: only its own shapes, never an image it links to (a file on disk) or embeds (a
`data:` URL); a picture that isn't square is fitted into the icon's square with its aspect kept;
one that isn't an SVG document is dropped (the icon from the id, the name). Hosts without the fields ignore them.
`plugin.list` shows `icon` and `header` as booleans; `plugin.picture {id, picture?: header|icon,
theme?: dark|light}` gives the SVG text.

**Where a filter comes from (ABI v1.1 proposal).** A manifest may carry `"homepage"`,
`"repository"`, `"changelog"` and `"license"`, with the same checks as a plug-in's
([Where it comes from](#what-a-plug-in-can-add)); the filter's page in the Plug-in Manager shows
them the same way, and `plugin.list` gives them as `about`. A filter has no log: a value dropped is
named in the install dialog, in `plugin.inspectFile` (`dropped`) and as a warning in the app's log.
Hosts without the fields ignore them.

**Pixel scale.** A Source filter that reads neighbours (manifest `overlap` > 0: an unsharp mask,
grain, a blur) would look different at each render size, its kernel spanning more of the photo in
a small preview than in a full-size export. Such a stack runs once on the whole frame at the
source's own resolution (capped at 100 MP, 24 MP on the web) and every render (preview, loupe,
zoomed window, export at any size) is resampled from that result, so they agree. The result is
kept per photo, frame and stack: other sliders, zooming and a later export reuse it; a draft that
finds none shows the reduced-copy proxy until the full render replaces it. Per-pixel filters
(`overlap` 0) run on the render's own pixels.

Auto (tone), Auto B&W Mix, Upright (and Auto straighten), the auto masks (with or without a
model), automatic spot sources and a zoomed view's dehaze estimate read the photo as the Source
filters turn it (long edge 2048, cached per photo and stack; a change of the stack re-runs them).

## Not done yet

- A job can't yet hold `library.remove`, `develop.setCrop` or `photo.virtualCopy`.
  `job.progress` moves only a job's row, not an export hook's or a program wait's.
- A job that keeps replying `continue` runs until it is stopped; nothing caps the number of its
  calls. With `wait` from the CLI, only ending the process stops it.
- While a job holds its plug-in busy, a `program.end` hook of that plug-in waits up to ten
  minutes, as for any busy plug-in (after Quit Anyway, only until the app gives up on it); a job
  still running then drops the hook, with a warning in the app's log.
- Quit Anyway waits for the call then running only up to the plug-in window ([Quitting](#quitting));
  after it the app exits with the call still running, and what that call wrote to its namespace is
  lost. A background hook learns of the quit only through its failing host calls: there is no
  `job.stopReason` outside a job.
- A plug-in call that has started can't be interrupted (✕ takes effect between plug-ins, and
  between a job's calls; only a job's `fs.copy` and `program.run` wait stop at once, and, at Quit
  Anyway, a background hook's), and one
  export's hooks run at a time: hooks for an export that ends while the previous ones still run
  are skipped with a message.
- Background work runs only in the app with its window: a headless session (CLI, MCP) keeps a
  plug-in's watches and timers but runs none. Files that come into a watched folder while the app
  is closed (or the plug-in is disabled) are not handed over when it starts again; the plug-in
  can list the folder itself (`fs.list`). A watch hook that fails doesn't get its files again.
- Queued work (`job.spawn`) lives only in the running app: what is still queued when the app quits
  is dropped unrun (the plug-in's log counts it), and nothing calls the handler again on the next start. A hook that waits for a slice
  holds up what called it (an import waits for its `beforeImport`) and gives up after ten minutes,
  failing as a busy plug-in's hook does. A `convert.toDng` can't be stopped halfway, and outside a job a
  `program.run` stops waiting when the call's budget runs out, or in a background hook at Quit Anyway; the program goes
  on, its results unread.
- A chunked write (`fs.writeBegin`) can't span a job's `{continue}` slices: it ends with the call
  that opened it. `fs.copy` copies one file per call, checked only after it is written.
- Beyond the manifest's own roots and hosts, a plug-in reaches only one folder or host per
  `folder` / `host` setting, the one the user chose: a host setting takes a plain host name (no
  wildcard, port or scheme), so a server on another port can't be chosen.
- An `sftp.*` connection lasts one plug-in call (one slice of a job): a job that goes on with
  `{continue}` connects again in its next slice. A `sftp.upload` with `overwrite` deletes the old
  file just before renaming the new one into place (SFTP has no atomic replace), and nothing can
  set a remote file's permissions or times. A `host` setting chooses a `network` host, not an
  `sftp` one.
- `print.send` sends a ready-made file as it is, one job per call, and can't cancel a job once
  sent. A printer the app knows only by its Windows system name can't be reached from a plug-in.
- Removing a plug-in deletes only the secrets kept under its `secret` settings' keys; one it kept
  under a name of its own stays in the secret store (service `plugin:<id>`) until removed there.
- An author's update feed is checked only while the Plug-in Manager is open, and its updates
  are installed by the user; only the [marketplace](#marketplace) updates automatically. The
  marketplace's index isn't signed, shows no icons or screenshots, and lists GitHub releases only.
  Lightroom Lua plug-ins don't run. Signatures say who made a plug-in, and the marketplace's
  vetted tier that someone read one version of it; neither says it is safe: the permissions still
  decide what it may do.
- Programs: a plug-in can't read a program's output while it runs, or stop it; ✕ only stops
  waiting. It adds what a program made only from the folder of the source photo, and can't make
  an album for the results. Versions are read on macOS only.
- Pixel filters: a Display filter with `overlap` > 0 still works in output pixels (it runs after
  every develop step, so a native-resolution pass would mean a full-size develop per preview), so
  a preview and a larger export of one differ.
