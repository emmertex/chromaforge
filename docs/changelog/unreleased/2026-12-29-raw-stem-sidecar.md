## Fixes

- **XMP beside a raw:** a JPEG, TIFF or other picture imported without the raw beside it no longer reads, overwrites or renames the raw's `name.xmp`; it uses `name.jpg.xmp`.
  - If the app already saved such a JPEG's metadata into `name.xmp`, that file is no longer read for it, and the photo shows its metadata file as changed. Use **Save Metadata to File** (not Read) to write your values to `name.jpg.xmp`.
  - An older sidecar that takes another's place is not read automatically.
