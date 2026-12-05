## Fixes

- **Remote denoise:** the tile protocol is now version 2 (it gained the optional `scale`), and the version is checked exactly, so an older client against a newer server (or the other way round) is refused with "protocol version N only" and falls back to local denoising instead of drawing a picture a power of two too dark. Both ends need updating together.
