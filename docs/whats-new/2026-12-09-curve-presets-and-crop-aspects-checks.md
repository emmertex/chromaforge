### Safer point-curve presets and crop ratios
- Importing point-curve presets now reads only real files of up to 8 MB, checks the file's format and version, and keeps the good presets of a file when one of them is broken.
- If your presets or crop ratios cannot be saved (a full disk, say), the menu now shows only what is really saved instead of a change that would be gone after a restart.
- Point-curve presets are limited to 500, 256 points a curve and 120 characters a name.
- Saved crop ratios are stored the way the crop applies them (to hundredths), names that differ only in upper and lower case count as the same name, accented letters included, a name cannot hold a line break or other control character, and at most 500 ratios can be saved.
- Extending the crop past the edge of a straightened photo: the box can no longer be dragged into an empty corner where it covers none of the photo.
