## Fixes

- **Opening a library** that has only its latest changes, without the files that hold the rest, is refused, when opening or importing it, instead of making a nearly empty library.
  - An older catalog file that is cut off is refused before any copy of it is made.
- **Checking a suspect catalog for damage** no longer fills the temporary drive or leaves large files there for good.
