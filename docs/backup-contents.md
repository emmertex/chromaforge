<!-- Generated from `crates/catalog/src/library_files.rs` by the test `the_contents_page_is_generated_from_the_tables`. Do not edit: change the table, then run that test with `BK_UPDATE_DOCS=1`. -->

# What a backup holds

A library's backup holds the catalog (`catalog.redb`, `catalog.log`, `catalog.snap`), the library's entry file and `catalog-settings.json`, and what the table below marks as kept. The same list, less the entries marked "a backup only", is what the copy kept before an upgrade and the copy kept before a v3 migration hold. A name the table does not list is left out, so a file the app starts writing has to be added to the table.

## In a library's folder

| Name | What it is | In a backup | Why |
|---|---|---|---|
| `catalog.redb` | the catalog | **yes** |  |
| `catalog.log` | the catalog | **yes** |  |
| `catalog.snap` | the catalog | **yes** |  |
| `lineage.json` | the catalog | **yes** |  |
| `catalog.log.damaged-*` | set aside for you to look at | no | a damaged log the app set aside, kept for the user to look at |
| `prefs.json` | your own work | **yes** |  |
| `presets.json` | your own work | **yes** |  |
| `folder-stamps.json` | tied to the catalog | **yes** |  |
| `people.json` | your own work | **yes** |  |
| `concepts.json` | your own work | **yes** |  |
| `publish.json` | your own work | **yes** |  |
| `Profiles/` | your own work | **yes** |  |
| `face-prototypes-*.json` | your own work | **yes** |  |
| `Interop/lightroom-index.json` | your own work | **yes** |  |
| `focus-scanned.bin` | tied to the catalog | **yes** |  |
| `face-scanned.bin` | tied to the catalog | **yes** |  |
| `genfill/` | your own work | a backup only (the whole folder, with the records of paid requests and their prompts and replies; you can switch it off) | the copy kept before an upgrade leaves it out |
| `face-embeddings-*.bin` | tied to the catalog | a backup only | the copy kept before an upgrade leaves it out |
| `ml-embeddings-*.bin` | tied to the catalog | a backup only | the copy kept before an upgrade leaves it out |
| `denoise/` | large, built again on demand | a backup only (its `.lcdn` files) | the copy kept before an upgrade leaves it out |
| `subject-masks/` | large, built again on demand | a backup only (its `.lcsm` files) | the copy kept before an upgrade leaves it out |
| `view.json` | where you left off | no | where the user left off (source, sort, selection), not something set up; rewritten at every close |
| `import-finishing.json` | where you left off | no | the plan of an import not yet finished, bound to this moment's photo ids; removed when it is done |
| `background-skipped.json` | tied to the catalog | no | which photos the background jobs found nothing to do for; they are tried again if it is lost |
| `thumbs/` | large, built again on demand | no | a cache: thumbnails |
| `Smart Previews/` | large, built again on demand | no | a cache: smart previews, built again from the originals |
| `fills/` | large, built again on demand | no | a cache: spot-removal fills, computed again |
| `Originals/` | photos and other programs' files | no | the photo files the library copied in: the photos themselves, backed up as files, not with the catalog |
| `Synced/` | photos and other programs' files | no | copies of photos synced from other devices, which still have them |
| `Immich/` | photos and other programs' files | no | files downloaded from the Immich server, which still has them |
| `Backups/` | backups | no | the backups themselves, under the name the first versions used |
| `backups/` | backups | no | the backups themselves |
| `Interop/` | photos and other programs' files | no | archives and lists of exceptions of imports from other programs, about what the source catalog holds, which is the real source; only Forget reads one back, for its warnings about the source as a whole (issue #2329); the import index in it is kept |
| `sync/` | not decided | no | device-sync state (the replica of the library); whether a backup keeps it is not decided |
| `backup.json` | a working file | no | what a backup holds, checksummed (`crate::manifest`): it is made with a backup and lives in its folder |
| `catalog.lock` | a working file | no | the lock that keeps a second program out of the open library |
| `catalog.lock.owner` | a working file | no | a note of who holds the lock |
| `*.tmp` | a working file | no | a file being written, renamed into place when whole |
| `*.new` | a working file | no | a store being made, renamed into place when whole |
| `*.rewrite` | a working file | no | a store being rewritten, renamed into place when whole |
| `*.migrating` | a working file | no | a store being migrated, renamed into place when whole |
| `*.partial` | a working file | no | a backup or copy being made, renamed into place when whole |
| `*.corrupt-*` | set aside for you to look at | no | a damaged settings file the app set aside, kept for the user to look at |
| `restore.journal` | a working file | no | the record of a restore that is under way: made before the first file moves, retired when it ends |
| `.restore-*.staged/` | a working file | no | a restore's files from the backup, waiting to be moved in |
| `before-restore */` | set aside by a restore | no | what a restore replaced, kept so that it can be undone; a copy of the library does not hold it |
| `restore-abandoned-*/` | set aside by a restore | no | what a rolled-back restore had put in place, kept for you to look at |

## In the app's settings folder

None of this belongs to one library, so no backup of a library holds it, and a restore never touches it.

| Name | What it is | Why |
|---|---|---|
| `ui.json` | your own work | the interface's settings and the list of recent libraries |
| `Library Store/` | your own work | presets, folders and favourites shared by the libraries that keep none of their own |
| `sensor-maps/` | your own work | each camera's sensor map, learned over many shots, and the dark frames |
| `connections.json` | not decided | the connected services (machine-local); what a restore does with it is not decided |
| `genfill-consent.json` | not decided | the generative-fill terms accepted (machine-local); what a restore does with it is not decided |
| `genfill-keys.json` | a secret | the API keys of the generative-fill services |
| `genfill-keys.lock` | a working file | the lock a change to the generative-fill keys is made under |
| `credentials.enc` | a secret | the credentials of the connected services |
| `credentials.json` | a secret | which credentials are stored |
| `instance.json` | a secret | a token and the process id of the running copy |
| `control-token-*` | a secret | the token of the control channel, written while it is on |
| `immich/` | large, built again on demand | the Immich accounts' cache |
| `logs/` | a working file | the log files |
| `window-init.marker` | a working file | a marker that a window opened, to notice a graphics failure |
| `window-hung` | a working file | which graphics backends hung or died while a window was starting |
| `window-lost` | a working file | which graphics backend a window lost its device with |
| `window-renderer-2` | a working file | the graphics backend chosen for the window |
| `gpu-init.marker` | a working file | a marker that the graphics card was being set up, to notice a failure |
| `gpu-lost.marker` | a working file | a marker that the graphics card was lost |
| `control-surfaces.json` | your own work | the settings of control surfaces |
| `ui.json.corrupt-*` | set aside for you to look at | a damaged settings file of the interface, set aside |
| `ui.json.layout-*` | set aside for you to look at | the interface's settings as they were before a damaged layout was dropped |
| `models/` | large, built again on demand | downloaded face models |
| `denoise-models/` | large, built again on demand | downloaded denoise models |
| `ml-models/` | large, built again on demand | downloaded search and selection models |
