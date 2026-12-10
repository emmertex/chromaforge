## Fixes

- **Large layout images:** one over about 16 megapixels is reduced before it is scaled, whatever its longest side, and only the newest chosen is decoded.
- **Graphic limits:** a graphic file over 256 MB names the limit; an EXR graphic over about 33 megapixels is refused (counted at 16 bytes a pixel).
- **Second window Compare:** follows the selection without pinning the main window's compare pair.
