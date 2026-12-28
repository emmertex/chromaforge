## Develop

- **Panoramas use the photos' lens corrections**, so seams line up and corners are not darker.
  - A panorama or HDR panorama of raws with lens corrections (distortion, vignetting) now applies them to each photo before stitching, so seams line up and corners are not darker.
  - An HDR panorama whose positions were metered differently comes out at the first position's brightness instead of in between.
  - Merge previews of photos with lens corrections look like the merged photo opens.
  - Panoramas whose photos overlap a lot are made smaller when memory needs it, instead of failing.
