## Fixes

- **Point-curve presets:** importing reads files of up to 8 MB, checks the format and version, keeps the good presets of a file with a broken one and reports what it left out or changed; a preset change that cannot be saved is not kept; `curve.reset` refuses a channel that is not a name.
- **Crop aspect ratios:** a saved ratio is the one the crop applies, names compare accented letters case-insensitively, and `crop.moveAspect` refuses a position past the end.
