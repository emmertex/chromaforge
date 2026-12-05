## Fixes

- **Glow's H/V Ratio keeps its shape in thumbnails, draft previews and small exports:** on a render under about 768 px on its long side (540 at a ratio of 2) the halo's proxy cells were cut to the window's pixels on one axis, so a Ratio of 100 gave a halo twice as wide as it was high instead of four times, and the same edit looked different in a preview and in the export. The halo's width ratio is now the slider's at any size; a render with H/V Ratio at its middle (50) is unchanged.
