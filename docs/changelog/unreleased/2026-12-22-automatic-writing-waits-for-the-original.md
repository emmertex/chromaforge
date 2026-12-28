## Library

- **Sidecars are safe after a Lightroom import that reads originals later:** automatic writing leaves a photo alone until its sidecar has been compared, and one that differs is marked as a metadata conflict.
  - `library.readOriginals` never writes XMP sidecars, with automatic writing on or off, and reports the count that differ.
  - An edit you made meanwhile to something the sidecar states counts as a difference too. **Save Metadata to File** writes at any time.
