# Performance budgets (P6.1)

Measured 2026-10-11 on `integ/batch2` + P6.1 fixes. Machine: AMD Ryzen AI Max (Strix Halo, 32 threads, Radeon 8060S over Vulkan/RADV), Linux, btrfs on NVMe. Loaded runs shared with 4 build agents (load avg 30–90, ±50% wall noise); idle runs (`main` at `488ef9ac`, release, load < 1, median of 3) supersede them.
Test file: `corpus/raw/arw-sony-a7m3-compressed.arw` (6000×4000, 24 MP, `cargo xtask corpus --download`).

## Summary

Status: ✅ met · ❌ missed (owned) · ❌ᵘ missed (shared/upstream) · — no budget.

| Budget | Target | Measured (loaded) | Idle 2026-10-11 (median of 3) | Status (idle) |
|---|---|---|---|---|
| Slider update, draft preview, 24 MP | ≤ 16 ms | GPU 4.7–8.7 ms (exposure, highlights, clarity); CPU 34–47 ms; NR drag GPU 27 ms / CPU 297 ms | GPU 1.8–1.9 ms (highlights, clarity); CPU 6.3–7.1 ms; NR drag GPU 9.2 ms / CPU 22.8 ms | ✅ GPU, ✅ CPU, 🟡 CPU NR drag 15.7–16.0 ms after U3 fix (load ~25) |
| Loupe update (1920×1280) | ≤ 60 ms | GPU 8.6 ms; CPU 72 ms | exposure drag GPU 2.5 ms / CPU 16.4 ms; NR drag GPU 28.5 / CPU 54.7 ms; cold GPU 35 / CPU 69 ms | ✅ |
| 1:1 tile (1024², `Session::region_job`) | ≤ 100 ms | 530–1140 ms/window | probe artifact (see U1): first 528 ms, same 496 ms, pan 493 ms, exposure 486 ms, NR 497 ms; with source kept (app behavior): first 372–468 ms (decode), same 1.7 / 5.0 ms, pan 5.9 / 15.1 ms, exposure 1.3 / 6.0 ms, NR 12.9 / 18.5 ms (GPU / CPU) | ✅ (first tile pays decode) |
| Export 24 MP JPEG | ≤ 1 s | GPU render 865 ms + encode 386 ms = 1.25 s; CPU 2.8 s + 0.4 s | GPU render 361 ms + encode 68 ms = **0.43 s**; CPU 477 + 68 ms = 0.55 s; whole `chromaforge-cli render` 846 ms | ✅ |
| Import 1,000 raws + standard previews | < 2 min | import 16 s + previews 354 s = **370 s** | import ~4 s + previews 172 s = **176 s**; after U2 fix (load ~25, A/B): previews 239 s → **75 s**, total **78.5 s** | ✅ after U2 fix |
| Catalog at 1M photos | interactive | v3: open 20.7 s, filter ≤ 98 ms, 7.7 GB RSS; v4: open 13.2 s, filter ≤ 339 ms, 1.9 GB peak, first snapshot 44 s | v3: open 14.2 s, filter ≤ 75 ms, 7.7 GB; v4: open 1.4 s, filter ≤ 48 ms, 1.9 GB, first snapshot 10.3 s (9.8–19.5), snapshot after edits 338 ms | ✅ v4 (10 s snapshot off UI path); v3 open 14 s ❌ᵘ |
| Map, 50k geotagged photos | frame ≤ 16 ms | frame 6–15 ms, cached pins 4.0 ms → **0.8 µs**; zoom re-cluster 6–49 ms | frame 3.3–5.9 ms, cached pins 0.7 µs, zoom re-cluster 4.4–11.0 ms; Library grid 0.97 ms | ✅ |
| Print / Book page render (300 dpi, raws) | — | 1 photo 0.7–2.2 s, 4 photos 3.5 s → **0.6 s**, 20-photo contact sheet 8.1 s → **2.0–3.1 s** | 1 photo 0.65 s (150 dpi 0.19 s), 4 photos 0.52 s, 20-photo contact sheet 1.81 s | — |
| Publish 1,000 raws to Hard Drive (2048 px JPEG) | — | 512 s → **157 s** | **102.6 s** | — |

## How to reproduce

```sh
cargo xtask corpus --download                    # CC0 raws into corpus/
cargo xtask bench                                # all probes + budget table (see Budget gate)
CHROMAFORGE_PROFILE=1 cargo run --release -p lcc-cli -- render corpus/raw/arw-sony-a7m3-compressed.arw -o /tmp/o.jpg --size 2048
ONLY=source N=3 cargo run --release -p lcc-engine --example render_bench -- corpus/raw/arw-sony-a7m3-compressed.arw
cargo run --release -p lcc-engine --example perf_tile -- $PWD/corpus/raw/arw-sony-a7m3-compressed.arw   # 1:1 tile
cargo xtask bench-catalog --photos 100000,1000000 [--backend v4]
cargo xtask bench-keywords [--listed 2000] [--photos 20000]                                             # Keywording panel
cargo test --release -p lcc-ui-egui map_50k -- --ignored --nocapture                                   # Map, 50k pins
```

1,000 unique raws (reflink copies of 24 MP ARW with appended bytes for distinct hashes):
```sh
chromaforge-cli run --library L --import DIR library.buildPreviews size=standard wait=true
chromaforge-cli run --library L --script publish.jsonl   # publish.createService (dir, export {jpeg, longEdge 2048}), library.selectAll, publish.createCollection {addSelected}, publish.run {service}
chromaforge-cli run --library L --script pages.jsonl     # print.render / book.render with built-in templates at 300 dpi
```

## Budget gate (`cargo xtask bench --strict`)

Runs `PROBES` (`xtask/src/bench.rs`) with `CHROMAFORGE_PROBES=1` (release):

| Probe | What runs |
|---|---|
| `render` | `render_bench` (24 MP raw or procedural 24 MP): slider drags (draft), loupe drags @ 1920×1280, export |
| `grid` | `tests_grid::scale_*` (`lcc-ui-egui`): Library grid @ 100k photos, filter bar @ 68k |
| `tiff` | `tiff_zip::bench` (`lcc-codecs`): 24 MP 16-bit TIFF, none / ZIP / LZW |
| `keywords` | `probe_keyword_tree_cost` (`lcc-catalog`): keyword tree @ 58k photos, 2,000 keywords |
| `startup` | `startup_bench` (`lcc-ui-egui`): start-up to usable library @ 100k photos |
| `wheel` | `tests_viewperf::wheel_scroll_100k_frame` (`lcc-ui-egui`): grid wheel-scroll frame @ 100k |
| `export45` | `export45_bench` (`lcc-engine`): 45 MP raws to 2048 px and full-size JPEGs, CPU and GPU |

- Compares against machine-local `target/bench/baseline.json` (or prior run on same host; cross-host baselines never used) using CPU time when reported, else wall time.
- `--strict`: fails on enforced budget > `ceiling × (1 + threshold)` (default `--threshold 20%`, also noise allowance) or regression > 20%. Advisory budgets never fail until met and promoted.
- Adding probe/budget: `probe("name", &[cargo args…])` in `PROBES` (prints `label: N ms wall[, N ms cpu]`), `budget("name:label/cpu/wall", ms, "why")` or `advisory(…)` in `BUDGETS` (unit test verifies probe name exists).

First run (Windows, heavy concurrent build load, 2026-11-24, 24 MP ARW; wall ms):

| Budget | Ceiling | Measured | Gate |
|---|---|---|---|
| draft highlights / clarity drag, GPU | 16 | 3.9 / 4.1 | enforced |
| draft highlights / clarity drag, CPU | 16 | 78 / 51 | advisory |
| draft NR drag, GPU / CPU (4.5) | 16 | 11.3 (was 39.9, A/B loaded) / 519 | advisory |
| loupe 1920×1280 exposure drag, GPU / CPU | 60 | 13 / 127 | GPU enforced, CPU advisory |
| loupe 1920×1280 NR drag, GPU / CPU | 60 | 255 / 573 | advisory |
| grid 100k unchanged frame | 16 | 13.2 | enforced |
| grid wheel-scroll frame, filter bar hidden (4.8) | 16 | 17.5 | advisory |
| grid wheel-scroll frame median, 100k (`wheel` probe, 4.8; 2026-11-24) | 16 | 6.2 | enforced |
| grid 100k jump to 90k / filter change | 1500 / 1000 | 971 / 232 | enforced (guessed ceilings) |
| TIFF ZIP 24 MP 16-bit | 3000 | 960 | enforced (guessed ceiling) |
| keyword tree kept / rebuilt | 16 / 400 | 0.6 / 198 | enforced (rebuilt: guessed ceiling) |

```sh
cargo xtask bench --save-baseline            # on main: record this machine's baseline
cargo xtask bench --strict                   # on branch: budgets + regressions vs baseline
cargo xtask bench --only grid,keywords       # subset (updates only those rows with --save-baseline)
```

## Render (`cargo xtask bench`)

Loaded machine (best-of-3 warm; cold first run `decode full: 4206 ms`):
```
loupe 1920×1280 cold:                  cpu: 956.3 ms wall, 1011.5 ms cpu  |  gpu: 85.2 ms wall, 19.0 ms cpu
loupe draft 1152×768 cold:             cpu: 381.5 ms wall, 362.4 ms cpu   |  gpu: 43.4 ms wall, 14.8 ms cpu
loupe 1920×1280 exposure drag (warm):  cpu: 71.7 ms wall, 472.9 ms cpu    |  gpu: 8.6 ms wall, 4.7 ms cpu
loupe draft highlights drag (warm):    cpu: 34.4 ms wall, 175.4 ms cpu    |  gpu: 4.7 ms wall, 4.3 ms cpu
loupe draft clarity drag (warm):       cpu: 47.2 ms wall, 176.4 ms cpu    |  gpu: 8.7 ms wall, 3.7 ms cpu
loupe draft NR drag (warm):            cpu: 296.8 ms wall, 316.0 ms cpu   |  gpu: 26.7 ms wall, 8.5 ms cpu
loupe 1920×1280 NR drag (warm):        cpu: 358.4 ms wall, 861.2 ms cpu   |  gpu: 70.1 ms wall, 12.2 ms cpu
export render 6000×4000:               cpu: 2839.8 ms wall, 10338.1 ms cpu | gpu: 864.9 ms wall, 436.9 ms cpu
export JPEG encode:                    386.4 ms wall, 1177.7 ms cpu
```

Idle, 2026-10-11 (median of 3):
```
loupe 1920×1280 cold:                  cpu: 68.5 ms wall, 1469.6 ms cpu   |  gpu: 35.4 ms wall, 10.7 ms cpu
loupe draft 1152×768 cold:             cpu: 28.4 ms wall, 466.2 ms cpu    |  gpu: 13.4 ms wall, 6.7 ms cpu
loupe 1920×1280 exposure drag (warm):  cpu: 16.4 ms wall, 433.3 ms cpu    |  gpu: 2.5 ms wall, 1.6 ms cpu
loupe draft highlights drag (warm):    cpu: 6.3 ms wall, 138.6 ms cpu     |  gpu: 1.9 ms wall, 1.4 ms cpu
loupe draft clarity drag (warm):       cpu: 7.1 ms wall, 165.9 ms cpu     |  gpu: 1.8 ms wall, 1.4 ms cpu
loupe draft NR drag (warm):            cpu: 22.8 ms wall, 414.7 ms cpu    |  gpu: 9.2 ms wall, 3.2 ms cpu
loupe 1920×1280 NR drag (warm):        cpu: 54.7 ms wall, 1164.4 ms cpu   |  gpu: 28.5 ms wall, 4.9 ms cpu
finish 1920×1280 typical:              cpu: 17.2 ms wall, 476.7 ms cpu    |  gpu: 2.5 ms wall, 1.6 ms cpu
export render 6000×4000:               cpu: 476.8 ms wall, 11506.1 ms cpu |  gpu: 361.1 ms wall, 152.9 ms cpu
export JPEG encode:                    68.3 ms wall
```

- `CHROMAFORGE_PROFILE=1 chromaforge-cli render` (full size): develop 226 ms, highlights 43 ms, colour 135 ms, fit 18 ms; GPU sample 35 ms, wb/nr 89 ms, planes 38 ms, finish+readback 23 ms. Whole process: 846 ms full size, 216 ms @ 2048 px.
- Source stages (idle median of 3): raw decode 5.0 ms, normalize 8.0 ms, demosaic AHD 190 ms (5.0 s CPU), `load_bytes(2560)` 95 ms (1.9 s CPU), `load_bytes(full)` 436 ms (10.7 s CPU).
- Source stages (`ONLY=source`, best of 3, loaded):
```
raw decode:                 5.1 ms wall,   136.9 ms cpu
normalize:                  9.0 ms wall,   261.0 ms cpu
demosaic AHD:             193.5 ms wall,  4844.3 ms cpu
load_bytes(2560):          93.0 ms wall,  1855.4 ms cpu
load_bytes(full):         425.3 ms wall, 10448.3 ms cpu
```

## Export, 45 MP (`export45_bench`; #1377)

`cargo run --release -p lcc-engine --example export45_bench -- [--photos N] [--lanes N] [--sizes 2048,full] [--cpu-only] [--dir DIR | FILES…]`
- Exports JPEG quality 90, sRGB, parallel lanes (app's lane count unless `--lanes`), @ 2048 px and full size, CPU + GPU (each scenario in own process after 1 untimed warmup).
- Metrics: wall & CPU (`getrusage`), peak RSS (macOS/Linux), GPU busy % (`lcc_gpu::busy`, `queue.submit` to wgpu work-done callback; upper bound), stage breakdown (`lcc_pipeline::meter`, summed over lanes / photos): `export decode` (`file read`, `raw decode`, `raw defects`, `raw hot pixels`, `raw starting colour`, `raw binning`/`raw demosaic`, `raw finish`, `memory release`), `export waiting for the GPU`, `export render`, `export encode`. `MB peak` and `% busy` logged to `target/bench/history.jsonl` (not regression-compared).
- Default input: 6 synthetic 45 MP (8256×5504) lossless-JPEG Bayer DNGs in `target/bench/export45/`. Real raws (e.g. Nikon HE* JPEG XS): `cargo xtask bench --only export45 --export-dir DIR`.
- Baseline (2026-11-27, 4-core Linux cloud container, no GPU, 3 synthetic photos, 2 lanes): 2048 px: 1.24 s wall, 3.9 CPU-s, 677 MB peak (decode 1.1 s: raw decode 0.56 s, Remove Hot Pixels 0.13 s, Fix Hot/Dead 0.09 s, binning 0.05 s, finish 0.21 s; render 0.73 s). Full size: 9.7 s wall, 33 CPU-s, 5.1 GB peak (CPU render 10.0 s, demosaic 1.6 s).
- Step 2 (#1377, 2×2 raw binning when ≥ `1.15 ×` needed pixels via `EXPORT_BIN_MARGIN` + 1 Lanczos step): 3000 px: 3.61 s → 1.95 s wall, 12.0 → 6.2 CPU-s, 1.86 → 1.06 GB peak. 2048 px: 1.26 → 1.29 s wall, 3.97 → 3.97 CPU-s (finish 0.21 → 0.09 s, render 0.72 → 0.91 s), sharper. `cargo run --release -p lcc-engine --example bin_sharpness`: SSIM ≥ 0.998 vs full AHD (1024–3840 px); zone plate 0.96–0.998 vs 0.64–0.80 box-fit; crops in `target/bench/bin-sharpness/`.
- Step 3 (#1377, GPU Bayer AHD `lcc_gpu::demosaic`, `docs/gpu-pipeline.md`): bit-identical to CPU on lavapipe (`CHROMAFORGE_GPU_SOFTWARE=1`) across Bayer phases and strip seams; export uses it (`gpu` 17% busy on 2 full-size photos; lavapipe 2.84 s vs CPU 1.65 s — compare `CHROMAFORGE_GPU_DEMOSAIC=0` on real GPU).

## Start-up (`startup_bench`; plan 4.1, #979)

`cargo run --release -p lcc-ui-egui --example startup_bench -- [DIR] [PHOTOS]` (default 100k raws, 1/3 edited; headless):
- Outputs: `startup first frame`, `startup library ready` (advisory ≤ 3 s), `startup slowest frame`, `startup prep tick` (slowest of first 30 ticks).
- 2026-11-24 (Windows 11, shared, ±100% noise, 3 interleaved pairs @ 100k): prep tick 12–19 ms → **4 ms**; library ready 1.0–3.9 s → 1.0–8.2 s (noise; remaining long frame is UI-thread session open).
- Fixes: catalog change log names edited photos; full walk capped at 16,384 photos/tick; view signed in place; preview build covers stretch around photo; lens DB loaded on worker after open (activity row).

## CPU-only stages vs loupe budget (plan 4.6, 2026-11-24)

- Stages without WGSL kernel: 3D-LUT device soft proofs (GPU declines whole render via `lcc_gpu::handles`) and Fill / Generate / sourceless Remove spots (scene-linear stage falls back to CPU via `lin_needs_cpu`). Matrix soft proofs and Clone / Heal / sourced Remove / Even Out run on GPU.
- Probe: `cargo test -p lcc-pipeline --release cpu_only_stage_cost -- --ignored --nocapture` (1920×1280, median of 7, synthetic, loaded 16-core machine; quietest run quoted):
  - CPU render plain: 74 ms
  - `+ device proof (33³)`: +6 ms (+12 ms with both gamut warnings) — fits 60 ms idle loupe budget
  - `+ 1 Even Out (size 0.05)`: +12 ms render; spot stage 34 ms; size 0.20: 223 ms; 10× size 0.05: 325 ms
  - `+ 1 Fill (size 0.05 / 0.20)`: 84 / 334 ms first solve (`fills()` cached afterwards)
  - Dropped experiment: taller `box_v` bands (no clear gain over noise).
- **Even Out on GPU (2026-11-24):** `spot_prep` → GPU box-blur `gaussian` → `spot_apply` (`flat_gain`). `lin_needs_cpu` no longer triggers CPU fallback for Even Out. Accuracy (`spots_match`): within 1 LSB, mean 0.0001 across 4 cases. Probe (`cargo test -p lcc-gpu --release --test it even_out_render_time -- --ignored --nocapture`, 1920×1280, fastest of 7 under 10-lane load): no spots 1947→4017 ms (noise), 1 Even Out 0.05: 2361→937 ms, 1 Even Out 0.20: 2963→1507 ms, 10× 0.05: 3757→1982 ms.

## Catalog (`cargo xtask bench-catalog`)

| backend | photos | open | peak RSS | filter (worst) | first snapshot | snapshot after 1000 edits | import | disk |
|---|---|---|---|---|---|---|---|---|
| v3 (loaded) | 100000 | 2817 ms | 779 MB | 15 ms | 2233 ms | 1623 ms | 21696/s | 444 MB |
| v3 (loaded) | 1000000 | 20658 ms | 7744 MB | 98 ms | 8481 ms | 16615 ms | 49434/s | 4445 MB |
| v4 (loaded) | 1000000 | 13235 ms | 1903 MB | 339 ms | 43976 ms | 2832 ms | 58359/s | 2178 MB |
| v3 (idle) | 100000 | 1454 ms | 778 MB | 7 ms | 568 ms | 580 ms | 128692/s | 444 MB |
| v3 (idle) | 1000000 | 14181 ms | 7747 MB | 75 ms | 5754 ms | 5760 ms | 130304/s | 4445 MB |
| v4 (idle) | 1000000 | 1388 ms | 1926 MB | 48 ms | 10306 ms | 338 ms | 134064/s | 2178 MB |

v4 uses 1/4 memory and checkpoints 6× faster; first snapshot (44 s loaded / 10.3 s idle) and worst filter (339 ms loaded / 48 ms idle) are catalog follow-ups.

## Keywords (`cargo xtask bench-keywords`)

Library: 2,000 nested keywords (3 levels), 20,000 photos × 3 keywords each. Fix: `KeywordIndex` (`crates/catalog/src/keywords.rs`), built on first query and invalidated on keyword-modifying ops. Measured 2026-10-20 (release):
- Selection change (Suggestions): 116 ms → **0.07 ms**
- Keystroke (offers + new name): 198 ms → **0.06 ms**
- First ask after keyword edit (index rebuild): 214 ms → **23 ms**

## Map (50k geotagged photos, headless frame loop, 1400×900)

Fix: cached pin list stored in `Arc` (`crates/ui-egui/src/map/mod.rs`) instead of cloning 50k ids per frame.

| zoom | pins | drawn | cluster (zoom step) | cached pins before → after | frame |
|---|---|---|---|---|---|
| 3 | 42 | 42 | 6–24 ms | 17 µs → 0.8 µs | 6–20 ms |
| 5 | 440 | 352 | 6–27 ms | 165 µs → 1.2 µs | 5–19 ms |
| 8 | 22,821 | 385 | 14–64 ms | 1.5 ms → 0.8 µs | 8–21 ms |
| 12 | 50,000 | 4 | 18–73 ms | 4.0 ms → 0.8 µs | 9–24 ms |

Idle 2026-10-11 (median of 3): zoom 3 cluster 4.4 / frame 3.3 ms; zoom 5 4.8 / 3.6 ms; zoom 8 8.9 / 4.6 ms; zoom 12 11.0 / 5.9 ms; cached pins 0.7 µs; Library grid 0.97 ms/frame (1.2–3.2 ms under load).
Follow-up (`lcc-geo`): replace `BTreeMap` cell clustering on zoom step (~50 ms at 50k) with hash map + key sort or off-UI-thread clustering.

## Print / Book page render (raws, 300 dpi, built-in templates)

Fix: `creations::run_jobs` renders up to `render_width()` (`clamp(cores / 4, 1..=4)`) photos concurrently, ordered results.

| render | before (loaded) | after (loaded) | idle 2026-10-11 (median of 3) |
|---|---|---|---|
| print `1 Large, Letter` 150 dpi (1 photo) | 345 ms | 213–226 ms | 192 ms |
| print `1 Large, Letter` 300 dpi (1 photo) | 2178 ms | 733–750 ms | 649 ms (20 photos: 10.8 s = 0.54 s/page) |
| print `2×2 Cells, A4` 300 dpi (4 photos) | 3549 ms | 566–672 ms | 517 ms |
| print `4×5 Contact Sheet` 300 dpi (20 photos) | 8054 ms | 2023–3102 ms | 1814 ms |
| print `2×2 Cells, A4` → PDF (cached) | 545 ms | 408–1863 ms | 396 ms |
| book `Full Bleed Spread` 300 dpi (2 photos) | 802 ms | 865–1844 ms | 1364 ms |
| book `Two Up with Caption` 300 dpi (2 photos) | 413 ms | 415–480 ms | 354 ms |

## Publish 1,000 raws to Hard Drive (JPEG, long edge 2048)

Fix: `Plan::execute` (`crates/engine/src/cmd/publish.rs`) renders batches of `render_width()` concurrently, writes in order on worker; thread panics reported per photo; cancel checked per batch and upload.
- Loaded: 512 s → **157 s** (3.3×). Idle: **102.6 s** (102.1 / 102.6 / 103.3 s), ~0.1 s/photo.

## Upstream-PR / shared-code notes

- **U1 — 1:1 tiles (`Session::region_job`, `crates/engine/src/media.rs`, `crates/pipeline`):** Not a product bug (`examples/perf_tile.rs` omitted `Session::accept`, whereas `ui-egui/src/render.rs` accepts and reuses full-size source). With fix: 1.7 ms same, 5.9 ms pan, 1.3 ms exposure, 12.9 ms NR (GPU; CPU 5–18.5 ms); ~0.4 s decode on first tile only.
- **U2 — `library.buildPreviews` (`crates/engine/src/cmd/previews.rs`, `run_all`):** Fixed on `upstream/perf-previews` (G6): (a) `export_parallelism` lanes (2 for 1:1), (b) thumbnail derived from view's decoded source (1 decode instead of 2), (c) `HsvTable::apply` in `lcc-raw` skips sRGB round-trip for unit value scale and `fmodf` (2048 px render 16.4 → 15.1 G instructions single-thread). 1,000 ARWs A/B @ load ~25: previews 239.3 → **75.0 s** (CPU 34m06 → 26m59), full import+previews 243.5 → **78.5 s**; 100 ARWs 20.7 → **8.4 s**.
- **U3 — CPU draft NR drag:** Improved on `upstream/perf-nr-drag` (G6): plan caches linear key without NR; draft NR drags skip rebuilding wide spatial planes (base, clarity, dehaze, chromaticity), redoing only log luminance and texture band (full renders unaffected). A/B @ load ~25: 18.5–20.2 → **15.7–16.0 ms** wall (335 → 270 ms CPU; single-thread `prepare` 18.7 → 7 ms).
- **Task 4.5 — Draft Luminance NR drag (2026-11-24):** Draft with luminance NR runs colour NR first and caches `Plan::draft_col_key` (`local::denoise_lum_draft`); Luminance/Detail drag reruns luminance NR only. Full renders/exports keep original order and are bit-identical (`tests_draft_nr.rs`). Windows loaded median of 4: 63.8 → **33.4 ms** wall (single thread 280 → 200 ms).
- **U4 — Export 24 MP JPEG (1.25 s loaded; 0.43 s GPU / 0.55 s CPU idle):** Budget met; optional future optimization: overlap strip *n* JPEG encode with strip *n+1* render.
