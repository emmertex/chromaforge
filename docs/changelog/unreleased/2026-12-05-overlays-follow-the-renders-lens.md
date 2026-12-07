## Fixes

- **Overlays for preview-only raws:** the crop frame, the focus box and the Edit panel's "Correction from the file" note read the lens stored with a raw even when the raw is shown from its embedded preview, where the render applies no lens warp. They now ask the one rule the render uses (`media::render_lens`).
