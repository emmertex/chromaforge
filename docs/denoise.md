# AI Denoise

Edit ▸ Detail ▸ **AI Denoise**: toggle + `Amount` (`0–100`; default `50` on enable; `0` or off keeps ordinary pipeline; Auto Sync supported; queued under single batch row in activity stack). Import auto-enable: Settings ▸ Import ▸ *AI Denoise from* (`library.preferences {import: {denoiseAboveIso}}`).

## Built-in denoiser (`crates/denoise-core/src/builtin.rs`, id `builtin`)

- Zero-setup, pure Rust, MIT OR Apache-2.0 (`builtin::VERSION`; `builtin` id reserved).
- **Pipeline**: per-plane 12×12 second-difference noise estimation (`builtin::estimate_noise`: `var = a·signal + b`, quietest 5% divided by `0.67` quantile bias) → VST → 4-plane Bayer rotation (luma + 3 chroma diffs) → 2-stage BM3D/CBM3D (`crates/denoise-core/src/bm3d.rs`: 4×4 blocks, 2D DCT + Haar, noise-scaled `Params::lambda` `[0.0028→1.2, 0.0062→1.9, 0.0094→2.3, 0.0152→2.65, 0.038→3.2, 0.14→3.5]`, search 8, step 3, Wiener pass, 256-cell tiles, 16-cell overlap) → edge-directed demosaic. NLM fallback: `crates/denoise-core/src/nlm.rs` (`Tuning::bm3d = None`).
- **GPU twin** (`crates/gpu/src/bm3d.rs`, `wgsl/bm3d_*.wgsl`): runs BM3D filter on GPU if faster and within 1/3 σ max / 1/1000 mean of CPU check tile. 3 tile failures disable GPU for session. Multi-GPU (Settings ▸ Performance) splits batches across cards (`denoise.status` → `device.cards`, `running.photos`). Modes: Automatic / Graphics card / Processor.
- **Benchmarks**:
  - A7 III 1536×1024 crop (4 CPU threads vs RTX 4080 SUPER): 1.0–2.1 s CPU (408 ms/tile) vs 0.13–0.24 s GPU (22 ms/tile). PSNR/texture (light/med/heavy/extreme): NLM `+3.70/0.62`, `+7.22/0.42`, `+9.69/0.22`, `+10.37/0.09`; BM3D `+4.28/0.58`, `+7.60/0.44`, `+10.04/0.22`, `+10.62/0.12`.
  - Run quality bench: `LC_DENOISE_RAW=.../arw-sony-a7m3-compressed.arw LC_DENOISE_OUT=/tmp/dn cargo test --release -p lcc-engine --test denoise_builtin_quality -- --ignored --nocapture` (`LC_GPU=1 --features denoise`, `LC_NLM=1`, `LC_B_*` params). Noise estimator bench: `LC_CORPUS=... cargo test --release -p lcc-engine --test denoise_noise_estimate -- --ignored --nocapture`.

## Optional ONNX models

- Stored in `<config>/denoise-models` (`CHROMAFORGE_DENOISE_MODELS`). Installed via file (`denoise-model.json` + `.onnx`) or downloaded via `lcc-fetch` (resume, SHA-256, size cap, terms consent). Async install via `denoise.models.downloads` / `denoise.pump` (`background: true`); preserves existing model on failure.
- **Own model** (`own-model` feature, enabled in desktop): upstream *Denoise (Bayer) 0.1.0* U-Net (7.8M weights, 31,091,398 B, SHA-256 `abd3c4cd…3247dea9`, MIT OR Apache-2.0, `crates/denoise-core/src/known.rs`). Downloads from upstream release or `https://radfilms.com.au/<name>/models/<name>-bayer-0.1.0.onnx` (`CHROMAFORGE_DENOISE_MODEL_URL` overrides). Test: `CHROMAFORGE_TEST_OWN_DENOISE_MODEL=<file> cargo test --release -p lcc-engine --features denoise tests_denoise_own -- --nocapture`.
- **RawNIND** (`rawnind-model` feature): CC BY 4.0 weights (`bayerToRgb`: `[1, 4, tile, tile]` → `[1, 3, 2*tile, 2*tile]`, 512 tile, 64 overlap, gain 1e6).
- **`DenoiserManifest`**: strict camelCase JSON (unknown keys rejected; invisible/bidi chars rejected; multiline only in `notice`/`provenance`). Self-test checks finite output, shape, repeatability, scale, noise reduction.

## Cache, finished pictures & non-Bayer

- **Cache**: `<library>/denoise/<key>.lcdn` (compressed f16, checksummed, default 20 GB LRU limit). Blending occurs before highlight recon/WB/matrix/edits (`enhance.denoise`). Exports compute missing products synchronously (never silently drop denoise).
- **Finished pictures (`rgbToRgb` models)**: separate `rgbModel` slot in `settings.json` (`denoise.models.select {id: null, kind: "rgb"}`). Converts to sRGB (alpha flattened to white), mirrored-margin tiled (outer quarter of overlap discarded), `gain: matchMean` restores input color/luma blurred at σ=8 (`RESTORE_SIGMA`) up to `maxDeviation`. `rawnind-model` supports `denoise-nind.dtmodel` (`nind-rgb`, 768 tiles, GPL-3.0 weights).
- **Non-Bayer (X-Trans)**: `remosaic_rggb` (`crates/raw/src/demosaic`, ~65 ms on 26 MP, 39% native sites preserved, ~42 dB PSNR vs direct demosaic). Foveon, demosaiced DNG, non-RAW (without `rgbToRgb` model) unsupported.

## Pure-Rust ONNX executor & remote GPU

- **CPU**: bounded im2col + `faer-core 0.17.1` GEMM (no BLAS/C/Tract). Feature-gated (`denoise = ["dep:lcc-denoise", ...]`; `lcc-denoise-core` stays lightweight for WASM). Caps: 110 MP max image, ≤4 concurrent tiles.
- **GPU (WGSL)**: scalar shared tile writes (avoids WGSL vector-component race on Metal #479); checks against CPU (`1e-3` rel tol).
- **Remote GPU (`lcc-cli denoise-serve`)**: unencrypted TCP (use over Tailscale/WireGuard/LAN) with constant-time shared token (`CHROMAFORGE_DENOISE_TOKEN` ≥16 chars, `CHROMAFORGE_DENOISE_URL`). Benchmarks 1 check tile (`device.remote.state = slower` skips if slower); 3 failures fall back locally.
  - Protocol v2 (`crates/denoise/src/remote.rs`, strict exact version match): JSON line + byte-shuffled deflated f16 payload + power-of-2 `scale` (≤`2^64`, avoids f16 65504 overflow). Auth timeout 10 s; exponential backoff 1 s–5 min on bad token; `--max-connections` default 8.

## Commands

`denoise.toggle`, `denoise.settings`, `denoise.queue`, `denoise.cancel`, `denoise.status`, `denoise.pump`, `denoise.clear`, `denoise.models.{list, install, download, downloads, downloadCancel, test, remove, select}`.
