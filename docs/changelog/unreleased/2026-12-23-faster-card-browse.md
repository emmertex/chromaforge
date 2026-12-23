## Import

- **Browsing a card reads a fraction of each raw:** the Import tab describes a TIFF-based raw (CR2, NEF, ARW, DNG, ORF…) from its headers without reading the inside of its image data, and hashes nothing while browsing: about 0.3 MB of a 24 MB Canon CR2 instead of all of it, so a card's photos come in far sooner (#2522). The import that takes a browsed photo reads its file in full, as before: duplicates are still found by content, Copy still verifies each copy, and the photo joins the library with its hashes.
