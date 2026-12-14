### Saving a sidecar is safer when another app is writing it
- A sidecar another app writes while it is being merged is no longer overwritten with a merge made from the older bytes: the save is refused with "it changed while the new file was being made" and the other app's file is left as it is (try again).
- The copy kept before a sidecar that isn't XMP is replaced is now written like the sidecar itself (read back, folder synced), so it can't be lost to a power cut while the replacement survives, and a failed copy leaves no partial `.bak-` file.
- Read Metadata from File on a virtual copy now says the copy has no sidecar of its own instead of putting its master's metadata and settings over it.
- Read Metadata from File reads a DNG or other TIFF-based raw's XMP without reading the whole file, and the log says why when a sidecar or a raw couldn't be read (a share that dropped out, a file too large).
