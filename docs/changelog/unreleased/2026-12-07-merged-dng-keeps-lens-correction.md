## Fixes

- **Merged DNGs keep a `WarpRectilinear2` lens correction:** the correction re-expressed for the merge's default crop used a valid-radius range past what the DNG reader accepts, so the merged file read back with an unknown opcode and no correction. The range is now clamped to 1, which changes no pixel of the crop; a crop too small and far from the optical centre to express is left without the correction.
- **Hostile opcode numbers:** non-finite or absurd gains, deltas, scales, warp and vignette coefficients and optical centres in a DNG's opcode lists are read as refused opcodes, and a list's product of many multipliers is held to a finite value, so a broken file cannot fill the picture with NaN.
