## Fixes

- **Full colour when zoomed in:** on a wide-gamut monitor, zoomed-in views keep the same colours as the view at Fit.
  - **Zoomed views and the monitor profile:** zoomed in, the loupe, Before/After, Compare, Reference and Survey were rendered in sRGB, so a wide-gamut monitor showed nothing beyond it, and the part of a 1:1 preview shown meanwhile was not converted at all. Both use the monitor profile like the view at Fit now.
