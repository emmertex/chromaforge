### Levels and colour layout of Pentax raw files (PEF)
- The white level is now measured inside the picture only, so bright border columns no longer keep a clipped highlight from reaching full white.
- In files that record no black level, it is now measured from the dark border beside the picture alone, leaving out empty and saturated lines.
- A file that describes a colour-filter layout the app cannot read is now reported as unsupported instead of being opened with a guessed layout, which could swap red and blue. So is one with missing or impossible sample depth, which used to open nearly black.
