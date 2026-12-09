## Fixes

- **Vignetting Calibration's plausibility check on frames over about 27:1:** the flat-field fit, the calibration and the plausibility check now share one set of grid statistics (reflection padding, median, Gaussian smoothing, trimmed mean). The plausibility copy clamped a mirrored index where the others reflected again, so its smoothing bent a ramp at the edge of a grid 2 or 3 cells across (a panorama strip); that verdict can change. Results are bit-identical for the fit, the calibration and every frame whose grid is at least 4 cells on both axes.
