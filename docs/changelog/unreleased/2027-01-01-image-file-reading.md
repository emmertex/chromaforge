## Fixes

- **Image files:** a cut-off XMP packet no longer clears metadata, and odd JPEG headers that import can now be compared. (#2258)
  - Such a header's values are read only with overwrite, and writing such a file is still refused.
