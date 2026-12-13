## Fixes

- **Catalog store: no write on open of large libraries, damaged meta values refused:** a store loaded in pieces is read from a read-only file with redb's writes kept in memory, so the file is untouched (and loads from read-only media); a damaged `version`, `seq` or `generation` is reported as damage with restore advice rather than read as 0.
- **Import of the earlier catalog format:** an unreadable History, Versions, import look or Before no longer costs the photo its other edits (each field left out is counted); reading the library no longer trims a photo's History (adding the photo keeps its newest 200 steps); a top-level section of the catalog this app has no place for is counted as left out and logged; a gap in the log stops the replay there and is reported.
