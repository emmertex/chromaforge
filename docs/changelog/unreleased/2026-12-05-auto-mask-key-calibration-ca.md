## Fixes

- **The automatic selections follow the vignetting calibration and Remove CA:** turning either on or off reused a cached Sky, Subject or scene analysis made on the other picture, because the analysis was filed without them. They are now part of what the analysis is filed under (the lateral-CA shift itself is read from the pixels, which differ per decode size).
