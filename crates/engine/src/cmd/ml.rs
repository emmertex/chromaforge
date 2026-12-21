//! The shared AI backend (#491): `ml.status`, `ml.enable`, `ml.models.*`, `ml.pump`, `ml.index`, `ml.orientation.*` (#490), `ml.aesthetic.*` (#488), and
//! `search.semantic`.
//! The queue, encoder and embedding store live in `crate::ml`.

use super::{CommandSpec, cmd};

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "ml.status",
            "AI Backend Status",
            [],
            None,
            "{preference?: auto | cpu, device?: string, onnxBackend?: auto | tensorrt} → {device: {kind: gpu | cpu, name, whyCpu} | null (until the first job), preference, deviceChoice, availableDevices, pending, running (the running job's key), done, failed, cancelled, threaded, enabled, modelId, modelInstalled, indexedPhotos, unindexedPhotos, onnxBackendPreference, onnxRuntime: {state: notLoaded | ready | unavailable, compiledIn, version?, library?, providers?, webgpu?, webgpuMissing?, reason?, configuredLibrary?, restartRequired}}: the shared queue the AI features (search embeddings, scores, culling, orientation) run their models through, on a worker thread with one `mlIndex` row in the activity stack while busy (its ✕ cancels the batch). `preference: cpu` keeps the jobs on the CPU; `auto` (the default, or `{ENV_PREFIX}_ML_DEVICE`) takes the GPU when GPU rendering may use one, and a job that fails on the GPU runs again on the CPU. `onnxBackend: tensorrt` prefers TensorRT for new ONNX GPU sessions and persists in app settings; incompatible models fall back to the normal GPU providers. `auto` restores the normal provider order. `configuredLibrary` is the saved ONNX Runtime library or bundle folder, `library` the one in use, and `restartRequired` (a flag) says the saved one waits for the next start of the app",
            super::always,
            |s, p| s.ml_status(p)
        ),
        cmd!(
            query "ml.onnxRuntime.configure",
            "Configure ONNX Runtime Library",
            [],
            None,
            "{path: string, probe?: bool} → {libraryOrFolder, runtime, probeError?, nvidiaGpuDetected, tensorRtAvailable, cudaAvailable, restartRequired, activeLibrary?}: select an externally installed ONNX Runtime library or a folder containing it, or pass an empty string for automatic discovery; the path is always saved, and `restartRequired` says whether it waits for the next start of the app (a shared library cannot be swapped once it is loaded); `probe: true` loads the runtime and checks its TensorRT/CUDA providers and detected NVIDIA adapters; the app does not download or install the library or dependencies",
            super::always,
            |s, p| s.ml_onnx_runtime_configure(p)
        ),
        cmd!(
            query "ml.enable",
            "Enable Background AI Indexing",
            [],
            None,
            "{enabled: bool} → {enabled}: turn semantic search and its background photo indexing on or off (saved in the models folder; on unless switched off, except on Android, where it is off until switched on). Off: nothing is indexed, `search.semantic` and `library.filter {semantic}` are refused, and a description filter on the grid is cleared; the index already made is kept",
            super::always,
            |s, p| s.ml_enable(p)
        ),
        cmd!(
            query "ml.indexStatus",
            "Search Indexing Status",
            [],
            None,
            "{} → {enabled, paused, state: off | idle | indexing | paused | complete, done, total, indexedPhotos, unindexedPhotos}: how far background indexing for semantic search is",
            super::always,
            |s, _| s.ml_progress()
        ),
        cmd!(
            "ml.pause",
            "Pause Search Indexing",
            [],
            None,
            "{} → {enabled, paused}: pause background indexing for semantic search (the photo being embedded waits, nothing new starts); it stays paused across restarts until `ml.resume`",
            super::always,
            |s, _| s.ml_set_paused("ml.pause", true)
        ),
        cmd!(
            "ml.resume",
            "Resume Search Indexing",
            [],
            None,
            "{} → {enabled, paused}: resume paused background indexing for semantic search",
            super::always,
            |s, _| s.ml_set_paused("ml.resume", false)
        ),
        cmd!(
            "ml.clearIndex",
            "Clear Search Index",
            [],
            None,
            "{} → as ml.indexStatus: drop this library's semantic search index (every photo's embedding, of every model) and pause indexing. Destructive: frontends ask first",
            super::always,
            |s, p| s.ml_clear_index(p)
        ),
        cmd!(
            "ml.restart",
            "Restart Search Indexing",
            [],
            None,
            "{} → as ml.indexStatus: drop the semantic search index (as ml.clearIndex) and index the library again from the start (resumes paused indexing)",
            super::always,
            |s, p| s.ml_restart(p)
        ),
        cmd!(
            query "ml.models.list",
            "List AI Models",
            [],
            None,
            "{} → {models: [{id, name, role, versionTag, embedDim, sizeBytes, licence: {spdx, commercial, url, attribution}, notes, installed, selected, download}], selectedEmbedder}: known and installed AI models in `<config>/ml-models`",
            super::always,
            |s, p| s.ml_models_list(p)
        ),
        cmd!(
            query "ml.models.install",
            "Install AI Model Directory",
            [],
            None,
            "{path: string, select?: true} → model manifest info: verify `manifest.json` and every declared file's size and SHA-256 in `path`, install into `<config>/ml-models/<id>`, and select as the active embedder when `select` is true",
            super::always,
            |s, p| s.ml_models_install(p)
        ),
        cmd!(
            query "ml.models.select",
            "Select Active AI Model",
            [],
            None,
            "{id: string | null} → {selectedEmbedder}: choose which installed embedder model is used for background indexing and semantic search",
            super::always,
            |s, p| s.ml_models_select(p)
        ),
        cmd!(
            query "ml.models.remove",
            "Remove Installed AI Model",
            [],
            None,
            "{id: string} → {id, removed: bool}: delete an installed AI model directory from `<config>/ml-models/<id>`",
            super::always,
            |s, p| s.ml_models_remove(p)
        ),
        cmd!(
            query "ml.models.download",
            "Download Known AI Model",
            [],
            None,
            "{id: string, acceptLicence: true} → {id, name, sizeBytes, licence, state}: download a known open-weights AI model in the background with SHA-256 verification and a cancellable `download` row in the activity stack",
            super::always,
            |s, p| s.ml_models_download(p)
        ),
        cmd!(
            query "ml.models.downloads",
            "AI Model Downloads Status",
            [],
            None,
            "{} → {downloads: [{id, state, bytes?, total?, error?}]}: status of AI model downloads started in this session",
            super::always,
            |s, p| s.ml_models_downloads(p)
        ),
        cmd!(
            query "ml.models.downloadCancel",
            "Cancel AI Model Download",
            [],
            None,
            "{id: string} → {id, cancelled: bool}: cancel a running AI model download or clear a finished/failed one",
            super::always,
            |s, p| s.ml_models_download_cancel(p)
        ),
        cmd!(
            query "ml.pump",
            "Pump Background AI Indexing",
            [],
            None,
            "{pace?: pause | light | normal | full} → {ready, enabled, paused, added, indexedPhotos, pending, running, done, failed}: drain finished embeddings into the library's embedding store and queue unindexed photos on the background AI worker",
            super::always,
            |s, p| s.ml_pump(p)
        ),
        cmd!(
            query "ml.index",
            "Index Photos for AI Features",
            [],
            None,
            "{ids?: [PhotoId], wait?: false, budgetMs?: 30000} → {queued, indexedPhotos, unindexedPhotos, inFlight}: queue unindexed library photos (or `ids`) on the AI worker and optionally wait up to `budgetMs` for completion",
            super::always,
            |s, p| s.ml_index(p)
        ),
        cmd!(
            query "ml.orientation.status",
            "Orientation Detection Status",
            [],
            None,
            "{} → {classifier: {available, modelInstalled, origin?: fitted | builtIn, embedder?, minConfidence?, source?, report?, path?, fittedAt?, reason?}, running: {checked, total} | null, fitting: {phase: embedding | fitting, checked, total, failed} | null, last: (the last finished photo.autoOrient answer) | null, lastFit: (the last finished ml.orientation.fit answer) | null, libraryPhotos}: which classifier AI orientation detection uses, whether a fit is running, and how the last runs went",
            super::always,
            |s, p| s.ml_orientation_status(p)
        ),
        cmd!(
            query "ml.orientation.fit",
            "Fit Orientation Classifier",
            [],
            None,
            "{ids?: [PhotoId], out?: path, steps?: 600, wait?: true, budgetMs?: 21600000} → {done, path, embedder, photos, failed, notReached, minConfidence, report: {photos, holdoutPhotos, viewAccuracy, photoAccuracy, thresholds: [{minConfidence, coverage, accuracy}]}} (or {done: false, queued, checked, total, phase} when `wait: false`): fit AI orientation detection's classifier on the library's photos (or `ids`) as they are shown now, taken to be upright: each is rendered, turned four ways and embedded by the active CLIP model, then a 4-way linear classifier is fitted, measured on one photo in five held out, and saved as `<models>/orientation-<model id>.json` (or `out`), where photo.autoOrient uses it. With `wait: false` it runs in the background with a `mlOrient` activity row (its ✕ cancels it) and finishes via `ml.pump`. Only the fitted numbers are kept, never the photos",
            super::always,
            |s, p| s.ml_orientation_fit(p)
        ),
        cmd!(
            query "ml.orientation.clear",
            "Clear Orientation Classifier",
            [],
            None,
            "{} → {removed, path?}: delete the fitted orientation classifier file for the active CLIP model so a new one can be fitted",
            super::always,
            |s, p| s.ml_orientation_clear(p)
        ),
        cmd!(
            "photo.aiKeywords",
            "Find Keywords with AI",
            ["Metadata"],
            None,
            "{ids?, skipTagged?: true, apply?: true, writeFiles?: false, maxKeywords?, minScore?, minZ?, parent?, extra?, banned?, builtin?, wait?: false, budgetMs?: 120000} → {done, checked, total, taggedCount, skipped, words, photos: [{id, keywords: [{keyword, score, z}], added: [keyword]}], failed: [{id, error}], written: [path], fileErrors: [{id, error}], leftAsIs: [id]} (or {done: false, queued, skipped} while it runs; {done, cancelled} when stopped): give the selected photos (or `ids`) keywords chosen on this machine by the active CLIP model: each word of the vocabulary (the built-in list of everyday subjects plus your own words, without banned ones; see ml.keywords.settings) is compared with the photo's search embedding, and the words that stand out are added to its keywords in one undoable \"AI Keywords\" step. Photos that already have keywords are skipped (`skipTagged: false` does them too). The keywords are written to the photos' XMP sidecars with `writeFiles: true` or when XMP auto-write is on. Runs in the background with a `mlKeywords` row in the activity stack (its ✕ stops it, nothing is added) and finishes via `ml.pump` (`keywordsDone`); `wait: true` waits for the answer; `apply: false` only reports. The other fields override the saved settings for this run. Needs the CLIP model (Settings ▸ AI Models); not in the web build",
            super::has_selection,
            |s, p| s.photo_ai_keywords(p)
        ),
        cmd!(
            query "ml.keywords.settings",
            "AI Keyword Settings",
            [],
            None,
            "{builtin?: bool, extra?: [word] | \"a, b\", banned?: [word] | \"a, b\", maxKeywords?: 1..50, minScore?: -1..1, minZ?: 0..10, parent?: keyword | null, reset?: false} → {builtin, builtinWords, extra, banned, maxKeywords, minScore, minZ, parent, words, running, last}: read or change what photo.aiKeywords uses, saved beside the AI models (`ai-keywords.json`): the built-in word list on or off, your own words, words never given, at most how many keywords a photo gets (default 8), the least CLIP similarity a word needs (default 0.20), how far above the photo's average similarity over all the words it must be in standard deviations (default 2.0), and a keyword to put the AI keywords inside (`AI` gives `AI|dog`; default none)",
            super::always,
            |s, p| s.ml_keywords_settings(p)
        ),
        cmd!(
            "photo.aiCaption",
            "Write Captions with AI",
            ["Metadata"],
            None,
            "{ids?, detail?: short | detailed | paragraph (default detailed), overwrite?: false, apply?: true, writeFiles?: false, wait?: false, budgetMs?: 300000} → {done, checked, total, captionedCount, skipped, detail, device, photos: [{id, caption, applied}], failed: [{id, error}], written: [path], fileErrors: [{id, error}], leftAsIs: [id], ok?, error?} (or {done: false, queued, checked, skipped} while it runs; {done, cancelled} when stopped): write a caption for the selected photos (or `ids`) with Florence-2 through ONNX Runtime on this machine (graphics card when it can, else CPU), into each photo's Caption, as one undoable \"AI Captions\" step. Photos that already have a caption are skipped unless `overwrite`. Written to the XMP sidecars with `writeFiles: true` or when XMP auto-write is on. Runs in the background with a `mlCaptions` row in the activity stack (its ✕ stops it, nothing is written) and finishes via `ml.pump` (`captionsDone`); `wait: true` waits for the answer; `apply: false` only reports. Needs the caption model (ml.captions.download) and ONNX Runtime (desktop builds)",
            super::has_selection,
            |s, p| s.photo_ai_caption(p)
        ),
        cmd!(
            query "ml.captions.enabled",
            "Write Captions with AI",
            [],
            None,
            "{enabled?: bool} → {installed, enabled}: enable or disable the downloaded caption model (off by default)",
            super::always,
            |s,p|s.ml_captions_enabled(p)
        ),
        cmd!(
            query "ml.captions.status",
            "AI Caption Model Status",
            [],
            None,
            "{} → {modelId, installed, path, licence, url, attribution, sizeBytes, download: {state: running | done | failed | cancelled, bytes?, total?, error?} | null, onnxRuntime: {available?, reason?}, running: {checked, total} | null, last}: whether the AI caption model (Florence-2-base-ft, MIT, about 275 MB) is installed, its download, and the last photo.aiCaption run. The query never loads ONNX Runtime: `available` says whether this build can use it (it is left out while the runtime has not been loaded yet, because that is not known without loading it), and `reason` says why not when it cannot",
            super::always,
            |s, p| s.ml_captions_status(p)
        ),
        cmd!(
            query "ml.captions.download",
            "Download AI Caption Model",
            [],
            None,
            "{acknowledged: true, cancel?: false} → as ml.captions.status: download Florence-2-base-ft (Microsoft, MIT licence, about 275 MB) from Hugging Face at a pinned revision into the models folder, its graphs checked against pinned SHA-256 digests, with a row in the activity stack (its ✕ cancels). `acknowledged: true` says the licence was shown; `cancel: true` stops a running download",
            super::always,
            |s, p| s.ml_captions_download(p)
        ),
        cmd!(
            query "ml.captions.remove",
            "Remove AI Caption Model",
            [],
            None,
            "{} → {removed}: delete the downloaded AI caption model",
            super::always,
            |s, p| s.ml_captions_remove(p)
        ),
        cmd!(
            query "ml.aesthetic.status",
            "AI Aesthetic Score Status",
            [],
            None,
            "{} → {modelInstalled, head: {available, origin?: prompts | fitted, embedder?, source?, report?: {photos, holdoutPhotos, holdoutSpearman, priorSpearman, holdoutMae, l2}, path?, reason?}, scoredPhotos, ratedPhotos, minRatedPhotos, backlog, fitting, lastFit}: which head the AI aesthetic score (1..10, `Analysis.ai_aesthetic`) uses, how many library photos are scored, and how the last fit went",
            super::always,
            |s, p| s.ml_aesthetic_status(p)
        ),
        cmd!(
            query "ml.aesthetic.score",
            "Score Photos (AI Aesthetic)",
            [],
            None,
            "{ids?: [PhotoId], wait?: true, budgetMs?: 120000} → {done, photos, scored, changed, notIndexed, head, scores?: [{id, score}]} (or {done: false, queued, photos} when `wait: false`): score the library's photos (or `ids`) 1..10 from their CLIP embeddings now, indexing the ones that aren't within the budget. Scores are kept on the photos (sort by AI Aesthetic, smart-album field AI Aesthetic Score) and kept up by `ml.pump` as photos are indexed, without undo steps",
            super::always,
            |s, p| s.ml_aesthetic_score(p)
        ),
        cmd!(
            query "ml.aesthetic.fit",
            "Fit AI Aesthetic Score to My Ratings",
            [],
            None,
            "{wait?: true, budgetMs?: 120000} → {done, ok, path, embedder, photos, notIndexed, report: {photos, holdoutPhotos, holdoutSpearman, priorSpearman, holdoutMae, l2}} (or {done: false, photos, notIndexed} when `wait: false`): fit the AI aesthetic score to the library's star ratings (1–5 stars → 2–10) and rejects (→ 1) on indexed photos (at least 20), starting from the zero-shot prompts head, measured on one photo in five held out, and saved as `<models>/aesthetic-<model id>.json`; every photo is then rescored with it. With `wait: false` it runs in the background with a `mlAesthetic` activity row (its ✕ cancels it) and finishes via `ml.pump`. Only the fitted numbers are kept, never the photos",
            super::always,
            |s, p| s.ml_aesthetic_fit(p)
        ),
        cmd!(
            query "ml.aesthetic.clear",
            "Reset AI Aesthetic Score",
            [],
            None,
            "{} → {removed, path?}: delete the AI aesthetic head fitted to your ratings for the active CLIP model; photos are rescored with the zero-shot prompts head",
            super::always,
            |s, p| s.ml_aesthetic_clear(p)
        ),
        cmd!(
            query "search.semantic",
            "Semantic Photo Search",
            [],
            None,
            "{text: string, topK?: 50, threshold?: -1.0, scope?: all | filtered | selected, filter?: false, clear?: false} → {query, modelId, hits: [{id, score}], indexedPhotos, pendingPhotos}: encode `text` with the active CLIP text tower at interactive priority, rank library photos by cosine similarity, and optionally filter the library grid (`filter: true`)",
            super::always,
            |s, p| s.search_semantic(p)
        ),
    ]
}
