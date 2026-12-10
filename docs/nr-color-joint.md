# Colour noise reduction: the joint filter

Used from process V8 ([`process-versions.md`](process-versions.md)); V1–V7 retain blurred chromaticity + speckle median. Adapted from upstream #1348 (upstream V6).
- **CPU:** `crates/pipeline/src/nrc_joint.rs`
- **GPU:** `crates/gpu/src/wgsl/nrcj.wgsl` (processed in row bands with halo)

## Method

- **Colour space:** Filters signed, linear `R-Y` and `B-Y` and restores original Rec.2020 luminance per pixel. No channel clipping, root transform, or Jensen correction.
- **Noise model (`lcc_pipeline::colour_noise`):** Estimated from median squared high-pass residuals at spacings 1, 2, and 4 (captures demosaic correlation). Fits equal-count luminance bands with nonnegative coefficients, rejects texture outliers, and does not extrapolate past supported bands.
  - Frames > 12×12 tiles of 128 px measure on `nrc_joint::tiles` (resampled, tone-mapped, white-balanced, luma-denoised; no retouch/defringe). Smaller frames rendered whole measure on themselves; windows measure on the whole frame (`joint_colour_nr_measures_the_noise_of_the_whole_frame`). Cached before NR so colour slider drags do not re-measure. Falls back to measuring held pixels when a source plug-in filter is active.
- **Speck brake (pre-guide):** Pixels whose chroma differs from the distance-2 8-neighbour median above threshold (noise variances), with small luminance step and chroma shift not reaching the 5×5 16-pixel border at two places, move toward that median (Color 25: threshold 64, ≤ 50% move; Color 100: threshold 25, 100% move). Luminance never changes (stars keep brightness and colour).
- **Guide & diffusion:** Lightly denoised directional guide (averages along smoother axis at directional edges to preserve thin isoluminant lines). Conservative symmetric chroma exchanges across increasing scales with identical neighbour weights, expected noise subtracted from guide distances, and long-tap edge checks. Preserves full-res channel sums incl. borders (not arbitrary subcrops).
- **Controls (`local::nrc_params`):** Clamped; NaN → 0. Color ramps radius and blend from 0 to default 25; Color Detail sets edge tolerance; Smoothness scales radius (coarse reach `3 · (2 + 10 · Color) · (1 + Smoothness)` px at full size, scaled to output).
- **Windows & cache:** Windowed renders request `joint_nr_reach` surrounding pixels and crop (`a_deep_window_with_colour_noise_reduction_matches_the_whole_render`). Stage cache keys by active colour filter (`a_process_change_does_not_reuse_the_other_colour_filter`). Draft renders run the full V8 filter.

## GPU bands

- Horizontal band halo: `2 · Σ delta + max delta + 10` rows.
- Memory budget: `50%` of GPU VRAM (`lcc_gpumem`, `Gpu::vram`; 2 GB default if unreported) minus renderer buffers and 384 MB per in-flight render; override via `CHROMAFORGE_NR_GPU_BAND_MB`.
- Falls back to CPU when not even a small band fits (`joint_colour_nr_bands_match_one_piece_and_the_cpu`).

## Checks

```sh
cargo test --release -p lcc-pipeline --lib nrc_joint
cargo test --release -p lcc-pipeline --lib probe_nrc -- --ignored --nocapture
cargo test --release -p lcc-gpu --test it equivalence
CHROMAFORGE_GPU=0 chromaforge-cli render INPUT.ARW -o OUTPUT.png --set detail.nrColor=100
```

- `CHROMAFORGE_PROFILE=1` logs step timings, GPU band budget, and fitted `Y`/`R-Y`/`B-Y` model.
- Regressions: `joint_colour_nr_survives_hostile_input`, `colour_nr_follows_the_process`; `nrc_joint_reference.rs` provides a bit-exact reference for optimizations.
