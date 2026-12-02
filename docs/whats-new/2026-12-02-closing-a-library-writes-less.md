### Closing a library no longer rewrites the catalog
- Closing a library you did not change leaves its files exactly as they were (before, every close rewrote the catalog store, so backups copied the whole file again). After a few edits, closing only appends them to the catalog's log, which the next open reads back; the store is rewritten at close only once the log has grown to the size that compacts it during a session.
- Backups, the integrity test and Optimise still save everything first, so a backup always holds every change.
