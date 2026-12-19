### Face-aware sharpness in the Image Quality Scanner
- The Image Quality Scanner now measures sharpness inside detected faces, so Portrait Mode and shallow depth-of-field photos with a sharp subject are no longer penalized for their deliberately soft background (issue #1857).
- A new **Face-aware sharpness (ignore background bokeh)** toggle under **Basic Factors** controls it (on by default). Photos without detected faces still use whole-frame sharpness, and the other factors are unchanged.
