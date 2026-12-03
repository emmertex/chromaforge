## Fixes

- **A mask with out-of-range numbers can no longer black out its area:** a sidecar, preset or `develop.merge` carrying a mask exposure of 1e30 (or a mask curve point at 1e300) turned the pixels under the mask to NaN, which render black and write NaN into float exports. Mask sliders, curves and colour mixers now go through the same range check as the global ones when settings arrive as JSON; the limits are the ones the Mask panel already used.
