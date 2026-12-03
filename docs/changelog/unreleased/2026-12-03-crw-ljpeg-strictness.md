## Fixes

- **Damaged Canon CRW and lossless-JPEG raws are refused instead of decoding wrongly:** a CRW whose picture width is not a multiple of 8 stopped decoding part-way and returned a picture with the rest zero; a lossless JPEG whose Huffman table held a symbol above 16 (not a valid difference category) produced wrong samples; and a second frame header in one stream added its components to the first one's (up to 255). All three are now errors.
