### Search indexing skips photos it can't read
- Indexing photos for search no longer pauses on photos whose pictures can't be read (a damaged or unsupported file): it skips them and goes on, so a large library indexes overnight without stopping (issue #2066). Indexing still pauses if the AI model itself keeps failing.
- Each skipped photo is listed with its file's full path and the reason, on the row's "failed" count and in the log.
