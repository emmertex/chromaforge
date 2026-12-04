## Fixes

- **The web build refuses oversized raw files instead of aborting:** on 32-bit targets the raw sample cap was the same 2^30 as on desktop, which is more than a 32-bit allocation can hold, so a file at the cap made the app stop instead of reporting "image too large". The cap is 2^27 samples there (over 100 megapixels).
