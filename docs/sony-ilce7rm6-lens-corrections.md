# Sony ARW lens corrections (`arw_lens_rm6.rs`)

Converts Sony raw-IFD distortion (`0x7037`) into DNG `OpcodeList3::WarpRectilinear` for **ILCE-7RM6** and APS-C **ZV-E10** (**ILCE-6700** also in `APSC_BODIES` at unit 15000). **ILCE-7RM4A** and **ILCE-7CR** use `arw_lens.rs` ([sony-lens-corrections.md](sony-lens-corrections.md)). Lateral CA (`0x7035`) is parsed but **off by default** (`lateral_ca: false`); vignetting (`0x7032`) is unread/unapplied.
- New imports start with `optics.lens_profile` **off** (`Photo::lens_correction_built_in`); *Photo → Reload from Disk* populates lens data and enables it on unedited photos. Profile Distortion slider scales warp.

## Raw-IFD Tables (`SubIFD`, `SSHORT`)

| Component | Table tag | Flag tag | Knots (FF / APS-C) | Flags seen |
|---|---|---|---|---|
| Distortion (`DistortionCorrParams`) | `0x7037` | `0x7036` | 16 / 11 (in 17-elem array) | 0 (off), 1 (on) |
| Vignetting (`VignettingCorrParams`) | `0x7032` | `0x7031` | 16 / 11 (in 17-elem array) | 2 |
| Lateral CA (`ChromaticAberrationCorrParams`) | `0x7035` | `0x7034` | 32 / 22 (R then B, in 33-elem array) | 1 |

First element is knot count; tables built regardless of camera on/off flag. Rejects counts outside `2..=16` (CA: odd or outside `4..=32`), out-of-bounds counts, or non-integers.

## Measured Conventions (ILCE-7RM6, 54 ARWs vs Camera JPEG)

- **Knots & centre:** Linear interpolation between knots at sensor radius `i · s`, `s = hypot(9984, 6656) / 30 = 399.98 px` (fixed on sensor; APS-C uses same pixel spacing; last segment extended past final knot). Centre = default-crop centre (measured JPEG translation median 0.013 px, max 0.216 px @ 1440 px).
- **Distortion:** Indexed at corrected radius `r`: `S(r) = r · (1 + v(r) / 15000)` (+ = pincushion, − = barrel). Fill zoom `z` (`z ∈ [0.5, 2]`, observed 0.971–1.035) makes `max(S(ρ / z) / ρ) = 1` over 4097 crop-border radii. Global LS fit unit: `15000.7`; 15000 gives max 0.596 px / rms 0.143 px @ 1440 px across 34 measurable corrected photos (budget 0.75 px).
- **Lateral CA (provisional, off by default):** Relative to distorted green source radius `g`: `g · (1 + c(g) / 3.36e6)` (minimax 2.26e6, per-photo scatter 1.5e6–7.2e6, median of 20 cleanest = 3.36e6). Post-demosaic application overshoots because demosaic already hides ~70% of lens CA (corner rms rose 0.032 → 0.052 px @ 1440 px; raw CFA application halves CA 0.062 → 0.035 px).
- **Vignetting (unapplied):** Camera JPEGs show median corner/centre ratio 0.996 vs uncoated render (regression slope 0.009 ± 0.063); dark-frame read noise is flat centre-to-corner.

## `WarpRectilinear` Conversion (`crates/raw/src/vendor/arw_lens_rm6.rs`)

1. Builds green map `G(r) = S(r / z)` (bisection on `[0.5, 2]`); if `lateral_ca: true`, R/B use `G(r) · (1 + c(G(r)) / 3.36e6)`.
2. Samples 65 points `u = i / 64` (norm = farthest active-area corner `m`), fits 4-term odd polynomial `u · (k0 + k1 u² + k2 u⁴ + k3 u⁶)` via `vendor::fit_radial_warp`.
3. **Gate:** Rejects plane if error > **0.25 px @ 1440 px** at any sample within crop corner (max seen: 0.175 px ARW6, 0.160 px gated / 0.220 px all-65 lossless; 0.035 px APS-C). CA rejected if `|c| > 6720` (2e-3 radius; max seen 1724).
4. Emits single G plane (`arw_lens_rm6::distortion` passes `lateral_ca: false`); runs in `crates/pipeline/src/optics.rs`, rotates with EXIF orientation, preserved in DNG export.

## Body Allowlists & ZV-E10

- `FULL_FRAME_CROP`: `ILCE-7RM6` (9984×6656).
- `APSC_BODIES`: `ILCE-6700` (unit 15000), `ZV-E10` (unit **16384**, crop-based knot spacing `half_diag / 10 = 360.56 px` for 6000×4000 @ (12, 12) in 6048×4024; verified on 4 E PZ 16–50 mm photos: p95 0.26–0.64 px, median 0.07–0.36 px @ 1440 px vs 0.45–2.18 px at unit 15000; 0.5 px fit gate; preserved in HDR DNG). Other Sony models/crops/ZV-E10M2 unverified.

## Comparison vs `arw_lens.rs` (ILCE-7RM4A)

| Aspect | `arw_lens_rm6.rs` (ILCE-7RM6) | `arw_lens.rs` (ILCE-7RM4A) |
|---|---|---|
| Knots | `i · 399.98 px` sensor-fixed; extended | `i / 15` crop half-diag; clamped to 1 |
| Indexed at | Corrected radius `r_o / z` | Output radius `r_o` |
| Unit | 15000 (FF), 16384 (ZV-E10) | 16384 |
| Zoom | Fill `max S(ρ/z)/ρ = 1` | `1 / max f` over border |
| Aspect crops / tables | Applied (unverified on aspect crops); 16/11 knots | Refused (3:2 only); 16 knots only |

Cross-check on 34 ILCE-7RM6 photos (@ 1440 px max / rms): **A (rm6, 15000)** 0.596 / 0.143 (corners 0.570 / 0.099); **B1 (rm4a, 16384)** 1.429 / 0.319 (misses 24–70 GM II wide end, better on 100 Macro 0.289 & 200–600 G 0.264); **B2 (B1 @ 15680)** 0.940 / 0.223; **B3 (A @ 16384)** 1.450 / 0.455. Best per-lens units on RM6: 14826 (24–70, 23 photos), 15659 (200–600, 3 photos, 0.59 px residual @ 15000), 16017 (100 Macro).

## Verification & Performance

- **Dataset:** 54 ILCE-7RM6 ARWs (42 private, 12 CC0 [dnglab RawDB](https://rawdb.dnglab.org/sets/Sony/ILCE-7RM6); 3 fetched by `cargo xtask corpus --download`, tested by `corpus_sony_lens_tables_become_opcodes`). Lenses: FE 24–70 GM II (27), FE 16–35 GM II (12), FE 100 Macro GM (9), FE 200–600 G (6).
- **Results @ 1440 px (33 measurable on-camera):** corners+midpoints max **0.679 px** / rms **0.150 px** (uncorrected 0.6–17.3 px); radial bins max 0.503 / rms 0.109 px. 13 off-camera controls match model shift within 0.639 px (FF RawDB ≤ 0.218 px); 8 portrait corrected ≤ 0.232 px.
- **Cost (`CHROMAFORGE_PROFILE=1`, 4-core loaded laptop, `sample` stage):**

| Render | Off | 1-plane (default) | 3-plane (CA on) |
|---|---|---|---|
| 9984×6656 lossless | 267 ms | — | 3098 ms |
| 9984×6656 Compressed HQ | 403 ms | 1187 ms | 4014 ms |
| 1920 px Compressed HQ | 23.7 ms | 45.4 ms | 112.0 ms |

## Limits & Sources

- **Limits:** Only ILCE-7RM6, ILCE-6700, ZV-E10; ILCE-7RM6 APS-C distortion and non-3:2 aspect crops unverified; lateral CA off until pre-demosaic CFA warp; vignetting unapplied.
- **Sources:** [ExifTool EXIF tags](https://exiftool.org/TagNames/EXIF.html) (`0x7031`–`0x7037` via ExifTool 13.59), [dnglab RawDB ILCE-7RM6](https://rawdb.dnglab.org/sets/Sony/ILCE-7RM6) (data only).
