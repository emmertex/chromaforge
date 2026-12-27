---
title: Command line
description: The chromaforge-cli program runs commands, renders and exports without a window.
sidebar:
  order: 2
---

- **Start**: `chromaforge-cli --help` lists everything; `chromaforge-cli --version` prints the version.
- **`chromaforge-cli run`**: run a chain of commands and print one JSON line per command. A word without `=` starts the next command; `key=value` values are JSON when they parse.
- **`chromaforge-cli render`**: develop one file and export it (see [Headless](../headless/)).
- **`chromaforge-cli run-action NAME`**: play a saved [action](../actions/) on the selection or on `ids`.
- **`chromaforge-cli sync-folder FOLDER`** and **`open-url URL`**: synchronise a library folder, or follow a `Chromaforge` link. Opening the link itself (Windows, Linux) starts the app, or hands it to the copy already running, which opens Synchronize Folder for the folder.
- **`chromaforge-cli mcp`**: the [MCP server](../mcp/).
- **`chromaforge-cli merge hdr|panorama|hdr-panorama|hdr-batch|focus FILES…`**: Photo Merge without a window.
- **`chromaforge-cli quality-scan [FOLDER]`**: the [Image Quality Scanner](../../library/quality-scanner/) without a window: scores the library (or a folder) and prints the summary as JSON. `--accepted`, `--rejected`, `--apply-flags` (`--auto-flag`), `--rescan`, `--weights`, `--auto-rate`, `--overwrite-metadata` and `--star-breaks` (five scores) set what the dialog sets; `--connect` scans in the running app. `run photo.qualityScan …` does the same from a script.
- **`chromaforge-cli run photo.sourceReport ids=[…]`**: says how the app reads each photo's original (up to 10 at a time; the active photo if `ids` is left out; each photo is decoded again to answer, nothing is changed): whether it develops the sensor data or shows the embedded preview, where the starting colour and tone came from, and the lens correction that applies by itself. For a DNG it also has an `opcodes` entry that counts the opcodes the file lists: `applied` (opcodes the app runs; a count of the ones it knows how to run, not a promise that each changed a pixel), `leftOut` (everything it does not run: opcodes it does not know or does not implement, `refused` ones whose parameters it rejected, and `unread` ones a damaged or oversized list declared but did not hold) and `mandatoryLeftOut`, true when any left-out opcode is one the file does not mark optional, so the picture may differ from what the file intends.
- **`chromaforge-cli commands` / `controls`**: the command and Develop-control registries (`--json` for scripts).
- **`chromaforge-cli compare REFERENCE TEST`**: how far two renders of one photo are apart (CIEDE2000 by tone band and hue).
- **Library choice**: `--demo` (procedural demo photos), `--library DIR` (a saved library; `@app` is the one the desktop app opens), `--import PATH`, or `--connect` to drive the running app.
- **Calibration tools** for contributors: `calibrate`, `calibrate-chart`, `calibrate-lightroom`, `camdb`; `denoise-serve` runs AI Denoise tiles for other computers. `calibrate-lightroom add` keeps a file already there, readable or not, unless you pass `--replace`.
- **`chromaforge-cli vignetting-calibration REFERENCE.raw`**: measure a flat-field reference without a window. `--save` and `--save-settings` keep a map only of a photo the app's Create would take (`--force` keeps a borderline one); `--check B.raw` compares a second reference of the same setup, by the app's rule (`--force` compares another setup anyway).

```sh
chromaforge-cli run --import ~/Photos/a.dng develop.set control=light.exposure value=0.7 \
    develop.auto app.export path=/tmp/a.jpg longEdge=1600
chromaforge-cli run --library ~/lib --import ~/Photos/shoot library.info
chromaforge-cli run --demo --script steps.jsonl --keep-going
```

- A command that writes a file you name (`compare --diff`, `vignetting-calibration --save` and `--save-settings`, the profile, report and pictures of the calibration tools) refuses a name that is one of the files it reads, and writes nothing.
- **`--connect [ADDR]`** is read the same way everywhere: the next word is the address only when it is a port or `host:port` (write a folder that looks like one as `./name`). `--connect=ADDR` works too.
- **A folder** may be typed relative to the current one.
- `sync-folder` and `open-url` need `--library` or `--connect`; `cull` and `quality-scan` need one of those, `--import` or `--demo`. Without them nothing would be looked at or kept, so they stop with a message.
- Name the photos for `cull` and `quality-scan` one way only (a folder, `--scope`, `--collection` or `--ids`); options that disagree are refused.
- Exit status is non-zero when a command fails; `--keep-going` continues after a failure.
- A library is open in one program at a time. While the app has it open, use `--connect` instead of `--library`.
