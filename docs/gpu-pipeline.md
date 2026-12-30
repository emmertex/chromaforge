# GPU develop pipeline (M5.2)

CPU (`crates/pipeline`) is the reference oracle. `lcc-gpu` (`crates/gpu`, L3) runs the same stages via pure-Rust `wgpu`/WGSL compute shaders (Metal, Vulkan, DX12; no GL backend compiled).

- **Fast guided filter:** CPU memory reduction documented in [guided-filter-memory.md](guided-filter-memory.md); GPU keeps full coefficient buffers.
- **Warped geometry coverage bit mask (`Warp::block_coverage`):** Evaluates boundary on CPU in `f64` (1 bit/output px, rows padded to 32 bits) to avoid GPU `f32` edge-rounding artifacts. Generic `lcc_geom::Real` formulas run with outward-rounded `Interval`s per 32×16 block; interior/exterior blocks fill immediately, only boundary/undecided blocks run per-pixel `Warp::covers`. At 6000×4000 (lens warp + perspective): `~2.7 ms` (32t) / `~24.5 ms` (1t) vs. `~30 ms` / `~580 ms`; cached with geometry stage.

## Backends, Env Vars & Troubleshooting

To prevent native crashes in unused drivers (e.g., Windows 11 Intel UHD 630 `igvk64.dll` access violation during Vulkan enumeration, #136), `lcc_gpu::backend` and `window_wgpu_options` (`apps/app/src/main.rs`) restrict wgpu instance backends:

| Platform | Default backends (window & compute) |
|---|---|
| Windows | Vulkan, fallback DX12 (probed individually; FXC cold compile ~31 s on DX12, #934). Compute follows window backend, else first hardware GPU |
| macOS | Metal |
| Linux / BSD | Vulkan (window list includes GL for eframe default; no GL compiled) |

### A Start That Shows No Window
The log file gets a `start-up: <step>: started` line before each window renderer probe (Windows), each listing of graphics cards for editing at start-up, and each main-thread step up to the first frame on screen, then a second line when it ends. A step with no second line is where the start stopped. Steps run on several threads, so look for every unfinished one, not only the last line (`lcc_gpu::steps`). A window that is minimised or hidden draws no frame, so its first-frame steps stay open until it is shown.

### Env Overrides (Read at Launch)
- `CHROMAFORGE_GPU_BACKEND=dx12 | vulkan | metal | gl | auto | off` (or comma list): overrides window + compute (`off` disables compute GPU only; unknown/uncompiled backends like `gl` warn and skip). Falls back to `WGPU_BACKEND`.
- `CHROMAFORGE_GPU=0`: disables GPU rendering, AI Denoise, face GPU models, and SAM 3 Metal (window unaffected).
- `CHROMAFORGE_GPU_ADAPTER=<substring>` (case-insensitive, e.g., `4070`, `radeon`): picks first matching hardware GPU (`backend::pick_adapter`); ignores software adapters (WARP, llvmpipe). Window stays on display GPU. Logs `gpu: GPU_ADAPTER=…`.
- `CHROMAFORGE_GPU_INIT_TIMEOUT=<sec>` (`1–3600`, default `30`): per-kernel progress timeout for compute device init (`10×` total cap).
- `CHROMAFORGE_GPU_DEMOSAIC=0`: forces CPU demosaic.
- `CHROMAFORGE_GPU_LIMITS=webgpu | downlevel | <n>`: caps storage bindings / max buffer (`128/256 MiB` for `webgpu`/`downlevel`, or `n / 2n MiB`).
- `CHROMAFORGE_GPU_WINDOW=0 | 1`: disable/force sharing window wgpu device with compute renderer.
- `CHROMAFORGE_PROFILE=1`: prints per-stage GPU timings (forces sync wait per stage).
- `CHROMAFORGE_FPS=1`: enables Frame Rate HUD (`view.frameRate`, logs `fps-hud:` every 1 s).
- `CHROMAFORGE_PRESENT=fifo | mailbox`: overrides window present mode (default FIFO, except Mailbox on Wayland + NVIDIA HDR when offered, #633).

### DX12 Shader Compiler (`lcc_gpu::backend::backend_options`, #471)
- Uses Windows FXC (`d3dcompiler_47.dll`) by default instead of `Auto` (avoids loading stale system `dxcompiler.dll` without `dxil.dll` → unsigned DXIL → `Parent device is lost`).
- `WGPU_DX12_COMPILER=dxc | auto | fxc` overrides (`dxc` requires `dxcompiler.dll` + `dxil.dll` ≥ 1.8.2502 beside `chromaforge.exe`; ~7.5 s vs ~9 s for GPU test suite on RTX 4080).
- **FXC workarounds:**
  - `nn_conv.wgsl` (and transposed conv) stride storage writes by `1 + zero` (uniform) to prevent FXC from merging stores into broken 16-byte stores (observed on NVIDIA GTX 1070 DX12; tests: `nn::tests::a_layer_stores_every_pixels_channels_where_the_next_reads_them`, `a_transposed_convolution_stores_every_pixels_channels_where_the_next_reads_them`).
  - `wgsl/bm3d_*.wgsl` use module-scope `var<private>` arrays (`bm3d_transform.wgsl`) and `array<f32, 4>` accumulators to avoid FXC `X3550`/`X3511` loop-unroll failures on `ptr<function, array>` and dynamic `vec4` indexing.
- **Parallel DX12 kernel compile (#2936):** `ctx::build_kernels` builds the 27 kernels across worker threads with per-thread wgpu error scopes (`~2.4 s → ~1.2 s` median on Intel Core Ultra 7 165U).

### Startup, Timeouts, Shutdown & Sentinels
- **Off-startup init:** `gpu::warm_up` creates compute device on background thread after window opens (skipped if GPU disabled).
- **Init timeout (`lc-gpu-device`, `crates/gpu/src/init.rs`, #3068):** Isolates synchronous driver init/compile so hung display servers (e.g., WSLg, stale `WAYLAND_DISPLAY`) time out after `CHROMAFORGE_GPU_INIT_TIMEOUT` with no `init::Progress` tick (`10×` total limit). Hung thread holds in-flight guard and crash sentinel; later creations fail immediately; late-returning device leaks rather than dropping. Window device excluded (#410).
- **Clean shutdown (`crates/gpu/src/exit.rs`, #620):** Devices are never dropped (avoids NVIDIA Linux Vulkan SIGSEGV on exit). `LccApp::shutdown` calls `gpu::begin_shutdown()`, drains render `JobPool::shutdown` (`crates/preview/src/pool.rs`), and runs `gpu::wait_idle` up to a 2 s total deadline.
- **Crash sentinel (`gpu-init.marker`, #250):** Written in settings dir (`%APPDATA%\Chromaforge`, `~/Library/Application Support/Chromaforge`, `~/.config/Chromaforge`) before compute device/kernel build and AI denoise kernel compile; cleared on return or orderly quit (`backend::release_init_marker_on_quit`). Surviving marker disables GPU rendering on next launch with notice (skipped under `CHROMAFORGE_NO_PREFS` or `--memory`, though `--memory` honors an existing marker).
- **Windows window renderer fallback (`window-renderer-2`, `window-init.marker`, #136, #1624):** Probes Vulkan → DX12 → GL → OpenGL (`glow`) inside error scopes. Lock-protected `window-init.marker` catches driver crashes before window open and auto-relaunches (max 4×) demoting the failed renderer. The renderer a start hung or died in is also kept in `window-hung` (one `<name> <version>` line each): until the next version, processing on Automatic leaves that backend's driver alone, and with none left runs on the CPU. A backend chosen in Settings or by the environment is still used. Delete the file to try again sooner.
- **A driver that never answers (`crates/gpu/src/deadline.rs`, `lc-gpu-bounded`):** A window probe gets twice `CHROMAFORGE_GPU_INIT_TIMEOUT` (default 30 s, so 60 s) while another renderer is left; on timeout it is recorded in `window-hung` and the app restarts, because the thread still in the driver may hold the Windows loader lock. The last renderer left, and one the environment names, have no limit. Renderers in `window-hung` are tried after the others. A card listing gets the limit once: after that the backend counts as stuck, no device is asked for on it, and processing goes to the next backend or the CPU with the reason shown. The app's main thread does wait for the window probes, up to that limit; the face and GPU status it reads while drawing never waits for a card listing. `CHROMAFORGE_GPU_HANG=<vulkan|dx12|gl>` makes that backend's probe and listing never return, to test this on a healthy machine.
- **Window device loss (`window_gpu::LossWatch`, #1194, #1337):** Detects 30 consecutive failed `on_frame_acquired` frames over ≥2 s after device-lost (or 600 over 20 s), writes `window-lost`, drops renderer from `window-renderer-2`, saves library/settings, alerts, and exits. Compute watchdog resets (`0x887A0005`) record `gpu-lost.marker` to disable compute GPU on next launch.
- **Window device recovery (`vendor/egui-wgpu/recover.rs`, #1974; `apps/app/src/window_gpu.rs` `recover_window_device`/`take_device_replaced`):** The window draws egui on its own device (always on Windows, since GPU-STABLE-4; elsewhere unless the GPU renderer shares it). On OOM/loss egui-wgpu skips every frame (a 748-photo import once left it blank: ~1,000 `Dropped frame with error: Validation` lines, 0 % CPU, 977 threads). 5 failed frames over 1.5 s → new device on the same adapter: egui textures re-uploaded from the renderer's CPU copy, surfaces rebuilt, toast shown, app GPU textures redrawn next render. Limits: ≤3 devices per 5 min; not while the GPU renderer uses the window device (`CHROMAFORGE_GPU_WINDOW=1`, non-Windows defaults; `LossWatch` still saves and exits); HDR loupe textures wait for restart. `LossWatch` stays the last resort.
- **Low-latency surface (`window_gpu::base_options`):** Uses `SurfaceConfig::LOW_LATENCY` (≤1 queued frame; 2 drawables on Metal, 3 during live resize) instead of `HIGH_THROUGHPUT`.
- **NVIDIA Shader Cache Disabled hang (#374):** Global NVIDIA Control Panel *Shader Cache Size = Disabled* stalls `D3D12CreateDevice`/Vulkan in `NvMemMapStoragex.dll!TotalDiskUsage` for minutes; set to *Driver Default*.

## Usage & Pipeline Architecture

- **Used by:** `lcc_engine::media::develop` (`RenderJob`: loupe, before/after, compare, `render_now`, exports). Grid/filmstrip thumbnails stay on CPU.
- **Fallback to CPU (`None`):** No adapter, software adapter, disabled via env/pref (`app.gpu`), buffer > device limit, error/timeout, or wasm32.
- **Shared host parameters (prevent drift):** `pipeline::plan`, `Frame::sample_plan`, `local::{wb_matrix_for, nr_params, plane_sigmas, guided_fast_step, airlight_of}`, `finish::{FinishParams, mask_terms}`, `masks::brush_dabs`, `finish::local_curve_luts`, OkLab matrices, tone/sRGB/curve LUTs, resample taps.
- **Data layout:** Interleaved `array<f32>` storage buffers (1–3 ch) matching `Rgb32f`/`Plane`/`Rgba8`.
- **WGSL kernels (`crates/gpu/src/wgsl/`):** `geom` (orientation/crop/lens/perspective), `resize` (separable taps, Mitchell, box/bilinear), `blur` (3× box Gaussian; adjacent threads read adjacent horizontal pixels), `map` (log luma, dark channel, guided filter, WB, luma/chroma NR, airlight), `mask` (shapes, tile-binned brush dabs ≤65,536 dabs / 8M tile words, combine, finalize), `finish` (per-pixel + matrix soft proof), `fit`/`fit_pack` (Lanczos display fit), `hist` (`hist_k` workgroup/global atomics matching `Histogram::of_srgb8_covered`), `skin` (`skin_lab`, `skin_reduce`, `skin_combine`), `hdr_texels`, `present` (256-byte stride copy), `demosaic` (Bayer AHD in ≤512-row mirror-padded strips).
- **Hybrid CPU stages:** Device-profile 3D LUT soft proofing, Visualize HDR, defringe, spot removal, heuristic masks (Sky/Subject/etc.), pen-pressure or >65,536-dab brushes, Smooth Skin/sources > buffer limit, Retouch Teeth (`lcc_pipeline::retouch::apply`), X-Trans/non-Bayer demosaic.
- **Display fit (`lcc_gpu::try_render_fitted`):** Bins full-frame histogram on GPU then downscales to drawn size before readback (`2560 → 1728 px`: `11.4 → 3.7 ms`, matches `fit_rgba8` ≤1 LSB). Settled renders also read full image for view cache; drags cache drawn size.
- **Stage cache (`GpuStages`):** Mirrors `StageCache` (`geo`, `lin_key`, plane radii); tone/colour/exposure drag re-runs `finish` + readback. Recycled buffer pool (exact size, ≤2 GB, freed after 3 s idle). Only mid-render readback is airlight samples when dark channel rebuilds.

## Safety, Limits & Fallbacks (#78)

- **Short submissions:** Flushes every stage and every `16M` invocations (`FLUSH_INVOCATIONS`); `finish` runs in ~4 MP bands to stay below TDR (~2 s) / i915 watchdogs and reuse freed buffers.
- **Error scopes & timeout:** Per-render OOM/validation/internal error scopes; 60 s readback timeout; device-lost / uncaptured error callbacks permanently disable GPU for process.
- **Buffer bounds:** Checked against `min(max_storage_buffer_binding_size, max_buffer_size)`; workgroups folded into 2D (`groups1` < 65,535/dim). Oversized exports render on CPU (un-tiled).
- **Result validation:** Clears output alpha to 0; `finish` writes 255 everywhere (any unwritten pixel → `incomplete image`, disables GPU). All-black results (≥4096 px) re-render once on CPU.

| Failure | This render | Later renders |
|---|---|---|
| Buffer > device limit / OOM (pool emptied) / all-black result | CPU | GPU |
| Validation/internal error, device lost, readback fail/timeout, incomplete image, panic | CPU | CPU (whole process) |

- **Diagnostics:** `ui.inspect` (`perf.gpu`, `perf.gpuReason`, `perf.gpuFallback`), `app.gpu` (`reason`, `lastFallback`), `lcc_gpu::try_render` → `RenderResult::gpu_fallback` → `Exported::gpu_fallback` / `app.export` `gpuFallback` (#675). Tests inject thread-local faults via `lcc_gpu::inject_fault` (`crates/gpu/tests/it/fallback.rs`).

## Correctness & Benchmarks

- **Equivalence (`crates/gpu/tests/it/equivalence.rs`):** Bounds `mean |Δ| < 0.5 LSB`, `max |Δ| ≤ 3 LSB`.
  - **Apple M4 Pro (Metal):** max `1 LSB`, mean `≤ 0.0003 LSB` across 26 cases, 8 orientations, 24 MP export, and `windows_match` (`RenderRequest::window`).
  - **AMD Radeon 8060S (RADV Vulkan, Mesa 26.2.4, Linux 7.2):** 16 tests / 135 cases pass — 124 max 1 LSB, 10 bit-identical, 1 (point colour overlay) max 2 LSB on 0.0002% px, worst mean 0.0003 LSB.
  - **HDR (`OutputDepth::F32Hdr`, `hdr_renders_match`):** Float sRGB×255 max `< 0.01`, mean `≤ 0.0001` on Radeon 8060S; `hdr_texels.wgsl` (`Rgba16Float`, 8 vs 12 B/px) within `2e-3` relative. 3000×2000 HDR: CPU `200–575 ms`, GPU `50–70 ms`.
  - **Smooth Skin (`crates/gpu/tests/skin_gpu.rs`):** max `1 LSB` (saves ~0.8 s readback/upload on 45 MP export).
  - **Bayer AHD (`the_gpu_demosaic_matches_the_cpu`):** <0.5% boundary rounding pixels differ.
  - **Histogram (`gpu_histogram_matches_the_cpu_oracle`):** exact match (saves ~7 ms at 24 MP).

### `render_bench` (24 MP `arw-sony-a7m3-compressed.arw`, loupe 2560 → 1920×1280, min of 7, load avg 60–110)

| Scenario | CPU | GPU |
|---|---:|---:|
| Loupe cold (incl. upload) | 415 ms | 32 ms |
| Loupe draft 1152×768 cold | 169 ms | 21 ms |
| Exposure drag (warm) | 22–42 ms | 3.9 ms |
| Highlights / Clarity drag, draft (warm) | 14 / 16–23 ms | 3.2 / 3.0 ms |
| NR drag, draft / 1920×1280 (warm) | 186 / 301–471 ms | 10 / 18 ms |
| Per-pixel + vibrance/saturation | 53–65 ms | 5 ms |
| Export 6000×4000 | 1037–1414 ms | 291–330 ms |

- **Radeon 780M iGPU (DX12, heavy 24 MP export):** coalescing horizontal box-blur reads improved export `3.6–4.0 s → 1.9–2.0 s` (NR `1.5 → 0.4 s`, spatial `0.89 → 0.29 s`).
- **CPU draft colour NR (`HALF_RES_NR_SIGMA = 4 px`):** blurs chroma at ½ res during drags only (mean `< 0.002`, max `< 0.02` linear); `colour_nr_timing` (32t, load avg 105): 1936×1290 `140 → 78 ms`, 6000×4000 `670 → 336 ms`.

## Opening a Photo & Memory (M5.4 / M5.6)

- **Quick preview (`media::QuickJob`):** cached view → embedded JPEG → thumbnail → full render. Thumbnails/2560 px previews use `RawImage::develop_binned`; full demosaic only on 1:1/export. Adjacent filmstrip photos prefetch in background (~50 ms step).
- **Source retention:** View stages hold sources `≤ 96 MB`; larger full originals share one cross-view slot (Before/After waits for After's decode) freed on idle when zoomed view closes.
- **Memory budget (`memory::budget`, default `min(25% RAM, 16 GiB)`, max `75%` manual, respects Linux cgroup v1/v2, `CHROMAFORGE_MEMORY_MB`, `app.memoryBudget {mb}`):** 50% engine caches (cross-tier LRU), 25% `memory::work_gate` (thumbs/prefetch/probes wait; loupe/export bypass), 12.5% GPU buffer pool (best fit ±25%, 3 s idle free).
- **Probes & allocator relief:** `lcc_raw::probe_info` reads headers only (except Nikon NEF first 128 rows for masked columns, #708). `memory::set_release_hook` calls `malloc_zone_pressure_relief` on macOS.
- **14-raw loupe step test (M4 Pro):** peak RSS `1.9–2.3 GB → 0.83–0.99 GB`, peak footprint `2.5–2.6 GB → 0.91–0.96 GB`, heap peak `930 → ~600 MB`, step median `~13 ms`.
- **Diagnostics:** `library.memory`, `ui.inspect` → `memory`, `--features dhat-heap` (`CHROMAFORGE_DHAT_FILE` → `dhat-heap.json`).

## GPU-Resident Drafts (`RenderJob::on_screen`)

- Desktop window offers its `wgpu` device (`lcc_gpu::offer_window_device`). Slider-drag drafts (`Detail`, `Before`, hover, `Compare`, 2nd window) stay on GPU as `Rgba8Unorm` textures (`lcc_gpu::try_render_display`, `present.wgsl`, `ScreenTextures`) with zero CPU readback/re-upload. Validated via GPU pixel-write atomic counter + device histogram.
- **CPU readback kept for:** settled full renders, HQ adjustment previews, zoomed windows/tiles, thumbnails, exports, overlays, spot-expanded windows, monitor profiles, HDR views (`Rgba16Float` texels).
- **Platform defaults:** Disabled by default on HDR Wayland windows (RADV 2026-11-03 blank draw) and Windows (2026-11-29: `Surface::configure` readback drops + RTX 5070 device loss freezing window; dedicated render device keeps UI responsive at `386 vs 410 ms` Fit and `1.0 vs 2.7 s` 1:2 on 45 MP + masks). Override with `CHROMAFORGE_GPU_WINDOW=1|0`. Inspect via `ui.inspect` (`perf.gpuWindowDevice`, `perf.screenTextures`, `perf.mainOnGpu`).

## Multi-GPU Scheduling

**Settings ▸ Performance ▸ Second graphics card** (`app.gpu {helper}`, `CHROMAFORGE_GPU_HELPER` overrides) initializes `helper.rs`.
- **Batch turns (`lcc_gpu::batch_turn_any` / `wait_batch_turn_any`):** `gate.rs` tracks per-card throughput (`bytes / busy sec`, EWMA) and assigns each export/preview/prefetch photo to whichever card finishes soonest.
- **Editing card yield (`lcc_gpu::track_interaction`):** yields batch work until `~1 s` idle (1 job at a time when helper works; pauses between submissions on slider/brush/pan/photo input, `batch.pauses`; 55% memory budget vs 80% on helper).
- **Lanes & controls:** 1:1 Build Previews uses 2/card (`batch_lanes_hint(2)`); `CHROMAFORGE_EXPORT_LANES` pins exact count. **Graphics cards for exports** (`lcc_engine::export::ExportCards`, `app.exportTuning {cards}`): both, editing only (`try_batch_turn_on(false, …)`), or helper only (falls back to editing if unavailable). Inspect via `app.gpu` → `batch.{cards, rate, renders, interfaceBusy}`.
- **AI Denoise (`nn::Card` / `bm3d::Bm3dGpu::new_on`):** independent device/self-test per card (`gpu-setup-helper.marker`); processes 1 photo per card concurrently (helper first; editing card yields to UI when helper active).
- **Face recognition (`faces.rs`, `ai::Card`):** places 1 weight copy on helper if working else editing card; fails over to other card then CPU (`face_detect::move_off_lost_card`, `faces.gpu` `recognition.card`). Pace throttles helper only at `light` (`faces::set_pace`).

## Open Items

- WebGPU in wasm32 build (async init, shared canvas device).
- Defringe and spot-removal WGSL kernels; Sky/Subject kernels (replaced by segmenter in M12).
- Tiled GPU rendering for sources/outputs > device buffer limit (24 MP+ WebGPU, 60 MP+ desktop).
- Per-device CPU-vs-GPU export speed selection for slow iGPUs (#78 GT1).
- Summed-area table or downsampled dehaze dark channel for large-radius 24 MP blurs.
