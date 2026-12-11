## Fixes

- **Settings left out on load are reported:** curve presets, crop ratios, file-name templates, user presets that share a built-in id, profile edits and a malformed previews setting that the load drops now raise a library warning (the log held them before).
- **A refused close leaves the library open:** when a presets.json save is still running at close, closing the library, switching libraries or renaming the catalog now fails before anything is closed, instead of after the catalog's journal was closed.
