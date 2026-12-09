## Fixes

- **Profile Manager lists in the shared store:** hidden profiles, renames/regroupings and per-camera-body profiles are read back from the store's presets.json (they were written and never read).
- **Shared-store curve presets:** sanitised on load like a catalog's own (cap, names, points), with a notice for what is left out.
- **Shared-store files:** an unreadable entry costs only itself (the file is kept aside and named); a shared.json from a newer format is never overwritten.
- **Store merge and keep-a-copy:** a merged profile file never replaces an existing one; the keep-a-copy reply names files that were not copied; presets gathering reports unreadable or skipped backups and retries a library that did not read.
