## Fixes

- **More unusual JPEG files open**, and a 12-bit lossy JPEG, which the app can't open, is refused at import instead of added without a picture.
  - A 12-bit lossy JPEG, which the app cannot open, is now refused at import instead of being added without a picture.
  - Lossless JPEG files with fewer than 8 bits per sample open correctly, and 8-bit lossless gain maps are applied.
  - A JPEG with stray bytes between its sections now opens.
