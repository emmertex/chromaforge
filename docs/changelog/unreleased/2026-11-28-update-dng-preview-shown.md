## Fixes

- **Update DNG's preview is shown:** the embedded-preview reader took the largest JPEG, and Update DNG keeps the camera's previews, so a camera DNG with a large preview kept showing it after the update. A preview this app wrote is now taken first by `embedded_preview`, and by `embedded_preview_covering` when its long edge is at least what is asked.
