### Rotate no longer pretends to turn a video clip
- Rotate Left / Right used to store a turned crop on a video clip whose frames never turn, and report a change. It now refuses a clip with a message (Flip and Crop still apply to it) and leaves clips out of a selection that also holds photos.
