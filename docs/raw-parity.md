# RAW parity: cameras, formats, demosaic, colour and lens profiles

Feeds [target-app-parity.md](target-app-parity.md); shortfalls ranked in [gaps.md](gaps.md). Format/stage docs: [cr3.md](cr3.md), [raf-compression.md](raf-compression.md), [sony-lens-corrections.md](sony-lens-corrections.md), [sony-ilce7rm6-lens-corrections.md](sony-ilce7rm6-lens-corrections.md), [nikon-lens-corrections.md](nikon-lens-corrections.md), [camera-preview-colour.md](camera-preview-colour.md), [denoise.md](denoise.md).

## Headline

| Measure | Value | Source |
|---|---:|---|
| Adobe-listed models | **1,446** | [raw/adobe-cameras.tsv](raw/adobe-cameras.tsv) |
| Decoded & **verified** on real file | **645** (45%) | [raw/evidence.tsv](raw/evidence.tsv) |
| Decoder path should handle (**unverified**) | **679** (47%) | Format rules (632 DNG, mostly phones) |
| **Preview-only** (embedded JPEG) | **87** (6%) | Measured |
| **Unsupported** (not imported / refused / wrong) | **35** (2%) | Measured |
| Models since 2017 (ACR 10+): ver / unver / prev / unsup | 195 / 546 / 5 / 8 of 754 | Measured |
| **Use-weighted photographers whose camera decodes** | **~98%** | Format classes × [raw/usage-weights.tsv](raw/usage-weights.tsv) × format confidence |
| …on a verified body | **~89%** | Same weights |
| **Phase 3 target** (≥ 60% verified models OR ≥ 95% photographers on verified body) | **not met** (45% / ~89%) | Missing: phones (3% weight, 5% verified), niche/old bodies, popular bodies lacking public samples (OM-1, OM-5, Z 6III, 90D, 250D, X-H2S) |
| Camera colour: Adobe vs ours | 1,500 Adobe Standard, 481 Camera Matching vs **11 bundled profiles** + per-file fits + 52 spectral matrices | Bundle, Adobe list, `assets/camera-profiles` |
| Lens profiles: Adobe vs ours | **3,635 vs 0** (in-file corrections only) | Measured |
| **RAW readiness** (60% decode, 25% colour, 15% lens) | **~63%** (range 57–67%) | See [Scores](#scores) |

- Re-measure / verify staleness: `python3 docs/raw/coverage.py [--check]` (rewrites [raw/coverage.tsv](raw/coverage.tsv)).
- Discovery/pickers/CLI/MCP share `lcc_engine::import::EXTENSIONS` (may open preview-only or error).
- 2026-10-12 CLI check on public DSC-R1 SR2 & DSC-F828 SRF: DSC-F828 moved unsupported → preview-only (later SRF decoded 2026-11-24).

## Measurement Methodology

- **Adobe list:** Wayback capture (2026-10-03) of Camera Raw supported cameras: 1,446 models across 40 makers (profile-only rows dropped), with extension, Camera Matching flag, min ACR version.
- **Decoder classification:** From `crates/raw/src` (`lib.rs`, `vendor/*.rs`, `crx.rs`, `srw.rs`), `lcc_engine::import::EXTENSIONS`, and `KNOWN_UNSUPPORTED` in `crates/raw/tests/it/corpus.rs`.
- **Verified criteria:** Real file decoded from sensor data in: `RAW_SAMPLES` (`xtask/src/main.rs`, ~500 CC0 files), `crates/raw/tests/it/cr3_corpus.rs` (3 exact vs external decoder, R5 Mk II pinned + 33,665 private QP maps, +22 CC0 bodies vs camera JPEG, [cr3.md](cr3.md#further-bodies-one-cc0-file-each)), RAF check ([raf-compression.md](raf-compression.md)), raw.pixls.us bulk checks (#535: 87/100 Sony bodies; PR #215: 178 files / 118 Panasonic/Leica bodies; 2026-11-24 Olympus 65-file check), 38 private Leica Q3 DNGs (2026-10-11, ΔE 6.3–13.9 @ 400 px), and 2026-10-12 sweep (`crates/raw/tests/it/coverage_sweep_corpus.rs`, [raw/coverage-sweep.tsv](raw/coverage-sweep.tsv), 30 models / 40 CC0 files, luminance r = 0.6801–0.9998). Verified = sensor decoded, not colour parity.
- **Usage weights ([raw/usage-weights.tsv](raw/usage-weights.tsv)):** 2025 Nikkei/BCN market share adjusted for DSLR base + 325 repo issues; 80% popular bodies (~last 8 yrs), 20% tail.
- **Format confidences (unverified):** DNG/CR2/RAF/RW2 0.95; NEF/ARW/PEF 0.9; ORF/SRW/SR2 0.8; CR3 0.7 (26 verified; partial subbands / 0x200 multi-tile / adaptive LF gains ported from LibRaw and synthetic-tested; sRAW/mRAW, rounded/non-partial planes, median-bit-depth header refused); SRF 0.6.

## By Maker (measured)

| Maker | Models | Verified | Unverified | Preview | Unsupported | Preview / unsupported reason |
|---|---:|---:|---:|---:|---:|---|
| Sony | 149 | 105 | 44 | 0 | 0 | SRF decodes (`vendor/srf.rs`, F828 emerald→green, V3 unverified) |
| Canon | 134 | 110 | 16 | 6 | 2 | CRW decodes (15 Bayer verified); CMYG CRW (G1, Pro70, Pro90 IS, 600, A5, A50) preview; EOS-1D/1Ds TIFF not imported |
| Samsung | 128 | 14 | 114 | 0 | 0 | Compressed SRW verified (NX300/500/2000/3000 + NX1/NX30/NX mini) |
| Apple | 113 | 4 | 109 | 0 | 0 | DNG / ProRAW |
| Panasonic | 104 | 93 | 11 | 0 | 0 | — |
| Nikon | 99 | 77 | 19 | 0 | 3 | COOLPIX 5700/8400/8800 decode wrongly (2 stacked half-height fields, CMYG read as RGB); HE/HE★ preview-only |
| Fujifilm | 97 | 79 | 18 | 0 | 0 | SuperCCD lattices + upright S200/S205 EXR decode (S200 verified) |
| Google | 88 | 5 | 83 | 0 | 0 | — |
| Olympus | 71 | 64 | 7 | 0 | 0 | 63/64 raw.pixls.us ORFs match camera JPEG (E-10 r = 0.59) |
| Leica | 61 | 27 | 34 | 0 | 0 | — |
| Xiaomi, Oppo, LG, Huawei, OnePlus, Motorola, Nokia | 139 | 0 | 139 | 0 | 0 | DNG |
| Pentax / Ricoh | 60 | 41 | 19 | 0 | 0 | — |
| Hasselblad | 34 | 7 | 2 | 25 | 0 | Hasselblad-compressed 3FR / FFF |
| Phase One / Leaf / Mamiya | 59 | 1 | 0 | 43 | 15 | IIQ, MOS preview; TIFF raws not imported; MEF decodes (ZD verified) |
| Casio | 26 | 0 | 26 | 0 | 0 | DNG |
| DJI | 21 | 4 | 17 | 0 | 0 | DNG |
| OM Digital Solutions | 7 | 2 | 5 | 0 | 0 | OM-3, OM-5 II verified; no public OM-1 / OM-5 / TG-7 sample |
| Kodak, Konica Minolta, Epson, Sigma, GoPro, Contax, others | 56 | 12 | 16 | 13 | 15 | DCR/GPR not imported; KDC/X3F preview; MRW (6 verified) & ERF (R-D1/s/x verified) decode |
| **All** | **1,446** | **645 (45%)** | **679 (47%)** | **87 (6%)** | **35 (2%)** | |

## By Use (estimated)

| Bucket | Weight | Works | Verified body | Notes |
|---|---:|---:|---:|---|
| Canon | 33% | 98% | 96% | 18/22 popular bodies CR3; 26 CR3 verified, rest 0.7; CRW decodes |
| Sony | 27% | 100% | 93% | Bulk-checked; ARW v1 (A100, A200…A390) decodes |
| Nikon | 16% | 98% | 89% | All NEF codings except HE; 77 verified |
| Fujifilm | 10% | 100% | 96% | X100V/VI, X-E4, X-S10/20, X-T30 II + 12 pre-X SuperCCD verified |
| Panasonic | 4% | 100% | 98% | Bulk-checked |
| OM / Olympus | 3% | 94% | 71% | 6/9 popular verified; OM-1, OM-1 II, OM-5 lack public samples |
| Phones | 3% | 95% | 5% | DNG |
| Pentax / Ricoh | 1.5% | 100% | 93% | K-1 II, K-3 III, K-70, KF verified |
| Leica | 1% | 99% | 72% | Q3 + 13 CC0 bodies pinned |
| DJI | 1% | 96% | 19% | — |
| Medium format & others | 0.5% | 35% | 11% | IIQ, 3FR, X3F preview; MRW, ERF, MEF decode |
| **Weighted** | **100%** | **98%** | **89%** | |

## Variant Matrix

✅ decoded & real-file checked · 🟡 partial or unverified · ⬜ preview-only or refused.

| Format | Variant | Status | Evidence |
|---|---|---|---|
| CR2 | lossless JPEG slices | ✅ | 8 corpus bodies; `AspectInfo` / `SensorInfo` crop; `CR2CFAPattern` (#85, 35 bodies); masked-column black; active-area white level (#1272: fixes 50D/60D/450D/500D/550D/1200D/100D 81–98% highlight clipping) |
| CR2 | sRAW / mRAW (YCbCr) | ✅ | `vendor/cr2/sraw.rs`, 31 samples / 16 models |
| CR3 | CRX lossless 0x100 | ✅ | M50, R100, R8 exact; R5 Mk II (odd-height planes) pinned |
| CR3 | C-RAW 0x100 horiz tiles, 0x200 14b single tile + adaptive QP / QP-map escape | ✅ | Same 3 exact; R5 Mk II pinned; 33,665 QP maps verified |
| CR3 | C-RAW 0x100 vert/grid tiles | 🟡 | Same 5/3 overlap rule; synthetic tests only |
| CR3 | C-RAW partial subbands, 0x200 multi-tile, adaptive LF gains | 🟡 | Ported from LibRaw `crx.cpp`; synthetic tests only; 10 CC0 oracle files bit-exact |
| CR3 | rounded / non-partial planes, median-bit-depth header, sRAW/mRAW, HEIF/HDR PQ, dual-pixel | ⬜ | Refused in `crx.rs` / preview fallback (4-plane Bayer only) |
| CRW | CIFF Huffman 10/12-bit | ✅ | `vendor/crw.rs`; 15 Bayer bodies match camera JPEG (r = 0.77–0.99); WB from `0x10a9`/`0x102c`/`0x0032` or JPEG; CMYG bodies preview |
| NEF | uncompressed, lossless, lossy type 1/2, lossy after split | ✅ | D5100, D7000, D7500, Z f + ~60 NEFs; #633; D4/D90/D5000/D600/D610 image area & white level measured vs JPEG |
| NEF | packed 12/14-bit without linearization table (Z 6II) | ✅ | `nef.rs` `packed_lsb` (#769, tight or 16-byte-padded rows, Z 6II CC0) |
| NEF | NEFX (NX Studio 1.7/1.10 merged pixel shift, 3×14b) | 🟡 | `vendor/nefx.rs`; 5 16-shot Z 8 files (`w*h*42/8` LSB-first, white 16383, distortion optical centre in merged px); 4/8/32-shot & non-mult-4 widths refused; previews bin samples |
| NEF | HE / HE★ (JPEG XS) | 🟡 | Z50 II profile decodes (`vendor/nefhe.rs`, [nikon-he.md](nikon-he.md)); other profiles preview (#193) |
| ARW | uncompressed, cRAW (ARW2), lossless LJ92 (L/M/S) | ✅ | 86 bodies (#535); M/S black level 1024 |
| ARW | packed 12-bit (A900, A850) | ✅ | 1 CC0 file each |
| ARW | ARW6 Compressed / HQ (32766; ILCE-7RM6) | ✅ | 8 CC0 files; 12-bit synthetic-tested ([arw6-compression.md](arw6-compression.md)) |
| ARW | ARW v1 (12-bit Huffman columns: DSLR-A100, A200…A390) | ✅ | `arw1.rs`; 9 CC0 bodies, black 0; A100 frame/WB from MRI block |
| ARW | ARQ pixel shift | ⬜ | No code |
| SRF | DSC-F828, DSC-V3 | 🟡 | `vendor/srf.rs` (from dcraw `sony_load_raw`); F828 CC0 matches JPEG (G r=0.96, R/B r=0.86; emerald read as green); V3 unverified |
| SR2 | DSC-R1 | ✅ | CC0 3221 sample |
| RAF | uncompressed, lossless/lossy compressed (Bayer, X-Trans, GFX 14/16b) | ✅ | 24 files / 13 bodies exact |
| RAF | pre-X SuperCCD (45° lattice; SR Pro S frame; SR S sites) | ✅ | `raf_superccd.rs`: 15 CC0 files / 14 bodies checked vs JPEG; SR R photosites unused |
| RAF | SuperCCD EXR upright (S200 / S205 EXR) | ✅ | `raf_superccd.rs::decode_upright` (RGGB, centred window, black 512); S200 verified (G r=0.98, R/B r=0.92); S205 unverified |
| ORF | uncompressed 16b, 12b packed, 2-field 12b, 12.8 bpp, compressed | ✅ | E-1, E-400, XZ-2 (#651); `orf.rs::decode_compressed` (translated from dcraw `olympus_load_raw`; see US7333035B2 / US7715639B2 for background): 65-file bulk check (`bulk_dir_decodes_like_the_camera_jpeg`), 64/65 match JPEG; OM-1/OM-1 II/OM-5/TG-7 unverified |
| RW2 / RWL / RAW | formats 2, 4, 5, 6, 7, 8, 16-bit | ✅ | 118 bodies (#215) |
| PEF | uncompressed, Huffman, packed 12b | ✅ | K10D, K-3, K-5 IIs; border tags missing on KP/KF/K-3 III/K-70/K-1/K-1 II/K-S1/K-S2/645Z (#1271) |
| PEF / DNG | Pentax pixel shift | ⬜ | Not combined |
| SRW | uncompressed, 12b packed, compressed (32770/32772/32773) | ✅ | EX1, NX10, NX20; `srwc.rs`: NX300/2000/30/3000/mini/1/500 match JPEG (r=0.88–0.98); CFA read from embedded JPEG |
| DNG | uncompressed, LJ92, lossy JPEG/Smart Preview, Deflate (incl. float), LinearRaw, JXL (DNG 1.7), ProRAW | ✅ | 6 corpus DNGs + 4 ILCE-6400 JXL; LrC 15.1 LinearRaw sRGB-labeled linear tiles handled; PQ/HLG preview-only; ProRAW `ProfileGainTableMap` off (ΔE00 19 with it on) |
| DNG | Phone DNGs (Pixel, Galaxy, Xiaomi…) | 🟡 | Pixel 2 XL + 13 Apple/Google/Samsung pinned; white-level fix #548 |
| DNG | GoPro GPR (VC-5) | ⬜ | Refused |
| 3FR / FFF | DNG-like / Hasselblad compressed | 🟡 / ⬜ | 6 models / 9 files verified (FFF neutral-matrix unverified); compressed preview-only |
| MRW | 16b words, 12b packed | ✅ | `vendor/mrw.rs`; 6 bodies match JPEG (r=0.73–0.99); WB from `\0WBG` |
| ERF | 12b 16-byte blocks | ✅ | `vendor/erf.rs` (upstream #1087); R-D1/s/x; black from maker note, WB from preview |
| MEF | uncompressed 12b | ✅ | `vendor/mef.rs` (upstream #1105); Mamiya ZD |
| FITS | 8/16/32b int, 32/64b float; mono/CFA/RGB | ✅ | `vendor/fits.rs`, `crates/meta/src/fits.rs` (#1604); synthetic-tested; D65 + neutral colour |
| IIQ, MOS, KDC, X3F | all | ⬜ | Preview-only (uncompressed MOS detected via Leaf `0x8606`, #1275) |
| DCR, MFW, DXO, GPR, TIFF raws | all | ⬜ | Not imported |

## Demosaic, Levels, Crops & Metadata

| Stage | Target | App | Status |
|---|---|---|---|
| Bayer demosaic | Adobe + Raw Details | AHD (default), PPG, bilinear, RCD (RawTherapee; not user-selectable) (`crates/raw/src/demosaic`) | 🟡 Unmeasured vs Lr; no Raw Details |
| X-Trans demosaic | ✅ | Classified LMMSE G + residual-interpolated R/B (`crates/raw/src/demosaic/xtrans_ri.rs`, [xtrans-demosaic.md](xtrans-demosaic.md)) | 🟡 +4.8 dB CPSNR, −40% false colour vs old; unmeasured vs Lr |
| Foveon / Mono & LinearRaw | ✅ | Foveon ⬜; Mono/LinearRaw ✅ | ⬜ / ✅ |
| Pixel shift | Sony, Pentax, Nikon, OM | Nikon Z 8 raw merge ✅ ([pixel-shift.md](pixel-shift.md)); NEFX decode 🟡; Sony ARQ/Pentax/OM ⬜ | 🟡 |
| Black / white levels | Calibrated per model | Masked cols, maker notes, SR2SubIFD, CMP1 | 🟡 Per-body issues: #535/#548/#1272/#2053 fixed; 5D Mk IV CR2 dark (#455 open) |
| Crop & aspect | ✅ | DefaultCrop, Sony recorded size, Canon AspectInfo, Panasonic crops, Nikon CropArea + measured D4/D90/D5000/D600/D610 | 🟡 7RM3/7RM4 origin 8–32 px off |
| Highlight reconstruction | ✅ | Neutral clip, chromaticity diffusion (`highlight.rs`), opposed inpaint & guided Laplacian from darktable (`highlight/opposed.rs`, `laplacian.rs`, `sensor.highlightMode`) | 🟡 Tuned by eye |
| AI denoise | Bayer & X-Trans, bundled | Bayer native; X-Trans via RGGB re-mosaic; user-installed weights, pure Rust CPU/GPU | 🟡 No bundled weights; X-Trans unmeasured |
| Super Resolution | ✅ | AI SR on rendered 16-bit TIFF ([super-resolution.md](super-resolution.md)); classical raw SR | 🟡 No raw-domain AI SR |
| HDR / Pano / Convert to DNG | ✅ | Float16 linear DNG; uncompressed or LJ92 tiles (`dngwrite.rs`, no lossy DNG) | ✅ |

## Colour & Lens Profiles

- **Default profile hierarchy:** DNG own matrices → pooled profile (**12 bundled:** ILCA-99M2, ILCE-7CR, ILCE-7M4, ILCE-7RM5, X-H2S, X-T4, NIKON Z 6_2, Z 8, D5300, D750, D780, D90) → guarded per-file embedded-JPEG fit → 52 spectral matrices (`rawtoaces-data`) → neutral matrix. Dual-illuminant `.dcp` importable at runtime (`camera.importDcp`, `develop.cameraProfile`), none bundled.
- **Creative profiles:** Color, Neutral, Vivid, Landscape, Portrait, Monochrome (no Adobe Camera Matching).
- **Kelvin WB:** Available with colour matrices, per-file JPEG fit (#730), WB presets (6 Sony + Canon G1 X III, `kelvin_presets`), or Fuji X-Trans III neutral pair (6 bodies, #730); others use relative WB (#296).
- **Measured colour error:**
  - vs camera JPEG: Sony 81/87 accepted, median ΔE 5.1 (rejected neutral fallback: ΔE 18.5, ΔL\* −11, chroma ×0.39); RW2 140/174 median 5.0; NEF 13/13 2.9–7.8; RAF 23/24 (pooled X-H2S 1.62, X-T4 2.34); SRW 2.2–7.6.
  - vs Lightroom: Sony DRO median ΔE76 7.5 → 3.3; Olympus E-1 ΔE00 11.25 → 8.30; ProRAW w/ gain map ΔE00 19. 33 open raw-colour user issues.
- **Lens profiles:** 0 bundled LCPs (3,635 Adobe). In-file opcodes: DNG opcodes; RW2 distortion (79 photos, 13 bodies, 11 lenses); Sony `0x7037` distortion on ILCE-7RM4A (2 lenses), ILCE-7CR (3 lenses, full-frame 3:2 Auto), ILCE-7RM6 (3 lenses, 54 photos), ZV-E10 (0.64 px worst); Nikon `0xc7d5` distortion on 14 Z bodies, on by default (FTZ ≤ 0.2 px, Z 0.5–1.5 px, wide Z ends up to ~22 px). Maker-note vignetting/CA not applied; manual sliders work.

## Scores & Remaining Work

| Component | Weight | Score | Basis |
|---|---:|---:|---|
| Decoding | 60% | **88%** | 98% use-weighted × 0.9 for per-body level/crop/WB bugs |
| Colour | 25% | **35%** | ~10% neutral-fallback ΔE ~18, uncalibrated, missing Kelvin WB on fitted bodies |
| Lens profiles | 15% | **10%** | Covers RW2 + phone/drone DNG + verified Sony/Nikon (~9% users) |
| **RAW readiness** | **100%** | **~63%** (57–67%) | 52.9 + 8.75 + 1.5 |

Remaining work (Opus 5.5 agent-hour estimates; ~60% parallelizable; total **240–465 h**):
- Decoding (105–205 h): Nikon HE/HE★ pure-Rust JPEG XS (+1.1 pts, 20–40 h); 3FR/IIQ/X3F/KDC/DCR/GPR (+0.6 pts, 45–85 h, needs samples); remaining CRX variants (+0.3 pts, 10–25 h, needs samples); verify 90D/250D/X-H2S/Z 6III (+0.3 pts, 2–4 h); FinePix SR R sites (<0.1 pts, 2–4 h); F828 4-colour demosaic (<0.1 pts, 3–6 h).
- Colour & fidelity: measured profiles for ~60 popular bodies + Kelvin WB + Lr fidelity suite (80–150 h, needs chart shots); lens DB + maker-note vignetting/CA (40–80 h, needs calibration shots); demosaic/highlight parity + X-Trans AI denoise (15–30 h).
