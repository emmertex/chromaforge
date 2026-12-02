## Performance

- **Cancelling an export stops sooner:** an Original or DNG export of a large file checks for a cancel between its steps (location checks, raw decode, colour, write), and a JPEG file size fit or a gain map or HDR encode checks between its full-size encodes, so a cancelled photo no longer runs to the end of its stages.
- **Graphic watermarks prepare their logo once:** the premultiplied, resized logo is kept for photos of the same size, and the colour conversion into the export space is set up once per photo instead of once per logo pixel (a 2048 px logo on a 6000 x 4000 photo: sRGB 22 ms to 8 ms, Display P3 224 ms to 29 ms per photo on one machine).
