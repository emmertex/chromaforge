# Colour noise reduction: the joint filter

Used from process V8 ([`process-versions.md`](process-versions.md)); V1–V7 retain blurred chromaticity + speckle median. Adapted from upstream #1348 (upstream V6).
- **CPU:** `crates/pipeline/src/nrc_joint.rs`
- **GPU:** `crates/gpu/src/wgsl/nrcj.wgsl` (processed in row bands with halo)

## Method

- **Colour space:** Filters signed, linear `R-Y` and `B-Y` and restores original Rec.2020 luminance per pixel. No channel clipping, root transform, or Jensen correction.
- **Noise model (`lcc_pipeline::colour_noise`):** Estimated from median squared high-pass residuals at spacings 1, 2, and 4 (captures demosaic correlation). Fits equal-count luminance bands with nonnegative coefficients, rejects texture outliers, and does not extrapolate past supported bands.
  - Frames > 12×12 tiles of 128 px measure on `nrc_joint::tiles` (resampled, tone-mapped, white-balanced, luma-denoised; no retouch/defringe). Smaller frames rendered whole measure on themselves; windows measure on the whole frame (`joint_colour_nr_measures_the_noise_of_the_whole_frame`). Cached before NR so colour slider drags do not re-measure. Falls back to measuring held pixels when a source plug-in filter is active.
- **Speck brake (pre-guide):** Pixels whose chroma differs from the distance-2 8-neighbour median above threshold (noise variances), with small luminance step and chroma shift not reaching the 5×5 16-pixel border at two places, move toward that median (Color 25: threshold 64, ≤ 50% move; Color 100: threshold 25, 100% move). Luminance never changes (stars keep brightness and colour).
- **Sensor noise (process V14, `lcc_pipeline::sensor_noise`):** For a raw whose decode measured the sensor noise on its mosaic (`SourceInfo::sensor_noise`: `estimate_noise_by` on the repaired Bayer mosaic, stored once per file as `Photo.sensor_noise`, catalog format 30), the model is that noise carried exactly through the development (a demosaic's response to noise measured once per white balance on a flat synthetic mosaic, or k × k binning), the colour model and white balance, and every resampling (the decode's fit and orientation, the frame's orientation, prefilter and bilinear sample: `Frame::noise_steps`) to the whole output frame, instead of measured on the render, where foliage texture counted as noise (25–35× the sensor's at a 2048 px export of a 45 MP photo). Neutral-axis approximation: a pixel's noise is that of a grey of its luminance. Not carried (documented limits): DNG and camera-look hue/saturation tables, the lens's vignetting gain, the luminance NR before the colour NR. Kept measured: non-Bayer mosaics, linear RGB files (merges: V16, below), rendered files, reduced decodes, opcode lists on raw values, a mix with AI Denoise, the camera's local tone map, Source plug-in filters, smart previews without the stored field. From V14 the speck brake fades out past 16 times its threshold (to none at 32): a colour that far beyond the sensor's noise is a thing in the picture, not a speck (`nrc_joint::speck_brake_for`, GPU P[15]).
- **Merges (process V16, `sensor_noise::LinearNoise`):** A merge stored as linear RGB has no mosaic to measure. The decode measures its own full-size samples (before any lens correction, whatever size is developed): a second difference on samples 2 px apart, the quietest 5 % of 12 px blocks in each of up to 10 brightness groups, a line in the signal (per colour for a pixel shift; green's for all three in a demosaiced merge, where red's and blue's fine noise is mostly that of the green samples, so a line in their own signal bends with the scene's colours); blocks with a clipped sample, or with most of a colour stored as 0 (empty canvas), are left out. The response of the merge's structure turns that into a level per sensor sample: independent samples (pixel shift, NEFX; also binned by any factor), or the AHD response through a Lanczos-3 sample at an evenly spread phase (HDR, panorama). Next-neighbour differences would read 1.4× the mean noise in a frame that was not resampled (an HDR's reference) and half of it at half-pixel positions; at 2 px the resampler's position changes the reading by under 2 % (computed from its weights: `the_operator_reads_a_resampled_frame_as_one_that_was_not`), so no correction and no record of what was resampled is needed. Which merge a file is comes from the file alone (`lcc_raw::linear_source`): its marker ([merge.md](merge.md)), else float samples = HDR, integer samples with lens corrections or a turned IFD 0 orientation = focus stack. **Limits:** an old upright focus stack with neither is taken for a panorama; an HDR's noise is not one line in the signal, so areas only the shortest exposure recorded have more noise than the model says. ~20–30 ms per decode, not stored.
- **Guide & diffusion:** Lightly denoised directional guide (averages along smoother axis at directional edges to preserve thin isoluminant lines). Conservative symmetric chroma exchanges across increasing scales with identical neighbour weights, expected noise subtracted from guide distances, and long-tap edge checks. Preserves full-res channel sums incl. borders (not arbitrary subcrops).
- **Controls (`local::nrc_params`):** Clamped; NaN → 0. Color ramps radius and blend from 0 to default 25; Color Detail sets edge tolerance; Smoothness scales radius (coarse reach `3 · (2 + 10 · Color) · (1 + Smoothness)` px at full size, scaled to output).
- **Windows & cache:** Windowed renders request `joint_nr_reach` surrounding pixels and crop (`a_deep_window_with_colour_noise_reduction_matches_the_whole_render`). Stage cache keys by active colour filter (`a_process_change_does_not_reuse_the_other_colour_filter`). Draft renders run the full V8 filter. The GPU keeps each frame's model under the frame and the model's own key (`Plan::noise_key`), so two processes of one frame never share a model.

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
