## Fixes

- **Sidecar saves are safer beside other apps:** a sidecar another app wrote between our read and our write is left as it is (the save is refused, try again) instead of being overwritten by a merge of the older bytes; the backup made before a non-XMP sidecar is replaced is verified and durable; Read Metadata from File no longer applies a master's sidecar to its virtual copy, and reads a TIFF-based raw's XMP without reading the whole file.
