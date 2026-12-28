## Fixes

- **The command line does what you typed, or says why not:** options that would be ignored are refused, and `cull` and `quality-scan` find relative folders.
  - `cull` and `quality-scan` find a folder typed relative to the current one.
  - `cull --set-badge` with a folder, `--scope` or `--collection` badges those photos, not the selected ones.
  - `quality-scan --scope selection` works.
  - Options that name different photos, numbers such as `nan`, and `restore` options that would be ignored are refused.
  - `sync-folder` and `open-url` need `--library` or `--connect`, and `cull` and `quality-scan` need photos to look at, instead of reporting success for nothing.
  - `--connect` is read the same way by every command.
