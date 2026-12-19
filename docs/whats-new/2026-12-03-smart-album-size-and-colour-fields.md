### Smart albums can test size before the crop, bit depth and colour
- New smart-album fields: size before the crop (long edge, short edge, width, height, megapixels), Bits Per Channel, Source Color Mode and Source Color Profile. Lightroom smart collections that use them now import as smart albums.
- Width, Height and the other size fields now follow the crop, as in Lightroom; use the "uncropped" fields for the photo's full size.
- The colour fields come from the files. New imports record them, and photos imported earlier are read in the background (a **Reading source colours** row; Metadata ▸ Read Source Colour). This raises the library format, so older versions can't open a library this version has upgraded.
