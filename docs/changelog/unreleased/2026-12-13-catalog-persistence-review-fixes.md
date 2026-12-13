## Fixes

- **Backups hold what you set up in the library and are never half-written:** scheduled backups and the pre-upgrade and pre-migration copies include `prefs.json`, `presets.json`, `folder-stamps.json`, `people.json`, `concepts.json`, `publish.json` and the `Profiles` folder (not the photo files or the caches); a backup takes its name only when complete. A change to any of these except the folder stamps counts as a change since the last backup.
- **Export and Import as Catalog:** companion JPEGs travel with exported originals, copies are flushed and verified (an unflushable Originals folder fails the export), an unreadable source log is an error, a catalog file over 8 GiB is refused on import, same-named collections no longer overwrite each other, and a partly-new stack is counted.
- **Browsed records:** more kinds of edit keep a baseline-less record from being forgotten.
