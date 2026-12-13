## Fixes

- **Catalog saves and backups:** an interrupted read no longer fails the pre-upgrade backup, backup progress counts each byte once, a stalled drive during a save is reported as a timeout rather than a stopped writer, and a failed catalog write no longer leaves a temp file behind. Read-only files keep their extended attributes when replaced.
