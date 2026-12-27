# Calibrating a camera against Lightroom

Black-box color + look calibration via `chromaforge-cli calibrate-lightroom` using user's own raws and exported 16-bit TIFFs. Maintainer decision 2026-10-25: fitted aggregate statistics ship under MIT OR Apache-2.0; Adobe DCP/LCP files, DNG-harvested matrices, and Adobe-rendered pixels never ship.

## CLI locations

| Platform | Command |
|---|---|
| Windows MSI | `& "C:\Program Files\Chromaforge\chromaforge-cli.exe" ...` (ARM64 uses `arm64` installer) |
| Windows Portable | `.\chromaforge-cli.exe ...` from unzipped folder |
| macOS | `/Applications/Chromaforge.app/Contents/MacOS/chromaforge-cli ...` (open app once first) |
| Linux deb/rpm | `chromaforge-cli ...` |
| Linux tarball / AppImage | `./.../bin/chromaforge-cli` or `--appimage-extract` → `./squashfs-root/usr/bin/chromaforge-cli` |
| Flatpak | `flatpak run --filesystem=home --command=chromaforge-cli com.emmertex.chromaforge ...` |

## Calibration workflow (Lightroom)

Requirements: ≥20 raws of one camera model across varied lighting (daylight, shade, tungsten/indoor for 2-illuminant white points) and saturated colors.

1. **Generate baseline preset**: `chromaforge-cli calibrate-lightroom preset -o Baseline.xmp` (zeroes Basic, Presence, the tone curves, colour mixer, colour grading, split toning, calibration sliders, sharpening and NR, disables lens/CA/vignetting/crop, keeps WB *As Shot*, no profile). Import in Lightroom Develop. A preset can't remove masks: exports with masks are skipped.
2. **Create virtual copies** and apply `Baseline.xmp`.
3. **Export per profile** (*Adobe Standard* required; *Adobe Color*, *Camera Standard*, etc. optional):
   - Format: 16-bit TIFF, **ProPhoto RGB**, None/ZIP compression, full size, no output sharpening, Metadata: **All** (an export without Lightroom's develop settings is skipped: its edits can't be checked).
   - Place in one subfolder per profile (e.g. `exports/Adobe Standard/`); profile read from metadata or folder name. One export per raw and profile counts (the TIFF, if there is also a JPEG).
4. **Dry run**: `chromaforge-cli calibrate-lightroom fit --raws ~/Pictures/raws --exports exports --dry-run` (checks pairs, skipped files, WB span, looks).
5. **Fit**: `chromaforge-cli calibrate-lightroom fit --raws ~/Pictures/raws --exports exports -o out --contributor "Name"`.
   - Outputs `out/<Make>_<Model>.json` (for submission) and `out/<Make>_<Model>.<look>.dcp` (local testing only via `camera.importDcp`; never publish).
   - `--lens "Lens model"` fits from the photos taken through that lens only (Exif `LensModel`); without it, a lens model comes only from a `--base` file made for one.
   - Prints held-out ΔE00 against the app's colour without a calibration. For a camera that already has a bundled calibration, compare the two before replacing it. If the held-out raws can't be rendered, the fit is checked against plain colour only and kept for own-matrix DNGs. If camera-JPEG fit beats calibration on raws without matrices, sets `"ownMatrixOnly": true` (default only for own-matrix DNGs; looks remain selectable).
   - **Mixed raw + converted DNG set** (≥3 each): fits `raw_baseline_exposure` so raws match DNGs' `BaselineExposure` (issue #1485; omitted if unmixed).
   - **Raws only** (no converted DNG, or only one or two among more raws; probe files don't count): writes `dng_baseline_exposure: 0`, so converted DNGs drop their own `BaselineExposure`, which the fitted tone already holds (issue #1485). The `.dcp` files carry both values in private tags 65101/65102.
6. Submit JSON (Discord calibration thread or repo issue); `--contributor` optional.

## Other editors

```sh
chromaforge-cli calibrate-lightroom fit --editor capture-one --raws RAWS --exports EXPORTS
```

- `--editor`: `lightroom` (default), `capture-one`, `darktable`, `rawtherapee`, `dxo-photolab`.
- Export 16-bit wide-gamut TIFFs with embedded ICC, default unedited settings, WB As Shot, no crop/lens/sharpening/NR, one folder per look.
- Outputs `<Make>_<Model>_<editor>.json`; white points come from camdb matrices (no editor temp/tint metadata); looks appear in Profile ▸ Camera profile only (never default).

## Output JSON & privacy

Allow-listed aggregate numbers only (checked on write & `add`): make/model, 2 color + 2 forward matrices, optional hue/sat maps, `raw_baseline_exposure`, `dng_baseline_exposure`, per-look exposure offset + tone curve + optional look table, evidence (photo/sample counts, WB buckets, hue coverage, held-out ΔE00), optional contributor + tool version. No image content, filenames, dates, serials, locations, or lens data (the lens model only with `--lens`).

## Developer commands

### Adding a calibration (`add`, `list`)

```sh
chromaforge-cli calibrate-lightroom add path/to/<Make>_<Model>.json [--repo .] [--contributor "Name"] [--lens "Lens model"] [--replace]
```

- Validates schema/bounds, writes `crates/camdb/data/calibrations/<Make>_<Model>[_<Lens>].json`, updates `assets/ATTRIBUTION.md`. Refuses overwrite without `--replace`.
- `--lens`: binds to Exif `LensModel` (e.g. phone multi-camera modules); matches exact lens else lens-less calibration.
- Local testing: `CHROMAFORGE_CAMERA_CALIBRATIONS=<dir>`. `chromaforge-cli calibrate-lightroom list` lists built-in calibrations (`cal:<id>`), looks, held-out ΔE00.

### Synthetic probes & slider sweeps (`probe`, `probe-check`)

```sh
chromaforge-cli calibrate-lightroom probe -o probes --like IMG_0001.ARW
chromaforge-cli calibrate-lightroom probe-check --probes probes --exports probe-exports [--json] [-o FILE]
```

- `probe`: writes `probe_base.dng` (384 patches: RGB cube, grey ramp, saturated primaries/secondaries) + XMP-embedded sweep DNGs (Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Dehaze, Vibrance, Saturation, 8-color HSL). Uses `--like` or `--make`/`--model` + camdb matrix + `UniqueCameraModel` (`--unique-model`).
- Export all as 16-bit ProPhoto TIFF (after *Metadata ▸ Read Metadata from Files* if unedited).
- `probe-check`: reports default ΔE00 and per-slider delta match vs app control mapping. Include `probe_base` pair in `fit` for saturated gamut coverage.

### Verifying edited photos (`verify`)

```sh
chromaforge-cli calibrate-lightroom verify --raws DIR... --exports DIR... [--report DIR] [--json] [--max N] [--size N]
```

- Matches raw ↔ edited 16-bit TIFF (Metadata: All) by camera+capture time (else filename), imports XMP (preferring export's `crs:`), renders in export's color space, measures CIEDE2000 overall and by control group (`--report` writes `verify.json` + ΔE00 maps).

### Comparing renders (`compare`)

```sh
chromaforge-cli compare REFERENCE TEST [--diff MAP.png] [--json] [--size N] [--no-align]
```

- Compares any ICC-tagged images (`--size` default 512; aligns scale/shift unless `--no-align`), reports CIEDE2000 mean/median/p95/p99, L* bands, hue sectors, bias.

Sources: own design; DNG spec 1.7 ch. 6; CIEDE2000 (Sharma, Wu, Dalal 2005).
