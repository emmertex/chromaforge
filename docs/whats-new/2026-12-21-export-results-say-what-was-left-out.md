### Exports say what they left out, and keep what they were told
- Edit In, web galleries, publishing and the command-line render now report what a render left out without failing.
- The command-line render follows `preset=` and `conflict=`, and refuses options it cannot use, a movie name for a still photo, and a still name for a video clip.
- Edit In no longer replaces a file that appears while the copy renders, and a very long title no longer makes it fail.
- A truncated or damaged export preset file is reported with what is wrong, and Lightroom settings that cannot be read stay on the private side.
- The Watermark editor no longer saves a preset that keeps an old "Choose folder later" folder, and says why when it cannot save one.
- A gain map chosen for AVIF or JPEG XL no longer blocks a later PNG or TIFF export.
