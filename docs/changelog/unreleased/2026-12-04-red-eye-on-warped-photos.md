## Fixes

- **Red Eye finds the pupil on a lens-corrected, straightened or keystoned photo:** the pupil was looked for in the uncorrected photo at the place the ellipse sits in the corrected picture, so with Enable Profile Corrections, manual distortion, Upright or Transform and an eye away from the centre the search read pixels displaced by percent of the long edge and missed the pupil (the correction then fell back on the ellipse's own centre and size). The search now follows the same lens and perspective correction the picture is drawn with.
