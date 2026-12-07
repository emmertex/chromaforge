## Fixes

- **The histogram stays the photo's under a diagnostic view on a profiled display:** with a display profile set, holding Alt on Whites or Blacks (the clipping view), or showing the mask, Spot or Point Color range overlay, replaced the histogram with the overlay's own (a black-and-white histogram); it now keeps the photo's. While the overlay shows, the histogram reads the display-primary pixels as sRGB, so it can differ slightly from the one shown without the overlay.
