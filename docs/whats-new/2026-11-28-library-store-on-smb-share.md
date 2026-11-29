### A library on an SMB share (macOS)
- On a Mac, the library's catalog store flushed itself to disk without the fallback the library's other files use on
  an SMB share, where the full flush is refused, so a library there could fail to be created, opened or saved. The
  store's flushes now fall back to a plain flush there too (upstream issue 1407), as do the folder flushes after the
  catalog's own renames.
- When a catalog can't be upgraded, the message now says to check that the library's folder can be written to and has
  free space, instead of only to free disk space.
