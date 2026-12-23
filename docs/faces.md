# Faces

Reads XMP face names (Lightroom, digiKam), displays toggleable/resizable/removable boxes in loupe, and groups people in the People view. This document covers automatic face detection, recognition, and retouching models. Named faces, ignored faces (`mwg-rs:Type` `IgnoredFace`) and drawn boxes are written back to sidecars; unnamed detections are not (`docs/xmp-interop.md`, issue #1799).

## Models & Runtime

No weights are bundled; all models are opt-in via **Settings ▸ Faces**.

- **Face detection:** Google MediaPipe **Face Landmarker** (3.8 MB, Apache-2.0: BlazeFace + FaceMesh-V2 478 landmarks, plus BlazeFace full range 1 MB for small group faces), shared with Retouch. Downloaded via AI Models (`ai.models.download {"id": "face"}`; prompted on first **Library ▸ Detect Faces**) and executed on pure-Rust `lcc-tflite`. Replaced **YuNet** (ported from OneSlips; MIT weights trained on CC BY-NC-ND WIDER FACE — no longer offered; legacy installed YuNet appears in Settings ▸ Faces for removal only and never runs; manual detector install disabled; historical YuNet timings retained below).
- **Face recognition:** Opt-in (e.g., AuraFace 261 MB). Everything else (XMP names, People view, face boxes) works without one.
- **Pure-Rust CPU interpreter** (shared by detector & recognizer): dense convolutions use bounded im2col + single-threaded f32 GEMM (`ndarray` 0.17.2 / `matrixmultiply` 0.3.11, MIT/Apache-2.0, default/BLAS/threading features disabled); depthwise convolutions use row-wise Rust loops. No nested thread pool, no C/assembly. Always compiled into desktop and CLI (no feature flag); browser builds keep model-install and background-scan restrictions.

### Supported ONNX Graphs & Limits

- **Opset & operators:** Pinned SFace 2021dec and AuraFace v1 use ONNX opset 11: `Conv` (incl. depthwise groups), `BatchNormalization`, `PRelu`, `Add`, `Sub`, `Mul`, `Dropout` (inference identity), `Flatten`, `Gemm`. Shared engine also supports `Relu`, `Sigmoid`, `MaxPool`, nearest integer `Resize`, `Transpose`, constant-shape `Reshape`, `GlobalAveragePool`, `Identity`.
- **Rejected with explicit error:** all other ops (incl. `MatMul`, `Concat`), custom domains, training graphs, unsupported attributes, external/sparse weights, non-f32 I/O.
- **Validation & bounds** (checked before install self-test across all intermediates and output size): file ≤ 512 MiB; combined weights ≤ 64 Mi elements (256 MiB f32); max rank 8; live tensors + retained conv scratch ≤ 512 MiB. Weights and activations must be finite. Embeddings keep manifest RGB/BGR and mean/std preprocessing and normalize with bounded f64 norm.
- *Note:* One-off ONNX reference runtime comparisons below used external tooling outside this repo.

## Recognition Switch & Scan Controls

- **Default off:** **Settings ▸ Faces ▸ Recognise faces** stays off after model download/install (`faces.enable`; `faces.models.install {enable: true}` does both). Stored as `enabled` in `<models>/settings.json` (missing = off).
- **State (`faces.status`):** `off | idle | indexing | paused | complete` with `done` / `total`.
- **Pause / Resume** (`faces.pause`, `faces.resume`): persisted as `paused` in `settings.json`; in-flight photos finish.
- **Clear…** (`faces.clearIndex`): deletes `face-embeddings-<model id>.bin` and `face-scanned.bin`, leaves scan paused; preserves catalog faces.
- **Restart…** (`faces.restart`): same deletion, then restarts scan (resuming if paused).
- **Activity row ("Finding faces"):** no `✕`; exposes `controls` in `activity.list` (pause/resume button—stays visible showing "Paused"—and gear opening Settings ▸ Faces). Driven via `activity.pause {id}`.

## Face Maintenance

**Library ▸ Faces ▸ Face Maintenance…** (or folder context **Scan Folder for Faces…**) starts a cancellable background pass.

- **Scope:** visible photos, selection, filesystem folders (subfolders included by default; direct-children toggle applies to folders only), or collections (sets include nested collections; multiple regular/smart collections union). Cataloged photos only; folder membership follows current source path.
  - In **People ▸ Unknown**: select faces or right-click → **Select look-alikes**.
  - In **Suggested**: click faces or right-click to select whole suggestion group.
- **Actions:**
  - **Detect and Recognize:** detect unsearched photos with no face regions; embed existing and newly found boxes missing embeddings.
  - **Recognize Existing Faces:** embed boxes missing embeddings (runs face model for landmark alignment; in Suggested, re-judges against named gallery).
  - **Train Face Prototypes:** train 1 prototype/person from confirmed faces in People selection or scope (records left-out faces; cap keeps largest faces; newly named faces count immediately; trained and untrained people score identically). Options: *Rebuild embeddings for selected confirmed faces*, *Run recognition on unconfirmed faces afterward*. Reports trained face and person counts.
  - **Scan New Items:** process only photos not yet marked searched (detect if no regions, embed missing embeddings).
  - **Rebuild All Embeddings / Rebuild Named Faces:** recompute active model's embeddings for all / named regions in scope without changing names (**Rebuild Named Faces** refreshes already-trained prototypes only).
  - **Rescan and Merge:** re-run detection on photos with existing boxes. **Replace** removes earlier automatic detections first; **Merge** keeps them. Named, ignored, manual, and non-face regions are preserved in both modes.
  - **Clear Selected Face Data:** removes cached embeddings and suggestions only (preserves names/decisions; background indexing may recreate cache).
- **Requirements & control:** Every scan action requires a recognition model; detection/alignment require the detector (without it, faces are cut by boxes; with it, a box no detection matches is aligned by FaceMesh landmarks found inside it, or left out of matching when FaceMesh finds none). Controlled via `faces.scanStatus`, `activity.cancel {id: taskId}`, `faces.pause`, `faces.resume`.
- **CLI / MCP:**
  ```sh
  chromaforge-cli run --library DIR faces.maintain mode=detect folder=/Photos/Trip includeSubfolders=true
  chromaforge-cli run --library DIR faces.scanStatus
  ```
  MCP tools: `cmd_faces_maintain`, `cmd_faces_scanStatus`, `cmd_faces_reset`, `command_run`.
- **Reset All Face Data** (`faces.reset {confirmed: true}`): deletes `Face` and `IgnoredFace` regions, face names, appearance examples, suggestion decisions, and recognition indexes; preserves other region kinds and People role bindings; leaves background scan paused.

## Installing & Managing Models

### Download (**Settings ▸ Faces ▸ Download**)
1. Shows model licence, commercial-use status, training data, and source URL; **Download** remains disabled until *"I have read these terms and accept them for my own use"* is ticked (**Open page** opens browser).
2. Fetches from pinned commit URL over HTTPS via pure-Rust `lcc-fetch` (no `curl`/OpenSSL; GitHub for YuNet/SFace, Hugging Face for AuraFace) with resume support.
3. Rejects and discards file unless byte size and SHA-256 match.

### Add Local Model (**Settings ▸ Faces ▸ Add a model file…** or drop `.onnx`)
1. Inspects without executing: matches known SHA-256 or reads I/O shapes assuming ArcFace convention (112×112 aligned RGB, `(x − 127.5) / 127.5`, 1 vector/face).
2. Requires licence acceptance checkbox; copies to models folder and verifies hash. Non-commercial models (e.g., InsightFace) can be added manually here; never bundled or linked in built-in picker.
3. Switching models (**Use**) retains per-model `face-embeddings-<model id>.bin` caches; removing the active model falls back to another installed one; in-flight results from an old model are discarded.

### Custom `catalog.json`
Place in models folder (`%APPDATA%\Chromaforge\models`, `~/Library/Application Support/Chromaforge/models`, `~/.config/Chromaforge/models`, or `$CHROMAFORGE_FACE_MODELS`; shared by desktop, CLI, MCP):

```json
{ "models": [ {
    "id": "my-recogniser", "name": "My recogniser (R50)", "version": "1", "role": "embedder",
    "url": "https://example.org/weights/recogniser.onnx",
    "sha256": "(64 lowercase hex digits)", "sizeBytes": 166000000,
    "licence": { "name": "Research use only", "commercial": "no", "notice": "Not for commercial use." },
    "provenance": "Trained on ...",
    "output": { "kind": "embedding", "dim": 512 },
    "thresholds": { "matchCosine": 0.4 },
    "speed": 1.7
} ] }
```

- `speed` (optional): multiplier relative to R100 (e.g., `1.7` for R50, `7` for MobileFaceNet).
- `input` (optional, defaults to 112×112 RGB ArcFace): `{"width": 112, "height": 112, "colour": "bgr", "mean": [0,0,0], "std": [1,1,1]}`.
- Required: `sha256`, `sizeBytes`, `https` URL, 1 vector/face output. Licence notice renders in warning colour unless `"commercial": "yes"`. Invalid entries report an error and skip without breaking other entries.

### Recognised Models

| Model | Weights licence | Training data | Notes |
| --- | --- | --- | --- |
| YuNet 2023mar (detector) | MIT | WIDER FACE | 232 KB (retired) |
| AuraFace v1 | Apache-2.0 | "a commercial dataset", undisclosed | 261 MB; best on sculpted busts |
| SFace 2021dec | labelled Apache-2.0 | undocumented (repo cites CASIA-WebFace, VGGFace2, MS1MV2) | 39 MB; upstream commercial-use questions unanswered |

*"Commercial use allowed"* reflects weights licence only, not training data.

## Performance & Benchmarks

### Pure-Rust CPU (Single-Threaded)
Release build (no `target-cpu=native`), Windows, Ryzen 9 7945HX, 40 aligned crops from `corpus/public-faces` (`SOURCES.tsv`), median of 2 runs (incl. preprocessing/inference/norm; excl. load/decode/detect/align):

| Model | CPU / face (median) | Speed (R100 = 1×) | 5 faces | 10 faces |
| --- | ---: | ---: | ---: | ---: |
| SFace 2021dec (39 MB) | **33.82–36.29 ms** | **6.9×** | 169–181 ms | 338–363 ms |
| AuraFace v1 (261 MB) | **233.18–252.14 ms** | **1×** | 1.17–1.26 s | 2.33–2.52 s |

- AuraFace load time: 120–172 ms. Dense kernels lower ≤256 positions with contiguous plane copies and border masks; depthwise kernels are direct. x86 AVX-512 intrinsics used where supported; Rust fallback elsewhere and on wasm. Background scan parallelizes across photos via bounded worker pools (no inner recognizer pool).

### GPU Inference (`wgpu`)
Implemented in `crates/gpu/src/faces.rs` + `crates/faces/src/net/program.rs` (`wgsl/faces_conv.wgsl`, `wgsl/faces_conv_f16.wgsl`, `wgsl/faces_ops.wgsl`, `wgsl/faces_ops_f16.wgsl`).
- **Execution:** Flat lowered graph; batched `[B, C, H, W]` implicit GEMM with workgroup shared memory (sliced `K` for small maps) + direct depthwise conv; pooled GPU scratch buffers; single submission/readback per batch (≤16 faces in `Embedder::embed_batch`, ≤16 windows in `FaceModel::detect_far`). Shape-only ops emit no step.
- **Device & precision (`faces.gpu`):** **Automatic** prefers NVIDIA (`0x10de`) > other dedicated GPU > integrated GPU. With `wgpu::Features::SHADER_F16` (Vulkan, DX12, Metal), **Automatic** precision uses `f16` storage + `f32` accumulators/reductions, falling back to `FP32` then CPU on overflow, tolerance failure, or slower speed. Manual overrides: adapter, `CPU`, `FP16`, `FP32`, `CHROMAFORGE_GPU=0`, `CHROMAFORGE_GPU_BACKEND=off`.
- **TensorRT opt-in (recognition only):** Settings ▸ Faces ▸ **Face recognition ONNX backend** can opt recognition models into ONNX Runtime TensorRT. The face detector and FaceMesh models are TFLite and stay on their existing CPU/wgpu path. The selected recognition model is checked against the Rust reference before TensorRT is used, its FP16 engine is cached, and later inference errors deactivate TensorRT in favour of the checked Rust/wgpu fallback. TensorRT uses CUDA-visible device ordinal 0, not the wgpu adapter selection. It requires an externally installed TensorRT-enabled ONNX Runtime and matching NVIDIA libraries; Settings ▸ Performance ▸ External ONNX Runtime library selects and probes that runtime without bundling it.
- **Verification & plan cache:** CPU is reference. Background task ("Checking the GPU for faces") runs 1-probe check (`1e-3` rel tol in FP32, `1e-2` in FP16) + 8-face benchmark vs CPU, cached in `face-models/.gpu-cache/plan-*.bin` per `(driver/adapter, fingerprint, precision)`. Errors/wrong sizes/non-finite outputs fall back to other GPU (`card`: `second` | `editing`) or CPU.
- **Background scan GPU pacing:** paused/light = 1 run, ≤25% GPU time; normal = 2 runs, ≤75% (unlimited on second card); full = unlimited.
- **Provenance:** Device selector, FP16 preference, and plan-caching follow pure-Rust wgpu patterns informed by VisoMaster (GPL-3.0-or-later), with zero copied code or C++ deps.
- **Measured timings** (Linux Radeon Vulkan + 32-thread CPU, heavy load avg 100–250):

| Model | CPU | GPU (layer-by-layer) | GPU (whole net) | Batch 16 / face |
| --- | ---: | ---: | ---: | ---: |
| YuNet (640², 1 photo) | 58–60 ms | 85–89 ms | 21 ms | – |
| SFace 2021dec | 40–42 ms | 47–51 ms | 9.6 ms | 8.1 ms |
| AuraFace v1 | 295–308 ms | 165–172 ms | 70–73 ms | 71 ms |

Verify GPU models/operators: `LC_FACE_MODELS=<folder> cargo test --release -p lcc-gpu faces::tests -- --include-ignored --nocapture`.

### Agreement & Regression Coverage
- **Public crops vs. external ONNX reference:**

| Model | Max abs diff | Mean abs diff | Min cosine | Mean cosine | Max rel diff |
| --- | ---: | ---: | ---: | ---: | ---: |
| SFace | 2.0266e-6 | 2.0542e-7 | 0.999999999992 | 0.999999999994 | 8.60e-6 |
| AuraFace | 1.2219e-6 | 1.2725e-7 | 0.999999999990 | 0.999999999993 | 7.10e-6 |

- **20 seeded synthetic nets:** max abs diff 7.45e-7.
- **YuNet (4 synthetic images):** passes `1e-6` abs + `1e-3` rel (exponential sigmoid vs rational approx differs ≤4.47e-7 abs, 6.44% rel on blank, well below 0.6 detection bar).
- **Self-test:** `LC_FACE_MODELS=<folder> cargo test --release -p lcc-faces runtime::tests::real_models_pass_the_self_test -- --ignored --nocapture`.

### Published Recognition Benchmarks (External Sources)
*Different evaluation sets across rows; blanks are unmeasured, not zero.*

| Model | Speed (R100 = 1×) | IJB-C | CFP-FP | AgeDB-30 | Source |
| --- | --- | ---: | ---: | ---: | --- |
| MobileFaceNet (InsightFace `buffalo_s`/`sc`) | 7× | 95.02 | 98.00 | 96.58 | InsightFace zoo |
| SFace (OpenCV Zoo) | 6.9× (Rust) | – | – | – | OpenCV Zoo (0.9940 unnamed) |
| ResNet-50 (InsightFace `buffalo_l`) | 1.7× | 97.25 | 99.33 | 98.23 | InsightFace zoo |
| ResNet-100 (AuraFace v1) | 1× | – | 95.19 | 96.10 | Hugging Face |
| TopoFR R50 / R100 / R200 (Glint360K) | 1.7× / 1× / 0.5× | 97.27 / 97.60 / 97.84 | – | – | TopoFR repo |

*Note:* InsightFace pretrained weights are non-commercial research only; TopoFR states no weights licence.

## Detection & Matching Rules

### Manual Detection (`faces.detect`, **Library ▸ Detect Faces**)
- Runs MediaPipe on upright, uncropped default-settings photo (1280 px + `fine` overlapping half-size tiles → ≥60 px faces).
- Uses FaceMesh 5 landmarks (irises, nose tip, mouth corners), falling back to BlazeFace keypoints on strong profiles.
- Default `score`: 0.65; `maxFaces` caps output; `apply: false` dry-runs.
- Replaces earlier automatic detections only; preserves XMP/manual/named boxes; skips duplicates; 1 undo step; writes no XMP.

### False-Detection Quality Gates
- **Settings ▸ Faces ▸ Detection sensitivity / Confidence required:** default `0.75`, range `0.65–0.95` (`faces.matching {"detectionScore": 0.85}`, `null` resets). Applies to `Detect Faces` and future scans without removing existing regions.
- Drops candidates `<24 px` on either side before landmarking/recognition.
- Requires `≥0.90` confidence when FaceMesh does not confirm; rejects FaceMesh results that drift onto a neighbouring face.

### Recognition Matching & Background Scan
- **Alignment & mirror averaging:** Every scan aligns faces using the 5 detector landmarks when a detection overlaps the box by `≥0.3`. A box no detection matches (a loose XMP or hand-drawn box, a face the detector missed) is searched by FaceMesh itself, as if the detector had found an upright face filling it, and aligned by those landmarks when they belong to the box (centred in it, 0.4–2× its size); where FaceMesh places none there the face is left out of matching (no embedding: never suggested, never counted toward a person), since a face cut by its box passes the bar against strangers far too often; only without the face model is a face still cut by its box (#1616; face index file version 4, so every face is embedded once more after updating). By default (`faces.matching` `mirrorAverage: true`, cache tag `+mirror`, #1920), embeds normal + horizontally mirrored crops and averages them. On 1,800 LFW pairs (AuraFace v1 @ 0.40): match rate `93.1% → 94.3%` (`89.3% → 92.9%` at 37 px; `76.8% → 82.4%` at 24 px; 0 false pairs).
- **Storage:** `<library>/face-embeddings-<model id>.bin` (per-model, isolated per library, never in catalog or XMP).
- **Manual review offline:** Pausing/disabling background scanning preserves loupe/People suggestions and review queues over already-indexed faces.
- **Background scan flow (`faces.pump`):**
  - Photos with named faces go first. Raws decode embedded preview; other files render at 2048 px.
  - Photos without boxes are detected (`"Detected by MediaPipe Face Landmarker"`; old YuNet photos re-scanned once) and recorded in `face-scanned.bin` (internal bookkeeping, no undo step, no sidecar).
  - **Pacing** (via `faces.pump`, ~20 Hz when active, few/min idle): dragging/typing/scrolling = paused; pointer moving/minimized = light (1 photo, 2 threads); idle 3 s / unfocused = normal (50% threads); idle viewing Settings ▸ Faces or People = full (80% threads). Uses dedicated worker pools separate from loupe/export.
  - **Memory cap:** ~180 MB per in-flight photo; scan gets ≤50% of budget (`min(25% RAM, 16 GiB)` or cgroup limit or `CHROMAFORGE_MEMORY_MB`) ≈ 4 photos per 1.5 GiB (8 concurrent doubled peak 1.1 → 2.0 GB). `CHROMAFORGE_FACE_THREADS` overrides.
  - **Earlier scan throughput** (different runner, 32 threads): 6.4 / 6.0 / 1.8 photos/s (full/normal/light); 184-photo library (73 detected) took ~29 s (~6/s).

## People View & Review

- **Categories:**
  - **Unknown:** unnamed, unsuggested faces. Similarity grouping runs in background under numbered **Unknown group** headings + **Other unknown faces**.
    - Actions: **Select group**, **Select look-alikes**, **Remove from similarity groups** / **Restore automatic grouping** (persisted across sessions), Shift-click range, **Select all**.
    - Threshold toggle: **Loose / Balanced / Strict** = `−0.10 / 0 / +0.10` relative to active model threshold (does not alter suggestion bar).
    - Display cap: 3,000 faces/page (groups/selection span all pages; heuristic representative comparison).
  - **Suggested:** grouped under candidate person (most waiting faces first, highest similarity first; `faces.unnamed {bySuggestion: true}` returns `groups` across all filtered pages, computed incrementally per `budgetMs` with `scan` progress).
    - **✓ Confirm all** (`faces.confirmSuggestions`, 1 undo step/5000 faces): names faces using current live suggestion.
    - **✗ Reject all** (`faces.rejectSuggestions`): keeps faces in Unknown, stores rejection in `people.json` (`faces.suggestionDecisions`, `faces.undoSuggestionDecision`).
    - **− Ignore** (`faces.ignore`, 1 undo step): converts to `RegionKind::IgnoredFace` (catalog format 14); excluded from People/detection/matching; **Restore N ignored faces** / `faces.ignored`.
  - **Confirmed:** person cards with photo counts.
- **Filtering & sorting:** `faces.unnamed {scope: "filter"}` and `faces.person {scope: "filter"}` follow sidebar filters (ignoring person filter). Person page sort (`person.sort`, `faces.person {sort}`): `photo` (import order, default), `oldest`, `newest`, `folder`, `faceSize`. Confirmed card sort (`people.sort`, UI only, persisted): `count` (most photos, default), `name`, `recent` (newest capture time first via `Person.latest`, undated last).
- **Rename / Merge:** `faces.renamePerson {from, to, merge?}` matches trimmed case-insensitively, updates all library faces (incl. ignored) as 1 undo step; refuses existing target name unless `merge: true`.
- **Person's page ("More"):**
  - Shows confirmed faces then unnamed candidates scoring `> 0.8 × model bar` and clearly ahead of other people by suggestion margin (checked best-first up to 4× page size).
  - `↑` button or `A` key (hover/focus) confirms that face and all shown non-hidden candidates with equal/higher score (1 undo step); `×` hides for session.
  - **Settings ▸ Faces ▸ Matching ▸ Ignore a person's odd faces** (`faces.matching` `skipOdd`, off by default): excludes confirmed faces with cosine `< 0.3` to person mean unless <3 remain.
- **Accuracy & Alignment:**
  - Marble busts (755 named faces, >5 s apart): SFace 95.5% top-1 (~97% @ 0.55); AuraFace 94.7% (~97% @ 0.40). `faces.evaluate` runs leave-one-out check on user's library.
  - Alignment impact (3,360 LFW, 1,680 people, 5,641,440 non-match pairs, mirror avg off):

| Crop method | SFace own @ 0.55 | SFace stray | AuraFace v1 own @ 0.40 | AuraFace v1 stray |
| --- | ---: | ---: | ---: | ---: |
| Detector landmarks | 91.5% | 5 | 93.9% | 146 |
| Detector box, 1.5× padded (26.48.1–.2, #1616) | 63.0% | 77,472 | 91.0% | 361 |
| 1.9× offset box, 1.5× padded (<0.3 IoU fallback until version 4 of the index) | 88.8% | 2,847,334 | 72.1% | 1,005,680 |

Since the face index file's version 4 a box no detection matches is aligned by the landmarks FaceMesh places inside it. Spot check with SFace on five public-domain portraits of two people, each region drawn 1.2× the detector's box and moved off-centre: against faces aligned by the detector, the same person scored 0.72–1.00 aligned inside the box (0.73–0.99 aligned by the detector), 0.12–0.55 cut by the box; different people 0.08–0.27 aligned, up to 0.30 cut by the box.

## Face Thumbnails (`Session::face_job`)

- Square ~1.7× face box. Unedited raws slice largest embedded preview (`crates/engine/src/face_tiles.rs`, header+JPEG only, no sensor decode) when preview has ≥3/4 requested pixels (up to 2560 px) and matching aspect; otherwise develop render at smallest sharp source level.
- **5400 rpm USB disk benchmark** (4% & 10% face boxes, 176 & 352 px tiles): α1 ARW (74 MB) `70.6 MiB / 0.77–0.92 s → 7.8 MiB / 0.20–0.26 s`; A7S III ARW (25 MB) `24.3 MiB / 0.38–0.56 s → 1.1 MiB / 0.04–0.09 s`; 2–6/255 level diff vs develop path.
- **Cache:** `<library>/thumbs/` (LRU under Settings ▸ Performance cache budget), keyed by content hash, settings+face crop (using the active recognition model's detector view box when present), tile size (rounded up to 16 px multiples), renderer version, and camera profiles. A smaller requested tile size reuses an existing larger cached tile of the same face.
- **Pre-build:** **Library ▸ Faces ▸ Build Face Thumbnails** (`faces.buildThumbnails {edge?, lanes?, wait?, status?, cancel?}`): loads the active recognition model's on-disk face index first so CLI and UI runs share cache keys; skips cached and larger-reusable tiles by header lookup and reports `cached`, `reused`, `rendered` and `indexEntries` (default CLI `edge: 256`, 2 background lanes, `lanes` 1..8 with `wait: true`, cancellable activity row).

## Commands

- Models: `faces.models.list`, `faces.models.inspect {path}`, `faces.models.install {path, acknowledged: true, activate?}`, `faces.models.download {id, acknowledged: true}`, `faces.models.downloads`, `faces.models.downloadCancel {id}`, `faces.models.remove {id}`, `faces.models.select {id}`
- Scan & maintenance: `faces.enable {enabled?}`, `faces.detect {ids?, apply?}`, `faces.index {budgetMs?, ids?}`, `faces.maintain {mode?, scope?, faces?, ids?, folder?, folders?, album?, albums?, includeSubfolders?, minScore?, behavior?}`, `faces.scanStatus`, `faces.reset {confirmed: true}`, `faces.pump`, `faces.pause`, `faces.resume`, `faces.clearIndex`, `faces.restart`, `faces.status`, `faces.gpu`
- People & matching: `faces.matching`, `faces.suggest {ids?, threshold?, margin?}`, `faces.person {name, more?, sort?, scope?}`, `faces.unnamed {limit?, offset?, bySuggestion?, budgetMs?, clusterOffset?, scope?}`, `faces.splitUnknown {faces, split?}`, `faces.setName {id?, index, name}`, `faces.nameFaces {faces: [{photo, index}], name}`, `faces.renamePerson {from, to, merge?}`, `faces.confirmSuggestions {faces}`, `faces.rejectSuggestions {faces}`, `faces.undoSuggestionDecision {faces}`, `faces.suggestionDecisions {photo?}`, `faces.ignore`, `faces.ignored`, `faces.evaluate`, `faces.buildThumbnails {edge?, lanes?, wait?, status?, cancel?}`
- Prototypes (stored per model beside library, never in XMP/exports): `faces.trainPrototypes {faces?, people?, scope?, maxPerPerson?, replace?, merge?, recognizeAfter?}` (returns `excludedFaces`, `excluded`, `stale`), `faces.prototypes {name?}`, `faces.clearPrototypes {people?}`

## Retouch (MediaPipe Face + Selfie Multiclass)

- **Find Blemishes** (**Edit ▸ Retouch ▸ Blemishes ▸ Find Blemishes**, `spot.findBlemishes`, `crates/pipeline/src/blemish.rs`, `crates/engine/src/cmd/retouch.rs`, ported from OneSlips): adds heal spots (applied before Smooth Skin) on dark/red round skin spots within Selfie Multiclass skin mask + FaceMesh cutouts (eyes/lashes, brows, lips, lower nose). Skips profiles without landmarks and faces `<160 px` in 1600 px analysis image; suppresses faces with >14 candidates; caps at `maxPerFace: 6`. `body: true` (**Include body skin**) checks shoulders/arms/back at face scale (suppresses >10 candidates).
- **Smooth Skin** (**Edit ▸ Retouch ▸ Skin**, `skin.smooth`, `skin.set`, `skin.find`, `skin.status`, `crates/pipeline/src/skin.rs`, ported from OneSlips): scene-linear frequency separation scaled to per-face eye distance; sliders `Amount`, `Texture`, `Even Tone`, `Redness`, `Reduce Shine`; targets `Face | Body | Both`, `All` or person 1–4 (left-to-right). Analysis cached on photo without undo step; presets/copy/sync carry sliders only.
- **Teeth** (**Edit ▸ Retouch ▸ Teeth**, `retouch.set {section: "teeth", whiten?, brighten?, person?}`, `retouch.off`, `retouch.find`, `retouch.status`, `crates/pipeline/src/retouch.rs`, `crates/engine/src/segment/parts.rs`, ported from OneSlips): uses People `Teeth` part for everyone or person 1–4. `Whiten` shifts R/G and G/B log ratios toward neutral + slight lift; `Brighten` lifts up to ~0.5 EV. Applied scene-linearly after Smooth Skin and before exposure/tone/colour (GPU reads linear buffer back for Teeth so CPU/GPU match). Controls: `retouch.teethWhiten`, `retouch.teethBrighten`, `retouch.teethPerson`; analysis cached in `retouch_analysis` per orientation without undo step; never copied across photos.
