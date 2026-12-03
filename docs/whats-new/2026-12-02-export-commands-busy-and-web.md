### Export with Several Presets: not on the web, and one export at a time
- The web build greys out File ▸ More Exports ▸ Export with Several Presets…: it can't write the run's files there, where each one used to fail with a file-system error.
- The `export.runPresets` and `export.contactSheet` commands are refused while another export is running instead of racing it for the same folders, and the contact sheet command now shows a row in the activity stack that stops it (no file is written).
