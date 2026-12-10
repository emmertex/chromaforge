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
- **Windows window renderer fallback (`window-renderer-2`, `window-init.marker`, #136, #1624):** Probes Vulkan → DX12 → GL → OpenGL (`glow`) inside error scopes. Lock-protected `window-init.marker` catches driver crashes before window open and auto-relaunches (max 4×) demoting the failed renderer.
- **Window device loss (`window_gpu::LossWatch`, #1194, #1337):** Detects 30 consecutive failed `on_frame_acquired` frames over ≥2 s after device-lost (or 600 over 20 s), writes `window-lost`, drops renderer from `window-renderer-2`, saves library/settings, alerts, and exits. Compute watchdog resets (`0x887A0005`) record `gpu-lost.marker` to disable compute GPU on next launch.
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

**Crash sentinel.** The desktop app writes `gpu-init.marker` into its settings folder (next to
`ui.json`: `%APPDATA%\Chromaforge`, `~/Library/Application Support/Chromaforge`,
`~/.config/Chromaforge`) just before the compute device is created and its kernels are compiled (and, on the first
AI denoise, before that network's kernels are) and removes it as soon as that returns, successfully or
not (issue #250: Apple's Metal compiler, `MTLCompilerService`, aborting on a kernel on an older Intel
Mac). A kernel the driver refuses without crashing is caught by wgpu error scopes: the log says why
(`gpu: rendering on the CPU: …`) and renders stay on the CPU. `CHROMAFORGE_GPU=0` (or Settings ▸
uncheck *Use the GPU for rendering*) forces the CPU path from the start. If the marker is still there at the next launch, the process died inside
the driver: the app starts with GPU rendering off (the preference is saved unchecked), removes the
marker and says so in a notice. The same happens after a quit while a device creation that passed its
time limit was still inside the driver (above): the driver hung rather than crashed, but it would
likely hang again, so the next launch starts on the CPU too. Checking *Use the GPU for rendering* again tries the GPU once more
(and re-arms the sentinel). Not with `CHROMAFORGE_NO_PREFS` (tests, scripts), and not in a `--memory` session,
which writes nothing: it neither arms the sentinel nor removes a marker it finds (it still starts with GPU
rendering off when one is there, and the next ordinary launch reports and clears it). Quitting the app
normally removes the marker even when device creation has not returned yet (a launch closed a few
seconds in, while a large library was still opening): an orderly quit proves the process was not killed
inside the driver (`backend::release_init_marker_on_quit`, called in `App::on_exit` after the shutdown wait). Killing the app during
the ~0.3 s of device creation, or two instances starting at the same moment, can trip it falsely —
harmless: rendering is then on the CPU until the box is checked again. The sentinel covers the compute
device and every kernel build; a crash while the window's renderer starts is avoided by the backend defaults above
or worked around with `CHROMAFORGE_GPU_BACKEND`.

**The window's renderer and its fallback (Windows).** Before the window opens, each renderer is probed in
order: Vulkan, DX12, GL, then eframe's OpenGL renderer (glow). A broken Vulkan driver can crash the process before
any window (#136): the marker below then puts Vulkan last. A probe creates a device and builds egui's
pipeline inside wgpu error scopes, so a driver that cannot compile egui's shaders ("The parameter is
incorrect. (0x80070057)" in `egui_pipeline`) is logged and skipped instead of killing the app; no pop-up
unless that renderer was forced (#1624). The renderer
that worked is remembered in the settings folder (`window-renderer-2`); a start that dies before the window is up
leaves the renderer's name in `window-init.marker` (emptied once the window is up), and the next start
(relaunched automatically, at most 4 times) tries that renderer last. Where the file system supports locks, the
starting copy holds an operating-system lock on the marker until its window is up, so a second copy started on
the same settings folder while the first is still starting leaves the first's marker alone and does not read it
as a failed start (no "could not start with its … renderer last time" notice, and Windows does not remember a
weaker renderer because of it). That second copy writes no marker while the first holds it, so if its own start
dies it is not relaunched. A crash or kill releases the lock, so a marker with no live owner (also one an older
version left) still counts as a failed start; a copy that hangs inside the driver without dying keeps the lock
until it is ended. An empty or unreadable marker names no failed start. `CHROMAFORGE_GPU_BACKEND=dx12 | vulkan | gl | glow` (or `WGPU_BACKEND`) forces one; DX12 stays
first because a broken Vulkan driver can crash the process uncatchably (#136). Compute keeps its own
device and falls back to the CPU as before.

**A window device lost while running (#1194).** egui-wgpu skips a frame it cannot draw (#1098), so a
window whose device was lost would skip every frame forever (frozen, "Application Hang"). eframe cannot
rebuild a window's device in place, so `window_gpu::LossWatch` watches the frames instead (a vendored
egui-wgpu hook, `on_frame_acquired`, reports each frame that got its texture): an unbroken run of failed
frames — 30 over at least 2 s after the GPU reported a lost device, 600 over 20 s otherwise — means the
device is gone. A single skipped frame, a hidden or resizing window never counts. The renderer is then written
to `window-lost` in the settings folder (at once, so it survives the process being killed) and dropped from
`window-renderer-2`; every later start tries it last (unless `CHROMAFORGE_GPU_BACKEND` forces it). The library and
settings are saved, a native message box says what happened, and the app ends.

**The window's surface: one frame in flight.** The window's wgpu options start from eframe's defaults
(`NativeOptions::default().wgpu_options`, `window_gpu::base_options`), whose surface is egui-wgpu's
`SurfaceConfig::LOW_LATENCY`: vsync, at most one frame queued ahead of the display (two drawables on
Metal). egui-wgpu's bare `WgpuConfiguration::default()` is `HIGH_THROUGHPUT` (two frames queued, three
drawables), and the window used it from #136 until this change, so a drag reached the screen one frame
(8.3 ms at 120 Hz, 16.7 ms at 60 Hz) later. The window's own GPU work is small (egui's meshes and
texture uploads; renders run on the compute device), which is what `LOW_LATENCY` is meant for.
During a live window resize egui-wgpu still uses three drawables on macOS.

**Troubleshooting a crash at startup (Windows).** Start the app from a `.cmd` file or a terminal
with `set CHROMAFORGE_GPU_BACKEND=dx12` (the default since #136), or `=off` to keep the GPU out of
rendering; `set VK_LOADER_DRIVERS_DISABLE=*igvk64*` (Vulkan loader) hides a specific Vulkan driver
from every program started with it. Help ▸ System Info and `app.gpu` show the adapter and backend in
use (e.g. `Intel(R) UHD Graphics 630 (Dx12)`).

**The app stops during an export or a render; the log says "device lost" (Windows, issue #1337).**
When the graphics driver resets the GPU (the Windows watchdog, a driver hang: DXGI `0x887A0005`, "GPU
device instance has been suspended"), renders fall back to the CPU, but the window's renderer (egui-wgpu)
panics on the lost device and the app stops. It says so ("Chromaforge stopped unexpectedly", not "could
not open its window") and records it in `gpu-lost.marker` in the settings folder: the next start turns
*Use the GPU for rendering* off and says why once. Turn it back on in Settings ▸ Performance after a
driver update.

**Window never appears, "not responding" (Windows, NVIDIA; issue #374).** With *Shader Cache Size*
set to **Disabled** in NVIDIA Control Panel (Manage 3D settings → Global Settings), NVIDIA's driver
walks the whole system drive while the window's GPU device is created (`D3D12CreateDevice` →
`nvwgf2umx.dll` → `NvMemMapStoragex.dll!TotalDiskUsage`), before the first frame: a black,
unresponsive window for minutes. The Vulkan driver shares that code, so another backend doesn't
help. Set *Shader Cache Size* back to **Driver Default** (or any size); the setting is global, there
is no per-program override. Other programs that create a DX12 or Vulkan device at startup hang the
same way (PhotoCraft does). It is a driver issue: nothing in the app itself
walks the drive.

## Where it is used
- `lcc_engine::media::develop` (called by every `RenderJob`): loupe / before / compare views,
  `render_now` (CLI, MCP, control channel renders) and exports render on the GPU when one is
  available; grid/filmstrip thumbnails (many small jobs in parallel) stay on the CPU.
- Anything the GPU path cannot do returns `None` and the CPU renders instead: no adapter (CI
  machines, software-only adapters), `CHROMAFORGE_GPU=0` or `CHROMAFORGE_GPU_BACKEND=off` (whole
  process; see [Backends](#backends-environment-variables-and-troubleshooting-issue-136)), the `app.gpu {enabled}`
  command (runtime preference; `ui.inspect` → `perf.gpu` shows the adapter), a buffer larger than
  the device's storage-buffer limit, or a render the device did not complete correctly (see
  [Limits, failures and the CPU fallback](#limits-failures-and-the-cpu-fallback)).
- wasm32: the crate compiles to the CPU fallback (WebGPU needs asynchronous device creation and a
  device shared with the canvas — open item below).

## Structure
- Shared parameters, so the two implementations cannot drift apart: `pipeline::plan` (effective
  settings, frame, output size, stage-cache keys), `Frame::sample_plan`, `local::{wb_matrix_for,
  nr_params, plane_sigmas, guided_fast_step, airlight_of}`, `finish::{FinishParams, mask_terms}`,
  `masks::brush_dabs`; exact tables (tone LUT, sRGB LUT, curve LUTs, the masks' local Curves from
  `finish::local_curve_luts`, resample taps) and the OkLab
  matrices are uploaded / generated into the WGSL prelude from the CPU values.
- Buffers, not textures: images are `array<f32>` with the CPU's interleaved layout (RGB, 1–3
  channels), so upload / readback are plain copies of `Rgb32f` / `Plane` / `Rgba8` data.
- Kernels (`crates/gpu/src/wgsl/`): `geom` (orientation pixel map, bilinear through the
  crop/straighten/flip affine or the full lens + perspective warp), `resize` (separable resample
  with the CPU's taps; Mitchell prefilter, box/bilinear for the fast guided filter), `blur` (box
  passes, three each way = the CPU's Gaussian: horizontal ones sum each pixel's window, so adjacent
  threads read adjacent pixels; vertical ones slide running sums down chunks of a column), `map`
  (log luminance, dark channel, guided-filter steps, white balance, luminance / colour NR, airlight
  sampling), `mask` (linear / radial / luminance / colour range / brush shapes, combine, finalize),
  `finish` (the whole per-pixel stage), `fit` / `fit_pack` (the loupe's display fit: the 8-bit
  output unpacked for `resize`'s Lanczos taps and packed back with the CPU's rounding) — each
  mirrors a named CPU function.
- Soft proofing against an output space (`RenderRequest::proof`, with its destination and display gamut
  warnings) runs in `finish`; a proof against an output-device profile (its 3D table) renders on the CPU.
- Display fit (`lcc_gpu::try_render_fitted`, used by `RenderJob::run` for jobs with a
  `display_fit`): the render is shrunk to the size it is drawn on the device, after its histogram
  is binned from the whole frame, and only the fitted image is read back (2560 → 1728 px: 11.4 →
  3.7 ms with the fit, against the CPU's `fit_rgba8` after a full readback). It matches `fit_rgba8`
  within 1 LSB (`the_display_fit_on_the_device_matches_the_cpus`). Overlays, a window that spots
  grew, HDR renders and a monitor profile's conversion keep the CPU fit. A render at rest reads the full
  image back with the fitted one, for the photo's view preview; a drag's updates cache the fitted one.
- Smooth Skin (`skin` module: `skin_lab`, `skin_reduce`, `skin_combine`, with the box Gaussian on
  4-channel bands) runs on the device from the CPU's plan (`skin::plan`: the coverage over the
  skin's box, the faces grouped by size and each group's region), the same fast log / exp as the
  CPU (`crates/gpu/tests/skin_gpu.rs`: max 1 LSB). Before, a photo with Smooth Skin had its whole
  linear image read back, smoothed on the processor and uploaded again (a 45 MP export spent ~0.8 s
  of its GPU turn on that). The retouch of people's parts still runs on the CPU (read back, uploaded),
  and so does Smooth Skin when a region is over the device's buffer limit.
- Per-stage hybrid: defringe and spot removal (rare, CPU-only for now) download the resampled image,
  run on the CPU and upload; heuristic mask shapes (Sky, Subject, Background, …), brushes with pen pressure and
  brushes of more than 65 536 dabs (or whose tile lists would pass 8 M words) are evaluated on the CPU and uploaded. The
  brush kernel bins each stroke's dabs into tiles of about a quarter radius, so a pixel looks only at the dabs that reach
  its tile instead of every dab of the stroke (a dress brushed over, zoomed to 100 %: tens of seconds before); sources over the buffer limit are resampled
  on the CPU. Retouch ▸ Teeth (`lcc_pipeline::retouch::apply`) reads the
  noise-reduced scene-linear image back, runs the CPU's code and uploads it again, so the two renderers
  match by construction (`gpu_matches_cpu` case `retouch teeth (cpu stage)`); it is per-pixel inside
  small masks, so a kernel of its own was not worth a second implementation yet.
- Stage cache: `GpuStages` mirrors `StageCache` (same keys: source identity + `geo`, `lin_key`,
  per-plane radii) and lives in it as an extension, so the UI needs no change. The uploaded source is
  kept per view. A tone / colour / exposure drag re-runs one dispatch of `finish` plus the readback.
- One command encoder per render; the only mid-render readback is the airlight samples (dehaze, when
  the dark channel is recomputed). Dropped buffers are recycled (exact size, ≤ 2 GB pool) once the
  thread that dropped them has submitted — allocating and zero-filling fresh 100–300 MB buffers
  per pass cost as much as the passes.
- `CHROMAFORGE_PROFILE=1` prints GPU stage timings (each stage is then submitted and waited for).

## The window's own device: recovery

The window draws egui on its own device (on Windows always, since GPU-STABLE-4; elsewhere unless the GPU renderer
shares it). When that device runs out of memory or is lost, egui-wgpu can't stage its buffers and skips every frame.
Before, the window then stayed blank until the process ended (a 748-photo import ran ~750 renders and model runs at
once on two cards: ~1,000 `Dropped frame with error: Validation` lines, 0 % CPU, 977 threads). Now `vendor/egui-wgpu`
(`recover.rs`, see `vendor/README.md`) notices 5 failed frames over 1.5 s and gives the window a **new device on the
same adapter**: every egui texture is uploaded again from the CPU copy the renderer keeps, the surfaces are made
again, and the app (`apps/app/src/window_gpu.rs`, `recover_window_device` / `take_device_replaced`) shows a toast and
draws its own GPU textures again from the next render. Limits: it makes at most three devices in five minutes; it
doesn't run while the GPU renderer works on the window's device (`CHROMAFORGE_GPU_WINDOW=1`, or non-Windows
defaults), where `LossWatch` still saves and ends the run; the HDR loupe's own textures wait for a restart. The
`window_gpu` `LossWatch` (600 failed frames over 20 s, or 30 over 2 s after the GPU reported a loss) stays as the
last resort.

## Limits, failures and the CPU fallback
Issue #78: on an Intel UHD (ICL GT1) iGPU with Mesa/Vulkan, exports from the desktop app came out
as valid JPEGs that were entirely black, while previews, `chromaforge-cli render` and
`CHROMAFORGE_GPU=0` were fine — and the GPU export took ~15 s against ~3 s on the CPU. The readback
returned a buffer the per-pixel stage had never written, with no error. The likeliest cause: the
whole export was recorded as one command submission lasting seconds on that GPU, and the driver
reset it (GPU hang check / preemption timeout — the app's own window keeps the GPU busy, the CLI
doesn't) without the error reaching wgpu. wgpu also reports a lost device only through the
device-lost callback, which was not set. So a GPU render now refuses to hand back anything it
cannot vouch for:

- **Short submissions.** A render submits after every stage and every 16 M kernel invocations
  (`FLUSH_INVOCATIONS`); the per-pixel stage runs in bands of ~4 MP. Every submission on a slow
  iGPU stays short enough to be preempted and never trips a watchdog (Windows TDR ~2 s, i915).
  Buffers released by earlier stages are reused by later ones, lowering peak device memory.
- **Error scopes.** Each render runs inside out-of-memory, validation and internal error scopes
  (thread-local in wgpu): errors fail that render instead of disappearing into the uncaptured
  handler. The device-lost callback and the uncaptured handler (other threads) stop GPU use.
- **Readback.** The wait has a timeout (60 s); a failed wait, map error or missing map callback
  fails the render (before, a lost device left the readback waiting forever).
- **Limits.** The device is created with the adapter's limits; every buffer is checked against
  `min(max_storage_buffer_binding_size, max_buffer_size)` when it is created. A render with a
  buffer over the limit (24 MP RGB f32 = 275 MiB; a 128 MiB WebGPU-default device; many masks)
  falls back for that render, without a device error. Dispatches stay under 65535 workgroups per
  dimension (`groups1` folds 1-D kernels onto two axes). Exports over the limit are not tiled:
  most stages need neighbourhoods tens to hundreds of pixels wide (guided filters at clarity /
  base radius, dehaze dark channel) and some need global values (airlight percentile), so tiles
  would need wide overlaps and a two-pass plan — the CPU renders those exports instead.
- **Sanity checks on the result.** The output buffer is cleared before the per-pixel stage, which
  writes alpha 255 everywhere: any pixel without it means work did not run, and the GPU is not used
  again (`incomplete image`). An entirely black result (n ≥ 4096 pixels) is re-rendered on the CPU
  for that render only — a really black photo costs one extra CPU render, nothing else; there are
  no false positives because the CPU result is what is returned.

| failure | this render | later renders |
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
