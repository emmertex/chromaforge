## Fixes

- **Flat-field placement from the start of a file checks the whole structure:** the Optics panel's placement reader took a zero-padded first prefix of a NEF, ORF or PEF as the answer whenever it gave one, so a maker note's sensor window lying past the prefix read as absent and a cropped-frame file was matched, or refused, as if it were full frame. A prefix now answers only when every table and out-of-line value of the file's TIFF structure, the maker note's bytes included, lies inside it; otherwise the next prefix, then the whole file, is read.
