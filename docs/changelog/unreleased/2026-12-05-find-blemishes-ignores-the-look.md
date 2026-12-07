## Fixes

- **Find Blemishes no longer moves with the photo's look:** its fixed thresholds were applied to the render with the photo's own tone curve, exposure, contrast, black and white, noise reduction and grain (only Smooth Skin was taken out), so the same face gave different spots per edit; it now analyses the geometry-only render the dust analysis uses (`dust_map::blemish_settings`, built field by field so a new develop setting must be classified).
