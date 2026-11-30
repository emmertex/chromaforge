# Troubleshooting

> Names in angle brackets are the values set in [`brand.toml`](../../brand.toml); see the [manual index](README.md).

## Where things are

| What | Where |
|---|---|
| App settings, keymap, window layout | `<settings_dir>` in your configuration folder: `~/.config/<settings_dir>` (Linux, or `$XDG_CONFIG_HOME`), `~/Library/Application Support/<settings_dir>` (macOS), `%APPDATA%\<settings_dir>` (Windows) |
| Log file | `logs/<binary>.log` in that folder; the two previous runs are kept as `<binary>.1.log` and `.2.log`, so a crashed run's log survives the next start |
| Your library | the folder shown by `<cli> run --library DIR catalog.info` (default `<library_default>` under Pictures) |
| Catalog backups | `backups/` in the library, or the folder set in Edit → Catalog Settings… |

Attach the log to a bug report. Set `<PREFIX>_LOG=debug` for more detail, or `RUST_LOG` for per-module levels
(`warn,lcc_pipeline=trace`).

## The app hangs or quits during a long job

Start it with `<PREFIX>_DIAG=normal` (or `critical,commit=trace` for more on one part) and repeat what went wrong.
The app then keeps a record of its steps in `diag/` in the settings folder (or in `<PREFIX>_DIAG_DIR`); the log
says where. After a hang or a kill, the `inflight-…` file says which step was running and how far it had got, and
that the app did not end cleanly. The files hold step names, counts and timings, never file names or paths; nothing
is sent anywhere. Attach the folder to a bug report. `<PREFIX>_DIAG=0` (or `off`, `false`, `no`) turns it off.
Details: [diagnostics](../diagnostics.md).

## The app shows an error instead of doing something

That's by design: a damaged file, a bad argument or a full disk produces an error you can act on, never a crash,
and your edits are kept. If a command fails from a script, `<cli> run … --keep-going` continues past it and the
JSON line for each command says why it failed. If the app does crash, please report it with the log: that is a bug.

## Blank, black or slow previews

- GPU problems: start with `<PREFIX>_GPU=0` (CPU only) to confirm, or pick a backend with
  `<PREFIX>_GPU_BACKEND=vulkan|metal|dx12|gl` (`off` also disables the GPU). Settings has a GPU rendering switch too.
  `<PREFIX>_GPU_DEMOSAIC=0` keeps only the full-size raw demosaic on the CPU (it runs on the GPU otherwise).
- The window stopped drawing and the app ended with "its window stopped drawing: the graphics driver lost the …
  renderer's GPU device": the library and settings were saved first. From the next start the window uses the next
  renderer (Windows: Vulkan → DX12 → GL → OpenGL; Windows on ARM: DX12 → Vulkan → GL → OpenGL) and keeps trying the lost one last; `<PREFIX>_GPU_BACKEND=dx12`
  (or `vulkan`, `gl`, `glow`) still forces one. Deleting `window-lost` in the settings folder forgets the loss.
- `<PREFIX>_PROFILE=1` prints per-stage pipeline timings to standard error.
- A spinning cursor when the window comes back to the front: start with `<PREFIX>_PROFILE=1` from a terminal; each
  time the window gains or loses focus, or is hidden or shown, a `[profile] window focus gained: … ms` line says how
  long that frame held the app, and the next frame adds a `… ms host frame` line with the same change's painting and
  presenting included. Include those lines when reporting it.
- Library → Previews → Clear Preview Cache rebuilds thumbnails and previews.
- A Lightroom catalog import that stops with "needs more memory than the import may use": close other apps and retry, or set `<PREFIX>_LIGHTROOM_IMPORT_MEMORY` to the GiB it may use (by default three quarters of the memory free when it starts).
- A very large library on a network share or hard disk opens much faster since 26.46.2; culling stays responsive while previews are prepared in the background, and a raw's first picture is its camera JPEG.

## A raw file looks wrong or doesn't open

Colour for most raw formats is fitted from the camera's own embedded JPEG; a file without one, or a model that has
not been verified, can look muted. Check the camera's row in [parity-checklist.md](../parity-checklist.md)
(`LR-IMP-CAMERA-COVERAGE`, `LR-PROF-CAMERACOLOR`) and open an issue with the camera model; a CC0 sample file helps
most. `<cli> calibrate` can fit a profile for your camera from your own raws and their JPEGs (ARW, NEF/NRW, CR2/CR3/CRW, RAF, RW2/RWL, ORF, PEF, SRW, MRW, ERF; not DNG).

## Photos are missing

Library → Find Missing Photos… lists photos whose originals can't be found (a disconnected drive, a renamed folder)
and relinks them. Their edits and metadata are safe in the catalog meanwhile. A folder that can't be read (permissions, a
disconnected share) shows the reason in the grid instead of an empty "No photos in this folder".

Photo → File → Reload from Disk re-reads files changed outside the app; a file it can't read (gone, unreadable, on a
drive that isn't responding) is left as it was and counted in its message ("2 could not be read"), and the
`photo.reload` command lists each one under `failed` with the reason.

Library → Validate DNG Files checks the selected DNGs' raw data against their checksum and lists damaged files.

## The catalog won't open

- After an update the app first shows *Opening your catalog* while it makes and checks a safety copy of the
  catalog (the progress bar moves by the copy's bytes); on a large catalog this takes a little while and is
  normal, not a hang. A catalog that still can't be opened ends at the usual window offering Try Again.
- "This library is already open in …": another running program holds the library's lock (the message names the
  process and computer). Close it there. A `catalog.lock` file left by a crash doesn't block anything: the
  operating system releases the lock when the process ends.
- File → Test Catalog Integrity checks the store; File → Restore Catalog from Backup… or opening a copy from
  `backups/` gets you back to the last good state.

## Updating the app

Help → Check for Updates… reads the project's release feed and, when something newer exists, offers to
download it for this system and install it; the app restarts afterwards. The dialog says how long ago it last
checked ("Last checked 5 minutes ago"). When the download is ready, "Install and Relaunch" is highlighted and has
the keyboard focus, so Return presses it. When `<PREFIX>_DISABLE_UPDATES` is `1`, `on`, `true` or `yes` (distro packages
such as the Nix package set it), Check for Updates… is greyed out and the start-up check never runs: the package
manager handles updates. Things that can go wrong:

- "Could not reach the release server" or "the release server answered 403": no internet, a proxy, or GitHub's
  rate limit. The check uses the release's `latest.json` first, which usually still works; try again later.
- "Release X has no download for this system": that release has no file for this platform (a platform added
  after it was published, or one we don't package). Get it from the project's releases page, which the dialog
  links to.
- Before anything is downloaded, the app checks that the release's checksum list (`SHA256SUMS.txt`) is
  signed with the project's update key; the download must then match the size the release states and the
  SHA-256 that signed list records. "The update could not be verified, so it was not installed: …" says
  which check failed (the list or its signature is missing, it was signed with another key, or it doesn't
  list the file); a file that fails the check is deleted and nothing is installed. Get that version from
  the releases page instead, and tell the project.
- "This build can't verify updates": the build was made without an update key (a fork or a build from
  source). It still tells you when a new version is out; download it from the releases page.
- An update installed through the Windows installer (`.msi`): the app quits, the installer runs and
  the app starts again when it is done. When the installer wants a Windows restart as part of it
  (rare), the app starts after that restart instead. Start-menu shortcuts — and taskbar entries
  pinned from them — keep working across updates. If the installer fails, or Windows' permission prompt
  is declined, nothing is started; the next start writes the reason to the app's log, and the installer's
  own log is `update-install.log` beside the download.
- A Windows copy unpacked from the portable zip (with or without `portable.txt`) updates itself: the new zip is
  unpacked beside the program, its files replace the copy's own, and the new version starts once the app has quit.
  Only the zip's files are replaced; `portable.txt`, the portable data folder and anything else you put there stay.
  - If you cancel quitting (a task still running, say), the new version waits and starts when the window does
    close. A copy you start by hand meanwhile is already the new version.
  - The previous files are kept as `<file>.update-old` until the new version is up. If it doesn't come up (it
    stops before its window shows), its next start puts the previous files back and starts the previous version;
    the new version's files are then deleted as `<file>.update-failed`. Starting the app again while the new
    version is still coming up (a large library opening) doesn't count as a failure. If a previous file can't be
    put back (another program, often a virus scanner, holds it), the new version's file stays in its place,
    nothing is deleted, and the next start tries again.
  - The updater keeps its record of an update in `.<binary>-update.json` beside the program, and leaves a small
    hidden `.<binary>-update.json.lock` there for good.
  - The restart doesn't carry over the command-line arguments the app was started with (`--library`, files to
    import), as after the MSI: the library last used opens.
  - A copy under Program Files, or in a folder it can't write to, gets the zip and its folder shown instead. A copy
    the MSI installed (Windows Installer is asked, for every product that has the app's component) always updates
    through the MSI.
- A Mac app is replaced in place: the new version is copied beside it, checked (its version, and that this Mac's
  macOS is recent enough for it: "the new version needs macOS … or later" means the installed version stays),
  then swapped in. The previous app is kept beside it, hidden as `.<app name>.app.old`, until the new version has
  started; if the new one doesn't open, rename that folder back to use the previous version.
- An AppImage update replaces the AppImage this copy runs from, and nothing else. A copy installed another way (a
  package, a tarball) that was started from another AppImage's terminal or editor is told to install the update
  the way it was installed.
- A tarball (Linux riscv64, FreeBSD) is downloaded and its folder shown: quit the app and unpack it over the
  installation yourself.
- "Check for updates when the app starts" is off until you turn it on (Settings → General, the welcome dialog
  of a first start, or the update dialog); Help → Check for Updates… always works by hand. The setting lives in
  the app's own settings folder (`updates.json`), not in a catalog. Runs that keep no settings (`--memory`,
  `<PREFIX>_NO_PREFS`) and headless sessions (`snapshot`, MCP) never check at start.

## Chinese or Japanese text shows boxes

The build was made without craft-fonts. Release builds always include it; for source builds set
`CRAFT_FONTS_DIR` (see [getting-started.md](getting-started.md)).

## Tethered capture doesn't import

The session watches a folder; a shot is imported once its size stops changing between two scans. Check
`tether.status` (the folder, `active`), and that the camera software saves to that folder. Existing shots are
skipped when the session starts unless you turn that off ([tethering.md](tethering.md)).

## Network features

Nothing reaches the network on its own: the update check runs once, a few seconds after start-up, only when
"Check for updates when the app starts" is ticked (off by default — see above). Map tiles, reverse geocoding,
model downloads, Immich, SFTP upload and IPP printing all use the network too, and each asks or is configured
explicitly. Behind a proxy or offline, the rest of the app works.
