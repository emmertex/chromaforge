## Fixes

- **Raw previews read from part of the file are complete:** the byte-range plan for a raw's embedded preview and the preview reader now take their candidate ranges from one function, so a JPEG kept in a maker note, in Nikon's PreviewIFD, in Olympus's CameraSettings or in a RAF's header is loaded whole even when it lies inside the raw data, and the plan is never ready over bytes it did not read.
