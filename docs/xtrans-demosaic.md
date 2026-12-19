# X-Trans demosaic

Code: `crates/raw/src/demosaic/xtrans_ri.rs`, filters in `xtrans_taps.rs`. Tools: `crates/raw/examples/xtrans_truth.rs`, `crates/raw/examples/xtrans_bench/`.

## Algorithm (`Method::Ahd`, ≥24×24 any phase)

1. **Pre-balance**: multiply mosaic by as-shot multipliers (`demosaic::Options::balance`), divide back at end (reduces edge colour fringing).
2. **Initial green** at R/B sites: 4 directional linear interpolations (H, V, both diagonals) weighted by `1 / (ε + activity)²` (mean abs diff of same-colour pairs 1 step along direction in 5×5 window).
3. **Pixel classification** (72 classes): structure tensor of initial green (5×5 Gaussian, σ = 1.2) → 8 gradient angle bins × 3 relative strength bins (`√λ₁ / local mean`, 50/80% training quantiles) × 3 coherence bins (33/66% quantiles).
4. **Refined green** at R/B sites: 7×7 LMMSE linear filter per (8 pattern positions × 72 classes), constrained so green taps sum to 1 and R/B taps sum to 0 (exact flat colours). (16 R/B phases reduce to 8 under `(3, 3)` shift symmetry.)
5. **Red & blue (residual interpolation, Kiku et al. ICIP 2013)**: per-colour guided filter `C ≈ a·G + b` over samples in 7×7 window (ridge `λ = 10⁻⁵` toward `a = 1`, clamped `a ≥ 0`), window-averaged `a, b`; residual `C − (a·G + b)` interpolated by `1 / (d² (ε + |G(q) − G(p)|))`.

- **Tiling**: parallel 160 px tiles + 16 px halo, periodic same-phase border extension; bit-identical across tile boundaries. Native samples pass through unchanged.
- **Fallback (`Method::Ppg`)**: unbalanced directional colour-difference (~3× faster, lower quality); used for <24×24 or non-X-Trans 6×6 patterns.

## Ground truth & filter training

- `xtrans_truth` bins pattern-aligned 3×3 blocks (common centroid, clipping checked, as-shot WB, normalized exposure) into 1/3-res zero-interpolation truth from 38 CC0 Fujifilm scenes (~25 bodies, X-Trans I–V; `cargo xtask corpus --download` / `RAW_SAMPLES` in `xtask/src/main.rs`).
- `xtrans_bench`: 25 train / 13 held-out `TEST_REAL` scenes + `scikit-image` + 4 synthetic stress patterns, 3 illuminants × 3 noise levels:
```sh
cargo run --release -p lcc-raw --example xtrans_truth -- corpus/raw <truth dir>
XB_AUG=8 XB_WRITE=crates/raw/src/demosaic/xtrans_taps.rs XB_ONLY=proto,lib \
  cargo run --release -p lcc-raw --example xtrans_bench -- <scene dir> <truth dir>
```

## Benchmarks (CPSNR dB ↑ / sRGB chroma RMSE ↓, mean of 3 illuminants)

| Method | real clean | real ISO 6400 | photo clean | synthetic clean |
|---|---:|---:|---:|---:|
| bilinear | 33.93 / 6.57 | 29.43 / 11.21 | 33.33 / 7.95 | 25.49 / 40.1 |
| previous (directional) | 34.15 / 6.58 | 27.54 / 11.30 | 32.55 / 8.39 | 23.94 / 38.7 |
| **current** | **38.94 / 3.99** | **29.59 / 6.84** | **38.13 / 4.40** | **28.55 / 22.9** |

- 40 MP RAF (7728×5152, 20 threads, `xtrans_raf_bench`): bilinear 45 ms, directional 190 ms, current 550 ms (2.6 s single-threaded).

## Rejected experiments & open work

- **Rejected**: post-demosaic 3×3 chroma median (no gain over RI), iterative green colour-diff refinement (−1–2 dB on photos), 2nd learned R/B filter (loses to nonlinear RI), 16 angle bins / 9×9 filters (no gain), 3×3 green first pass (−0.14 dB real / −1.1 dB synthetic), noisy training (no change), 5×5 RI window (10% faster, −0.08 dB + high-ISO chroma noise).
- **Open**: comparison against Lightroom X-Trans rendering; faster 1:1 preview path.
