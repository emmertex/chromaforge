# Photo Merge (HDR, Panorama, HDR Panorama, Focus Stack)

Algorithms in `crates/merge` (L3, clean-room from published papers cited in module docs); orchestration in `crates/engine/src/merge.rs`.

## Entry points

- **UI:** *Photo Merge ▸ HDR…* (`Ctrl+H`), *Panorama…* (`Ctrl+M`), *HDR Panorama…*, *Focus Stack…*, *HDR for Each Bracket Set* (uses last HDR options per stack, then per bracket: `< 1 s` after shutter, `≥ 0.5 EV` step; single-exposure bursts skipped). Dialog previews at ≤ 1024 px reusing `Session` `FrameCache` (≤ 512 MB, keyed by file/size/mtime); click-to-zoom & pan persist across option changes. Full merge runs in activity stack (cancellable) and imports `<name>-HDR.dng`, `-Pano.dng`, `-HDR-Pano.dng`, or `-Focus.dng` beside first photo.
- **Commands:**
  - `merge.hdr {ids?, align=true, deghost=none|low|medium|high, autoSettings=true, stack=false, preview=false, showOverlay=false, previewPath?}`
  - `merge.panorama {ids?, projection=auto|spherical|cylindrical|perspective, boundaryWarp=0..100, autoCrop=false, fillEdges=false, autoSettings=true, maxMegapixels (default native), preview, previewPath?}`
  - `merge.hdrPanorama {ids?, bracket=0 (EXIF), …both}`
  - `merge.hdrBatch {ids?, align, deghost, autoSettings, stack}` → `{merged: [{id, path, …}], failed: [{photos, error}]}`
  - `merge.focusStack {ids?, align=true, autoSettings=true, stack=false, preview=false, previewPath?}`
- **CLI:** `chromaforge-cli merge hdr|panorama|hdr-panorama|hdr-batch|focus [options] FILES…`; `chromaforge-cli synth-merge hdr|panorama|focus -o DIR`.

## Algorithms

- **HDR (`hdr.rs`, `refine.rs`, `flow.rs`):**
  - Sorted by EXIF exposure (or median luminance; ties by content); middle frame = reference.
  - Alignment: ≤ 1200 px exposure-normalized luminance features → RANSAC translation/similarity/homography (simplest explaining ≥ 97% matches) → full-size 48 px patch NCC (~24 cells/long edge, unclipped pixels, sub-pixel peak, refit at 0.75 px; unaligned clipped frames recovered within ±16 px) → local tile flow (~96 tiles/long edge, ±5 px, outlier-filtered, smoothed).
  - Resampling: Single Lanczos-3 warp clamped to 4×4 neighbourhood (`lcc_raster::sample`). Well-exposed reference detail (`< σ = 2 px` luma) blended directly, fading near clip/shadows.
  - Radiance: Measured exposure ratios (EXIF fallback); linear weighted mean with `k · (1 − smoothstep(0.8·clip, 0.96·clip, max channel within 1 px))`. Moving clipped highlights preserved (darker moved objects dropped). Deghost: ≤ 2048 px per-pixel consistency vs reference (down to 0.1% clip), dilated/feathered.
  - Output: 16-bit float DNG carrying reference `OpcodeList3` (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`, `Opcode::cropped`) if orientations match.
- **Panorama (`pano/`, `vignette.rs`, `compensate_exposure`, `level.rs`):**
  - Used photos must share their colour kind (raw camera colour of one model, or linear colour of one set of primaries), have every opcode read and be within 60 EV of each other. A photo with the zenith or nadir inside it makes the projection spherical and extends the canvas to the pole.
  - MOPS features, pairwise RANSAC + Brown & Lowe verification, focal from homographies/EXIF 35 mm, MST rotation chain, LM bundle adjustment (rotations + focals), straightening.
  - Projections: `spherical`, `cylindrical`, `perspective`; `auto` = perspective `< 110°` FOV, cylindrical `< 90°` vertical FOV, else spherical.
  - Exposure/seam leveling: EXIF → shared residual vignetting `ln V = c₁r² + c₂r⁴ + c₃r⁶` (d'Angelo 2007; rejected if factor > 1.6) → 8-bin overlap LS gain + flare offset (camera-white subtracted, ≤ 0.5 px) → ≤ 384-cell Laplace membrane seam leveling (Levin et al. 2004, low frequencies) → centre-weighted log-space Laplacian multi-band blend. (`CHROMAFORGE_PROFILE=1` logs overlap levels.)
  - Post: Separable edge Boundary Warp, largest-inscribed-rect Auto Crop (stored in develop crop; none with Fill Edges), push–pull diffusion Fill Edges. Output: 16-bit int DNG (16-bit float for HDR panorama).
- **Focus Stack (`focus.rs`):**
  - Capture-time/filename order; two-pass streaming (1 full-size frame in memory at a time).
  - Pass 1 (≤ 1200 px, mosaic-binned raws): neighbour-to-neighbour similarity alignment (3-frame bridge on failure; unchained frames reported in `skipped`), most-magnified frame = reference; brightness from unclipped luma-thumbnail sums (steps `< 0.05 EV` snapped to 0; EXIF fallback).
  - Pass 2 (outward from reference): each frame placed by its step from its refined neighbour, the step refined by `refine.rs` similarity (±8 px, 96 cells along the long edge; kept as it is when too few patches match or a corner would move > 0.7 px of the small version, 4.8 px at 45 MP: a swaying subject would turn the whole photo; smaller sways get through), Lanczos-3 warp, square-root Laplacian pyramid fusion weighted by `1` (`e ≤ 2ε`) else `(1 + e/ε − 2)¹⁶` over `σ = 3` level-px Gaussian luma energy (`ε` = 10th percentile of first frame). Output: 16-bit int DNG with reference colour/metadata/lens corrections.
- **DNG output (`output.rs`):** LinearRaw, 3 samples, Deflate tiles, scaled `< 1.0` with `BaselineExposure`; preserves raw camera tags or writes `ColorMatrix1`/`ForwardMatrix1`.
  - **Marker:** each result says what it is in its XMP (`lcc_raw::linear_source::MergeMarker`, namespace `…/ns/photomerge/1.0/`, prefix `lcmg`): `Version`, `Result` (`hdr`, `hdrPanorama`, `panorama`, `focusStack`), `Sources` (`bayer` when every photo was a Bayer raw merged at full size, else `other`), `Scale` (result pixels per source pixel). Process V16's colour NR reads it ([nr-color-joint.md](nr-color-joint.md)). Files without it are told apart by what each merge stores; a marker of an unknown version or value leaves the source unknown.

## Benchmarks & memory (`cargo test -p lcc-merge`)

- **HDR:** 3 ±2 EV noisy handheld brackets: align `< 0.3 px`, exp `< 0.02 EV`, radiance med log err `< 0.03` (bias `< 0.01`), highlights `< 0.05`, High deghost err `< 0.06` (vs 0.2–2.0); `tests/sharpness.rs` (3 × 3000×2000): 0.014/0.11 px corner err, 98.8% detail kept (was 86%); 33 MP Sony handheld (`examples/real_bracket.rs`): 0.20 px local / 0.13 px frame; 67 MP A7R VI: ~1% frame agreement 3–90% clip, EXIF within 0.03 EV.
- **Panorama:** 5 views / 182° / 1.3× drift: rot `< 0.1°`, focal `< 1%`, BA RMS ≈ 0.35 px, med log err `< 0.02`.
- **Focus Stack:** 6 × 640×420 (`σ ≤ 10 px`, 0.6% breathing): 0.4–1.35 px corner err, worst tenth 0.057 vs 0.103 best single frame, 0.36× noise (8 frames); `tests/focus_sharpness.rs` (9 × 3200×2000): 0.03 px err, 98.3/98.5/99% texture; disc-edge test: 0.0025 √-err, 88% edge texture; 88-frame A7R VI crop: bg noise 0.39/0.33/0.56 vs 1.7/1.3/2.6 single, 95–100% texture; 175-frame 67 MP full-res: 6m58s wall / 1388s CPU (4 CPUs, 5.0 GB peak with #1320/#1731; 15m38s / 2468s before), timed before the 96-cell grid.
- **Memory optimizations:**
  - Previews bin from mosaic (`RawImage::develop_binned`, `Opcode::binned` for `OpcodeList3` gain maps/warps: 48 MP DJI DNG 1.7 GB / 2 s → 0.35 GB / 0.3 s); ≤ 4 concurrent preview decodes. 12 DJI DNGs HDR pano: 1.9 s / 1.9 GB preview, 27 s / 18.5 GB full 97 MP.
  - HDR input frames + saturation maps stored as `f16` ([`half.rs`](../crates/merge/src/half.rs), 8 vs 16 B/px: 5 × 48 MP peak 5.1 → 3.6 GB, radiance delta `2·10⁻⁵`; merged radiance stays `f32`).
  - JPEG/PNG/int-TIFF brackets with `≥ 0.5 EV` EXIF spread linearize via Debevec & Malik 1997 response recovery ([`response.rs`](../crates/merge/src/response.rs)).

## Limits & Pixel Shift

- **Limits:** Pano assumes rectilinear lenses (no 360° wrap); it applies each photo's DNG lens corrections before stitching (`Frame::apply_lens`), then models no distortion of its own; HDR with mixed orientations drops lens corrections. AI Denoise unsupported on merged LinearRaw DNGs. Boundary Warp is separable; Fill Edges is diffusion. Pre-decode memory check budgets `75% RAM - app cache` (8 GiB fallback), refusing oversized sets (`12×` input-area cap for perspective pano; ~25 B/px multiband blend; `maxMegapixels` default 40). HDR peak ~0.86 GB per 67 MP f32 frame + ~1.2 GB (measured: 3.8/4.7/5.5 GB for 3/4/5 frames). Browser build has no merge file access. Focus stack: similarity only, identical frame dimensions required, no depth-map/retouch/halo UI.
- **Pixel Shift:** *Photo ▸ Photo Merge ▸ Pixel Shift* (`merge.pixelShift`, `chromaforge-cli merge pixel-shift [--plain]`, `method=registered|plain`) outputs stacked `<name>-PixelShift.dng`; `merge.deleteSources` deletes frames past frame 01. See [`pixel-shift.md`](pixel-shift.md).
