## Fixes

- **The Image Quality Scanner sees JPEG blocks in large photos:** blockiness was measured on a 512 px copy looking for steps every 8 pixels, but a 4000 px photo's 8-pixel JPEG grid is about 2.6 pixels wide on that copy, so heavily blocky JPEGs over 512 px scored as clean. It now reads the photo's own pixels along up to 256 rows.
