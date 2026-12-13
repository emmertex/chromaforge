# Shared AI backend

Shared queue/device/model backend (`crates/ml`, `lcc-ml`, L3) for semantic search (#487), aesthetic scores (#488), culling (#489), and orientation (#490) (plan on #491).

## `crates/ml` (`lcc-ml`, L3)

- **Device (`device.rs`):** `Preference::Auto` probes GPU on worker thread before first job (panic → `"no GPU"`, reason in `Device::why_cpu`); `Preference::Cpu` skips GPU.
- **Queue (`queue.rs`):** Single `ml-queue` worker; priority `Interactive` > `Background`; duplicate key (e.g. `"embed:1234"`) replaces queued job; `Queue::drain` routes by key prefix.
  - Cancel: `cancel(key)` / `cancel_all()`, checked via `Ctx::cancelled()` / `Ctx::check()?`.
  - Fallback: `JobError::Device` retries job on CPU and locks queue to CPU until preference changes.
  - Resilience: Panics yield `Outcome::Failed` (worker continues); full queue returns `SubmitError::Full`; undrained results cap and drop oldest with warning; wasm32 runs 1 job per `drain` call; drop signals cancel without join.
- **Activity (`Rows` / `Row`):** Single batch row while queued/running; ✕ sets cancel flag; disappears when empty.
- **Manifests (`manifest.rs`, `known.rs`):** Models in `<config>/ml-models/<id>` or `CHROMAFORGE_ML_MODELS` with `manifest.json` (`embedder` | `aestheticHead` | `orientationHead`, arch, dim, `InputSpec`, `Licence`, `Commercial`, file sizes + SHA-256 verified by `ModelManifest::verify_dir`). Known: `clip-vit-b32-laion2b` (`laion/CLIP-ViT-B-32-laion2B-s34B-b79K`, MIT, `Commercial::Yes`, pinned rev + SHA-256).
- **CLIP (`encoder.rs`, `tokenizer.rs`, `weights.rs`, `clip.rs`):** Clean-room MIT `candle-core` CPU reference. GPU runs full vision/text towers in one wgpu submit via `accel::Accelerator` (`crates/gpu/src/clip.rs`, `wgsl/clip.wgsl`; Vulkan/DX12/Metal), reading back `[batch, embed_dim]`; each tower validated against CPU (`accel::agree`), falling back via `JobError::Device`. `.safetensors` loader validates shapes, bounds, and finiteness (`NaN`/`Inf` rejected); byte-level BPE (`vocab.json` + `merges.txt`).
- **Embedding store (`store.rs`):** `ml-embeddings-<id>.bin` beside library (rebuildable, outside `catalog.json`). L2-normalized `f32` keyed by `(photo_id, fingerprint)`, crash-safe against torn tails, resets on `tag` (`<id>@<sha256-prefix>`) or dim change, atomic `.tmp` write.

## Engine (`crates/engine/src/ml.rs`, `crates/engine/src/cmd/ml.rs`)

- **GPU selection:** Follows `CHROMAFORGE_GPU`, `CHROMAFORGE_GPU_BACKEND`, `app.gpu`, and `AppSettings::ml_device` / `ml.status {device}`; `CHROMAFORGE_ML_DEVICE=cpu` forces CPU (`auto` default).
- **Indexing (`ml.pump`):** Activity row kind `mlIndex` (`"Indexing photos · 37 of 200 · 2 failed"`, detail filename, pause button + gear → `app.settings {section: "semanticSearch"}`; paused idle state keeps resume row). Paces via `faces_index::Pace` (`fast` / `idle` / `pause`) + `memory::work_gate`, decodes thumbnails on worker, encodes batches ≤ 4 on `ml-queue`.
- **Commands:**
  - `ml.status {preference?: auto | cpu}` → device, queue counts, `enabled`, `modelId`, `modelInstalled`, `indexedPhotos`, `unindexedPhotos`, `onnxRuntime`.
  - `ml.enable {enabled: bool}` → persisted in models `settings.json` (default on). Off: keeps index, clears active description filter, hides AI button, refuses `search.semantic` & `library.filter {semantic}`.
  - `ml.indexStatus` (`state`: `off`|`idle`|`indexing`|`paused`|`complete`, `done`/`total`), `ml.pause` (persisted), `ml.resume`, `ml.clearIndex` (deletes `ml-embeddings-*.bin`, stays paused), `ml.restart`.
  - `ml.models.{list, install, select, remove, download, downloads, downloadCancel}` (requires explicit licence ack).
  - `ml.pump {pace?: fast | idle | pause}`, `ml.index {ids?, wait?, batchSize?}`.
  - `search.semantic {text, limit?, minScore?, scope?: all | filtered | selected, filter?: bool, clear?: bool}` → cosine similarity ranking; `filter: true` / `library.filter {semantic: text}` composes with ratings/flags/labels/keywords/folders and auto-refreshes on `ml.pump` batches (#487).
- **UI (`topbar.rs`, `modern_library.rs`, `ml_models.rs`, `settings.rs`):** `search:ai`, `modern:search:ai`, `AI search: “…”` chip, hardware selector (Settings ▸ AI Models & Performance), `dialog.aiModels`.

## ONNX Runtime & orientation detection

- **ONNX Runtime (`crates/onnxrt`, [`onnxruntime.md`](onnxruntime.md), `crates/ml/src/onnx.rs`):** CLIP vision tower built in-memory as opset-17 ONNX from CPU weights (no second download); tried before wgpu in `clip_accelerator_for` and CPU-verified. Text tower stays on wgpu.
- **TensorRT (optional, NVIDIA):** ONNX Runtime sessions can prefer the TensorRT provider (Settings ▸ AI Models); FP16 engines are cached by model/runtime/device/input shape and a failed or unsupported build falls through to the usual providers. An externally installed TensorRT-enabled ONNX Runtime can be selected and probed in Settings ▸ Performance without bundling it. Face recognition can separately opt ONNX embedding models into TensorRT from Settings ▸ Faces (checked against the Rust reference, safe fallback); Face detection/FaceMesh remain TFLite (#2031).
- **Orientation (`crates/ml/src/orient.rs`, `crates/engine/src/ml_orient.rs`, #490):**
  - `photo.autoOrient {ids?, minConfidence?, apply?, wait?}` (Photo ▸ Rotate & Flip ▸ Auto Orient (AI)): renders 448 px long edge, embeds 0°/90°/180°/270° CW in one `orient:<id>` batch, classifies via `orientationHead` (`4 × embed_dim` + bias JSON; version/shape/finite checked), log-prob pools across 4 views, applies turns ≥ threshold as one `"Auto Orient"` history step (rotates crop/masks; skips manually rotated photos) only if all photos succeed. Activity row `mlOrient` (`"Detecting orientation · n of m"`).
  - `ml.orientation.fit {ids?, out?, steps?, wait?}`: full-batch softmax regression on upright library photos; 1-in-5 hash holdout picks lowest threshold achieving 98% accuracy, then refits all; saves `<models>/orientation-<model id>.json` (matched by exact `embedder` tag). `wait: false` runs async under `mlOrient` (Settings ▸ AI Models ▸ Orientation classifier).
  - `ml.orientation.clear`, `ml.orientation.status`; `lcc_ml::orient::builtin` slot exists (none bundled yet).

## AI keywords (#1945)

- **`lcc_ml::tags`:** zero-shot keywords from CLIP. Each vocabulary word is embedded as `"a photo of <word>"` by the text tower; a photo's search embedding is compared with each by cosine, and `pick` keeps words with cosine ≥ `minScore` (0.20) **and** ≥ `minZ` (2.0) standard deviations above the photo's mean over the vocabulary, best first, at most `maxKeywords` (8). Built-in vocabulary `BUILTIN` (~330 original everyday subjects); user `extra` and `banned` lists; `vocabulary_key` fingerprints a list.
- **Engine (`crates/engine/src/ml_tags.rs`):** `photo.aiKeywords {ids?, skipTagged?: true, apply?: true, writeFiles?, maxKeywords?, minScore?, minZ?, parent?, extra?, banned?, builtin?, wait?}`: words job `aikw:words` (vectors cached per model tag + list), photos not yet in the search index queued at interactive priority, then one `"AI Keywords"` `SetMeta` batch. Skips photos that already have keywords. Sidecars written with `writeFiles` or XMP auto-write, after the queued automatic writes settle and as every automatic write does (`ForeignChange::Respect`): a sidecar another app changed that the library has not read is left as it is, the photo is marked as a conflict, and it is named both in `fileErrors` (`{id, error}`) and in the typed `leftAsIs` list (photo ids); a deleted sidecar is written again. The UI's finish toast (`keywords_summary`) reads only `cancelled`, `error` and `taggedCount`, so it does not report these. Activity row `mlKeywords` (`"Finding keywords · n of m"`); background runs finish in `ml.pump` (`keywordsBusy`, `keywordsDone`).
- **`ml.keywords.settings {builtin?, extra?, banned?, maxKeywords?, minScore?, minZ?, parent?, reset?}`** → saved as `<models>/ai-keywords.json` (read capped, out-of-range values reset).
- **UI:** Metadata ▸ Find Keywords with AI; toast on finish; missing CLIP offers Settings ▸ AI Models.

## AI captions (#1945)

- **Model:** `onnx-community/Florence-2-base-ft` (Microsoft, MIT) at a pinned revision, int8 `*_quantized.onnx` graphs `vision_encoder`, `embed_tokens`, `encoder_model`, `decoder_model` (no past; SHA-256 from the HF LFS listing) + `vocab.json`/`merges.txt` (non-LFS, pinned by size). Downloaded on request into `<models>/florence2-base-ft` (`ml.captions.download {acknowledged:true}`, `ml.captions.status`, `ml.captions.remove`).
- **`lcc_onnxrt`:** sessions take int64 inputs too (`Input::i64`, `run_inputs`), type-checked against the graph.
- **`lcc_ml::bart`:** BART/GPT-2 byte-level BPE tokenizer (encode with bos/eos, decode skipping specials). **`lcc_ml::caption::Florence2`:** 768×768 ImageNet-normalised pixels → image features, prepended to the task prompt's embeddings → encoder → greedy decoder from `[eos, bos]` with no repeated trigram, stop at eos, at most 256 tokens. `Detail` = short / detailed / paragraph prompts.
- **Engine (`crates/engine/src/ml_captions.rs`):** `photo.aiCaption {ids?, detail?, overwrite?: false, apply?: true, writeFiles?, wait?, budgetMs?}`: one job `caption:<id>` per photo (768 px preview, model loaded lazily, GPU first then CPU), then one `"AI Captions"` step setting `meta.caption`. Sidecars as for keywords (`fileErrors`, `leftAsIs`; `captions_summary` reads only `cancelled`, `error` and `captionedCount`). Activity row `mlCaptions`; background runs finish in `ml.pump` (`captionsBusy`, `captionsDone`). Missing model → `ModelMissing(Captioner)`; the UI offers the download with its licence and size.
- **Tests:** toy Florence-layout graphs run through the real ONNX Runtime (`a_toy_model_in_the_real_layout_writes_its_caption`); the real model is not run in CI.
## AI aesthetic score (#488)

- **Head (`crates/ml/src/aesthetic.rs`):** `score = 1 + 9·sigmoid(w·e + b)` on the unit-length CLIP embedding the store already holds. **Prompts** head (zero-shot): mean good-caption minus mean bad-caption text embedding (`aesthetic::PROMPTS`, 5 pairs) × CLIP's logit scale 100, so `sigmoid` is the two-way softmax CLIP gives each pair (CLIP-IQA idea, Wang et al. 2023, reference only). **Fitted** head: ridge regression in logit space on the library's ratings (stars 1–5 → 2–10, reject → 1), pulled towards the prompts head (`λ·n·‖w − w0‖²`), λ chosen from a grid on a 1-in-5 hash holdout, exact Cholesky in `f64`, refitted on all; report: held-out Spearman, the prompts head's Spearman, MAE. ≥ 20 rated indexed photos, ≤ 20 000 sampled. JSON `aesthetic-<model id>.json` beside the models (version/shape/finite/embedder-tag checked, 1 MiB cap).
- **Session (`crates/engine/src/ml_aesthetic.rs`):** prompts head made once per model tag by an `aesthetic:prompts` job; `ml.pump` scores new embeddings and, after a head change, every photo (≤ 20 000 per pump), writing `Analysis.ai_aesthetic` (catalog format 27) with `apply_unrecorded` (no undo step) only where the score moved by ≥ 0.005. Commands `ml.aesthetic.{score, fit, clear, status}`; the fit runs as `aesthetic:fit` with activity row `mlAesthetic`. Sort `aiAesthetic`, smart-album field `aiAesthetic`, Settings ▸ AI Models ▸ AI aesthetic score.

## Next & tests

- **Next (#491):** culling proposals (#489, user-confirmed only), built-in CLIP ViT-B/32 orientation classifier + import option.
- **Tests:** `crates/ml/src/tests.rs` + unit tests across `manifest.rs`/`known.rs`/`store.rs`/`encoder.rs`/`tokenizer.rs`/`weights.rs`/`clip.rs`; `crates/engine/src/tests_ml.rs`; `crates/ui-egui/src/tests_filter_search.rs`.
