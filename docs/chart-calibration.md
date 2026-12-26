# Calibrating a camera with a colour chart

`chromaforge-cli calibrate-chart` measures colorimetric camera matrices from raw shots of an **X-Rite / Calibrite ColorChecker Classic** (24 patches). Results rank as `chart` provenance (used before JPEG fit, spectral table, and dcraw matrices).

## Shooting & running

- Shoot raw, even glare-free light (45° or side daylight; optional 2nd shot under tungsten/halogen for 2-illuminant DNG interpolation). Expose white patch unclipped; any WB setting works (greys read from chart).
- Locate centers of the 4 corner patches in `[0, 1]` fractions of the photo as the app shows it (any perimeter order). Corners that don't read like the chart are refused.

```sh
chromaforge-cli calibrate-chart \
  --shot DSC_0001.NEF --corners "0.21,0.30 0.78,0.29 0.79,0.70 0.20,0.71" --light daylight \
  --shot DSC_0002.NEF --corners "0.22,0.31 0.77,0.30 0.78,0.69 0.21,0.70" --light tungsten \
  --preview chart-check --dcp my-camera.dcp
```

- Flags:
  - `--light`: `daylight` (D55, default), `d65`, `d50`, `shade` (D75), `tungsten` (Illum A), or kelvin (`3200`). Mapped to nearest DNG standard illuminant; shots that map to the same one must be under the same light.
  - `--chart 2005`: pre-Nov 2014 pigment reference (default: post-Nov 2014).
  - `--preview DIR`: patch-box overlay images (red box = clipped patch), numbered when two shots share a file name.
  - `--dcp FILE`: test profile (`Camera ▸ Import DCP`).
  - `--report FILE.json`: full JSON report.
- Output: per-patch CIEDE2000 (before, the camera's colour as the app has it now: its calibration, else the file's own matrices, else the camera database; and after) and a TOML block for `crates/camdb/data/cameras/<maker>.toml` (`provenance = "chart"`).

## Method & limits

- Per illuminant: fits white-preserving 3×3 forward matrix (WB camera RGB → XYZ D50) on 23 patches (black excluded) via least squares + Levenberg–Marquardt on L\*a\*b\* error while refining R/B neutral balance; derives exact color matrix. Refuses clipped grey patches; excludes other clipped patches.
- Colorimetric matrix only (no hue/sat look table; for editor looks see [calibrate-lightroom.md](calibrate-lightroom.md)).
- References: X-Rite 2016 ColorChecker Classic CIE L\*a\*b\* (ICC D50) via `colour-science` (BSD-3-Clause); DNG spec 1.7 ch. 6; CIEDE2000 (Sharma, Wu, Dalal 2005).

## Body coverage status (Plan 3.1)

Target: top 20 bodies chart-calibrated at mean ΔE2000 ≤ 3 (`crates/camdb/tests/body_coverage.rs`): Sony ILCE-7M3/7M4/7RM4/1/6400/7RM5; Canon EOS R5/R6/5D4/R/90D; Nikon Z 6II/Z 8/D850/D750/Z 6; Fujifilm X-T4/X-T5; Olympus E-M1 II; Panasonic DC-G9. Currently none have chart shots in `corpus/` or `photocraft-corpus`.

- `cargo xtask sil camera_colour`: checks top-body chart render consistency and dcraw/LibRaw matrix agreement against spectral sensitivities (~60 bodies on 2026-11-24: 2.4–9.2 ΔE2000, median ~4; gate: median ≤5, max ≤10).
- `body_coverage.rs` keeps pinned-sample bodies off neutral matrix; exceptions lacking matrix source: Leica D-Lux 7, Nikon COOLPIX P1100, Canon EOS 4000D/2000D.
