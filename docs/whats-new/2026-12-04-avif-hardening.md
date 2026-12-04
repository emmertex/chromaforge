### AVIF files: damaged ones give an error, colours and crops are exact
- A damaged or deliberately crafted AVIF file that asks for far more memory or work than it holds (repeated or zero-width data extents, thousands of transform properties, a grid of thousands of tiles or one that declares a huge canvas under a few small tiles) now gives an error instead of using up the computer's memory or making the app unresponsive. The decoder also honours the memory budget of an import and refuses a picture that would need more.
- A grid whose tiles do not cover its image is refused instead of showing a black margin. A picture whose declared size differs from its AV1 data opens at the declared size, as in other AVIF viewers.
- AVIF pictures coded in limited range with the identity (GBR) matrix, or with YCgCo, now show the right colours, and a monochrome picture is grey whatever its matrix.
- A cropped AVIF (a clean aperture) is cut at the same pixel as a cropped HEIC, and an impossible crop is an error instead of showing the whole picture.
- Gain map AVIF exports keep the link from the picture to its EXIF (and from an alpha plane to the picture), so other viewers find the EXIF in them.
