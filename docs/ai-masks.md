# AI Masks

## Models & Feature Gates

- Engine feature `sam` (on in desktop, off in CLI/web) gates all AI mask models. Without `sam`, commands report no AI masks.
- All models are optional, never bundled, downloaded only on user acknowledgement, and verified by exact size + SHA-256 via `lcc-fetch`.

| Model | Purpose | Backend | Size / Licence | Notes |
|---|---|---|---|---|
| **SAM 3** (Meta) | Object (clicks) + Describe (text) | `crates/segment` on candle (Metal on macOS, CPU elsewhere) | 3.4 GB / SAM License (non-OSI, gated on HF) | `DEFAULT_MIRRORS` empty until CDN exists. |
| **SAM 2.1 Hiera-Tiny** | Object (clicks) fallback | `crates/segment` (`hiera.rs`, `sam2.rs`, `sam2_kernels.rs` CPU) | 156 MB / Apache-2.0 | Ungated (`facebook/sam2.1-hiera-tiny`). |
| **BiRefNet_lite** | Subject / Background | `crates/segment/src/birefnet.rs` (candle) + `crates/gpu/src/birefnet.rs` (wgpu) | 178 MB / MIT | Adopted 2026-10-13. |
| **EoMT-S COCO** | Optional Sky / Landscape / People | `crates/segment/src/scene.rs` (candle) + `crates/gpu` (wgpu) | 96 MB / MIT (COCO CC BY 4.0) | Opt-in (`analysis` is default). |
| **MediaPipe People / Faces** | Retouch (Skin/Blemishes) + Face Detect | `crates/tflite` (`lcc_segment::people`) | 16 MB / 3.8+1 MB / Apache-2.0 | `storage.googleapis.com/mediapipe-models`. |
| **Depth Anything V2 Small** | Unused (registry only) | `depth.rs`, `dino.rs`, `grid.rs` | 99 MB / Apache-2.0 | Training data licence pending. |

## Usage & Behaviour

- **Object (SAM 3 / SAM 2.1):** Click to include (green), ⌥/Alt-click to exclude (red). Max 64 clicks sent to model.
- **Describe (SAM 3 only):** Text prompt (comma-separated for multiple). Instances with score > 0.5 join semantic mask.
- **Combine:** `+` / `−` / Intersect under mask.
- **Edge (`−100..100`):** < 0 crisper, > 0 feathered (up to 2% long edge).
- **Guided filter:** Object/Describe logits (288² SAM 3, 256² SAM 2.1) are guided-filtered by log luminance (1.5-cell window) when upscaled. People/remembered-object selections upscale plainly.
- **Detail pass:** ~1 s after last click (or after Describe), crops & re-analyzes at higher res; stores ≤ 4 patches (each ≤ 1024² logits).
- **Persistence:** Quantized, compressed logits (~10–30 KB) stored with mask in uncropped, oriented normalized coords. Renders/exports never need the model.
- **Worker & idle:** Runs on dedicated worker thread (`crates/engine/src/segment/`). Unloads after 10 min idle.
- **GPU fallback (#1974):** Candle GPU panic/error frees model and retries once on CPU (sticks on CPU until restart). `CHROMAFORGE_GPU=0` or `CHROMAFORGE_GPU_BACKEND=off` forces CPU (for the Subject model it turns off only the wgpu runner: its fallback, candle, still uses Metal on macOS).

## Heuristic Auto-Masks (`crates/pipeline/src/auto_mask.rs`)

Used when no AI model is active or for Sky/Landscape by default (embedded DNG/HEIC mattes take precedence). Runs once per look on 256 px proxy, cached, guided-filtered on sample:
- **Sky:** top colour model refitted twice, column-wise cut with edge bonus.
- **Subject / Background:** border-dissimilar, sharp, central regions, Otsu-thresholded.
- **Landscape:** `sky`, `water` (below sky, smooth, blue/green), `vegetation` (green).

## BiRefNet & EoMT Details

- **BiRefNet (`birefnet.rs`):** 1024² exposure-normalized sRGB input (no WB, so WB drags don't re-run). Cached per photo; holds `segment` activity row.
- **wgpu runner (`segment::subject::runner`):** One model per GPU (`ai::Card`, secondary card first). Shares runner between BiRefNet (170 MiB weights + up to 1,620 MiB scratch) and EoMT (89 MiB + 141 MiB). `auto_mask::model_generation` invalidates mask/render keys on model switch.
- **Which implementation goes first (`runner::first_backend`):** on macOS the candle model on Metal; elsewhere the wgpu runner above, with candle as the fallback. Measured 2026-12-14 with BiRefNet_lite: M4 (10-core GPU) 4.0 s a photo on candle-Metal against 13.8 s on the wgpu runner; M4 Max (40-core GPU) 1.2 to 1.5 s against 4.4 s. The runner's kernels are plain f32 tiles with no Apple-specific path (its time on an RTX 4070 SUPER is 2.2 s against 14 s on the CPU). `CHROMAFORGE_SUBJECT_BACKEND=wgpu|candle` overrides the choice (benchmarks); another value is ignored with a warning.
- **EoMT (`scene.rs`):** 640 px input; falls back to analysis on error. Feeds `people::Surfaces::from_scene` when active so floors/walls/chairs aren't classed as Clothes.

## Remote Metal Inference (`sam3-worker`)

Offloads SAM 3 to a Mac over SSH tunnel (loopback only, HMAC-SHA256 challenge-response via `CHROMAFORGE_SAM3_WORKER_TOKEN`, 10 s silent-peer timeout, 10 min idle unload).

```sh
# Mac:
cargo build --release --locked -p lcc-segment --bin sam3-worker
export CHROMAFORGE_SAM3_WORKER_TOKEN="$(openssl rand -hex 16)"
target/release/sam3-worker "$HOME/Library/Application Support/Chromaforge/models/sam3" 127.0.0.1:8793

# Client:
ssh -N -T -o ExitOnForwardFailure=yes -L 127.0.0.1:8793:127.0.0.1:8793 user@your-mac
CHROMAFORGE_SAM3_WORKER_TOKEN=<token> CHROMAFORGE_SAM3_REMOTE=127.0.0.1:8793 chromaforge
```
No silent CPU fallback if remote is unreachable.

## Model Config & Mirrors

- Settings dir: `~/Library/Application Support/Chromaforge/` (macOS), `%APPDATA%\Chromaforge\` (Windows), `~/.config/Chromaforge/` (Linux).
- Choice persisted in `models/ai-models.json`.
- Mirror precedence: `CHROMAFORGE_<MODEL>_MIRRORS` env (comma/space-separated URLs or local `file://`/abs paths) → `models/<model>-mirrors.txt` → `DEFAULT_MIRRORS`.
- Hugging Face gated SAM 3: `CHROMAFORGE_SAM3_MIRRORS=https://huggingface.co/facebook/sam3/resolve/main CHROMAFORGE_SAM3_TOKEN=hf_...` (bearer token sent only over HTTPS to mirror host, not redirect targets).
- Manual install: `tools/install-sam3.sh` / `.ps1` (`HF_TOKEN=hf_...`). Must be HF format (`3,439,938,512` bytes), not renamed `sam3.safetensors`.

## Commands (Control / MCP)

- `mask.add` `{kind: "object", points?: [[x,y],…], exclude?: [[x,y],…], seg?}` | `{kind: "prompt", text, seg?}`
- `mask.addComponent` `{op: add|subtract|intersect, kind: "object"|"prompt", …}`
- `mask.objectPoint` `{x, y, exclude?: bool, id?}` (≤ 64 clicks)
- `mask.refineDetail` `{id?, component?}` → `{started}`
- `segment.prepare` `{}` → `{busy}`
- `segment.model.status` / `download` (`{acknowledged: true}`) / `cancel`
- `segment.subject.status` / `download` (`{acknowledged: true}`) / `cancel`
- `ai.models.status` / `download` (`{id, acknowledged: true}`) / `cancel` (`{id}`)
- `ai.models.setObjectModel` `{model: auto|sam3|sam2}`
- `ai.models.setSceneModel` `{model: analysis|eomt}`

Desktop returns `{pending: true}` for async ops; CLI/MCP wait. Missing model returns `ErrorKind::ModelMissing(...)`.

## Implementation & Tests

- `candle` pinned at `0.9.2` (newer pulls `tokenizers` → Oniguruma C). Positional reads (no mmap/`unsafe`), bounds-checked at open.
- `crates/segment/src/cpu.rs`: fused parallel kernels (attention per batch/head/query-block, 2×2 transposed conv as GEMM).
- Tests: `cargo test -p lcc-segment`; `tests/it/reference.rs` (`tools/sam3_reference.py`); `tests/sam2_reference.rs`; `tests/scene_reference.rs`; `tests/birefnet_reference.rs` (`tools/birefnet_reference.py`); `cargo run --release -p lcc-engine --features sam --example subject_bench MODEL_DIR PHOTO_DIR`.
