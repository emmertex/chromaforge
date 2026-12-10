# AI Super Resolution and AI Sharpen

Adapted from upstream #3493 (Christian Bram). Photo ▸ Enhance… offers:
- **AI Super Resolution:** 2× (default, 4× pixels) or 4× (`scale: 4`) linear scale using installed neural upscaler.
- **AI Sharpen:** Runs upscaler then downsamples back to original dimensions for edge/detail sharpening.
- Both write a new unedited 16-bit TIFF beside the original (`<name>-Enhanced-SR.tif`, `-2`, `-3`, …; never overwrites), import it, and stack it with source (`Create Stack`). Runs as cancellable background activity row.

## Pipeline Input & Colour Spaces

- Renders full cropped photo **as exported** (all edits, crop, masks, AI Denoise) into 16-bit **sRGB** (default), **Display P3**, or **Adobe RGB** (`space`); ProPhoto RGB and Rec. 2020 are refused (outside model training domain). Dialog preview always sRGB.
- Output TIFF has edits baked in (unlike Lightroom's Enhanced DNG; raw-domain SR is gap 11 in [gaps.md](gaps.md)). Real-ESRGAN General v3 removes slight softness, noise, and compression artefacts, not heavy misfocus/motion blur.

## Models

- **None bundled.** Managed alongside AI Denoise models ([denoise.md](denoise.md#models-and-terms-optional)), requiring terms acknowledgement and self-test.
- Manifest requires `domain: "rgbToRgb4x"` (3 gamma-encoded sRGB `[0, 1]` planes in → 4× out). Active slot stored as `upscaleModel` in models `settings.json`; selected via `denoise.models.select {kind: "upscale", id: …}` (`null` clears). Denoise queue ignores upscalers.
- **Self-test:** Checks output 4× dimensions, determinism, brightness preservation, and gradient fidelity on black-to-white tile (downsampled error ≤ 0.5× input variation).
- **Real-ESRGAN General v3 (`realesr-general-x4v3`, ~5 MB, BSD-3-Clause, Wang et al.):** Downloadable via `realesrgan-model` Cargo feature (pinned Hugging Face rev + SHA-256) or manually installed from disk (matched by hash).

## Tiling, Limits & Performance

- Processes 256 px tiles with 80 px overlap (outer quarter of overlap discarded). For 2× and AI Sharpen, each tile's 4× output is averaged down before blending (no full 4× buffer held).
- **Output cap:** 110 MP (max ~27 MP input for 2×, ~6.8 MP for 4×).
- **Timings (Apple M2 Metal):** 0.28 s/tile GPU (~3 s/tile CPU); 1200×900 → 2400×1800 takes 11.5 s, 322 MB peak (~4 min for 24 MP).

## Commands & Tests

| Command | Parameters | Result |
|---|---|---|
| `enhance.superResolution` | `{ids?, method: "ai"\|"auto"\|"classical", scale?: 2\|4, space?, stack?, wait?}` | `{queued}`, or with `wait: true`: `{made: [{id, source, path, size, bytes}], failed}` |
| `enhance.aiSharpen` | `{ids?, space?, stack?, wait?}` | Same, at original dimensions |

`method: "classical"` (default) runs back-projection SR to linear DNG; `"auto"` picks AI if `upscaleModel` is set.

```sh
CHROMAFORGE_DENOISE_MODELS=<models> chromaforge-cli run --library <dir> --import photo.jpg \
  denoise.models.install '{"path": "realesr-general-x4v3.onnx", "acknowledged": true}' \
  enhance.superResolution '{"method": "ai", "wait": true}'
```

Real-model tests:
- `LC_SR_MODEL=<realesr-general-x4v3.onnx> cargo test --release -p lcc-denoise --all-features upscale -- --include-ignored`
- `cargo test --release -p lcc-gpu --features denoise real_upscaler -- --ignored --nocapture`

Sources: upstream #3493 (Christian Bram); Real-ESRGAN (Wang et al., arXiv 2107.10833, BSD-3-Clause).
