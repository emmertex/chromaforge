## Library

- **Imported `.cube` profiles that do not load say so:** `register_all` returns the profiles it could not register (missing, unreadable or oversized copy, a table the reader now refuses, one past the memory budget) with the reason; the session keeps them (`lut_profiles_unloaded`, recomputed on open, cleared on delete) and `profiles.menu` / `profiles.list` show an `unloaded` field on them. The log line stays; nothing reads the log.
