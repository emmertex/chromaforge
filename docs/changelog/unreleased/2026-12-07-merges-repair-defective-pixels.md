## Fixes

- **Merge frames are repaired before they are merged:** Pixel Shift (registered and plain), HDR, Panorama, Focus Stack and Enhance repair each raw frame's defective and outlier photosites first, with the photo's own settings; before, one defective photosite became a 4 × 4 block of identical outliers in every merged Pixel Shift DNG. Merges never learn into the camera body's pixel map, and a three-sample (merged or demosaiced) file neither teaches a body map nor is corrected by it.
