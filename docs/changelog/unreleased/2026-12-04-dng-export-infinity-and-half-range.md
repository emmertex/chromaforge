## Fixes

- **Render to DNG and half-float DNG exports read infinity as the brightest value, not black:** a +infinity sample (a division by zero in a render) came out black in a rendered DNG, while merges and the readers of float files treat it as the brightest value a half float holds. The DNG writers now use the same rule as everywhere else (+infinity is 65504; NaN and −infinity are black). Float data brighter than 65504 written as half floats is held to 65504 instead of becoming infinity.
