# Vendored crates

Third-party crates the app builds with local changes, wired in through `[patch.crates-io]` in
the workspace `Cargo.toml`. They are not workspace members (`exclude = ["vendor"]`), keep their
own licences, and change as little as possible so that an upgrade is a re-copy plus the patch.

## egui-wgpu 0.36.2 (MIT OR Apache-2.0, `vendor/egui-wgpu`)

Source: crates.io `egui-wgpu` 0.36.2 (<https://github.com/emilk/egui>), copyright Emil
Ernerfeldt and the egui contributors; licence texts in `LICENSE-MIT` / `LICENSE-APACHE`.

Patch: present mode (issue #633). `WgpuConfiguration::choose_present_mode` (copied to
`RenderState`) lets the app pick the window surface's present mode from the adapter, the surface's
colour space and the offered modes at every configure; `configure_surface` falls back to
`AutoVsync` (FIFO) when the chosen mode isn't offered. Marked `Patch (present mode)`.

Patch: no panic on a lost device (issue #1029). `Renderer::update_buffers` panicked when
`Queue::write_buffer_with` gave no staging buffer (the device out of memory or lost, seen on a
Qualcomm Adreno under Vulkan), and `Renderer::render` panicked on missing buffer slices. Now the
failed upload is logged (1st, 2nd, 4th… time) and leaves its slices empty, and `render` stops drawing
when slices are missing: the frame is skipped instead of the app crashing. Marked
`Patch (no panic on a lost device)`.

Patch: no panic on a lost queue submit (issue #1735). `Queue::submit` panics inside `wgpu-core`
once the device is lost. `RendererQueueGuard::drop`'s empty submit and the main frame submit in
`winit.rs` run under `catch_unwind` (a panicked main submit reports `CurrentSurfaceTexture::Lost`
to `on_surface_status` and requests a surface recreate), and a `Lost` surface texture sets
`commands_submitted` so the guard skips its empty submit. Three hunks, each marked
`Patch (no panic on a lost queue submit)`.

Patch: device recovery. A window whose device ran out of memory or was lost drew nothing again for
the life of the process (egui-wgpu skipped every frame; a 748-photo import left the window blank with
~1,000 "Dropped frame" lines). New file `src/recover.rs` and marked hunks (`Patch (device recovery)`):

- `Renderer` keeps a CPU copy of every managed texture (`mirror`, at most `MIRROR_MAX_BYTES` = 256 MiB;
  a texture past the budget is left out and reported as lost, so the app makes it again) and `Renderer::rebuilt_on(old, device, queue, format)` makes a
  renderer on a new device with all of them uploaded again, returning the ids that did not come back
  (native textures the app registered itself). `update_buffers` sets a flag when it gets no staging
  buffer (`take_frame_failed`). A partial update of a texture the renderer doesn't hold is skipped
  where it used to `expect`-panic.
- `FailureWatch` (in `recover.rs`) counts failed frames: `FAILED_FRAMES` (5) in a row over
  `FAILED_FOR` (1.5 s). `Painter::paint_and_update_textures` counts a frame as failed when the buffers
  could not be staged, the surface could not be configured, the surface texture came back `Lost` or
  `Validation`, or the submit panicked; occluded, outdated and timed-out frames are not the device's
  fault. After a run it calls `RenderState::replace_device`: a new device and queue on the same adapter
  (features and limits of the old one), the shared renderer rebuilt on it, every surface recreated and
  the capture state dropped; at most `MAX_REPLACEMENTS` (3) in 5 minutes, `REPLACE_EVERY` (10 s) apart.
- `WgpuConfiguration::{replace_device, on_device_replaced}`: the hook that makes the device (default
  `request_device` with a logging error handler) and the one that tells the app (`DeviceReplaced`:
  the new render state, the ids not given back, how many devices so far).

Tests: `cargo test -p egui-wgpu` (`recover::tests`, which need an adapter and say so when there is none).

Patch: unconfigured surface. wgpu attaches the device's error sink to a surface only when a
`Surface::configure` succeeds, and `get_current_texture` on a surface without one panics ("Surface
is not configured for presentation"); inside winit's callbacks that panic can't unwind, so the app
aborted when the window's first configure failed at launch (the GPU still busy). `configure_surface`
now runs the configure in Validation and OutOfMemory error scopes, logs a failure once per run of
failures and records it (`SurfaceState::configured`; the `on_surface_configured` hook and the HDR
re-query run only after a configure that worked), and `acquire_frame` configures the surface again
before a frame when the last configure failed, skipping the frame (a repaint 100 ms later) until one
works. A configure on a lost device reports no error, so it still counts as configured: that case
isn't covered. Its test (`winit::tests`, macOS: a `CAMetalLayer` with no window) runs with
`cargo test -p egui-wgpu` from the workspace root; the workspace's own test runs don't include
vendored crates. Marked `Patch (unconfigured surface)`.

Patch: spare buffer. The app asks for the lowest latency, which is two drawables on Metal. A second
window (the Secondary Display) that filled its display as it opened sometimes got none back for a
second, twice in a row, with the UI thread waiting: 9 of 64 opens on an M3 Max with an external
display, 0 of 64 with a third drawable. So on macOS every window but the first takes at least two
frames in flight (`least_latency`). Marked `Patch (spare buffer)`.

Patch: HDR display output (LR-VIEW-HDR-DISPLAY). Upstream egui-wgpu always picks an
8-bit surface in the default colour space and never hands the surface to the app. The changes,
each marked `Patch (HDR display output)` in the source:

- `WgpuConfiguration::hdr_output` (default `false`): configure the window surfaces as
  `Rgba16Float` in `SurfaceColorSpace::ExtendedSrgbLinear` (scRGB on Windows, EDR on macOS,
  extended linear sRGB on Vulkan / Wayland) when the surface offers it (`hdr_surface_format`); else
  `Rgba16Float` in `SurfaceColorSpace::Bt2100Pq` (GNOME's Mutter, where Mesa offers PQ only): the
  `output_pq` uniform makes the shader convert to BT.2020 and PQ-encode, `Renderer::set_pq_output`,
  and `capture.rs` decodes it.
- `RenderState::{target_color_space, surface_formats, display_hdr_info}`: the colour space
  chosen, what the first surface offered, and the display's `wgpu::DisplayHdrInfo`, re-queried
  on every surface configure (resize, moved window, OS HDR switch).
- `Renderer::set_output_scale`: egui's own drawing on a float target goes through a new
  fragment entry point, `fs_main_extended_linear_framebuffer` (sRGB-decode, then × the scale),
  so the UI stays at SDR white ("paper white") while textures holding values above 1 (the
  loupe's HDR texture) go above it.

- `WgpuConfiguration::{open_device, on_surface_configured}` (`RenderState::on_surface_configured`):
  hooks to create the device (the app adds `VK_EXT_hdr_metadata` through `crates/hdrmeta`) and to
  run after every surface configure (the app sets HDR metadata on the new swapchain).

To upgrade egui: copy the new egui-wgpu release over `vendor/egui-wgpu` (drop `.cargo-ok`,
`.cargo_vcs_info.json`, `Cargo.lock`, `Cargo.toml.orig` and the `include` list), re-apply the
marked changes, and run the app's HDR tests (`hdr_display`, `crates/hdrmeta`) and `cargo test -p egui-wgpu`. Drop the patch once egui exposes the
surface format, colour space and display HDR info itself.

## naga 30.0.1 (MIT OR Apache-2.0, `vendor/naga`)

Source: crates.io `naga` 30.0.1 (<https://github.com/gfx-rs/wgpu>), copyright the gfx-rs
developers; licence texts in `LICENSE.MIT` / `LICENSE.APACHE`.

Patch: no ArrayStride outside buffers (plan item 0.2). naga's SPIR-V writer decorates every
array type with `ArrayStride`, including arrays only used by Function, Private and Workgroup
variables (`hist.wgsl` `local_bins`, the `blur.wgsl` median window, `finish.wgsl`
`band_weights`, the `clip.wgsl` / `faces*.wgsl` / `bm3d*.wgsl` scratch arrays). The Vulkan
validation layer rejects that (VUID-StandaloneSpirv-None-10684: "the Workgroup storage class
has a explicit layout from the ArrayStride decoration"), and the full `lcc-ui-egui` test run on
Vulkan logged those errors before crashing. `src/back/spv/writer.rs` now collects the types
reachable from uniform / storage / immediate / task-payload globals (`explicit_layout_types`)
and only decorates those arrays. An array type shared by a buffer and a local would still carry
the stride; none of our shaders has one. Marked `Patch (no ArrayStride outside buffers)`.

Patch: no contraction (issue #1938). A shader compiler may fuse a multiply and an add into one
multiply-add, and which products it picks differs by card: an RTX 5070 and an RTX 4070 SUPER on one
driver render `a * b + c * d`, `dot` and matrix products to different bits, so the same photo
exported on the other card had different pixels. WGSL has no `precise`. A module that declares a
constant named `NO_CONTRACTION` now gets `NoContraction` on every float operation of its SPIR-V, and
`dot`, `length` and `distance` of float vectors written as multiplies and adds in a fixed order.
Modules without the constant are written as before (the AI models' kernels keep their fused speed).
The develop kernels declare it (`crates/gpu/src/ctx.rs` `constants`); `lcc-gpu`'s
`every_card_renders_the_same_bits` compares every card present. The HLSL and MSL writers are
unchanged, so the promise is for Vulkan. Marked `Patch (no contraction)`.

To upgrade wgpu: copy the matching naga release over `vendor/naga` (drop `.cargo-ok`,
`.cargo_vcs_info.json`, `Cargo.lock`, `Cargo.toml.orig`), re-apply the marked changes, and run
`WGPU_BACKEND=vulkan cargo test -p lcc-gpu --lib` with the Vulkan SDK's validation layer
installed: no `VUID-StandaloneSpirv-None-10684`. Drop that patch once naga stops emitting it. Then
run `cargo test -p lcc-gpu --test it` on a computer with two graphics cards.

## candle-core 0.9.2 (MIT OR Apache-2.0, `vendor/candle-core`)

Source: crates.io `candle-core` 0.9.2 (<https://github.com/huggingface/candle>), copyright the
candle authors; licence text in `LICENSE` (Apache-2.0; the crate declares MIT OR Apache-2.0).

Patch (zip 9): upstream pins zip 7.x, whose extract-to-disk advisories (RUSTSEC-2026-0367/68/69,
all fixed in zip >= 9.0) have no fixed 7.x release; candle 0.10+ would drag in `tokenizers`
(C++ via esaxx-rs), so the dependency stays at 0.9.2 and only the zip version moves. Changes,
each marked `Patch (zip 9)`:

- `Cargo.toml`: `[dependencies.zip]` version 7.2.0 -> 9.2.0 (`default-features = false`, as before).
- `src/npy.rs`: `ZipFile::name()` now validates the entry's encoding and returns `Result<Cow<str>>` — two call sites use `?` and borrow the name.
- `src/pickle.rs`: `ZipArchive::file_names()` items are now `Result<Cow<str>>` — `read_pth_tensor_info` maps each item into the crate's error type before collecting.

Patch (deprecation): `src/cpu/erf.rs` drops the `use std::f64;` so the four `f64::INFINITY` /
`f64::NEG_INFINITY` uses resolve to the associated constants (the inherent re-export module is
deprecated since Rust 1.85 and warns on every build). Behaviour is identical.

Everything else is upstream 0.9.2 unchanged; lcc-ml only touches safetensors loading, so the
patched paths (npz/pth) are not on the app's critical path. To upgrade candle: re-copy the new
release, re-apply the marked changes (or drop the patch once upstream bumps zip to 9 and stays
free of C dependencies).
