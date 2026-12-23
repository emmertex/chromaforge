### Plug-in background work: lists and patterns
- A plug-in's `watch.list` now gives every watch a `patterns` list, empty when it has none, the same shape `watch.start` answers with; before, a watch started without patterns had no `patterns` key in the list.
- A stored watch or timer that can't be read or no longer fits (a bad id, a relative folder, an interval out of range, a repeat, one past the most a plug-in may have) is now named in the log when it is dropped from `plugins.json`.
- A `?` in a watch's file-name pattern now matches a capital dotted `İ` as one letter.
