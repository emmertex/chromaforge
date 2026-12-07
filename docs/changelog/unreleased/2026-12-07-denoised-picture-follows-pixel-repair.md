## Fixes

- **AI Denoise reads the photo's own mosaic:** the denoiser decodes and repairs a raw exactly as the photo's plain development does (the raw decoder chosen for the camera, **Fix hot and dead pixels**, **Hot pixel removal**), and the denoised picture's name carries those settings, so switching one makes the picture again instead of reusing a stale one. A DNG with a gain map in its lens-shading opcodes shows its denoised picture binned in previews again.
