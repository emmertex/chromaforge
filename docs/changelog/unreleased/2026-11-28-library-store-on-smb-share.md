## Library

- **The catalog store on an SMB share (macOS):** the v4 store (`catalog.redb`) flushed through the full flush that SMB shares mounted by macOS refuse, with none of the plain-`fsync` fallback the library's other files have (#1407), so a library there could fail to be created, opened or saved. Its flushes, the log thread's folder flushes, the store's folder flushes and the copy kept before an upgrade now all go through the same fallback. The catalog-upgrade failure message no longer blames disk space alone.
