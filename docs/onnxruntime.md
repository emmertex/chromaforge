# ONNX Runtime

Every AI model has a pure-Rust reference runner (used on web and Android). Desktop builds optionally accelerate `.onnx` models via [ONNX Runtime](https://onnxruntime.ai) (C++, MIT) across OS GPU backends (issue #491).

## Architecture

- **`crates/onnxrt` (`lcc-onnxrt`, L0):** Sole integration crate. Enabled via `ort` feature (`lcc-app/onnxruntime` → `lcc-engine/onnxruntime`), using `ort` with `load-dynamic` (pure-Rust build, runtime shared-library load). Returns `Error::Unavailable` when disabled or on wasm32/Android.
  - `runtime()` loads library once and registers WebGPU EP; `peek()`/`status()` inspect without loading (`ml.status` → `onnxRuntime`).
  - `Session::load(path, Want::Gpu | Want::Cpu {threads})`: `Provider::gpu_candidates` order: Windows (WebGPU, DirectML, CUDA), macOS (Core ML, WebGPU), Linux (WebGPU, CUDA). Returns all failure reasons if none loads.
  - `Session::run`: float32 tensors, rank ≤ 8, ≤ 256M elements, shape-checked, serialized per session.
  - **Safety:** `catch_unwind` around `ort` calls, 2 GiB model read cap, pre-call input validation; callers verify outputs against pure-Rust runners since C++ faults cannot be caught.
- **AI Denoise & Super Resolution (`lcc_denoise::ort::OrtRunner`, `crates/engine/src/denoise.rs`):** Tries ORT on the AI GPU (second card if present) before `lcc_gpu::nn`. Requires `GPU_AGREE` against CPU check tile and `card_is_faster`; bad tiles fall back to CPU. Adapter shown in Settings ▸ AI Denoise (e.g. `"ONNX Runtime (WebGPU)"`).
- **CLIP vision tower (`lcc_ml::onnx`, `clip_accelerator_for`):** Exports in-memory opset-17 protobuf graph (`lcc_onnxrt::graph`) from `model.safetensors` weights (single SHA-256). Tried before wgpu kernels; verified on 2-image input against CPU (`clip::tests::the_onnx_export_matches_the_cpu_encoder`). Text tower stays on wgpu.
- **Typed inputs and external weights:** `Session::run_inputs` takes `Input::F32` (sent as f16 to half-precision inputs) and `Input::I64`; f16 outputs come back as f32. `Session::load_file` lets ONNX Runtime open the model itself so weights in `.data` files beside it load (the `.onnx` is still capped at 2 GiB); `input_dims` reads declared shapes.
- **FLUX.2 klein Generative Fill (`lcc_genfill::local`, [generative-fill.md](generative-fill.md)):** four sessions (text encoder, transformer, VAE encoder/decoder, ~6.7 GB), GPU first, else CPU.
- **LaMa Content-Aware network (`lcc_inpaint::ai`):** ORT CPU provider, batch dim fixed at 1 (`Session::load_for_shape`; free batch takes tens of seconds to load). ~2 s vs ~25 s in the pure-Rust interpreter, which takes over without the library or on a failed run (same pixels).
- **TensorRT (optional, NVIDIA, #2031):** `Want::TensorRt` loads a TensorRT-only session; Settings ▸ AI Models ▸ ONNX inference engine can prefer TensorRT for `Want::Gpu`, falling through to the normal WebGPU, DirectML, Core ML or CUDA providers on any provider/load failure. TensorRT needs an ONNX Runtime build with its TensorRT execution provider plus compatible CUDA/TensorRT libraries, which are not bundled. TensorRT sessions ask for layer normalization in FP32 (`trt_layer_norm_fp32_fallback`) so FP16 engines do not fail to build on fused layer-norm nodes, and the engine cache key is revised when provider options change. FP16 engines are cached by model content, requested input shape, ONNX Runtime version, CUDA-visible device selection, device id and precision under the platform cache directory (`tensorrt-engines`) or `CHROMAFORGE_ONNXRUNTIME_TENSORRT_CACHE` (`off` disables disk caching); build/load status and fallback reasons go to the app log. `ml.status` lists the loaded runtime's providers.

## Fetching, packaging, and discovery

`cargo xtask onnxruntime fetch --dest DIR [--platform P]` fetches pinned PyPI `onnxruntime` 1.32.0 + `onnxruntime-ep-webgpu` 0.5.0 (`xtask/src/onnxruntime.rs`, SHA-256 verified) with licences:

| Package | Location | Platforms |
|---|---|---|
| Windows MSI / portable zip | beside executable | x64, ARM64 (no x86) |
| Linux AppImage / deb / rpm / tar.gz / Flatpak | `usr/lib/chromaforge/` (`/app/lib/chromaforge/` in Flatpak) | x86-64, aarch64 (no riscv64) |
| macOS DMG | `Contents/Frameworks/` (signed) | Apple silicon (Intel runs without) |

- Closed-source `DirectML.dll` is not shipped (decided 2026-11-27; user-supplied DirectML builds still work).
- **Windows WebGPU EP pinned at 0.5.0** (tested 2026-11-27 Win11 RTX 4090): 0.6.0 requires preview DirectX 12 Agility SDK (fast-fails uncatchably without it; DXC fails Dawn shader compile with it). Windows refuses WebGPU EPs built against ORT newer than `WEBGPU_TESTED_WINDOWS` (DLL file version `1.31` for EP `0.5.0` in `crates/onnxrt`; reported in `ml.status`) or whose version cannot be read, unless `CHROMAFORGE_ONNXRUNTIME_WEBGPU_UNTESTED=1`. Re-verify before bumping:
  ```sh
  cargo xtask onnxruntime fetch --dest target/ort
  CHROMAFORGE_ONNXRUNTIME=<abs>/target/ort CHROMAFORGE_ONNXRUNTIME_WEBGPU_UNTESTED=1 cargo test -p lcc-onnxrt --features lcc-onnxrt/ort
  # must pass `the_gpu_is_tried_and_says_why_not ... ok`
  ```
- **Lookup order:** `CHROMAFORGE_ONNXRUNTIME` (file/dir; `off` disables) → exe dir → `lib/` → `../lib/chromaforge/` → `../lib/` → `../Frameworks/` → system loader (non-Windows). Min ORT 1.24. WebGPU EP loaded beside ORT or via `CHROMAFORGE_ONNXRUNTIME_WEBGPU`; Linux requires `libvulkan.so.1`.

## External TensorRT runtime (#2031)

To use TensorRT without increasing the app package size, install a compatible TensorRT-enabled ONNX Runtime library and its NVIDIA CUDA/TensorRT dependencies separately. In Settings ▸ Performance, choose the shared library or its containing bundle folder under **External ONNX Runtime library or bundle folder**, then use **Check Runtime & NVIDIA**. The check reports whether ONNX Runtime exposes the TensorRT/CUDA providers and whether an NVIDIA adapter is detected. It does not guarantee the driver, CUDA, cuDNN, TensorRT and provider versions are mutually compatible until an actual model session is created. Folder discovery follows the OS dynamic-library rules (on Linux, a folder alone does not alter `LD_LIBRARY_PATH`). This selection is saved in app settings and takes effect before first use. An explicit `CHROMAFORGE_ONNXRUNTIME` environment variable takes precedence. The app does not download, build, bundle, or update ONNX Runtime/TensorRT. The packaged Microsoft runtime does not include the TensorRT provider.

### Choosing a library while ONNX Runtime is loaded (#2330)

A shared library cannot be swapped once it is loaded, so a library chosen after that is **saved** and takes effect at the next start of the app; the choice is never refused:

- `lcc_onnxrt::set_library_override` always saves the path and answers `LibraryChange::Now` (nothing was loaded yet, or the path names the library in use) or `LibraryChange::AfterRestart` (the library in use is another one). Only a path that does not exist is refused.
- `lcc_onnxrt::library_change_pending` says whether the saved path is not the library this process runs on; `ml.status` reports it as the flag `onnxRuntime.restartRequired`, next to `configuredLibrary` (the saved path) and `library` (the one in use). `ml.onnxRuntime.configure` answers `restartRequired` and `activeLibrary`. Clearing the choice while the chosen library is in use also asks for a restart: the next start looks for the library beside the app again.
- Settings ▸ Performance shows the saved path and the library in use side by side, and says when the app has to be started again.
- A load that **failed** is not remembered as final: the next use tries again with the path saved in the meantime, so a broken default library can be replaced without a restart. A library that did load is kept for the whole process, and a library that was mapped but did not start is not joined by a second one.
- ONNX Runtime is not loaded before an AI feature needs it: the status queries (`ml.status`, `ml.captions.status`) only look at what is loaded (`peek`), never load anything.
- A saved library or bundle folder that cannot be configured at start (for example an external drive that is not mounted yet) is left pending and retried on later settings passes; once the path exists, the choice is saved and takes effect without another restart.

## Licences, tests, and roadmap

- **Licences:** ORT & WebGPU EP: MIT; Dawn: BSD 3-Clause; `dxcompiler.dll` (Windows): NCSA; crates (`ort`, `ort-sys`: MIT OR Apache-2.0; `libloading`: ISC) pass `deny.toml`. Listed in `NOTICE` with shipped licence files.
- **Tests:** `crates/onnxrt/src/tests.rs` (synthetic `Mul`+`Relu`, hostile models, shapes, lookup, GPU; uses `lcc_testkit::skip!` if absent); `crates/denoise/src/ort.rs` (synthetic U-Net vs CPU).
- **Next:** Move `lcc-faces`, CLIP text tower, SAM, and MediaPipe to `lcc-onnxrt` (CPU-checked); use ORT CPU provider where faster. Face detection and FaceMesh stay on TFLite until compatible ONNX equivalents exist; face-recognition ONNX models already have an opt-in TensorRT path checked against the Rust runner (#2031). (Aesthetic scoring, #488, reuses the CLIP embeddings with its own linear head: no second model.)
