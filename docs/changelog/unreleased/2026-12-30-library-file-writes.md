## Fixes

- **Saving the library** keeps the permissions of its files (macOS and Linux), so a library in a shared folder stays writable for others after a save or Optimise.
  - Optimise writes through a link at the database instead of replacing it. A folder that can't be flushed to disk after a rewrite is reported.
