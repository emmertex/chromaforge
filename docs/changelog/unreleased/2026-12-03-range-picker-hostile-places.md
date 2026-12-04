## Fixes

- **The Colour and Luminance Range pickers refuse impossible places:** a point that is not a number sampled the photo's top-left pixel instead of nothing, and an area millions of times past the photo's edge overflowed the pixel indexes (a crash in debug builds). Both now answer "nothing there".
