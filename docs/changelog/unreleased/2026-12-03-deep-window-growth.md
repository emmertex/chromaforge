## Develop

- **Zoomed HDR and 16-bit views keep their spot repairs and Smooth Skin at the edges:** a zoomed window of an HDR or 16-bit render did not read beyond its edge for spots whose source lay outside it, Smooth Skin, the Tone Equalizer or Lens Blur (only 8-bit windows did), so those effects were cut off where the window ended. Every depth reads the extra margin now and cuts it back.
