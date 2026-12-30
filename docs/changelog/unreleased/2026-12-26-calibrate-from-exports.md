## Develop

- **Command line camera calibration from Lightroom exports is stricter:** only exports at the baseline preset are used, and one lens is fitted from that lens's photos.
  - The command line calibration tool now uses only exports that are at the baseline preset and carry their develop settings; colour grading, colour mixer and mask edits are caught too, and the baseline preset resets the sliders it can.
  - Fitting for one lens now uses that lens's photos only.
  - A few converted DNGs among many raws no longer get the camera's exposure baseline twice.
  - A fit is checked on renders like the app's own, and one that could not be checked is kept for converted DNGs only.
  - Colours clipped in one channel of an export are no longer fitted as the true colour.
  - Very tall or very large images are refused or compared quickly instead of running out of memory or appearing to hang.
