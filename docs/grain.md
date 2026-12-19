# Film grain

Procedural per-pixel particle grain (`ctl:grain.*`, `crates/pipeline/src/grain.rs`, GPU port in `crates/gpu/src/wgsl/finish.wgsl`; CPU↔GPU equivalence ≤ 1 LSB in `crates/gpu/tests/it/equivalence.rs`). Ported from OneSlips' fork.

- **Process versions ([process-versions.md](process-versions.md)):** Particle grain applies to **V7+**; V1–V6 retain legacy value-noise (`finish::FinishParams::grain`). `develop.updateProcess` migrates in 1 undo step. `Size Variation`, `Clumping`, `Color`, `Response` apply to V7+ only; `Size`, `Roughness`, `Seed` apply to both.

## Mathematical Model

Based on Newson, Delon & Galerne (*Realistic Film Grain Rendering*, IPOL 2017), extended to clumps of irregular grains (clean-room implementation from paper).

- **Clumps & particles:** 1–11 grains per clump; clump centers follow a Poisson process on a fixed `2.5 × mean_radius` grid (seed- and cell-hashed, stable across sizes/sliders). Per grain:
  - **Size:** radius `exp(spread·z)`, `z ≈ N(0,1)` clamped to `±3` (Size Variation).
  - **Shape:** random-orientation ellipse, elongation ≤ 4:1 (area-preserving), radial lobe modulation `L·m·(0.6 cos(2θ − φ₂) + 0.4 cos(3θ − φ₃))` (Shape).
  - **Offset:** within `±0.8` to `±2` radii of clump center (Clumping).
  - **Optical density:** `0.25–1`.
- **Tone-dependent density:** Expected coverage `p = 0.2 + 0.6·(1 − l)^γ` (darker = denser); clump density satisfies `λ·E[∫a_clump] = −ln(1 − p)`.
- **Coverage & union:** Softened by edge width `s` combining film softness (`0.4` radii) and 1 output pixel; exact union `1 − T`, `T = Π(1 − aᵢ)`.
- **Development halo:** Active when `Roughness < 50` or `Size < 25`. Exhaustion ring from clump size `c` (`1 + 0.7·spread` radii) to `H = 3.2c` with integral `η` × clump grain integral: `k·W·(P(d²/R_out²) − P(d²/R_in²))`, `W = Σ oᵢ·rᵢ²`, `P(u) = (1 − u)²` for `u < 1` (`clump_halo`). Field: `1 − T − (1 − p)·(Hs − E[Hs])`.
- **Exact moments (`clump_moments`):** Mean `p`; variance `(1 − p)²·(exp(λ·E[∫a²]) − 1 + λ·(E[∫h²] − 2·E[∫a·h]))`, estimated from 512 sampled clumps (cached; Amount/Color/Response drags skip re-measurement).
- **Continuous fade-in:** Clumps enter in mark order and fade over 1 clump's mark span (no popping across pixels/sliders).
- **Tone normalization & Response:** Display-encoded per-channel offset `amp · w(l) · (p − field)` before profile LUT; `w(l)` divides by reference std dev (flat within 1% across 63–179/255) and scales by `exp(t·(l − ½))`, `t = ln(4) · Response/100` (±4× tilt at ±100).
- **Color:** `√(1 − c)·shared + √c·dye` (`0` = monochrome, `100` = independent RGB clouds, constant strength).

## Resolution Independence & Mapping

Geometry is in normalized uncropped long-edge fractions (`6000 px` 24 MP reference; `Amount 100` = `17` 8-bit levels at defaults `25/50`, `46` at `Size 0`, `12` at `Size 100`, linear in Amount):
- **Explicit particles:** used when 1-pixel softening ≤ `0.35` clump radii.
- **Correlated Gaussian noise (`noise_e`):** used from `0.8` clump radii (thumbnails, fit previews, `Size < 10` even at 24 MP); 4-neighbor correlation (`block_correlation`) preserves `−0.2` lag-1 correlation at `Size 0`. Cross-fades preserving variance between `0.35` and `0.8`.
- **Downscale calibration:** `0.44 → 0.5 px` pixel softness (`Clumping 0→100`) without halo; with halo, `ref_covariance` (128 clumps, lags ≤16) calibrates box-averaged variance for `6000/k` renders.
- **Tests:** `small_render_matches_a_downscaled_full_size_render`, `small_pipeline_render_matches_downscaled_full_render`, `downscale_report` (`--ignored --nocapture`; 1/2 to 1/8 sizes within ~10%).

### `GrainLook::new` (`S = Size`, `ρ = Roughness/100`, `d = ρ − ½`)

| Quantity | Formula | Size 0 / 25 / 100 (Roughness 50) |
|---|---|---|
| Mean radius (px @ 6000) | `(0.3 + 2.7·(S/100)^1.17) · (0.96 − 0.33ρ + 0.82ρ²)` | 0.30 / 0.83 / 3.0 |
| Shape (elongation, lobes) | `ρ` | — |
| Halo integral `η` | `(1 − 2ρ)⁺ + 1.1·((1 − S/25)⁺)²` | 1.1 / 0 / 0 |
| Halo radius `H` (clump sizes) | `3.2` | 3.2 |
| 8-bit levels @ Amount 100 | `exp(2.447 + 1.386·exp(−S/19.88)) · (1 − 0.084d + 1.6384d²)` | 46.2 / 17.1 / 11.7 |

## Lightroom Classic 15.1.1 (PV 15.4) Calibration

6000×4000 flat grey steps (`39, 63, 118, 179, 231` / 255; 900×3400 crops): std dev in 8-bit levels & half-autocorrelation lag (px).

| Amount / Size / Roughness | Lightroom Classic (sd @ 39·63·118·179·231; width) | Ours (CPU) | Before calibration |
|---|---|---|---|
| 25 / 25 / 50 | 4.29 · 4.29 · 4.29 · 4.29 · 4.29; 1.13 | 4.24 · 4.22 · 4.24 · 4.14 · 4.23; 1.24 | 1.78 · 2.24 · 2.83 · 2.52 · 1.43; 1.14 |
| 50 / 25 / 50 | 8.55 · 8.56 · 8.55 · 8.55 · 8.52; 1.13 | 8.65 · 8.65 · 8.60 · 8.59 · 8.58; 1.17 | 3.43 · 4.39 · 5.61 · 4.97 · 3.05; 1.16 |
| 100 / 25 / 50 | 16.81 · 17.03 · 17.01 · 17.01 · 15.71; 1.14 | 17.39 · 17.37 · 17.31 · 17.28 · 17.25; 1.13 | 6.79 · 8.81 · 11.19 · 10.06 · 6.02; 1.16 |
| 50 / 0 / 50 | 22.12 · 23.01 · 23.08 · 23.06 · 20.00; 0.43 | 22.41 · 23.29 · 23.30 · 23.32 · 20.21; 0.41 | 3.01 · 3.91 · 4.98 · 4.50 · 2.74; 1.02 |
| 50 / 100 / 50 | 5.82 · 5.84 · 5.83 · 5.85 · 5.83; 3.38 | 5.87 · 5.81 · 5.80 · 5.89 · 5.84; 3.45 | 4.61 · 5.91 · 7.52 · 6.73 · 3.82; 3.47 |
| 50 / 25 / 0 | 12.41 · 12.42 · 12.42 · 12.41 · 12.05; 0.86 | 12.60 · 12.58 · 12.53 · 12.51 · 12.44; 0.87 | 3.42 · 4.39 · 5.62 · 4.96 · 3.04; 1.20 |
| 50 / 25 / 100 | 11.68 · 11.68 · 11.68 · 11.68 · 11.42; 1.54 | 11.87 · 11.87 · 11.84 · 11.75 · 11.66; 1.48 | 3.43 · 4.40 · 5.60 · 4.97 · 3.04; 1.09 |

- **Autocorrelation lags 1, 2, 3 (mid grey):** `Size 0` LrC `−0.17, 0.02, 0.00` (ours `−0.22, 0.01, 0.00`); `Roughness 0` LrC `0.42, −0.15, −0.12` (ours `0.43, −0.12, −0.12`).
- **Box-downscaled 2× / 4× / 8× / 16× mid-grey std dev:**

| Amount / Size / Roughness | Lightroom Classic | Ours |
|---|---|---|
| 50 / 25 / 50 | 6.65 · 3.94 · 2.14 · 1.13 | 6.78 · 4.36 · 2.42 · 1.28 |
| 50 / 0 / 50 | 9.00 · 3.90 · 1.80 · 0.87 | 8.97 · 3.84 · 1.75 · 0.83 |
| 50 / 100 / 50 | 5.67 · 5.09 · 3.74 · 2.27 | 5.60 · 5.02 · 3.85 · 2.39 |
| 50 / 25 / 0 | 8.63 · 3.39 · 1.15 · 0.41 | 8.82 · 3.79 · 1.60 · 0.79 |
| 50 / 25 / 100 | 10.12 · 7.10 · 4.10 · 2.21 | 9.97 · 7.25 · 4.35 · 2.37 |

- **Known differences:** Within ~15% except `Roughness 0` (1.1–1.9× higher at 4–16 px); LrC drops off slightly at 231/255 for strong grain whereas ours stays flat. Non-6000 px exports and intermediate Size×Roughness unmeasured; `Size Variation`/`Clumping`/`Color`/`Response` have no LrC equivalent.
- **Tests:** `grain_matches_lightroom_classic_exports` (10% strength/width, 6% flatness 63–179, negative lobes); `lrc_fit_report` (`--ignored`).

## Controls

| Control | Range | Notes |
|---|---|---|
| `grain.amount` | 0–100 | Strength (`crs:GrainAmount`) |
| `grain.size` | 0–100 | Mean radius @ 6000 px, Roughness 50: 0.3 / 0.83 / 1.5 / 2.2 / 3 px (`crs:GrainSize`) |
| `grain.sizeVariation` | 0–100 | 0 = uniform; 100 = 0.35× to 2.9× (legacy load default: 40) |
| `grain.roughness` | 0–100 | 0 = fine/round/halo; 100 = 4:1 elongated/lobed (`crs:GrainFrequency`) |
| `grain.clumping` | 0–100 | 0 = single; 100 = avg 6, max 11 grains (legacy load default: 30) |
| `grain.color` | 0–100 | 0 = mono; 100 = per-channel dye clouds (legacy load default: 0) |
| `grain.response` | −100–100 | 0 = flat; ±100 = 4× stronger in shadows/highlights (legacy load default: 0) |
| `grain.seed` | 0–99,999 | Deterministic pattern hash (app-only; no Camera Raw equivalent) |

## Performance

- **GPU (2026-11-03, `CHROMAFORGE_PROFILE=1`, `gpu finish + readback`):**
  - 6000×4000: no grain `28 ms`, Amount 50 defaults `397 ms` (CPU `1312 ms`; full render ~460 ms < 1 s budget), Size 0 `165 ms`, Roughness 0 `619 ms`, Size 100 `323 ms`, Color 50 `1774 ms` (full ~1.8 s > budget).
  - 1900 px loupe: defaults `11 ms` (CPU `99 ms`; full ~33 ms < 60 ms budget), Size 0 `48 ms`, Roughness 0 `38 ms`, Size 100 `83 ms` (full ~105 ms > budget), Color 50 `34 ms`.
- **CPU (8-row band splatting, `band_matches_per_pixel`, 32 threads, 24 MP finish stage, ±10% shared machine):**

| Implementation (`765142bac`) | 0 (off) | 50 / 25 / 50 | 50 / 0 / 50 | 50 / 25 / 0 | 50 / 100 / 50 |
|---|---:|---:|---:|---:|---:|
| Before calibration | 0.12 s | 1.09 s | 1.25 s | 0.78 s | 0.59 s |
| Calibrated, per-grain halo | 0.13 s | 1.25 s | 7.72 s | 2.39 s | 0.70 s |
| Calibrated, per-clump halo + fine noise | 0.13 s | 1.15 s | 0.31 s | 1.49 s | 0.66 s |

- Moment + `ref_covariance` parameter precompute takes a few ms on 32 threads and is cached per setting.
