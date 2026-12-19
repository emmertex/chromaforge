# Fujifilm embedded lens corrections

Converts Fujifilm RAF raw IFD tables (`0xf00b` GeometricDistortionParams, `0xf010` VignettingParams, signed rationals) into DNG `OpcodeList3` (`FixVignetteRadial`, `WarpRectilinear`), integrated with profile corrections, CPU/GPU optics, EXIF orientation, and DNG export.

- **Supported:** Distortion (with frame-filling zoom) + vignetting for 59 `VALIDATED` bodies in `crates/raw/src/vendor/raf_lens.rs` (9-knot bodies other than X-T4 were validated under an earlier knot-radius interpretation; see *Knot radius*).
- **Excluded:** Lateral CA (`0xf00f`), unvalidated bodies, and unrecognised table layouts/normalisations.
- **Clean-room provenance:** Tag names from [ExifTool FujiFilm documentation](https://exiftool.org/TagNames/FujiFilm.html); ExifTool used black-box (`exiftool -j -n`, `-v3`) only. Measured on 129 CC0 RAFs (`raw.pixls.us`, 65 bodies) vs. embedded camera JPEGs and uncorrected renders. Scripts/results: `data/testing/raf-lens/`.

## Table Layout & Units

Each table is signed rationals `[scale, knot_1 … knot_n, value_1 … value_n]`:
- **`scale × n`:** Half-diagonal of recorded RAF crop in pixels (`3749` for 6240×4160, `4643` for 7728×5152, `2942` for 4896×3264, `7280` for 11648×8736 on 61/65 bodies). Bodies writing mismatched values (X-S20, X-T30 III, X-M5 writing 4643; X-T5 in-camera crops) are left uncorrected.
- **Knots (`ρ = r`, half-diagonals from center, farthest corner = 1):**
  - Older bodies: 11 knots (`0, 0.1 … 1`).
  - Newer bodies: 9 knots evenly spaced in `r²` (`√(k/8)`): knot 8 is corner (`1.0`), knot 9 (`√(9/8) = 1.0607`) repeats knot 8's value (verified on 1,140 tables / 570 X-T4 raws).
  - GFX 50: 8 knots (`√(k/8)`, last = `1`).
  - Axis (`ρ = 0`) anchored at 0 distortion / 100% illumination when first knot > 0.
- **Values:** Distortion `D` in `%` (radius multiplier `1 + D/100`); vignetting `V` in `%` of axial illumination at source radius; CA (`0xf00f`) layout `[scale, knots, red × n, blue × n, scale]` (fractional R/B radial shifts vs. green).

## Geometry & Opcode Ordering

- **Warp:**
  ```
  source = z · r · (1 + D(source) / 100)
  z      = 1 / max over output border radii of (1 + D(source) / 100)
  ```
  Solved per radius by fixed-point iteration, then minimax-fitted to `source(r) = r (k0 + k1 r² + k2 r⁴ + k3 r⁶)` (1,025 samples; rejected if residual > 0.0008 half-diagonals or folds; 118 sample tables: max 0.0007, median 0.00012). Linear interpolation between knots.
- **Vignetting:** Gain `100 / V(r)` at source radius, 5-term minimax polynomial in `r²` (`FixVignetteRadial`; rejected if error > 0.025).
- **Opcode order:** Emitted as `[FixVignetteRadial, WarpRectilinear]` so `apply_list3` gains the recorded image before warping—matching the develop pipeline (which always samples vignette at source radius).
  - *Known DNG spec discrepancy (`crates/engine/src/tests_lens_parity.rs`, gap 45 in [gaps](gaps.md)):* DNG 1.7.1.0 §7 executes opcodes sequentially, so a foreign `[WarpRectilinear, FixVignetteRadial]` DNG would differ between `apply_list3` and the pipeline (~0.43% gain error per 1% corner warp displacement, i.e., ~1.3% / 0.018 EV for 3%; extreme test lens `0.93 r + 0.12 r³ − 0.03 r⁵ + 0.01 r⁷` with `1 + 0.5 r² − 0.1 r⁴`: up to 0.95% interior / 1.8% corner). 187/2,385 sampled DNGs had both opcodes and all 187 listed vignette first.

## Validation

### 67 Body/Lens/Focal Combinations (129 CC0 RAFs, 1200 px long edge, earlier 9-knot reading `ρ = knot_last · r`)

| Warp model | Median NCC | Mean NCC |
|---|---:|---:|
| Similarity only (uncorrected) | 0.941 | 0.865 |
| Table, opposite sign | 0.493 | 0.530 |
| Table, output-radius lookup | 0.989 | 0.869 |
| **Table, source-radius lookup + computed zoom (adopted)** | **0.991** | **0.872** |
| Free 3-term radial polynomial (upper bound) | 0.994 | 0.985 |

- Wrong sign drops 48 combinations (>1% distortion) to median 0.29 (max 0.91). Source-radius beats output-radius on high-distortion bodies (GFX100RF 0.985 vs 0.971, X-S20 0.989 vs 0.971, X-S1 0.977 vs 0.961). Matches free fit within 0.02 NCC for 51/67 (with computed zoom; agrees within 0.0047) and 60/67 (free zoom).
- **Framing exceptions:** Camera JPEG didn't zoom on 5 combos (XC16–50 @ 16 mm on X-A10, XC15–45 on X-A5 & X-T100, F770EXR, HS50EXR) and zoomed ~1% differently on 2 (X-T30 III, XQ2); app always uses computed `z` (no empty border). 6 mismatched bodies remain uncorrected: F550EXR, S1, SL1000, X10, XF1, XQ1.
- **Shipped pipeline (`lcc-cli render`, global scale removed):** Median radial error `0.72% → 0.05%` half-diagonal (max `2.60% → 0.42%`); 54/57 corrected combos within `0.25%` (2 px @ 1440 px); similarity NCC `0.957 → 0.993` (`data/testing/raf-lens/out/after_table.md`).

### Vignetting
- Modeled as `log Y_jpeg = poly3(log Y_render) + β(radius bin)`. Across 42 combinations (>5% corner gain): median correlation with `-ln(V/100)` is 0.987 (37 > 0.9), proportionality 0.98 (IQR 0.73–1.31).
- Post-correction outer-3-bin `mean |β|` drops from median `0.184 → 0.031` log units (max `0.81 → 0.15`) across 38 corrected combos; corner `β` halves on 30/38. 7 combos show partial camera amplitude (S1, SL1000, X-A2, X-A3, X-S1, X-T1, X-Pro3).

### Knot Radius Verification (X-T4 Plain Radius vs. Earlier Reading)
- **Pixls X-T4 (`matches_the_measured_x_t4_geometry`, pixls 3913, XF16-55 @ 16 mm):** camera scale 1.0300; plain radius gives 1.0298 (max residual 0.0008 half-diagonals) vs. earlier 1.0333 (0.0034).
- **In-camera USB raw conversion of synthetic charts:** distortion within 1.2 px @ 3120×2080 out to 0.92 half-diagonal (445 markers; earlier 4.2 px); vignetting within 1.2% out to 0.9 (46,818 flat windows; earlier 6.5% bright, 5.9% @ 0.8).
- **500 private X-T4 raws + 292 held-out raws (XF16-55, XF70-300, 13 mm):** earlier reading bent at `1/1.0607 = 0.943` and failed warp polynomial checks on 253/425 zoom raws; plain radius passes 424/425 (13 mm has all-zero tables). Luminance NCC (1200 px → 780×520 vs camera JPEG): XF16-55 `0.03 → 0.90` (held-out `0.06 → 0.91`), XF70-300 `0.02 → 0.83` (`0.21 → 0.85`), 13 mm `0.96`. Corner-vs-center L*: XF16-55 `+0.56 → +0.21` (`+0.62 → +0.26`), XF70-300 `+0.49 → +0.21` (`+0.35 → +0.14`).
- Render cache v66 invalidates thumbnails from earlier readings. Other 9-knot bodies use plain radius by shared layout (`√(k/8)`) but remain unverified per-body against camera JPEGs.

### Chromatic Aberration (Not Applied)
- Raw mosaics (normalized convolution, no demosaic) correlate with `0xf00f` (median 0.93 across 46 curves/30 files, ~0.7× amplitude; synthetic check gives 1.0–1.15×).
- App's demosaic already registers R/B to 0.05–0.2 px where table specifies 1.5–5 px; applying per-channel warps post-demosaic worsened median shift `0.10 → 0.13 px` and grew >1.5× on 11/28 curves (X-T4 blue `0.16 → 0.58 px`, X-T3 red `0.06 → 0.59 px`). Needs pre-demosaic correction.

## Tests
- `crates/raw/src/vendor/raf_lens.rs`: layout, normalisation, model list, malformed tables, X-T4 zoom/vignette/geometry.
- `crates/raw/src/vendor/raf.rs`: synthetic RAF header + full decode (validated models only) + DNG round trip.
- `crates/raw/tests/it/corpus.rs` (`fuji_embedded_lens_tables_follow_the_validated_models`): `raf-fuji-*` corpus or `CHROMAFORGE_FUJI` folder (pixls set: 129 decoded, 88 warps, 98 vignette gains).
