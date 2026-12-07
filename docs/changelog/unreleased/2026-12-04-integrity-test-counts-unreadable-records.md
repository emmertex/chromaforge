## Fixes

- **Test Integrity counts records that could not be read:** `catalog.checkIntegrity` returns `unreadableRecords` and answers `ok: false` when it is above 0, for a record of any table (it was only the photo count before, so an unreadable collection or stack passed). The app words it on its own, with the count and the advice to restore a backup; any other failure keeps the older message. The backup's integrity test is unchanged.
