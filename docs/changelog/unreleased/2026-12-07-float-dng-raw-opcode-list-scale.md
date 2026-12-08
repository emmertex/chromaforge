## Fixes

- **OpcodeList1 on floating-point DNGs:** the raw-value opcode list ran with the 16-bit integer scale (65535 = 1.0) on every sample type, so deltas, polynomials and maps on a 0 to 1 float sample were off by a factor of 65535. It now runs at 1.0 for float samples. Integer samples are unchanged: they are held at their stored counts and the list runs at 65535 at any bit depth, which is now documented; whether the DNG specification scales them by white level first is not checked and left as it was.
