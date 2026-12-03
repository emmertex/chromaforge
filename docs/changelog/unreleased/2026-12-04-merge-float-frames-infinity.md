## Fixes

- **A float frame with an infinite highlight no longer comes out black in a merge:** a float or EXR frame fed to HDR, panorama or focus merge (or any other merge of frames) that held a +infinity sample (a damaged or overflowed render) had it read as black, where every other reader of float files reads it as the brightest value a half float can hold (65504). Merges now read +infinity the same way; NaN, −infinity and negative samples are still black.
