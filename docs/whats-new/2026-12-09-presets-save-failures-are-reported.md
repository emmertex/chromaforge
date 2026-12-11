### Presets that could not be saved are reported
- When the desktop app cannot write your presets and profile lists (a full disk, a share that dropped), the "changes not saved" warning stays until a write really succeeds, instead of clearing when the save is handed to the background. Quitting while a slow save is still running now says so rather than closing silently.
- The shared presets and settings files are no longer replaced by an empty file if they cannot be assembled, and a damaged crop-aspect list in a library's preferences no longer makes the app set the whole preferences file aside.
