---
title: Headless render and snapshots
description: Develop, export and screenshot with no window and no GPU.
sidebar:
  order: 3
---

- **Render**: `chromaforge-cli render IN -o OUT` develops one file and writes it with the same encoder as the Export dialog. The format follows the extension (`.jpg`, `.png`, `.tif`, `.webp`, `.avif`, `.jxl`, `.psd`, `.dng`; a video clip exports as `.mp4` / `.mov`). An extension that names no format is refused (the message lists the ones that do) unless `--opt format=…` names it. A name whose sidecar belongs to another file in the folder (another program's `OUT.NEF` and `OUT.xmp` beside an **Original** export) is refused, and the message names the file in the way.
- **Options**: `--set CONTROL=VALUE` (repeatable), `--settings FILE` (JSON, `.lcpreset` or XMP preset), `--preset ID`, `--size N` (long edge), `--quality Q`, `--trim IN,OUT` for clips.
- **Any export option**: `--opt KEY=VALUE`, e.g. `colorSpace=displayP3`, `bitDepth=16`, `percent=50`, `shortEdge=1080`, `metadata=none`, `preset=NAME` (an export preset, built in or saved; your own options win over its settings), `conflict=skip` or `conflict=unique` (what to do when `OUT` exists; the default overwrites it, also when `preset=NAME` is a preset saved with **Add number**: only a `conflict` you give on the command line changes that, and a `.mp4` or `.mov` name picks its movie format over the preset's unless you give `videoFormat`). Options about which photos, the folder or the file name (`id`, `ids`, `dir`, `naming`, `subfolder`, `startNumber`, `destinationMode`…) are refused: a render writes its one input to `OUT`.
- **Result**: what the export left out without failing is printed as `warning:` lines. A still photo given a movie name (`.mp4`, `.mov`), or a video clip given a still-image name, is refused.
- **Snapshot**: `chromaforge-cli snapshot --demo --script tour.jsonl -o out.png` runs the whole app UI headless and writes PNGs. Scripts are control-channel requests, one per line.
- Snapshots are CPU-rendered; use them on servers, in CI or when the display is asleep.

```sh
chromaforge-cli render in.dng -o out.jpg --set light.exposure=0.5 --set light.contrast=20 --size 2048
chromaforge-cli render in.dng -o out.tif --opt colorSpace=displayP3 --opt bitDepth=16
chromaforge-cli snapshot --demo --script tour.jsonl -o out.png --size 1600x1000
```

- The manual's own screenshots are made this way; see `docs/testing-sil.md` in the repository for the scripted-UI test suite.
