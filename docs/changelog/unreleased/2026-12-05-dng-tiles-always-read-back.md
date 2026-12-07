## Raw

- **A DNG written with a large tile edge reads back:** the writer held the edge only to 2048, where the reader also refuses a tile grid of more than four times the image's samples and a Deflate tile that is mostly padding; a three-sample or small or thin picture could be written as a file this app then refused. The writer now steps the edge down until the reader's own limits (one shared rule in `tiffraw`) accept it.
