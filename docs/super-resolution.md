# AI Super Resolution and AI Sharpen

Photo ▸ Enhance… offers, besides the classical Raw Details and Super Resolution ([gaps.md](gaps.md), gap 11), two
methods that need an installed upscaler (adapted from upstream #3493). **AI Super Resolution** makes a copy of the
photo with twice its pixels across (four times the pixels; `scale: 4` for four times across), filled in by a neural
upscaler. **AI Sharpen** runs the same upscaler and averages its answer back
down to the photo's own size: finer detail and slightly sharper edges at the same pixel dimensions. Both write a new
16-bit TIFF next to the photo, `<name>-Enhanced-SR.tif` (then `-2`, `-3` …; nothing is ever replaced), import it
and stack it with the photo (Create Stack). The photo and its edits are untouched.

The work runs in the background with a row in the activity stack that shows its progress and cancels it.

## What goes into the model

The photo is rendered **as an export renders it** — with all its edits, crop, masks and AI Denoise — to 16-bit sRGB
at its full (cropped) size. The upscaler works on that picture, because models of this kind are trained on finished
sRGB pictures. The Enhance dialog (or `space`) also offers **Display P3** and **Adobe RGB**, which keep more
saturated colours than sRGB and are close enough to it that the upscaler behaves the same; the TIFF is tagged with
the space's profile. ProPhoto RGB and Rec. 2020 are refused: too far from what the model learned on. The dialog's
preview is always shown in sRGB. The new TIFF has the look baked in, so it starts with no edits of its own; edit it like any other
photo. Changing the source's edits afterwards doesn't change the TIFF: run the Enhance again.

This differs from Lightroom, whose Super Resolution keeps a raw a raw (an enhanced DNG that the raw's edits carry
over to and stay editable). Doing the same here needs the model to run before the colour pipeline, on data it was
not trained on; that is a later step (gap 11 in [gaps.md](gaps.md)).

What an upscaler does is limited to what it learned. Real-ESRGAN General v3 was trained on pictures blurred, made
noisy and compressed on purpose: it restores slight softness, noise and compression artefacts well. It does not
undo motion blur or heavy misfocus.

## Models

**No upscaler is bundled.** Upscalers are kept with the AI Denoise models ([denoise.md](denoise.md#models-and-terms-optional))
and installed, chosen and removed the same way, with their terms accepted first and their installation self-test.
Their manifest says `domain: "rgbToRgb4x"`: three planes of gamma-encoded sRGB in 0 to 1 in, four times the size
across out. The upscaler in use is `upscaleModel` in the models folder's `settings.json`; installing one fills that
slot, and `denoise.models.select {kind: "upscale", id: …}` changes it (`id: null` empties it). The denoise queue never
uses an upscaler.

An upscaler's self-test checks that it gives the promised size and the same answer twice, keeps the picture's
brightness, and keeps to the picture: on a black-to-white test tile, its answer averaged back down strays from the
input by at most half as much as the picture itself varies (a flat grey strays by about all of it).

The `realesrgan-model` Cargo feature offers **Real-ESRGAN General v3** (`realesr-general-x4v3`, Xintao Wang et al.,
Tencent ARC Lab) for download: about 5 MB, code and weights BSD-3-Clause, trained on the DF2K and OST picture sets,
which are published for research. The file is fetched from a pinned revision of its Hugging Face re-host and checked
against its SHA-256. Whether releases offer it is a maintainer decision, like `rawnind-model`. Without the feature,
the same file installs from disk and is recognised by its hash.

## Tiles, memory and time

The picture is cut into overlapping tiles (256 pixels with an overlap of 80 for General v3), each run through the
model; the outer quarter of the overlap counts for nothing, because a model gets the edge of its tile wrong. For 2×
and AI Sharpen each tile's 4× answer is averaged down before it is blended in, so no picture larger than the result
is held. A result may have at most 110 megapixels: 2× works on photos up to about 27 MP, 4× up to about 6.8 MP.

On an Apple M2 (Metal) a 256-pixel tile takes 0.28 s on the graphics card and about 3 s on the CPU; a 1200 × 900
picture to 2400 × 1800 takes 11.5 s with 322 MB at its peak, so a 24 MP photo takes about four minutes.

## Commands

| Command | Parameters | Result |
|---|---|---|
| `enhance.superResolution` | `{ids?, method: "ai", scale?: 2\|4, stack?, wait?}` | `{queued}`, or with `wait` `{made: [{id, source, path, size, bytes}], failed}` |
| `enhance.aiSharpen` | `{ids?, stack?, wait?}` | the same, at the photo's size |

`method: "auto"` uses the upscaler when one is chosen and the classical method otherwise; `classical` (the default)
is the back-projection Super Resolution, which writes a linear DNG. The work runs in the background with a row in the
activity stack (cancellable); `wait: true` runs it to the end before answering (scripts, CLI, MCP).

```sh
CHROMAFORGE_DENOISE_MODELS=<models> chromaforge-cli run --library <dir> --import photo.jpg \
  denoise.models.install '{"path": "realesr-general-x4v3.onnx", "acknowledged": true}' \
  enhance.superResolution '{"method": "ai", "wait": true}'
```

Tests with the real model: `LC_SR_MODEL=<realesr-general-x4v3.onnx> cargo test --release -p lcc-denoise
--all-features upscale -- --include-ignored`, and `cargo test --release -p lcc-gpu --features denoise
real_upscaler -- --ignored --nocapture` for the graphics card.

Sources: upstream #3493 by Christian Bram; Real-ESRGAN (Wang et al., arXiv 2107.10833), BSD-3-Clause.
