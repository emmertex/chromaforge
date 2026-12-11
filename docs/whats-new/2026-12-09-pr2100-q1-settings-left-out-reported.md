### Settings the app leaves out are reported
- When the app opens a library and has to leave out saved curve presets, crop ratios, file-name templates, your own develop presets (one with the id of a built-in preset), or profile edits, it now says so in a message instead of only in its log. The next save writes the lists without them.
- A malformed preview setting in the catalog settings is reported too.
- Switching libraries or renaming the catalog while your presets are still being saved to a slow disk no longer leaves the library half closed: the app keeps it open, says that the newest presets may not be on disk yet, and closes it when you try again.
