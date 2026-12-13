### Backups hold the library's presets, and a backup is whole or not there
- A scheduled or manual backup, and the copy kept before an upgrade, now also hold the library's `presets.json` (develop presets, folders and favourites when the library keeps its own) and `folder-stamps.json`; the pre-upgrade copy holds `prefs.json` too. Restoring one brings those back with the catalog. A change to the presets alone now counts as a change since the last backup.
- A backup is built under a hidden name and takes its date name only when every file is copied and verified. After a crash or power loss part-way, the half-written copy is no longer taken for the newest backup (or counted toward how many to keep); the next backup removes it.
- A catalog whose last backup is dated in the future (a clock that was wrong once) is backed up at the next exit instead of waiting until that date.
- An older v3 library written by a newer version is refused before the copy of it is made.
