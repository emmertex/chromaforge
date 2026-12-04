## Fixes

- **Thumbnails and previews of EXR and float TIFF files no longer make a whole extra copy of the picture:** the 8-bit copy, the working-space conversion and the Enhance / denoise input now make NaN and infinity finite in the one pass that converts each pixel, instead of cleaning a full copy first (about 12 bytes a pixel more for a 100 MP file), and an ordinary JPEG or PNG no longer pays for the overflow check that only a float file can need. The pictures are unchanged.
