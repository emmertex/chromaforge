### Catalog saves and backups

- A signal that interrupts the copy no longer makes the pre-upgrade backup (and with it the upgrade) fail, and the backup's progress no longer counts earlier files twice.
- A slow or stalled drive while the catalog is being saved is now reported as taking too long, not as the log writer having stopped.
- A sidecar or original that is read-only (mode 0444/0400) keeps its extended attributes (Finder tags, comments) when it is replaced.
