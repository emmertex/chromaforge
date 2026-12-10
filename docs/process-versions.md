# Process versions

`DevelopSettings::process` (`ProcessVersion` in `crates/develop/src/settings.rs`) versions the rendering pipeline so pipeline improvements do not alter existing photos until explicitly updated.

## Versions

| Process | Changes |
|---|---|
| **V1** | the app's rendering from before process versions existed. Frozen. |
| **V2** | Highlights and Shadows keep fine detail (issue #632): their base layer (`local::tone_base`) is the edge-aware filter of a separable median of log luminance (radius 0.15 % of the long edge, at most 24 px, `local::BASE_DETAIL`) instead of log luminance itself, so twigs, lines and texture take their surroundings' shift and keep their contrast; region edges stay sharp. CPU (`local::prepare`) and GPU prepare branch on `local::tone_base_detail` (0 = no median under V1); the base plane is cached per process (`local::BaseKey`). Renders without Highlights or Shadows (global or local) are the same as V1's. Tone map unchanged. |
| **V3** | Dehaze (issue #1237): the haze plane is the Gaussian of a patch minimum (`local::min_hv`, radius 0.5 % of the long edge, at most 64 px, `local::dehaze_patch_radius`) of each pixel's darkest channel instead of the Gaussian of that channel itself, so textured, haze-free regions are no longer read as haze; positive amounts ease in (`k·(0.4 + 0.6·k)`), the transmission floor is 0.3, and the veil removed never exceeds 90 % of the pixel's darkest channel (`finish::dehaze_v3_pixel`), so shadows next to bright sky no longer clip to black. Negative dehaze is V1's. The dark plane's cache key carries the patch radius (`local::dark_key`). Renders without Dehaze are the same as V2's. |
| **V4** | Sharpening (upstream #757 / #762): an unsharp mask of log luminance against its own exact Gaussian (`local::sharpen_sigma`, σ = Radius in source pixels × output/source scale, 0.3–4 px, fading out below 0.5 px), soft-clipped by Detail (`finish::sharpen_limit`, `finish::sharpen_term`), gated by Masking on that term; local Sharpness uses the same band. Before V4 sharpening boosts the Texture band and ignores Radius and Detail (`finish::sharpen_v4` picks; GPU `SHARPEN_V4`). Renders without sharpening are the same as V3's. |
| **V6** | AI Denoise's Amount eases in: the share of the denoised picture mixed in is `1 − (1 − a)³` of the slider fraction `a` (`settings::denoise_weight`, applied in `DevelopSettings::denoise_amount`) instead of `a` itself, so 50 leaves about 0.17 of the noise σ on a flat patch where the straight mix left 0.51 (`tests_denoise::denoise_response_v6_is_mostly_clean_at_half_and_monotone`), close to Lightroom, whose Denoise is nearly clean by 30–50. The mix stays linear in scene-linear light (`lcc_denoise_core::product::blend`). Renders without AI Denoise, or at 0 or 100, are the same as V5's. |
| **V7** | Film grain is drawn as clumps of irregular particles (a filtered Boolean model after Newson, Delon & Galerne, IPOL 2017, resolution independent), with Size Variation, Clumping, Color and Response controls, its strength calibrated against Lightroom Classic exports of a grey chart (aggregate numbers only; [grain.md](grain.md); OneSlips). V1–V6 keep their value-noise grain, whatever the new grain fields say (`tests/it/grain_process.rs`). Renders without grain are the same as V6's. |
| **V8** | 8-bit output is dithered (adapted from upstream #3509): before it is truncated to 8 bits, each channel gets an offset from an 8×8 ordered (Bayer) matrix (`finish::bayer_dither_offset`, every threshold once, mean a half) instead of a plain half-level rounding, so a smooth gradient no longer breaks into flat bands: on a slow ramp the worst 8×8 tile mean is 0.03 levels from the exact tone where rounding leaves 0.43 (`tests/it/dither_process.rs`). Black, white (anything within a tenth of a level of it) and every exact 8-bit level stay exact. The pattern belongs to the whole output (its origin is the window's place in it, floored), so zoomed tiles line up, and the GPU computes the same thresholds (`bayer_dither` in `finish.wgsl`, GPU `DITHER`; `dithered_gradients_match_in_phase`). 16-bit and float output are not dithered. A raw's tone curve also rolls off into white in stops (adapted from upstream #3783), so raising Exposure keeps highlights the sensor recorded apart instead of turning them white: a camera curve past its last fitted knot (`CameraTone::apply_rolloff`, `ToneMap::camera_rolloff_hdr`), where V1–V7 close on white exponentially in linear light, and the generic raw curve from half a stop below its white point (`ToneMap::rolloff_hdr`, `GENERIC_KNEE_STOPS`), where V1–V7 clip. Both use one shoulder (`tone::rolloff_past`): same value and slope at the join, then the gap to white halving every stop (`ROLLOFF_STOPS`). On the CC0 corpus raws (long edge 1000, import defaults) the share of pixels at 8-bit white at Exposure +2 drops from 18–39 % to 7–18 % where the highlights weren't clipped in the raw (Sony A7 III, A7 IV, A6400A, Nikon Z 6II, Zf), and at +1 the A7CR's from 14–15 % to 2–3 %; at Exposure 0 the green channel moves by at most 1 level on average. JPEGs and other display-referred sources are unchanged; an HDR edit's SDR rendition rolls the V8 curve off into SDR white as it does the V7 one (`ToneMap::sdr_rolloff`). The CPU and GPU share the tone table (`base_tone`). Colour noise reduction filters the linear colour differences R−Y and B−Y jointly with the method in `docs/nr-color-joint.md` (adapted from upstream #1348): edge-aware weights from a denoised guide shared by both differences, diffusion over increasing scales and a brake for isolated colour specks; Y is kept exactly, and the noise model is measured on the whole frame, so a loupe window is filtered like the export. V1–V7 keep the blurred chromaticity and the speckle median (`local::denoise_with`); the CPU (`local::denoise_with`) and GPU (`render::denoise`) branch on `local::joint_colour_nr`. |
| **V5** | Over-range colours keep their hue (upstream #2262): after the tone map and in the output's gamut mapping, a colour whose brightest channel is above white has that channel limited to white with the darkest kept and the middle one in its place between them (`finish::hue_clip`), instead of moving toward its luminance (bright saturated reds went pink). It fades back to the V4 mapping as its brightest channel goes over white (fully at 0.5 EV over, `HUE_FADE_EV`) or as the colour's luminance nears white (from 35 %, `HUE_FADE_FROM`), so a blown sky still goes white and exposure ramps have no step; negative channels are lifted toward luminance after the limit (`finish::lift_negatives`). GPU `HUE_CLIP`. Renders with no colour above white are the same as V4's. Tuned in place on 2026-10-30 (review fix 5): the fade keyed mainly on luminance (brightest-channel fade over 2 EV), so dark-luminance hues (blue, violet, magenta) stayed purple up to two stops over while warm hues of the same brightest channel went white; the brightest-channel key now does most of the fading, over 0.5 EV, so every hue fades alike. It changes only photos on V5: the process is kept per photo, so photos on V4 keep V4's look until someone runs Update to Current Process. |
| **V11** (the latest) | Noise Reduction's Contrast works (gap 44; idea from upstream #1259): luminance noise reduction scales each pixel's change by `local::nr_contrast_keep`, all of it up to a knee of `local::NR_CONTRAST_KNEE` (0.1 stop) ÷ Contrast and none past twice that, a smooth step between, so a change larger than noise (detail, an edge) keeps its contrast as the slider rises. At Contrast 0 the render is V10's. V1–V10 store and import the slider but no stage reads it. |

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
