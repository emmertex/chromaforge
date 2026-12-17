## Fixes

- **Automatic XMP writing keeps another app's change (#1589):** an automatic write over a sidecar changed on disk and not read yet is skipped and the photo marked as a conflict; a retried write records the photo in step, and a background write records the state its packet was made from.
