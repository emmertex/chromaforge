## Fixes

- **Point Color's range view matches the slider on wide-gamut displays:** with a display profile set (an Apple P3 display, for one), the "visualize range" view read the screen's pixels as sRGB, so it could show a different set of colours from the one the Point Color range selects. It now reads them in the display's own primaries.
