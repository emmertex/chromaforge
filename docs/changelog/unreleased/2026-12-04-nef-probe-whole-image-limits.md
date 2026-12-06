## Import

- **A damaged uncompressed Nikon NEF is refused at import, as it is at render:** the quick read of an uncompressed NEF (older bodies, and files saved with no compression) checked only its first 128 rows against the image-size and strip-table limits, so a file cut short below them, or with an impossible height in its header, was imported as an editable raw and failed at the first render. It now applies the whole image's limits at import.
