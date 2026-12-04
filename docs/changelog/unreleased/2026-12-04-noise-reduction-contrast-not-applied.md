## Fixes

- **The manual says what Noise Reduction Contrast does, which is nothing yet:** the slider is stored with the edit and a Lightroom value is imported and kept, but no part of the render reads it, so moving it changes no pixel. The feature checklist no longer counts luminance noise reduction as complete, and a new test lists any slider with no effect so the next one is caught.
