## Fixes

- **The automatic selections' key sees the vignetting calibration and Remove CA:** `photo_key`'s identity branch built its frame with the lens only, while the frame the models sample (`frame_for`) also carries the calibration gain and the lateral-CA estimate, so toggling either reused a cached Sky, Subject or scene analysis made on the other frame. The key now adds the gain and the Remove CA switch (the estimate itself is read from the pixels, which differ per decode size).
