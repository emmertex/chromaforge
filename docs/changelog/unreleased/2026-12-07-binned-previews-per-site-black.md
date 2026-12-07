## Fixes

- **Reduced-size previews and black levels:** binned development (thumbnails, fit-to-screen previews, reduced-size exports) normalises every sample with its own site's black level, the rule of the full-size develop, so a clipped sample reads exactly 1.0 at every colour site and a clipped highlight no longer tints when the sites' black levels differ. Non-finite float samples read as black there too. A sample at the white level is now exactly 1.0 in the full-size normalisation as well (the multiplication by 1/range alone was one ulp short for about one range in seven).
