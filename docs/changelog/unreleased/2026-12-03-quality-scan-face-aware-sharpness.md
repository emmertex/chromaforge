## Library

- **Face-aware sharpness:** the Image Quality Scanner measures Blur (sharpness) inside a photo's detected face boxes, so Portrait Mode / shallow depth-of-field photos with a sharp subject score on the subject rather than the deliberately soft background; a photo with no measurable face falls back to whole-frame sharpness, and the other three factors stay whole-frame. A "Face-aware sharpness (ignore background bokeh)" toggle under Basic Factors (on by default), `photo.qualityScan`'s `faceAware`, and `chromaforge-cli quality-scan --face-aware|--no-face-aware` control it (#1857).
