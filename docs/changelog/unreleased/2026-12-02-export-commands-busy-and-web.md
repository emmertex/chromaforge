## Fixes

- **Export with Several Presets:** the item is now greyed out in the web build, which can't write the run's files (every file used to fail with a file-system error); the commands refuse there too.
- **Export commands:** `export.runPresets` and `export.contactSheet` are refused while another export is running, as the window's own exports already were, instead of starting a second export in the same folders.
- **Export Contact Sheet PDF command:** `export.contactSheet` now shows a row in the activity stack and `activity.cancel` stops it before the next photo, with no file written.
