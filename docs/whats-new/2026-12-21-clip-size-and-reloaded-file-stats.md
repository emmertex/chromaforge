### A portrait clip that cannot be decoded keeps its shape; analysis of a reloaded file reads the new file
- A portrait video clip whose frame could not be decoded (an unsupported codec, a damaged file) is no longer recorded as landscape because of the placeholder picture shown in its place.
- Auto tone, Auto white balance and the other commands that read a photo's pixels no longer reuse a still-held decode of the old file after the photo's file was changed and reloaded.
