# Status

> **Last updated:** 2026-12-11 · **Change:** optional TensorRT runtime: Settings ▸ Performance selects/probes an externally installed TensorRT-enabled ONNX Runtime without bundling it; face-recognition ONNX models can opt into cached TensorRT with a checked Rust/wgpu fallback, TFLite detection/FaceMesh unchanged (#2031); `DeepImage::to_rgba8` parallelization; Settings ▸ External Editing (#1315); GPL-only core policy; checklist 91.9% of 637 rows (`cargo xtask parity`); `cargo xtask bench` baseline (4.4); 100k-grid wheel-scroll (4.8); draft NR drag (4.5); CPU-only stages (4.6)

Detailed phased plan: gitignored `plan/completion-plan-2026-11-21.md`.

## Milestone & Next Task

**Alpha → beta** (2026-11-21 plan):
- **Phase 0:** Triage/process drift — landing (`p0/triage-docs`)
- **Phase 1:** Lightroom migration & Auto Import — landed (#1320, #1321, #1325); leftovers in gap 41
- **Phase 2:** Never-crash hardening (fuzz, checked indexing, caps, SIL) — landed (#1328, #1331, #1334, #1337, #1339, #1340); model-reference job in progress
- **Phase 3 (current):** Camera colour, CR3 variants, lens data, per-model verification ([gaps.md](gaps.md): gap 1 B colour calibration, gap 2 CR3 variants, gap 10 B per-model verification)

Checklist breadth: **91.9%** of 637 in-scope rows (P0 98.0%, P1 95.6%, P2 84.1%). Estimated overall readiness: ~60% ([target-app-parity.md](target-app-parity.md)).

## Blockers & Policy

- **Hardware:** Tethering (gap 17: Canon/Nikon/Sony bodies); Android/peer sync (gap 31); physical HDR/VRR monitors (gap 27).
- **Data / licences:** Shippable AI weights (gaps 5, 11, 39); SAM 2.1 real-checkpoint verification (`LR-MASK-OBJECTS` 🟡); chart shots for camera profiles (gap 1).
- **Dependencies:** `rustls-webpki` 0.102.8 (`rustls-rustcrypto` in `lcc-net`) lacks stable 0.103 path; `windows` pinned at 0.62.2 ([ci.md](ci.md#dependency-updates)).
- **Local Windows tests:** Full `lcc-ui-egui --lib` crashes locally; filter with `--test-threads=1` and `WGPU_BACKEND=dx12`.
- **Upstream policy (since 2026-11-30):** Ideas-only; never take upstream code/PRs/commits/patches/merges. Core is `GPL-3.0-or-later`; adopted third-party code must be GPL-3.0-compatible (incl. Apache-2.0/MIT/BSD, notice kept; since 2026-12-11, #2043).

## Metrics

Same-machine before/after pairs only (`AGENTS.md`). Budgets: draft slider ≤ 16 ms, loupe (~2.5 MP) ≤ 60 ms, 24 MP JPEG export ≤ 1 s.

| Date | Benchmark | Machine | Before | After |
|---|---|---|---|---|
| 2026-12-18 | Peak memory of a slideshow export, a timelapse and a web gallery against the memory they were counted as holding (`tools/x5-exporters` in the lab repo; `app-cli run`, one process per case, `/usr/bin/time -l` maximum resident set size minus 426 MB for importing the files, `CHROMAFORGE_GPU=0`, six 45.7 MP Nikon Z 9 raws) | macOS arm64 (M4 Max, 16 cores) | counted for the frames and one render only: a 1,920 × 1,080 timelapse 222 MB against 695 MB, a gallery at 1,600 px 70 MB against 728 MB | counted with the source's own pixels (16 bytes a pixel for a render up to a preview, 36 beyond it) and a movie frame at 120 bytes a pixel: peak over the import is 0.33 to 0.99 of the count (timelapse 1,080p fit 0.79, 4K fill 0.99; slideshow JPEG 0.77, PDF 0.74, video 0.91, 4K video 0.45, 4K PDF 0.33; gallery 1,600 px 0.91, 4,096 px 0.95); one run each, run-to-run about 5 to 15%. The demo library's gallery peaks at 3.8 times its count: its RSS grows 30 MB with each image and is not released until the run ends (not explained; a second run in the process did not add to it) |
| 2026-12-18 | Peak memory of one print job against the memory it was counted as holding (`tools/x4-need` in the lab repo; one process per case, `/usr/bin/time -l` maximum resident set size, `CHROMAFORGE_GPU=0`, demo library, 40 in page at 300 dpi) | macOS arm64 (M4 Max, 16 cores) | 8-bit PDF of four 12,000 px photos: counted 2.6 GB, peak 14.1 GB (5.4x); one photo: counted 0.65 GB, peak 3.8 GB (5.8x); four 6,000 px: counted 0.65 GB, peak 5.0 GB; JPEG pages of four: counted 3.2 GB, peak 16.4 GB; 16-bit PDF of four: counted 9.5 GB, peak 13.8 GB (1.5x) | counted with one render in flight at 36 bytes a pixel (16 for 16-bit) and as many more as the grant has room for: peak is at or under the claim in 12 of 13 cases (ratio 0.55 to 1.02), always under the grant; on a 16 GiB machine the four-photo 8-bit PDF runs one render at a time (claim 7.8 GB, peak 6.3 GB) |
| 2026-12-18 | The same with real Nikon Z 9 raw files (45.7 MP; import alone peaks at 0.13 to 0.32 GB) | macOS arm64 (M4 Max, 16 cores) | with the demo-photo figure only: peak over the claim in 5 of 6 cases, up to 2.2x (four 6,000 px renders: claimed 5.8 GB, peak 13.1 GB; one 12,000 px: claimed 5.8 GB, peak 8.2 GB), the source decode being 40 to 51 bytes a pixel of the source for each render in flight | with the decode of the source counted for renders larger than a preview (56 bytes a pixel of it, at most 64 MP): peak 0.81 to 0.96 of the claim in all 5 cases that were admitted (up to 29.5 GB for four 12,000 px JPEG pages), and a 16 GiB machine now refuses the four-photo 12,000 px job (needs 11.4 GB; its width-1 peak would have been 9.7 GB) |
| 2026-12-17 | Linux memory-stall file (`some avg10`) in a 2 GiB cgroup v2 container, no swap, Docker Desktop VM (kernel 6.12.54); tools and raw logs in the lab repo `tools/x3-pressure` | Docker Desktop VM on macOS arm64 (M4 Max), not a desktop | — | clean cache filling the limit and 1.5 GiB held: 0.00; 1.5 GiB held plus a 1.5 GiB file read in a loop: over 10 after about 8 s, 15.3 at 20 s, 21.8 at 1.9 GiB held; memory held until the kernel killed the process: 0.00 to the kill; with 1 GiB swap allowed: 41 four seconds before the kill. Trust: own-cgroup file Trusted, system file Advisory |
| 2026-12-17 | macOS memory-pressure events (`tools/x1-pressure`), 16 GB M4 mini, macOS 26.7.1 | M4 mini | — | warn held by `memory_pressure`: listener told after 107 s (idle-process kills first), told it ended after 10 s; 4 GiB cache + 8 GiB render: never any event. Trust: Advisory |
| 2026-12-12 | Test suite, `cargo nextest run --workspace --profile ci`, 8 threads, 14,035 tests | CachyOS Linux x64 (Strix Halo 32T) | 6,297 test-s cold scene cache / 4,701 warm; `tests_camera_colour` pending-row 120.7 s, `tests_osd` command sweep 108 s | pending-row **1.0 s**, command sweep **82 s**; `lcc-ui-egui` 52% of the suite, `pixelshift_registered` (`lcc-merge`) 10% |
| 2026-12-04 | `DeepImage::to_rgba8` 24 MP (`to_rgba8_cost`, release, median of 5) | macOS arm64 (M4 Max), shared | 1-thread: f32 sRGB 263 ms, gamma 227 ms, Rec.709 261 ms, u16 10 ms | parallel rows: **26 / 20 / 22 / 1 ms** (identical bytes) |
| 2026-11-25 | Export screen preview (`snapshot --demo`, headless CPU, 24 MP, `CHROMAFORGE_PROFILE=1`) | CachyOS Linux x64 | no preview | `dialog.export` 25 ms; settle 325 ms (150 ms debounce); `lc-export-preview` render 46 ms @ 2048 px (cached source; noisy 2nd run 209 ms); HDR on SDR settle 44 ms |
| 2026-11-25 | 4.1 session open off UI thread (`startup_bench`, 100k, release, 3 interleaved, `CHROMAFORGE_PROFILE=1`) | Windows 11, ~10 parallel builds | slowest frame 4.30 / 3.92 / 3.31 s (catalog 2.9–3.7 s + view 0.2–3.5 s) | slowest frame **0.65 / 0.36 / 0.89 s**; open frame 0.34 s (catalog 0 ms on UI). Library ready 5.9–11.6 s (noise) |
| 2026-11-24 | 4.1 start-up (`startup_bench`, 100k, release, 3 interleaved) | Windows 11, shared (±100% noise) | prep tick 12.1 / 17.6 / 18.6 ms; ready 0.99–3.9 s; slowest 0.52–3.3 s | prep tick 22.9\* / **4.0 / 4.2 ms** (16,384 photo cap); ready 1.0–8.2 s; slowest 0.59–4.7 s (\*heavy load) |
| 2026-11-24 | 4.4 `cargo xtask bench --save-baseline` (a7m3 24 MP, grid 100k, TIFF ZIP, keywords) | Windows 11, loaded | — | GPU draft 3.9–4.1 ms, GPU loupe exp 13 ms, CPU draft NR 519 ms, grid 13.2 ms, TIFF ZIP 960 ms, kept keywords 0.6 ms ([perf.md](perf.md)) |
| 2026-11-24 | Grid wheel-scroll 100k, 1600×1000 (`wheel_scroll_100k_frame`, release, median/p95 of 120 frames, 3 runs) | Windows 11 x64, shared | 3.3–5.3 / 5.1–7.5 ms (grid panel 0.8–1.4 ms) | unchanged (prefetch-row shortcut 3.7–5.3 / 6.4–21 ms dropped) |
| 2026-11-24 | 4.5 draft Luminance NR drag, CPU (`ONLY=drag N=9 render_bench`, `CHROMAFORGE_GPU=0`, 1152×768, median of 4) | Windows 11, loaded | 63.8 ms wall (1T: 280 ms) | **33.4 ms** wall (1T: 200 ms) |
| 2026-11-25 | Glow stage (24 MP JPEG & 1600 px loupe, `CHROMAFORGE_PROFILE=1`, CPU finish; Glow 60 / Spread 45) | Linux CachyOS x64 | CPU finish no Glow 129.4 ms; GPU finish 21.7 ms | CPU finish w/ Glow 171 ms (bilinear) / 207 ms (Catmull-Rom); export 0.36 → 0.40 s; loupe finish 15.3 ms (CPU fallback) |
| 2026-11-24 | 4.6 CPU-only stages @ 1920×1280 (`cpu_only_stage_cost`, release) | Windows 16-core, loaded | plain CPU 74 ms | device proof +6–12 ms; Even Out spot 34 ms (0.05) / 223 ms (0.20) ([perf.md](perf.md)) |
| 2026-11-24 | HDR export 6000×4000 synthetic, Q90 (`encode_gain_map_file` / `encode_deep`, release, 2 rounds) | Linux x64, Strix Halo 32T | — | AVIF PQ 27.5/27.1 s (6.82 MB); JXL PQ 1.65/1.77 s (6.49 MB); JPEG gain map 125/149 ms (25.3 MB); AVIF gain map 10.1/10.9 s (9.82 MB); JXL gain map 0.62/0.74 s (5.59 MB) |
