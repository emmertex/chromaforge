## Fixes

- **Catalog store: no write on open of large libraries, damaged meta values refused:** a store loaded in pieces is read from a read-only file with redb's writes kept in memory, so the file is untouched (and loads from read-only media); a damaged `version`, `seq` or `generation` is reported as damage with restore advice rather than read as 0.
- **LightCraft import:** an unreadable History, Versions, import look or Before no longer costs the photo its other edits (each field left out is counted); a photo's History is no longer trimmed to 200 steps; a gap in the log stops the replay there and is reported.
