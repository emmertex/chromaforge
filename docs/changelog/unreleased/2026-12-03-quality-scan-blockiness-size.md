## Fixes

- **The Image Quality Scanner no longer calls every large JPEG free of blocking artifacts:** the scan reads a 512 px thumbnail of each photo, where the 8-pixel block grid of a larger JPEG is narrower than a pixel, so its **Compression artifacts** factor came out as a "clean" 100 for essentially every JPEG over 512 px, and that number fed the score that assigns stars and flags. A JPEG larger than 512 px now has no compression factor (shown as absent, as for a raw) and its score is the mean of the other factors; JPEGs of 512 px or less are measured as before.
