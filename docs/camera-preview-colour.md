# Per-file camera look fitting & starting color

Covers ARW, NEF, RW2, RAF, CR3, CR2, PEF, SRW, ORF, ERF, CRW, MRW when usable measured camera matrices are absent. Fits a starting look from the file's embedded JPEG; output pixels always come from RAW sensor data.

## Fitting pipeline & acceptance gates

- **Proxies**: ≤96×96 sensor proxy (developed with file WB, black/white levels, active crop) paired with embedded JPEG (DCT-scaled, 128 MP input cap, ICC-converted). Aspect ratios must agree ≤2%.
- **Lens geometry alignment**: for raws with in-file lens warps (RAF, RW2, ILCE-7RM4A, `NikonNEFInfo`), also warps sensor proxy (`into_lens_geometry`, dropping out-of-bounds pixels) and picks whichever aligns better by high-passed log-luminance correlation.
- **Vignetting in proxy** (`proxies`, `correct_vignetting`, `LOOK_VERSION = 28`, `RENDER_CACHE_VERSION = 93`): applies embedded `FixVignetteRadial` (e.g. RAF) or lens-db vignetting before warp. For lens-db corrections (camera may disable peripheral illumination correction), `vignetting_shown` tests shares `0, 0.05, …, 1` and picks share minimizing 32-bin JPEG brightness spread; `>= 0.9` or log gain `< 0.03` uses full gain (`CR3` excluded pending framing step). DNGs with lens opcodes (`camera_preview::fit_dng_tone`) run full demosaic + opcodes before binning.
- **Clipped pixel exclusion**: sensor channels ≥0.99 white (`clip mask`) are excluded via refit of the winning attempt; reverts if refit fails gates (gains looks when refit passes).
- **Color fit**: 2/3 train, 1/3 holdout; excludes near-black (JPEG luma <0.015), clipped, nonfinite. Matrix requires ≥256 pairs, ≥5% colored samples (linear spread >0.05; >0.005 when camera profile supplies color), bounded-condition covariance. Ridge-regularized 3×3 chromaticity matrix (coeffs ≤8; from process V18 the ridge pulls to the camera model's standard colour, `standard_colour` at `STANDARD_PULL`, so a photo with few colours keeps the ones it barely shows; V1 to V17 and cameras without a database entry: to the identity. Mean change from V17 to V18, ΔE2000: 37 photos of many cameras 0.46 median, 30 under 1, 2.59 at most; two photos of a colour chart 0.79 and 0.60; a synthetic wheel of evenly spread hues 1.72) + optional `ProfileHueSatMap` (5 values [sRGB-encoded] × 72 hues × 5 sats in linear ProPhoto RGB; Gaussian kernels 2.5° hue, 0.15 sat, 0.12 value; luminance-preserving; sat=0 identity).
- **Chroma curve** (`CameraTone::chroma`): 8 nodes over display luma (applied in CPU/GPU finish stage post-tone map), kept only if it lowers holdout error.
- **Tone curve**: quantile matching (32 bins); requires `MIN_TONE_RANGE = 1.2×` scene luma ratio (brightest 1/32 vs darkest 1/32). Curves <1.5× must also match bright areas (JPEG luma ≥0.85) at least as closely as neutral fallback. Falls back to `fit_tone_conditional` (isotonic) only if quantile attempt fails gates.
- **Curve smoothing** (`with_smooth_tone`): resampled uniform in log scene luma, Gaussian blur σ=0.5 on log-log slope, re-integrated onto 32 log-spaced knots, shoulder rate preserved.
- **Full look gates**: holdout linear-display squared error reduced ≥30% vs neutral fallback and per-channel RMS ≤0.10 (gamma-encoded values select matrix vs matrix+table). If all pixels fail, retries away from edges (3×3 neighborhood luma ratio >3).
- **Partial look** (`fit_partial`): if full look fails, tries quantile tone + chroma curve + half-weight color matrix (`PARTIAL_MATRIX_WEIGHT = 0.5`) on all pixels then away from edges; requires Spearman rank correlation ≥0.5 (`PARTIAL_MIN_RANK_CORRELATION`) and <0.7× neutral fallback squared error in both linear and gamma domains.
- **Black-and-white JPEG** (`monochrome_look`): if all JPEG pixels (within 1/1000) have channels within `0.002`, fits quantile tone alone onto profile/spectral/neutral color; same Spearman ≥0.5 and <0.7× luma error gates.
- **Deep shadows & near-black fallback**: separate tone sample set (`0.0001 ≤ sensor ≤ 1.5`, `0.0003 ≤ JPEG luma ≤ 0.85`), ≥96 dark samples (<0.015 JPEG luma; ≥32 holdout), dark Spearman ≥0.5, reduces holdout dark error ≥1%. Near-black frames (<256 color pairs, ≥90% JPEG <0.015) use tone-only fallback (≥256 pairs, Spearman ≥0.5, ≥30% luma squared-error reduction linear & gamma). `LOOK_VERSION = 12`, `RENDER_CACHE_VERSION = 69`.

## Sony Dynamic Range Optimizer (DRO)

Reads maker-note `0xb025` (0 Off; 1 Standard; 2 Adv Auto; 3 Auto; 8–12 Adv Lv1–5; 16–23 Lv1–8). When on (or non-Standard picture styles), lowers fitted tone curve to `assets/camera-tone/sony-dro-off.json` wherever darker, smoothing transitions over ~2/3 stop and preserving shoulder rate (`RENDER_CACHE_VERSION = 23`). Compacts with darker native curves keep their own.

## Precedence order & color options (`camera_preview::starting_colour`)

1. File's own matrices (DNG), except a linear DNG without a look (below)
2. Measured camdb matrices (`native-dng`, `chart`, `manufacturer-doc`) + default tone
3. Camera profile (bundled/local) + per-file tone/chroma fit
4. File-local JPEG fit
5. Spectral / `dcraw` matrices + default tone (or median Canon RF CR3 tone `CANON_TONE_KNOTS` for HEVC-only HDR-PQ CR3s)
6. Neutral fallback (sRGB primaries)

- If steps 3 & 4 fail on a profiled model, keeps profile color + `monochrome_look` (if valid), else pooled profile `tone` (`fit_profile_tone` / `extend_tone`), else default tone (`with_profile_colour`).
- **Linear DNGs without a look** (`linear_dng_profile`, `linear_dng_look`): a DNG with three samples per pixel and no mosaic, with a sensor's color matrices but no hue/sat map, look table, tone curve or gain table map, holds the camera's own linear RGB. When the Exif `Model` has a camera profile (bundled or local, looked up as for raws), that profile's matrix and hue/sat table replace the file's matrices, with the profile's pooled `tone`, else the default. A file whose own preview passes the DNG tone fit keeps its matrices and that fitted tone instead (a thumbnail does not pass). Reported as `cameraProfile`. Not for mosaic DNGs, DNGs with any look of their own, the app's pixel-shift merges (read as the camera's raw), rendered RGB, or under a `.dcp`/calibration. Kelvin stays the file's scale; WB edits adapt from As Shot, as for fitted raws (no `camera_color`). `profile.camera_colour = colorimetric` selects the file's own matrices. Known limits:
  - Without a base curve such a file stays paler and often darker than its raws (measured: chroma 0.74-0.92x, up to 7 L*): a raw's tone and chroma curves come from its own camera JPEG, which the linear file does not have. Under a base curve neither is used and the two match (chroma 0.96-1.01x, hue within 0.5 degrees, mean CIE76 below 2).
  - A raw whose own JPEG fit wins over the profile's color (step 4) has colors the linear file does not get.
  - Exposure can differ from the raw's by up to about 0.1 EV (see `base-curve-format.md`).
  - Merge, Enhance or lossy DNG export from a mosaic DNG that has only plain matrices: the result is a linear DNG with those matrices, so it takes the camera profile while its mosaic source does not. Likewise, a DNG copy of a linear DNG whose own preview passes the tone fit does not carry that preview, so the copy takes the camera profile while its source keeps its preview-fitted look.
- **Caches of linear DNGs** (`crate::linear_dng`): renders of these files carry `linear_dng::VERSION` in their cache keys, so a change that only they see is bumped there and not in `RENDER_CACHE_VERSION`. Whether a file is one is read from its header (a worker thread in the app; a file that goes offline keeps its last answer, one not reached since the start has the key without the version until it can be read); smart previews record the version in their header.
- **Calibrated camera colour** (`profile.camera_colour`: `auto` | `colorimetric`, `media::LoadOptions`): on raw models with spectral matrices and no own matrices, `colorimetric` jumps to step 5 with default tone (ignores JPEG/DRO). It is a choice for a photo without a camera profile: under one the panel hides it and the render takes no notice of it, the tone a matrix-only profile keeps from the camera JPEG included (`KeyTerms::profile_tone` gives such a photo new cache keys). Synced/presetted via `presets::extract_groups`.
- **`photo.sourceReport {ids}`**: returns `colour.kind` (`file`, `measuredDatabase`, `cameraJpeg`, `cameraProfile`, `database`, `spectralStandIn`, `neutralFallback`), `tone` origin, `opcodes` (`applied`, `leftOut`, `refused`, `unread`, `mandatoryLeftOut`), preview vs sensor, DNG look tags, DRO flag, lens correction status.

## White balance scales

- **Relative scale**: uncalibrated raws without matrices/presets use 6500/0 internal neutral (`Photo::relative_wb`, UI `-100..+100`).
- **Kelvin via measured/spectral/dcraw matrices**: `spectral::as_shot_white_through` maps multipliers to Kelvin (2000–50000 K) + tint, Bradford-adapted from As Shot (`lcc_pipeline::local::legacy_white` preserves `WbScale::Legacy` pixel-identically until `normalize_wb`; `Op::SetAsShotWb` updates readout on decode). `lcc_catalog::relative_wb_camera` and `files::WbScaleOf` stay in sync.
- **Kelvin via WB presets** (`lcc_raw::kelvin_presets`):
  - Sony `SR2SubIFD` presets (2500, 3200, 4500, 6000, 8500 K; `ISOTHERM_TILT = 0.74`): enabled for ILCA-99M2, ILCA-77M2, SLT-A33, DSC-RX10, ILCE-3500, ILCE-7S.
  - Canon CR2 `ColorData` (`0x4001`, versions -4, 13–15; Daylight/Shade/Cloudy/Tungsten/Flash): enabled for PowerShot G1 X Mark III.
  - Fujifilm RAF tag `0xf00c` (`WB_GRBLevelsStandard`, Illum A & D65): `KelvinPresets::from_neutral_pair` enabled for X-T20, X-T2, X-Pro2, X-E3, X-H1, X100F (6.8 mired RMS, 3.0 tint RMS vs spectral X-T3/X-T4/GFX100).

## Camera database (`crates/camdb`) & pooled profiles

- **camdb precedence**: measured (`native-dng`, `chart`, `manufacturer-doc`) > `spectral-sensitivities` (52 bodies from `rawtoaces-data` v1.1.0 Apache-2.0 via `tools/spectral_camera_table.py`, `crates/raw/src/spectral.rs` + `SAME_SENSOR` X-Trans 4 bodies) > `dcraw` (`crates/camdb/data/cameras/dcraw.toml`, 611 rows from dcraw 9.28 via `tools/dcraw_adobe_coeff.py`, exact model match).
- CLI: `chromaforge-cli camdb extract NATIVE.dng...` (rejects Adobe/Chromaforge `Software` tags), `chromaforge-cli camdb show MAKE MODEL`, `chromaforge-cli calibrate-chart`.
- **Pooled camera profiles** (`chromaforge-cli calibrate [--max N] [--out DIR] FOLDERS...`): 192 px proxy, ≤4000 pairs/photo, ≥5 usable photos; builds matrix + HSV table + pooled `tone`. Stored in `$CHROMAFORGE_CAMERA_PROFILES` or `<config>/camera-profiles/<model>.json`; built-in profiles in `assets/camera-profiles/` (ILCE-7M4, ILCE-7CR, ILCA-99M2, X-H2S, X-T4, Z 6_2, Z 8, D5300, D780, D750, D90, D700, D70, X-T1, X100T, X20).

## Smart previews & Photo Merge

- **Smart previews**: pixels store color matrix; header stores tone/chroma curves + `look_version` (`LOOK_VERSION` in `camera_preview.rs`). Stale `file_local_look` proxies rebuild once per `LOOK_VERSION` via background scan (`look-version` marker) or `smart_run`; offline originals stay `staleKept`.
- **Photo Merge** (HDR/Pano): linear DNG encodes `starting_colour` via `starting_colour_tags` (forward matrix, `AsShotNeutral` matching `WbScaleOf::dng_white`, baseline exposure, `ProfileHueSatMap`, `ProfileToneCurve`; chroma curve omitted). Panos/HDR-panos compute `AsShotNeutral` from median R/G and B/G of voting frames (`Frame::wb_multipliers`) and strip `AsShotWhiteXY`.

## Format-specific notes & validation

- **Nikon**: `CropArea` (`0x0045`) validates against active area; 12-bit `0x003d` BlackLevel scaled from 14-bit units; JPEG `ColorSpace` (`0x001e`: 1=sRGB, 2=Adobe RGB) fallback (`RENDER_CACHE_VERSION = 12`).
- **Panasonic RW2 / Leica RWL**: WB tags `0x0024`–`0x0026`; crops active-area `JpgFromRaw` to default crop; `calibrate` skips RW2.
- **Canon CR3**: `96 px` gradient-direction framing alignment (scale `0.9–1.1`, translation `≤2 px`, ≥192 edges, ≥80% usable, holdout agreement `≥0.90`, improvement `≥0.04`); HEVC-only HDR-PQ shots use `CANON_TONE_KNOTS`.
- **Sony ILCE-7RM6**: 66.5 MP embedded JPEG requires 128 MP cap; per-file fit ships (pooled regressed 5.71 → 6.40 ΔE).
- **Other formats**: CR2, PEF, SRW (uncompressed), ORF (uncompressed, `WB_RBLevels`), RAF (`RENDER_CACHE_VERSION = 12` for initial fit) all use the same guarded fit.
