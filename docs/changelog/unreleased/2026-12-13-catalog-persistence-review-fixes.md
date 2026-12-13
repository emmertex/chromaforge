## Fixes

- **Backups hold the library's presets and are never half-written:** scheduled and pre-upgrade copies include `presets.json` and `folder-stamps.json` (and the pre-upgrade copy `prefs.json`); a backup takes its name only when complete.
- **Export and Import as Catalog:** companion JPEGs travel with exported originals, copies are flushed and verified, an unreadable source log is an error, same-named collections no longer overwrite each other, and a partly-new stack is counted.
- **Browsed records:** more kinds of edit keep a baseline-less record from being forgotten.
