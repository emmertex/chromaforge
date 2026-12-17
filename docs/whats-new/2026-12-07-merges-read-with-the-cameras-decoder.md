### Merges and Enhance read each raw with the decoder chosen for its camera
- The frames of HDR, Panorama, Focus Stack and Pixel Shift merges, and the photo Enhance starts from, are now read with the raw decoder chosen for the photo's camera (Settings ▸ Raw decoder), as the photo itself and AI Denoise are. Before, they were always read by the built-in decoder, so a camera set to LibRaw or dnglab was merged from another mosaic than the one its photos show.
- A merge preview's cached frames are kept per camera: choosing another decoder for one camera reads only that camera's frames again.
