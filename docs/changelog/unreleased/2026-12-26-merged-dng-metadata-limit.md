## Fixes

- **Update DNG Preview & Metadata no longer breaks a merged DNG:** when the metadata would grow too large, it refuses and says why.
  - Update DNG Preview & Metadata now refuses, saying why, when a merged DNG's metadata would grow too large for its merge record to be read back. Before, the file was rewritten and was no longer recognised as that merge.
