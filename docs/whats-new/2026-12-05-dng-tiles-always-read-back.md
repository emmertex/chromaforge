### DNG export
- A DNG written with a large tile size (Deflate, lossless JPEG or lossy tiles) now always opens again: a three-sample or very small or thin picture written with tiles far bigger than it used to be refused when read back, so the writer now shrinks the tile to what the reader accepts.
