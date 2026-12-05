## Fixes

- **Rotate no longer pretends to rotate a video clip:** it used to store a turned crop on a clip whose frames never turn, and reported a change. Rotate Left / Right now refuses a clip with a message (Flip and Crop still apply), and leaves clips out of a selection that also holds photos.
