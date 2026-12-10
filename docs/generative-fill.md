# Content-aware and generative fill

## Remove Tools

| Tool | Behavior | Source |
|---|---|---|
| **Remove** | Click = content-matched Heal (re-picks on move); painted stroke = Content-Aware Fill | Auto |
| **Content-Aware** | Local PatchMatch synthesis (`crates/inpaint`), no AI model | None |
| **Generative** | Cloud image model (BYO API key), off until configured, sends only on **Generate** | None |
| **Heal** | Gradient-domain (Poisson) blend: source texture + destination boundary tone/colour | Pin (auto-initialized) |
| **Clone** | Direct source copy with soft edge | Pin |

Panel opens on last-used tool. Painted strokes or existing masks (**Fill Selected Mask** / **Generate into Selected Mask**, `spot.fromMask`) create a dab-based spot and remove the mask (undoable).

## Content-Aware (Fill) — `crates/inpaint`

- **Content-Aware** (Fill): Chromaforge's own patch synthesis, local, no model.
- **Generative**: cloud image model you choose and pay for (own API key). Off until set up; nothing is sent until you
  click **Remove** or **Generate**. The button decides what is asked, never the box's words:
  - **Remove**, box empty: erases the selection, continues the background (the service's erase model where it has one).
  - **Remove**, with text: instruction edit ("remove the red cup") inside the selection only. Services with no
    instruction edit (Stability, fal.ai) refuse in plain words; the text is never sent to an inpainting model (6 Dec: a
    removal with text went to FLUX.1 Fill and painted a red blob).
  - **Generate** (Generative Fill): invents what the text says ("add a tree", "add a shadow", "add a sunflare") inside
    the selection; needs text. Only pixels inside the selection are kept.
    sunflare") inside the selection. It needs text. Only the pixels inside the selection are kept.

## Generative Fill

### Providers (Pricing/Policies Checked 2026-10-14)

`crates/inpaint` (PatchMatch completion, ported from PhotoCraft) rebuilds the hole from patches of
its surroundings, coarse to fine:

- **Structure first.** Straight edges and thin lines that cross the hole (a horizon, a door frame, a
  power line, a fence rail) are found on a ring around it (Hough votes on edge pixels, kept only when
  both sides match), refit to sub-pixel accuracy and continued through the hole: each line adds a
  guide channel (signed distance to the line) to the patch distance, and PatchMatch also tries
  copying the band along the line from beyond the hole. Texture without such lines fills as before.
- **No seams.** The completion also fills a 2-px ring of known pixels around the hole; the mismatch
  there (smoothed along the ring) is spread over the fill as a smooth correction (a membrane, as in
  Poisson image editing), so a band copied from one side of a long hole meets the other side without
  a hard, straight edge. A fill that already matches is unchanged.
- **Multi-scale.** The structure is decided at a scale set by the spot's size, so a preview and a
  full-size export agree.
- **Never copies from the wrong place.** Other spots' areas and faces (face regions of the photo)
  are excluded as sources at every pyramid level.
- **A little more than painted.** Fill and Generate grow the painted radius by 12 % + 1 px to take in
  an object's soft edge and the start of its shadow; the completion also covers one extra pixel.
- **Perceptual matching.** Patches are compared on the square root of the linear values, so
  highlights don't dominate every match.

Measured on synthetic cases (hole error, 200 × 200 box, radius 32; before → after): diagonal edge
0.030 → 0.0007, power line 0.100 → 0.015, horizon 0.064 → 0.037, stripes 0 → 0, noisy texture
unchanged, an excluded red block copied 1,749 → 0 pixels. Time (release): 400 px box with a 60 px
hole 60–150 ms, 1200 px box with a 200 px hole 0.26–0.45 s. The spot size limit (radius up to 25 %
of the long edge) is unchanged.

## Generative fill

### Providers

| Provider | Model (Generate / Remove with text / Remove empty) | Mask | Native crop | About | Uploads used for training |
|---|---|---|---|---|---|
| **OpenAI** (default) | gpt-image-2.6-sunburst edits (all three) | yes | 1024², 1536 × 1024, 1024 × 1536 | about $0.05 / image at medium quality (1.5 MP crop, measured 9 Dec: 1,616 input + 1,132 output tokens at $8 / $30 per million) | no (API); 30-day abuse retention |
| Stability AI | Inpaint / none (refuses text) / Erase | yes | up to 3072 px a side | $0.05 | **yes, unless you switch it off** in your account |
| Black Forest Labs | FLUX.2 [pro] / FLUX.2 [pro] / FLUX Erase | none for FLUX.2: the crop is sent with the selection painted solid green | up to 2048 px | $0.03 first MP + $0.015 each further MP, for the output and again for the input picture: $0.075 for a 1.5 MP crop (measured 9 Dec) | **terms allow it**; no images of anyone under 18 |
| fal.ai | FLUX Fill / object removal | yes | up to 2048 px | $0.05 / MP | not stated; Chromaforge asks fal not to store the request |

- **Omissions:** Adobe Firefly (clean-room policy + enterprise API), Gemini image models (no pixel mask), Replicate (256 KB inline cap).
- **Provenance marks:** App extracts RGB pixels only (discards C2PA metadata in returned PNGs); pixel-embedded watermarks (e.g., SynthID) may survive in the patch, attenuated by colour matching and grain. Writing XMP AI-fill provenance is a follow-up.

### Setup, Keys & Consent
- **Keys:** Pasted in Settings ▸ Generative Fill or via `CHROMAFORGE_GENFILL_<PROVIDER>_KEY`. Saved in `<settings>/genfill-keys.json` (0600 on macOS/Linux; never in catalog, XMP, exports, logs, or command responses; `genfill.providers` shows source + last 4 chars; `genfill.setKey` & `spot.generate` unjournaled; key stripped from provider errors). Native Keychain/Credential Manager (`crates/sysmem`) is a follow-up.
- **Consent:** First Generate per provider previews upload crop, resolution, cost, training/provenance summary; **Generate** persists per-provider consent (withdrawable in Settings).
- **UI:** Panel lists configured providers (**Set Up a Service…** if none), **Variations** (1–4, default 1, persisted), request/cost estimate, and failed-generation **Retry** / **Dismiss**.

### Persistence & Retry Guarantees
- **Disk-first:** Writes `<library>/genfill/<photo id>/<id>-<n>.lcpatch` and `<id>.json` before displaying; never auto-deleted.
- **Locked spot geometry:** Generated spots refuse drag/resize (*"A generated fill stays where it was made"*); sliders/`[`/`]` affect next stroke. Legacy moved spots offer **Put Back** (`spot.putBack`).
- **History & restore:** Up to 32 generations retained per spot (`spot.variation` `result`/`delta`). Completed generations always attach even if spot moved/deleted while running. Deleted/older generations remain restorable (`genfill.results`, `spot.restoreGenerated`).
- **No double-charge retry:** BFL/fal polling URLs are retained for several minutes so **Retry** fetches the existing job instead of re-submitting.

### Networking (`crates/fetch/src/http.rs`)
- Fresh connection per request (no pooling). Retries up to 3× on read/fetch drops; auto-retries paid POST only if TLS/socket failed before reaching server.
- Uses non-blocking sockets (fixes Windows `BadRecordMac` caused by 250 ms timeout re-sends repeating bytes inside TLS records); feeds large bodies in ≤64 KiB chunks for `rustls` (fixes 6 MB upload failure). Tested against slow-reading loopback TLS server.

- **OpenAI (GPT Image)**: best at following a written prompt and understanding the whole scene;
  redraws the whole crop (details can drift), at most 1536 px per request, 30–60 s per request,
  about $0.20. Does not train on API uploads.
- **Stability AI (Erase / Inpaint)**: best at removing without a prompt and at large areas (3072
  px); follows prompts less well; trains on uploads unless switched off in the account. About $0.05.
- **Black Forest Labs (FLUX.2 [pro] / Erase)**: photographic realism, textures, adding objects that fit the light (2048 px);
  its terms allow training on uploads with no opt-out; not for photos of children. About $0.08 for a 1.5 MP crop.
- **fal.ai**: FLUX Fill and object removal in one pay-as-you-go account (2048 px); does not say
  whether it trains on uploads. About $0.05–0.06.

### Testing & Mock Server
- **Live check (paid):** `GENFILL_REAL=1 cargo run --release -p lcc-engine --example genfill_check` (verified 2026-10-16 with OpenAI `gpt-image-1.5` on wedding photos: 1270 px crop at 81% in 46 s).
- **Local mock:** `chromaforge-cli genfill-mock --port 18510` + `CHROMAFORGE_GENFILL_MOCK=http://127.0.0.1:18510` (loopback-only; uses local content-aware fill).

## Commands

| Command | Params | Result |
|---|---|---|
| `spot.add` | `{mode: generate, points, size, …}` | a Generative spot (renders as Fill until generated) |
| `spot.fromMask` | `{mask, mode?: fill\|generate, deleteMask?}` | a spot covering the mask |
| `genfill.providers` | `{}` | providers, key status (never the key), consent, policy, price |
| `genfill.setKey` | `{provider, key \| null}` | stores or forgets your key |
| `genfill.consent` | `{provider, accept}` | records or withdraws consent |
| `genfill.plan` | `{index?, provider?, mode?: remove\|fill, variations?, prompt?, previewPath?}` | requests, cost, the crop, scale, warnings; sends nothing; an error for an area too large for one request |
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
