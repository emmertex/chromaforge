## Fixes

- **One picture for the mask measurements:** the Whites / Blacks fit and Recolor now both measure the photo after the Source plug-in filters (Recolor used to read the unfiltered photo, the fit the filtered one), and their cached measurement is filed with the filter stack. The render and the Colour / Luminance Range pickers share the stages between the resample and the masks, and a test compares the picture the render tests its masks on with the pickers' for every control moved.
