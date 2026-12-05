## Fixes

- **DNGs the app writes state the DNG version they need:** every DNG said it could be read by a DNG 1.3 reader, even when it held Deflate or floating-point data (HDR merges, Render to DNG, lossy DNGs; DNG 1.4), a profile gain table map (1.6 and 1.7) or a lens-correction opcode of DNG 1.6. The version tags are now worked out from what the file actually contains, so an older converter is told it cannot read such a file instead of showing a wrong picture. Plain integer exports are unchanged.
