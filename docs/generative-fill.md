# Content-aware and generative fill

## Remove Tools

| Tool | Behavior | Source |
|---|---|---|
| **Remove** | Click = content-matched Heal (re-picks on move); painted stroke = Content-Aware Fill | Auto |
| **Content-Aware** | Local AI network (MI-GAN default, LaMa optional), `crates/inpaint` | None |
| **Generative** | FLUX.2 klein on this computer, or a cloud image model (BYO API key); off until set up; sends only on **Generate** | None |
| **Heal** | Gradient-domain (Poisson) blend: source texture + destination boundary tone/colour | Pin (auto-initialized) |
| **Clone** | Direct source copy with soft edge | Pin |

Panel opens on last-used tool. Painted strokes make the spots; the panel has no button that fills or generates into a mask. The `spot.fromMask` command turns an existing mask into a dab-based spot and removes the mask (undoable).

## Content-Aware (Fill) — `crates/inpaint`

Local inpainting network; no account. Pure-Rust ONNX interpreter (`crates/inpaint/src/nn`, CPU threads, candle `gemm`;
every size checked, damaged file = error, never a crash). LaMa runs on [ONNX Runtime](onnxruntime.md) when available,
else the interpreter; both give ORT's pixels on the test picture (`cargo test -p lcc-inpaint`, files via
`LCC_TEST_MIGAN_ONNX` / `LCC_TEST_LAMA_ONNX`).

| Network | Licence | Size | Speed (512 window, CPU) | Use |
|---|---|---|---|---|
| **MI-GAN** (Picsart AI Research) | MIT (code + weights) | 28 MB | ~2 s | default; fetched on first Content-Aware use |
| **LaMa** (big-lama) | Apache-2.0 | 208 MB | ~2 s ORT, ~25 s interpreter | optional: Settings ▸ AI Models, or Content-Aware in the Remove panel |

- Until MI-GAN arrives (activity row) spots get a smooth stand-in fill (memory only; retried next session); LaMa chosen
  but absent → MI-GAN. Both trained on Places2 (research dataset): check its terms before a release.
- **Window:** square around the spot, ≥ 512 photo px and ≥ 3× the hole's long side (MI-GAN blacks out holes over half
  its window), scaled to 512²; only hole pixels replaced at full resolution. Zoomed pieces each hold the whole window,
  so pieces fill alike.
- **Light:** encoded to display values and back; above-white scaled into range and restored.
- **Grain:** the photo's noise, measured on the ring around the spot, is added (not for Cable spots).
- **Caching:** keyed by box pixels + model + window (`model::context`); near-identical renders (loupe, 1:1, drafts,
  export, Opacity/Feather drags) reuse one run; disk cache across sessions.
- Fill/Generate grow the painted radius 12 % + 1 px (soft edge, shadow start); the network fills one extra pixel.
- **Commands:** `ai.models.setFillModel {model: migan|lama}`, `ai.models.status` (`fillModel`, `fillModelInUse`),
  `ai.models.download {id: migan|lama}`.
- Measured (skin, grass, object on bokeh): PatchMatch smeared grass and ghosted the bokeh object; LaMa clean on all
  three; MI-GAN clean on skin/grass, dark smudge on bokeh → LaMa for large/busy areas.
- PatchMatch remains in `crates/inpaint` only for Expand's edge fill (`crop.fillEdges`).

## Remove modes

- **Generative**: cloud image model you choose and pay for (own API key). Off until set up; nothing is sent until you
  click **Remove** or **Generate**. The button decides what is asked, never the box's words:
  - **Remove**, box empty: erases the selection, continues the background (the service's erase model where it has one).
  - **Remove**, with text: instruction edit ("remove the red cup") inside the selection only. Services with no
    instruction edit (fal.ai) refuse in plain words; the text is never sent to an inpainting model (6 Dec: a
    removal with text went to FLUX.1 Fill and painted a red blob).
  - **Generate** (Generative Fill): invents what the text says ("add a tree", "add a shadow", "add a sunflare") inside
    the selection; needs text. Only pixels inside the selection are kept.

## Generative fill

### This computer: FLUX.2 [klein] 4B (`crates/genfill/src/local`, issue #1865)

Provider `local` ("This computer (FLUX.2 klein)", listed first): no key, cost or upload. Off by default. After downloading, enable it in Settings ▸ Generative Fill ▸ This computer (`genfill.consent {provider: "local", accept: true}`). Model
`flux2-klein` is installed (Settings ▸ AI Models, `ai.models.download {id: "flux2-klein", acknowledged: true}`; ~6.7 GB, files pinned by
size and SHA-256 in `lcc_segment::models::FLUX2_KLEIN`); needs the `onnxruntime` build feature and the library.

- **Model:** ONNX export `cgb/flux2-klein-4b-onnx-webgpu` (Apache-2.0, like BFL's weights): Qwen3-4B text encoder
  (int4), transformer (int8, f16 in/out), VAE encoder/decoder (f32). The 9B sibling is non-commercial: never offered.
- **Runtime:** `lcc_onnxrt::Session::load_file` (ONNX Runtime opens the `.onnx` itself, so the `.data` weight files
  beside it load), GPU first (WebGPU etc.), else CPU (minutes). Sessions kept loaded between fills
  (`lcc_genfill::local::unload` frees them).
- **Pipeline** (written from Diffusers' `Flux2KleinPipeline`): prompt in the Qwen3 chat template (thinking off), padded
  to 512 tokens; crop at ≤ 1024 px a side in whole 16 px tokens; the crop is VAE-encoded as is (`x₀`) and with the
  selection painted green (the reference image, time position 10, beside the generated tokens); 4 flow-matching Euler
  steps with the exponential dynamic shift; after each step tokens away from the selection go back to
  `(1 − σ)·x₀ + σ·ε`, so only the selection (plus one token of margin) is invented. Prompts per button as with
  FLUX.2 [pro] (green-marked). The engine then keeps only the hole's pixels, colour-matched, with grain.
- **Safety net:** the encoder's answer is read in any of the layouts an export may use (128-channel tokens, or the
  32/64-channel VAE latent, patched here); the first fill decodes `x₀` once and refuses the model in plain words if it
  doesn't come back as the crop (mean error > 8 %).
- **Tests:** tokenizer vs Hugging Face `tokenizers` on 169 texts (`bpe-check.json.z`), schedule vs Diffusers' numbers,
  and a whole fill on a stand-in model built in the test (runs where an ONNX Runtime library is found).
- **Not yet measured:** real-model quality and speed (needs the 6.7 GB download and a graphics card).

### Online providers

| Provider | Model (Generate / Remove with text / Remove empty) | Mask | Native crop | About | Uploads used for training |
|---|---|---|---|---|---|
| **OpenAI** (default) | gpt-image-2.6-sunburst edits (all three) | yes | 1024², 1536 × 1024, 1024 × 1536 | about $0.06 / image at medium quality, $0.07 for a square one (1,616 input tokens, measured 9 Dec on a 1.5 MP crop, once per request of up to 4; 1,372 output tokens, 1,756 square, from OpenAI's table for `gpt-image-2`, the dearest model in the list; $8 / $30 per million) | no (API); 30-day abuse retention |
| Black Forest Labs | FLUX.2 [pro] / FLUX.2 [pro] / FLUX Erase | none for FLUX.2: the crop is sent with the selection painted solid green | up to 2048 px | FLUX.2 [pro]: $0.03 first MP + $0.015 each further MP, for the output and again for the input picture: $0.075 for a 1.5 MP crop (measured 9 Dec). Erase: up to $0.03 first MP + $0.004 each further MP and per input MP. MP = 1,048,576 px, rounded up | **terms allow it**; no images of anyone under 18 |
| fal.ai | FLUX Fill / object removal | yes | up to 2048 px | Fill: up to $0.05 / MP (rounded up per image). Erase: $0.024 / request | not stated; Chromaforge asks fal not to store the request |

- **Retired:** Stability AI was offered until it retired the image endpoints the app called (10 December 2026). Asking for the provider `stability` says so. Edits made with it keep their patches and look the same. A Stability key saved earlier stays, unused, in `genfill-keys.json`; delete that entry or revoke the key in your Stability account.
- **Omissions:** Adobe Firefly (clean-room policy + enterprise API), Gemini image models (no pixel mask), Replicate (256 KB inline cap).
- **Provenance marks:** App extracts RGB pixels only (discards C2PA metadata in returned PNGs); pixel-embedded watermarks (e.g., SynthID) may survive in the patch, attenuated by colour matching and grain. Writing XMP AI-fill provenance is a follow-up.

### Setup, Keys & Consent
- **Keys:** Pasted in Settings ▸ Generative Fill or via `CHROMAFORGE_GENFILL_<PROVIDER>_KEY`. Saved in `<settings>/genfill-keys.json` (0600 on macOS/Linux; never in catalog, XMP, exports, logs, or command responses; `genfill.providers` shows source + last 4 chars; `genfill.setKey` & `spot.generate` unjournaled; key stripped from provider errors). The file is replaced whole under a lock (`genfill-keys.lock`), so two saves keep both keys and a failed save keeps the old file. A keys file that can't be read, or a saved or environment value that is no key, is reported (`genfill.providers` `keyProblem`, Settings) and nothing is sent: no other key or service stands in, and the file is not written over. Native Keychain/Credential Manager (`crates/sysmem`) is a follow-up.
- **Consent:** First Generate per provider previews upload crop, resolution, cost, training/provenance summary; **Generate** persists per-provider consent (withdrawable in Settings).
- **UI:** Panel lists configured providers (**Set Up a Service…** if none), **Variations** (1–4, default 1, persisted), request/cost estimate, and failed-generation **Retry** / **Dismiss**.

### Prices and failures
- **Price:** `lcc_genfill::cloud::price` computes it from each service's formula for the size sent, for every area Generate will send; shown as *About* or *Up to* (an upper bound), rounded up to the cent, with the date the pricing pages were read (`PRICES_CHECKED`). With `CHROMAFORGE_GENFILL_OPENAI_MODEL` set the price is unknown and shown so.
- **Failures** are told apart by HTTP status and the service's typed code (OpenAI `error.code`, fal `detail[].type`), never by the wording: refused key (401), no access, often a model the account may not use (403), payment or quota (402, OpenAI quota codes, fal 403), rate limit (429), content refused. Only OpenAI's `model_not_found` moves on to the next model.
- **Short replies:** fewer images than asked is said, and nothing is sent again (it would be billed again). No more are decoded than asked for, and none over 4096 px a side.

### Persistence & Retry Guarantees
- **Disk-first:** Writes `<library>/genfill/<photo id>/<id>-<n>.lcpatch` and `<id>.json` before displaying; never auto-deleted.
- **Backups:** a backup holds the whole `genfill/` folder (local and cloud results alike, and the `edge/` fills); Library Settings ▸ **Include generative fills** (`catalog.settings {backupGenfill}`) leaves it out, and shows what it takes now. The copy kept before an upgrade does not take it.
- **Locked spot geometry:** Generated spots refuse drag/resize (*"A generated fill stays where it was made"*); sliders/`[`/`]` affect next stroke. Legacy moved spots offer **Put Back** (`spot.putBack`).
- **History & restore:** Up to 32 generations retained per spot (`spot.variation` `result`/`delta`). Completed generations always attach even if spot moved/deleted while running. Deleted/older generations remain restorable (`genfill.results`, `spot.restoreGenerated`).
- **No double-charge retry:** BFL/fal polling URLs are retained for several minutes so **Retry** fetches the existing job instead of re-submitting.

### Networking (`crates/net`)
- Fresh connection per request (no pooling). Retries up to 3× on read/fetch drops; auto-retries paid POST only if TLS/socket failed before reaching server.
- Uses non-blocking sockets (fixes Windows `BadRecordMac` caused by 250 ms timeout re-sends repeating bytes inside TLS records); feeds large bodies in ≤64 KiB chunks for `rustls` (fixes 6 MB upload failure). Tested against slow-reading loopback TLS server.

- **OpenAI (GPT Image)**: best at following a written prompt and understanding the whole scene;
  redraws the whole crop (details can drift), at most 1536 px per request, 30–60 s per request,
  about $0.06 to $0.07 per variation. Does not train on API uploads.
- **Black Forest Labs (FLUX.2 [pro] / Erase)**: photographic realism, textures, adding objects that fit the light (2048 px);
  its terms allow training on uploads with no opt-out; not for photos of children. About $0.08 for a 1.5 MP crop.
- **fal.ai**: FLUX Fill and object removal in one pay-as-you-go account (2048 px); does not say
  whether it trains on uploads. Fill up to $0.05 per MP; erase about $0.02.

### Testing & Mock Server
- **Live check (paid):** `GENFILL_REAL=1 cargo run --release -p lcc-engine --example genfill_check` (verified 2026-10-16 with OpenAI `gpt-image-1.5` on wedding photos: 1270 px crop at 81% in 46 s).
- **Local mock:** `chromaforge-cli genfill-mock --port 18510` + `CHROMAFORGE_GENFILL_MOCK=http://127.0.0.1:18510` (loopback-only; uses local content-aware fill). A value the app can't use stops generation with a message; only an unset or blank one means the real service.

## Commands

| Command | Params | Result |
|---|---|---|
| `spot.add` | `{mode: generate, points, size, …}` | a Generative spot (renders as Fill until generated) |
| `spot.fromMask` | `{mask, mode?: fill\|generate, deleteMask?}` | a spot covering the mask |
| `genfill.providers` | `{}` | providers, key status (never the key), consent, policy, price for a 1 MP area, `mock` / `mockError` |
| `genfill.setKey` | `{provider, key \| null}` | stores or forgets your key |
| `genfill.consent` | `{provider, accept}` | records or withdraws consent |
| `genfill.plan` | `{index?, provider?, mode?: remove\|fill, variations?, prompt?, previewPath?}` | requests, cost (`usd` this area, `usdTotal` every area, `upTo`), the crop, scale, warnings; sends nothing; an error for an area too large for one request. `previewPath` is a new `.png` file: an existing one is refused |
| `spot.generate` | `{index?, provider?, mode?: remove\|fill (remove), variations?, prompt?}` | generates (background in the app, activity row with ✕) |
| `spot.variation` | `{index?, variant \| result \| delta}` | which result a spot shows (`result`, `delta`: across every generation kept) |
| `spot.putBack` | `{index?}` | a moved or resized generated spot back where its fill was made |
| `genfill.results` | `{}` | every generation in the library for the photo: id, service, prompt, when, the spot that keeps it |
| `spot.restoreGenerated` | `{id}` | shows that generation again (its spot, or a new spot where it was made) |
| `genfill.status`, `genfill.cancel` | `{}` | the running generation |

### Model ids and prices (checked 9 Dec 2026 on the services' own pages)

- **OpenAI**: `gpt-image-2.6-sunburst` (edits endpoint default; its docs describe it for editing precision; `…-flare`
  is the faster one). `gpt-image-2` deprecated (shutdown 2027-02-10); `gpt-image-1.5` shut down 2026-12-01.
  `input_fidelity` not sent (API refuses to change it for these models). The mask's transparent pixels are the ones
  edited (confirmed with a live edit).
- **Black Forest Labs**: no "FLUX.2 Fill" in its docs. FLUX.2 [pro] (`/v1/flux-2-pro`) edits from a text instruction
  with no mask field, so Remove with text and Generate send the crop with the selection painted solid green plus an
  instruction; Chromaforge keeps only pixels inside the selection. Side-by-side live test, same prompt: full apple tree
  with FLUX.2 [pro] and OpenAI, two small apples with FLUX.1 Fill [pro], so FLUX.1 Fill is no longer used. Erase with
  no text stays on FLUX Erase (`/v1/flux-tools/erase-v1`, built on FLUX.2 Klein 9B, which has a real mask).

## Remove's own selection

Stored on the spot (`Spot.selection`), never a mask (not in the mask list; mask sync/copy/paste never see it). A list of
parts, each adding or subtracting an area (one undo step each):

| Command | Params | What it does |
|---|---|---|
| `spot.selection` | `{index?, op: add\|subtract, kind: brush\|subject\|sky\|background\|clothing\|people\|object\|colour, points?, size?, at?, box?, rgb?, tolerance?}` | adds a part; makes a spot when none is selected. Subject/Sky/Clothing/People/Object/Background run Masking's models into the selection; `colour` keys a green, blue or grey screen (`at` or `rgb`, `tolerance` 0..100) |
| `spot.selection.undo` | `{index?}` | takes the last part back |
| `spot.selection.clear` | `{index?, keepSpot?}` | drops the selection |

Compiled into the spot's fill strokes (≤ 900 dabs), so Content-Aware, Heal and Clone read one thing. Remove/Generate on
it follow `mode` as above (`spot.generate` `mode: remove|fill`; never an instruction prefix in the prompt).
`spot.generate` with more than one paid request needs `confirm: true`; `all: true` also generates the photo's other
Generate areas without a fill, one after another (a failed area is noted, Cancel drops the rest).
