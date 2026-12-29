## Fixes

- **Opening a library** that has only its latest changes, without the files that hold the rest, is refused instead of making a nearly empty library.
  - An older catalog that is cut off or not readable as a catalog file is refused before any copy of it is made.
- **Checking a suspect catalog for damage** no longer fills the temporary drive or leaves large files there for good.
