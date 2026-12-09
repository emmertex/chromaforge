## Fixes

- **Merged DNGs keep a `WarpRectilinear2` lens correction:** the correction re-expressed for the merge's default crop used a valid-radius range past what the DNG reader accepts, so the merged file read back with an unknown opcode and no correction. The range is now clamped to 1, which changes no pixel of the crop; a crop too small and far from the optical centre to express is left without the correction.
