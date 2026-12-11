## Fixes

- **Presets save failures stay visible:** a failed background save of `presets.json` keeps the presets counted as unsaved (the warning, the backup refusal) until a write lands; closing while that save is still running reports it; a panic or a serialization error never empties the file; a non-object `cropAspects` in `prefs.json` reads as the default list instead of discarding the preferences; the catalog store reports a directory sync that failed after a rename.
