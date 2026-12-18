# Process versions

`DevelopSettings::process` (`ProcessVersion` in `crates/develop/src/settings.rs`) versions the rendering pipeline so pipeline improvements do not alter existing photos until explicitly updated.

## Versions

| Process | Changes |
|---|---|
| **V1** | Pre-versioned rendering. Frozen. |
| **V2** | Detail-preserving Highlights/Shadows (#632): `local::tone_base` uses edge-aware filter of separable median of log luminance (radius 0.15% long edge, max 24 px, `local::BASE_DETAIL`). CPU (`local::prepare`) and GPU branch on `local::tone_base_detail` (0 in V1); cached via `local::BaseKey`. No change without Highlights/Shadows. |
| **V3** | Dehaze (#1237): haze plane = Gaussian of patch minimum (`local::min_hv`, radius 0.5% long edge, max 64 px, `local::dehaze_patch_radius`) of darkest channel; positive amounts ease in (`k·(0.4 + 0.6·k)`), transmission floor 0.3, veil ≤ 90% of darkest channel (`finish::dehaze_v3_pixel`). Negative dehaze unchanged. Cache key: `local::dark_key`. |
| **V4** | Sharpening (upstream #757/#762): unsharp mask of log luminance against exact Gaussian (`local::sharpen_sigma`, σ = Radius × output/source scale, 0.3–4 px, fades below 0.5 px), soft-clipped by Detail (`finish::sharpen_limit`, `finish::sharpen_term`), gated by Masking; local Sharpness shares band. Pre-V4 boosts Texture band and ignores Radius/Detail (`finish::sharpen_v4`, GPU `SHARPEN_V4`). |
| **V6** | AI Denoise Amount easing: mix fraction `1 − (1 − a)³` (`settings::denoise_weight`, `DevelopSettings::denoise_amount`) in linear light (`lcc_denoise_core::product::blend`); Amount 50 leaves ~0.17 noise σ (`tests_denoise::denoise_response_v6_is_mostly_clean_at_half_and_monotone`). Unchanged at 0, 100, or off. |
| **V7** | Film grain: resolution-independent filtered Boolean model (Newson, Delon & Galerne, IPOL 2017) with Size Variation, Clumping, Color, Response ([grain.md](grain.md)). V1–V6 keep value-noise grain (`tests/it/grain_process.rs`). |
| **V8** | 1) **8-bit Bayer dithering** (upstream #3509): 8×8 ordered dither (`finish::bayer_dither_offset`, GPU `DITHER`/`bayer_dither` in `finish.wgsl`, aligned to global output origin; `dithered_gradients_match_in_phase`); exact black/white (within 0.1 level) and exact 8-bit levels preserved; worst slow-ramp 8×8 mean error 0.03 vs 0.43 (`tests/it/dither_process.rs`). 16-bit/float undithered.<br>2) **Raw highlight rolloff** (upstream #3783): camera curve past last knot (`CameraTone::apply_rolloff`, `ToneMap::camera_rolloff_hdr`) and generic curve from −0.5 EV (`ToneMap::rolloff_hdr`, `GENERIC_KNEE_STOPS`) share `tone::rolloff_past` (C¹ join, gap to white halves per `ROLLOFF_STOPS`); SDR rendition of HDR edits rolls off via `ToneMap::sdr_rolloff`. JPEGs/display-referred unchanged. CPU/GPU share `base_tone`.<br>3) **Joint colour NR** (upstream #1348, [nr-color-joint.md](nr-color-joint.md)): filters R−Y and B−Y jointly using denoised guide weights, multi-scale diffusion, and speckle brake; Y unchanged; whole-frame noise model. V1–V7 keep blurred chromaticity + speckle median; CPU (`local::denoise_with`) and GPU (`render::denoise`) branch on `local::joint_colour_nr`. On the CC0 corpus raws (long edge 1000, import defaults) the share of pixels at 8-bit white at Exposure +2 drops from 18–39 % to 7–18 % where the raw's highlights weren't clipped (Sony A7 III, A7 IV, A6400A, Nikon Z 6II, Zf), and at +1 the A7CR's from 14–15 % to 2–3 %; Exposure 0 moves green by at most 1 level on average. |
| **V5** | Over-range colours keep their hue (upstream #2262): after the tone map and in the output's gamut mapping, a colour whose brightest channel is above white has that channel limited to white, the darkest kept, the middle one in place between them (`finish::hue_clip`), instead of moving toward its luminance (bright saturated reds went pink). Fades back to the V4 mapping as the brightest channel goes over white (fully at 0.5 EV over, `HUE_FADE_EV`) or as luminance nears white (from 35 %, `HUE_FADE_FROM`), so a blown sky still goes white and exposure ramps have no step; negative channels are lifted toward luminance after the limit (`finish::lift_negatives`). GPU `HUE_CLIP`. Renders with no colour above white are the same as V4's. Tuned in place 2026-10-30 (review fix 5): the fade keyed mainly on luminance (brightest-channel fade over 2 EV), so dark-luminance hues (blue, violet, magenta) stayed purple up to two stops over while warm hues of the same brightest channel went white; the brightest-channel key now does most of the fading, over 0.5 EV, so every hue fades alike. Changes only photos on V5 (process is kept per photo; V4 photos keep V4's look until Update to Current Process). |
| **V11** | Noise Reduction's Contrast works (gap 44; idea from upstream #1259): luminance NR scales each pixel's change by `local::nr_contrast_keep`: all of it up to a knee of `local::NR_CONTRAST_KNEE` (0.1 stop) ÷ Contrast, none past twice that, a smooth step between, so a change larger than noise (detail, an edge) keeps its contrast as the slider rises. At Contrast 0 the render is V10's. V1–V10 store and import the slider but no stage reads it. |
| **V12** | Heal (and Remove with a source) takes colour/brightness from the stroke's edge pixels (`spots::heal_patch`): target/source ratio there, outliers pulled to the edge trend, spread smoothly across the spot; thick things the stroke runs into (hair, a dress edge) are left out of the edge read. V1–V11 blur the difference over the surroundings (`surround_field`), so nearby bright/dark things bleed in. CPU and GPU ask `spots::heals_from_edge`; the linear stage's cache key carries it. |
| **V13** | White balance keeps negative values (#1718): `local::wb_gain` and GPU `wb_k` no longer floor each channel at zero per pixel, which turned zero-mean sensor noise into a positive bias largest in the noisiest channels (red, blue) and rendered high-ISO shadows magenta. Negative values now reach defringe, spots, NR and the per-pixel stage as they already reached the stages before WB; consumers that need positive input guard it themselves (`tests_dark_noise` sweeps every control on a noisy dark frame for non-finite output). A noisy dark frame with the raw import defaults renders within 1 level of neutral (V12: ~13 levels of magenta). Not-a-number samples still become 0. `local::wb_floors`; in `pre_nr_key`, `frame_lin_key` and the colour-noise key. |
| **V14** | The joint colour NR filters the sensor's noise ([nr-color-joint.md](nr-color-joint.md)): for a raw whose decode measured it on the Bayer mosaic (`SourceInfo::sensor_noise`, measured only when the edit is on V14, stored once per file as `Photo.sensor_noise`), the model is that noise carried through the development, colour model, white balance and every resampling to the output frame (`lcc_pipeline::sensor_noise`, `carries_sensor_noise`), not measured on the render, where foliage texture read as noise (25–35× at a 2048 px export of a 45 MP photo) and fine colour (small leaves) was smoothed away, most of all in small exports. Synthetic foliage at base ISO keeps 98–100 % of its fine colour at every size (V13: 33–79 %), a quarter-size render matches the full one scaled down 2.8× more closely, high-ISO noise is removed as before (88 % vs 92 % at very high ISO, full size). The speck brake fades out past 16× its threshold (`nrc_joint::speck_brake_for`, GPU `nrcj_speck` P[15]); real high-ISO specks are removed as by V13. Sources it can't describe keep V13's measured model. In the colour-noise key; the GPU keys its frame models by `noise_key` too. |
| **V16** (the latest) | The joint colour NR filters the sensor's noise in merges too ([nr-color-joint.md](nr-color-joint.md)): for a file of linear RGB whose making is known (`lcc_raw::linear_source`: a NEFX, the app's pixel-shift merge, an HDR, HDR panorama or panorama), the decode measures the noise on the stored full-size samples (`SourceInfo::linear_noise`, `sensor_noise::LinearNoise`; only when the edit is on V16, never stored in the catalog) and the model is that noise carried to the output frame as V14 carries a mosaic's. Focus stacks, merges of rendered photos or of sensors that are not Bayer, and other programs' linear DNGs render as under V14, and so does every other source. The number after V14 is 16 on purpose. |

## Versioning Policy & In-Place Bug Fixes

**Rule:** Any deliberate look change requires a new `ProcessVersion`. **V1 is frozen.** Bug fixes (crashes, NaNs, broken output, CPU/GPU mismatch) and decoder/camera-colour changes land in place.

Notable in-place landings (affect all processes):
- **HDR SDR rendition (fork #69):** Stopped clipping HDR highlights in thumbnails/SDR exports.
- **Neutral display tone map (#1945):** Identity up to 1.0 when Contrast/Whites/Blacks = 0 (was 0.9875).
- **Intersect-first masks (upstream #3854):** Starts from first component instead of empty mask.
- **Edge-aware AI mask upsampling (upstream #3298):** Tightens Object/Describe masks 1–2 px at subject contrast edges.
- **2026-12-04/05 pipeline fixes** (`process-baseline.json` not regenerated; `TOOLS` in `crates/pipeline/tests/it/fidelity.rs` stays within 0.35 tolerance):
  - `curve.rs`: level table computed in `f64`, rounded once to `f32` (max diff 2.4e-7; 0.09% of 16-bit entries ±1).
  - `estimate_lateral_ca_uncached`: downscales > 1024 px sources to 1024 px long edge (fixes export saturation past ~3 px corner fringe / α > 0.0008 @ 6000 px).
  - `skin::Bucket::fine`: faces < 58 px inter-eye keep more fine detail (38% vs 34% @ 40 px); 58–82 px ramps linearly 1.98× → 1.0× to eliminate 58 px jump.
  - `Halo::new`: Glow H/V Ratio works in renders < ~768 px long edge (300×300 @ Ratio 100: 3.2–4.8× vs ~2×).
  - `reference_proxy` / `masked_image`: Whites/Blacks fits, Recolor alphas, and Colour/Luminance Range pickers read post-Tone Equalizer/Smooth Skin/retouch/local tone map/Source plug-in filter image.
  - Unsourced Clone/Heal spots (e.g. sidecar/CLI): always pick source from 512 px original; NaN offsets treated as unsourced.
- **Base curves:** `profile.base_curve` overrides `base_tone` regardless of process when non-empty (omitted from JSON when empty).

## Adding a New Process

1. Regenerate references on `main`: `cargo xtask fidelity --regen` ([testing-sil.md](testing-sil.md#render-fidelity-reference-suite)).
2. Add variant to `Process` (append to `Process::ALL`, set `Process::version` and `Process::LATEST`).
3. Branch on `s.process.process()` in `lcc_pipeline::finish::base_tone` or relevant stage; include process in cache keys (`Plan::lin_key`, `local.rs`).
4. Keep `#[serde(default = "ProcessVersion::legacy")]` on field (so missing → V1, `tests_process.rs`) while `Default` sets `LATEST`.
5. Run `cargo xtask fidelity` and `cargo xtask fidelity --baseline` (updates `crates/pipeline/tests/fidelity/process-baseline.json` tested by `frozen_processes_keep_their_committed_baseline`). Update `docs/parity-checklist.md`.

## Assignment & Storage

| Case | Process assigned |
|---|---|
| New import, merge, Lightroom import, `develop.reset` | Latest |
| Missing/damaged field (non-`0..2³²-1` integer) in catalog/XMP/history | V1 (saved as V1) |
| Section/slider reset, copy/paste/sync/Auto Sync/presets, `crs:` edits | Unchanged (kept per photo; `crs:ProcessVersion` ignored) |
| Virtual copy, duplicate, restoring snapshot/version/history | Source's / stored process |
| `develop.updateProcess {ids?}` | Moves older photos to latest (1 undo step; never downgrades) |
| Unknown newer version number (from newer build) | Preserved on save, rendered as this build's latest |

- **Storage:** `"process": <n>` in settings JSON (omitted for V1 to keep legacy `DevelopSettings::hash64` keys intact; always included in `develop.get` / MCP `get_develop`).
