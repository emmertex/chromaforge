## Library

- **Sidecars are safe after a Lightroom import that reads originals later:** nothing is written until each sidecar has been compared, and one that differs is marked as a metadata conflict.
  - `library.readOriginals` never writes XMP sidecars, with automatic writing on or off, and reports the count that differ.
