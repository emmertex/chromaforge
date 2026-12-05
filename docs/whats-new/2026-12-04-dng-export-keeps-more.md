### DNG export keeps more of the original
- A Nikon D1X or D1H raw exported or converted to DNG keeps its pixel shape, so the DNG no longer reads back squashed.
- A DNG exported or converted as DNG keeps its noise profile and render hints (the camera's noise model and demosaic hints that other converters use).
- DNGs the app writes now state the DNG version they need, so an older converter says it cannot read a file with Deflate, floating-point or lens-correction data instead of showing a wrong picture.
- Render to DNG and half-float DNG exports no longer turn an infinite brightness into black.
