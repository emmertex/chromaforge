## Raw

- **`DefaultScale` is written for the ratios the reader keeps, exactly:** the writer wrote it for any non-square pixel, but the reader keeps only 1.5 to 4, so other ratios came back as square pixels; and a ratio like 5/3 written as a six-decimal rational read back one `f32` step off. Only a tall pixel is written now, as the short rational when that reads back the same `f32`, else as the exact binary fraction.
