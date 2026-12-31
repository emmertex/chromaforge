# Sony embedded lens corrections (`arw_lens.rs`)

**ILCE-7RM6 / ILCE-6700 / ZV-E10** use `arw_lens_rm6.rs` ([sony-ilce7rm6-lens-corrections.md](sony-ilce7rm6-lens-corrections.md)).
`crates/raw/src/vendor/arw_lens.rs` + `crates/raw/src/lens_metadata.rs` decode shading, lateral CA, and distortion into `RawInfo::lens_metadata` / `RawImage::lens_metadata` across all ARWs, and convert distortion into DNG `OpcodeList3::WarpRectilinear` for **ILCE-7RM4A** and **ILCE-7M3** (Bayer 3:2) and **ILCE-7CR** (full-frame Bayer 3:2, distortion Auto/forced Auto). Shading, CA, non-3:2 crops, linear YCbCr, and `SR2SubIFD`-only tables are never applied.

## Decoded Fields & Bounds

| Component | Raw-IFD setting / table | `SR2SubIFD` setting / table | Accepted layout |
|---|---|---|---|
| Shading | `0x7031` / `0x7032` | `0x797c` / `0x797d` | `SHORT[1]`; `SSHORT[17]` (`16` + 16 samples) |
| Lateral CA | `0x7034` / `0x7035` | `0x797f` / `0x7980` | `SHORT[1]`; `SSHORT[33]` (`32` + two 16-sample curves) |
| Distortion | `0x7036` / `0x7037` | `0x7981` / `0x7982` | `SHORT[1]`; `SSHORT[17]` (`16` + 16 samples) |

- **Bounded TIFF/SR2 parsing:** Raw-IFD uses first TIFF-parsed entry (8,192-entry dir cap, value budget); directory also scanned in LE/BE/BigTIFF for `raw_ifd_repeated` / `sr2_repeated` and out-of-bounds/over-limit diagnostics (`SonyFieldError`). `SR2SubIFD` (`vendor/sr2.rs`, 1 MiB block cap, decodes first entry value only — `tests/sr2_heap.rs`: 37 kB heap vs 134 MB) is read as fallback/comparison (`copies_agree`), never applied as a warp. Settings accept nonnegative `SSHORT`.
- **Setting values (not bitmasks):** Shading: 256 Off, 257/272 Auto, 511 unavailable; CA: 0 Off, 1 Auto, 255 unavailable; Distortion: 0 Off, 1 Auto, 17 Auto fixed, 255 unavailable; else `Unknown(v)`. Off keeps its table.
- **11-sample tables** (compacts/APS-C in 17/33-elem array): refused as `CountPrefix(11)`. All-zero tables kept as `Neutral`.
- **Statuses:** `Applied`, `NoTable`, `NotValidatedComponent`, `NotValidatedModel`, `NotValidatedMode`, `CameraCorrectionDisabled` (A7CR Off/missing/unavailable/unknown), `Neutral`, `Rejected`.
- **A7R IVA invariants:** Receives raw-IFD `0x7037` unchanged; repeated tags keep first reader entry; entries past limit ignored.

## Formulas & Framing

### ILCE-7RM4A (`16384` unit, output-radius indexed)
```
f(r) = 1 + interpolate(table, r) / 16384        // r normalized to DefaultCrop half-diagonal
source = center + (output - center) * zoom * f(r)
zoom = 1 / max(f(r)) over rectangular crop border
```
- Weighted LS fit `r * (k0 + k1*r² + k2*r⁴ + k3*r⁶)` rejected if radial error > `0.0005` half-diag (~0.43 px @ 1440 px) or folding.
- Centre/norm use `DefaultCropOrigin` / `DefaultCropSize` (raw x=32 on A7R IVA) while image keeps decoder crop precedence (Sony crop x=0 → 32 px raw / 8 px @ 2376 px shift vs Sony TIFF).

### ILCE-7CR (`15559.300457825264` unit, corrected-radius indexed)
```
spacing = hypot(9504, 6336) / 30
S(r) = r * (1 + interpolate(table, r / spacing) / 15559.300457825264)
source_radius(rho) = S(rho / zoom)              // final segment extended; fill zoom max S(rho/z)/rho = 1
```
- Crop: `9504×6336` at `(32, 20)` (9600×6376 and 9728×6656 padding yield same physical warp).
- 4-term odd polynomial checked at 32,769 points (rejects folding or > 0.25 px @ 1440 px error). `LOOK_VERSION = 11`, `RENDER_CACHE_VERSION = 68`.
- **Unresolved components on A7CR:** Shading lacks gain curve / pre-compensation evidence; CA (~2⁻²¹ candidate) requires decoupling CA from `optics` distortion scaling and resampling R/B before camera colour matrix (`engine::files::load_bytes_now`).

## Validation & Coverage

- **A7R IVA (Sony Imaging Edge On/Off TIFFs @ 2376×1584, SIFT):**
  - On vs Off same-renderer pairs: FE 200–600 @ 200 mm median **0.043 px** / p95 **0.191 px**; @ 600 mm **0.055** / **0.231 px**. Polynomial approximation error < 0.12 px @ 1440 px across 20 RAWs.
  - App vs Sony corrected TIFF (after restoring crop precedence, 2026-10-10, `b70ae174`): 24 mm 0.36 / 1.12 px (uncorr 5.62 px); 200 mm 0.13 / 0.35 px (uncorr 8.65 px); 600 mm 0.10 / 0.37 px (uncorr 10.33 px); ~8 px x-translation from crop origin difference.
- **A7CR (131 owner ARWs + 11 public CC0 ARWs vs camera JPEG):**
  - Direct table max bin residual 0.590 px @ 1200 px (0.708 @ 1440); polynomial 0.638 bin / 0.692 edge @ 1200 px; raster matches median/p95 0.173/0.605 px, bin max 0.763 px, edge max 0.969 px @ 1200 px (1.162 px @ 1440 px — exceeds 0.75 px budget at one edge region); unit test vs curve max 0.895 px @ 1440 px.
- **Local inventory test (`crates/raw/tests/it/sony_lens_inventory.rs`, opt-in):** Uses `CHROMAFORGE_SONY_LENS_DIR`, `CHROMAFORGE_SONY_LENS_FULL=1`, `CHROMAFORGE_SONY_LENS_INVENTORY`, `CHROMAFORGE_SONY_LENS_UNSUPPORTED`. Passed 131/131 A7CR files and 133 public Sony ARWs (110 with record, 14 without, 9 unsupported).
- **Corpus regression (`crates/raw/tests/it/corpus.rs`):** 25 Sony CC0 samples (`SONY_SAMPLES`; run them with `cargo xtask corpus test`, [ci.md](ci.md#corpus-tests)). `sony_embedded_distortion_is_limited_to_validated_models` and `sony_lens_records_of_the_public_samples` verify exact model boundary (rejects `ILCE-7RM4`, `ILCE-7M4`, etc.), byte-order, orientation invariance, hostile byte-mutation/truncation, and DNG export preservation.

## Clean-Room Sources

- [ExifTool EXIF tags](https://exiftool.org/TagNames/EXIF.html) (`0x7031`–`0x7037`), [ExifTool Sony SR2SubIFD](https://exiftool.org/TagNames/Sony.html#SR2SubIFD) (`0x797d`/`0x7980`/`0x7982`; settings `0x797c`/`0x797f`/`0x7981` identified from files), Sony Imaging Edge Edit 4.1 (black-box output on scratch copies).
