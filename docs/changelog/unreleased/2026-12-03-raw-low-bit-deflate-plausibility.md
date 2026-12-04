## Fixes

- **A mostly blank low-bit compressed raw image is no longer taken for a damaged one:** the check that a file holds enough data for the size it claims allowed 2048 samples a byte whatever the sample size, but a blank 1-bit Deflate strip reaches about 8000; the allowance now grows with the number of samples that fit a byte (8-bit and wider samples keep 2048), and the message names the sample size.
