## Library

- **Switching catalogs waits for running tasks:** opening, creating, renaming or restoring a catalog while an export, a plug-in or another task runs asks first, as Quit does; Switch Anyway stops them and waits a few seconds before the switch, and leaves the catalog open if one doesn't stop in time. Plug-ins learn the reason (`job.stopReason` → `switch`, `program.end` status `switch`).
