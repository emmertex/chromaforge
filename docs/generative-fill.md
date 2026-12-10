# Content-aware and generative fill

> **Last updated:** 2026-12-10 · **Change:** Content-Aware runs on a local AI network (MI-GAN by default, LaMa
> optional) in place of the PatchMatch completion, which Remove no longer uses. Before (2026-10-23): a paid fill is never lost (test note 5): a generated spot keeps its
> stroke, Generate Again keeps earlier results, every generation can be restored, Retry fetches what the service
> already made; the HTTPS client no longer corrupts slow uploads ("BadRecordMac"). Before (2026-10-17): a fill is
> never sent in pieces: one request or none
> ("The model can't take an area this large. Please select a smaller area."). Before (2026-10-16):
> first real-account test (OpenAI): the HTTPS upload fixed, a Generative spot only marks its area until its result
> arrives, the short consent dialog, errors with Retry, a card per service. Before: new page
> (2026-10-14).

## The Remove tools

| Tool | What it does | Source |
|---|---|---|
| **Remove** | Chromaforge decides: a click copies the best-matching area nearby and blends it in (as Heal), and chooses again when the spot is moved; a painted stroke is rebuilt from its surroundings (as Content-Aware) | its own |
| **Content-Aware** | a local AI network paints the area from its surroundings (below) | none |
| **Generative** | an online image model with your own account (below) | none |
| **Heal** | the texture of a source, the colour and tone of the destination's surroundings: a gradient-domain (Poisson) blend, the membrane of the edge's difference, at any size of area | yours (a pin, starting at the best match) |
| **Clone** | the source exactly as it is, with a soft edge | yours |

Each button's tooltip says the same in a sentence. The panel opens on the tool used last.

The Remove panel has two ways to replace an area with something new instead of copying one source:

- **Content-Aware** (Fill): an AI network on this computer (MI-GAN, or LaMa when you choose it); no account.
- **Generative**: a cloud image model you choose and pay for (your own API key). Off until you set
  it up; nothing is sent until you click **Generate**.

Both start from a painted stroke, or from a mask: select something in Masking (an **Object** mask
from a click with SAM 2.1, a brushed mask, a People mask…) and click **Fill Selected Mask** or
**Generate into Selected Mask** in Remove (`spot.fromMask`). The mask becomes a spot made of dabs
that cover it; the mask itself is removed (undo brings it back).

## Content-Aware (Fill)

`crates/inpaint` runs an inpainting network on this computer. A small pure-Rust interpreter
(`crates/inpaint/src/nn`) reads the model's ONNX file and runs it on the CPU's threads (matrix products through
candle's `gemm`). It checks every size in the file, and a damaged file is an error, never a crash. LaMa, the heavier
network, runs on [ONNX Runtime](onnxruntime.md) when the build and the computer have it, and in the interpreter
otherwise. Both give ONNX Runtime's pixels on the test picture (`cargo test -p lcc-inpaint`, with
`LCC_TEST_MIGAN_ONNX` and `LCC_TEST_LAMA_ONNX` naming the files).

| Network | Licence | Size | Speed (a 512 window, CPU) | Use |
|---|---|---|---|---|
| **MI-GAN** (Picsart AI Research) | MIT (code and weights) | 28 MB | about 2 s | the default; fetched the first time Content-Aware is used |
| **LaMa** (big-lama) | Apache-2.0 | 208 MB | about 2 s on ONNX Runtime, about 25 s without | optional: downloaded in Settings > AI Models, chosen there or under Content-Aware in the Remove panel |

Until MI-GAN has arrived (an activity row shows the download) a spot is filled smoothly from its surroundings, so
nothing waits. If LaMa is chosen but not downloaded, MI-GAN is used. Both networks were trained on Places2, a research
dataset: check its terms before a release.

- **One run for one fix.** The renders of a photo (the loupe, its 100 % view at each size it takes, drafts) ask for
  the same fill with differences too small to see, so a run is kept and answers every later render that shows the
  network all but the same picture and hole. A zoomed view is drawn in pieces, and each piece holds the whole window the network sees, so the
  pieces fill a spot alike.
- **Native size.** The network sees a square window of the photo around the spot: at least 512 photo pixels (the
  texture stays native) and at least three times the hole's longer side (a hole takes at most a third of what the
  network sees; MI-GAN returns black for the middle of a hole that fills more than half of its window), shrunk to the
  network's 512 x 512. The result is scaled back and only the hole's pixels are replaced, at the photo's full
  resolution, so a 24 MP photo works and the rest of the photo is never touched.
- **Light.** The window is encoded to display values for the network and decoded back, with brightness above white
  scaled into range and restored.
- **Grain.** A network's picture is cleaner than a photograph, so the photo's own noise, measured on the ring of
  pixels around the spot, is added to the fill.
- **One solve per fill.** The result is cached by the box's pixels, the model in use and the window it saw, so
  dragging Opacity or Feather, a second view or an export of the same edit does not run the network again.
- **A little more than painted.** Fill and Generate grow the painted radius by 12 % + 1 px to take in an object's soft
  edge and the start of its shadow; the network also fills one extra pixel.
- **Commands.** `ai.models.setFillModel {model: migan|lama}`, `ai.models.status` (`fillModel`, `fillModelInUse`),
  `ai.models.download {id: migan|lama}`.

On three test photos (a spot on skin, grass, an object against bokeh) the old PatchMatch fill left a pale smear on grass
and a ghost on the bokeh object. LaMa is clean on all three. MI-GAN is clean on skin and grass and leaves a dark
smudge on the bokeh object, so choose LaMa for large or busy areas.

The PatchMatch code stays in `crates/inpaint` for Expand's Content-Aware edge fill (`crop.fillEdges`).

## Generative fill

### Providers

| Provider | Model (fill / remove) | Mask | Native crop | About | Uploads used for training |
|---|---|---|---|---|---|
| **OpenAI** (default) | gpt-image-1.5 edits | yes | 1024², 1536 × 1024, 1024 × 1536 | $0.13–0.20 / image (high quality) + input tokens | no (API); 30-day abuse retention |
| Stability AI | Inpaint / Erase | yes | up to 3072 px a side | $0.05 | **yes, unless you switch it off** in your account |
| Black Forest Labs | FLUX.1 Fill [pro] / Erase | yes | up to 2048 px | $0.05 | **terms allow it**; no images of anyone under 18 |
| fal.ai | FLUX Fill / object removal | yes | up to 2048 px | $0.05 / MP | not stated; Chromaforge asks fal not to store the request |

**Provenance marks.** OpenAI says images from its API carry C2PA provenance metadata *and* an invisible
SynthID watermark (help center: "C2PA and SynthID in OpenAI-generated images"); Google's image models
add SynthID; Black Forest Labs may embed C2PA Content Credentials and its terms forbid removing them;
Stability's API docs say nothing (third parties report C2PA on its hosted images); fal depends on the
model. **Chromaforge keeps only the pixels** of the filled area: C2PA metadata in the returned PNG is
not read, so it is not in the patch, the photo or any export. A watermark hidden in the pixels
(SynthID) may survive in the patch, weakened by the colour match and the added grain. The consent
dialog says so. Writing Chromaforge's own note that generative fill was used (XMP) is a follow-up.

Prices and policies were read from each provider's own pages on 2026-10-14; the consent dialog
shows the summary and links the page. Adobe Firefly is not offered: Chromaforge is a clean-room
alternative to Adobe's apps and uses no Adobe services or assets (and the API is enterprise-only).
Google's Gemini image models have no pixel mask (prompt-only edits) and Replicate takes inline images
only up to 256 KB; both are possible later.

### Which service, for what

Settings ▸ Generative Fill has a card per service: what it is best at, its weak spots, the largest
area it takes at full resolution, the price per fill, whether it trains on uploads and what marks
it adds. In short (2026-10-16):

- **OpenAI (GPT Image)**: best at following a written prompt and understanding the whole scene;
  redraws the whole crop (details can drift), at most 1536 px per request, 30–60 s per request,
  about $0.20. Does not train on API uploads.
- **Stability AI (Erase / Inpaint)**: best at removing without a prompt and at large areas (3072
  px); follows prompts less well; trains on uploads unless switched off in the account. About $0.05.
- **Black Forest Labs (FLUX Fill)**: photographic realism, textures, extending a scene (2048 px);
  its terms allow training on uploads with no opt-out; not for photos of children. About $0.05.
- **fal.ai**: FLUX Fill and object removal in one pay-as-you-go account (2048 px); does not say
  whether it trains on uploads. About $0.05–0.06.

Recommended for removing distractions from client photos: OpenAI, or Stability with training
switched off. Only OpenAI has been tried with a real account so far (below); a side-by-side
comparison of the services needs the user's keys and test crops.

### Setting it up

1. Create an API key in your account with the provider (Settings ▸ Generative Fill ▸ *Get an API key*).
2. Paste it in Settings ▸ Generative Fill and click **Save Key**. Or set
   `CHROMAFORGE_GENFILL_<PROVIDER>_KEY` (e.g. `CHROMAFORGE_GENFILL_OPENAI_KEY`) before starting Chromaforge.
3. The first Generate with a provider opens a short dialog: the crop that will be uploaded (the
   area to fill lightly tinted), its size and the cost ("About $0.20, billed to your OpenAI
   account"), with **Generate** and **Cancel**. What the provider does with uploads, its
   provenance marks and a link to its policy are behind **Details**; a warning shows only when it
   matters (the area will be softer; the service trains on uploads by default). **Generate**
   records your consent for that provider and starts; you are not asked again. Settings ▸
   Generative Fill withdraws it.

The Remove panel shows only the services that have a key (none: **Set Up a Service…**).
**Variations** is 1 unless you choose more (each is a paid result) and is remembered, with the
price per variation; once an area is painted the estimate shows the requests and the total. A
failed generation stays in the panel with what went wrong, **Retry** and **Dismiss** (and a
toast); while one runs, a spinner and "Generating…" sit over the area on the photo.

### A paid result is never lost

Every generation is paid for, so Chromaforge keeps it (test note 5: a fill "vanished" after the brush size,
changed with the generated spot still selected, resized the spot, and a nudge moved it):

- **Kept on disk first.** The patches (`genfill/<photo id>/<id>-<n>.lcpatch`) and a record of the generation
  (`<id>.json`: the stroke it was made for, the service, the prompt, when) are written before the result shows.
  Chromaforge never deletes them.
- **The spot keeps its stroke.** A spot that shows a generated fill is not moved or resized: the Size, Feather and
  Opacity sliders (and `[` / `]`, a console dial) set the next stroke's brush; dragging its pin says "A generated
  fill stays where it was made". A spot moved or resized by an earlier build shows **Put Back**
  (`spot.putBack`), which returns it to the stroke its fill was made for (from the fill, or the photo's history).
- **Generate Again keeps the earlier results.** They are offered with the variations ("Variation 2 of 3"), any
  can be shown again (`spot.variation` `result` / `delta`); a spot keeps up to 32 generations.
- **A finished generation always lands**, also when its spot was moved, resized or deleted while it ran (it goes
  back on its stroke, or on a spot of its own).
- **Restore.** "Fills made earlier for this photo, not on it now" lists every generation in the library that no
  spot shows (a deleted spot, an older build), each with **Restore** (`genfill.results`, `spot.restoreGenerated`).
- **Retry does not pay twice.** Black Forest Labs and fal accept a request, then the result is fetched from an
  address they give. When fetching fails, Chromaforge keeps that address: Retry (or Generate with the same
  choices) within a few minutes fetches the result instead of sending a new paid request, and the error says so.

### Connections

Every request opens a new connection (none is reused). A broken connection while asking for a result or
downloading it is followed by a new one (three tries); a paid request is sent again on its own only when it
certainly never reached the service (the connection broke while it was being sent, or the service's TLS layer
refused it with an alert). Otherwise the error says what happened, that it tried, and that a VPN, proxy or
antivirus that inspects secure connections may be in the way.

The "received fatal alert: BadRecordMac" of test note 5 was Chromaforge's own: the client waited on the socket
with 250 ms send timeouts and sent again after one, but on Windows a send that times out may already have sent
part of its data, so a slow upload could repeat bytes inside an encrypted record and the service refused it.
The sockets are non-blocking now (a send that can't go out sends nothing), tested against a local TLS server
that reads slowly.

Keys are kept in `genfill-keys.json` in Chromaforge's settings folder (`Chromaforge` (per OS) on
Windows, macOS and Linux),
written with owner-only permissions on macOS and Linux. They are never in the catalog, XMP, exports
or logs, never returned by a command (`genfill.providers` shows where a key comes from and its last
four characters), and removed from any error a provider sends back. `genfill.setKey` and
`spot.generate` are never journaled. Windows Credential Manager / macOS Keychain storage would need a
native call, which Chromaforge keeps in `crates/sysmem` only: a proposed follow-up.

### What is sent

Only a **context crop** around the spot, with the mask of the area to fill — never the whole photo
(unless it is smaller than one crop), never its metadata:

- The crop is as large as the provider takes **at the photo's native resolution** (OpenAI: one of
  its three sizes; others: up to 2048–3072 px), centred on the hole, so the model sees the scene.
- **One request per fill, never several pieces** (the user's decision, 2026-10-16: each piece is a
  paid request, and pieces that don't match show seams). A hole too large for one native crop is
  **downscaled**: the hole with a little context, sent smaller and upscaled back. That patch is
  softer than the photo, and the panel and the consent dialog say so ("generated at 72 %"). A
  result sent smaller than native has the model's own grain smoothed away before the photo's grain
  is added.
- **Too large for one request.** When the area would have to go at under half the photo's
  resolution (`MIN_SCALE` in `crates/engine/src/genfill.rs`), nothing is sent and no cost is
  incurred: the estimate (`genfill.plan`), Generate (`spot.generate`) and the Remove panel all say
  *"The model can't take an area this large. Please select a smaller area."* (A long, thin area
  such as a wire across the frame counts by its whole extent.)
- The cost is known before sending: the panel and the consent dialog show the requests and the
  price; the patch's edge is feathered into the photo over the spot's feather (its blend weight
  falls from 1 over the hole to 0 on a ring of original pixels).
- **Variations** (1–4): pick with ‹ › under the spot; **Generate Again** makes new ones.

### Where the patch goes: the photo's own pixels

Image models read and write display-referred 8-bit RGB. Chromaforge edits scene-linear camera data.
A generated patch is brought back to the raw-level picture and placed **before every edit**:

1. **Sending.** The crop is cut from the full-size source: the demosaicked raw, linear, at the
   camera's as-shot white balance (Chromaforge's raw development before any user edit). It goes
   through a fixed, invertible transform (`lcc_genfill::encode`): one gain per generation
   (the crop's bright end near white), linear sRGB primaries, a flat log curve with two stops of
   highlight headroom, 8 bits. The look is flat, like a camera's log profile; models continue it in
   the same flat look.
2. **Receiving.** The same steps backwards give linear as-shot light again. The result is then
   **matched** to the original pixels around the hole: the per-channel ratio of original to
   generated on a ring outside the hole, spread smoothly over it, corrects the model's colour and
   level shifts (±2 stops at most), like Heal's tone correction.
3. **Storing.** The matched pixels, at the **native resolution** of their area, and their blend
   weight (1 over the hole, feathered to 0, 0 on an outer ring) are a `.lcpatch` file (32-bit float
   RGB + weight, zlib) in the library's folder `genfill/<photo id>/<generation id>-<n>.lcpatch`.
   Its place is stored in normalized source coordinates. The spot in the develop settings (and XMP)
   only refers to it: `generated: {id, variants, variant, provider, prompt, stroke, scale}`.
4. **Rendering.** First thing in the scene-linear stage, before the raw's own local tone map, white
   balance, defringe, other spots, red eye, noise reduction, exposure, tone, colour, grading, masks
   and effects (`crates/pipeline/src/genpatch.rs`). It is sampled through the render's own mapping
   (orientation, lens corrections, perspective, crop, a zoomed window), which is the same as pasting
   it into the source before that resample. So **white balance, exposure, tone, colour, masks, crop,
   rotation, lens corrections and noise reduction changed after generating apply to the patch as to
   the rest of the photo**, at any export size.
5. **Noise.** The patch is clean. Each render measures the noise of the original pixels around it
   in the image it is rendering (a Poisson-Gaussian fit, variance `a·L + b` per channel, from the
   high-pass residual) and adds the noise the patch lacks, before noise reduction. So the patch has
   the photo's grain at every size, the same noise reduction removes it, and a photo developed from
   its AI-denoised picture (which has almost none) gets almost none.

What changes a patch: only what is upstream of it — the raw decode itself (a new Chromaforge version
that demosaics differently) and the AI Denoise amount (the patch keeps its pixels; only the noise
added changes). The patch belongs to the stroke it was made for: moving or resizing the spot leaves the photo
untouched there until it is generated again.

**Until its result arrives a Generative spot only marks its area**: painting with the Generative
tool runs no heal or content-aware fill (an early build did, and it looked like a poor AI result).
The same holds while a generation runs, after a move, and when the patch file is missing.

Limits:

- **Highlights.** 8 bits over two stops of headroom: areas above about 4× the crop's white clip in
  what is sent, and come back as flat highlight; near-clipped skies lose some gradation.
- **Out-of-gamut colours** (saturated neon, some flowers) clip to sRGB in what is sent; matching pulls
  the average back, not every hue.
- **Resolution.** A downscaled generation is softer; the warning says by how much.
- **Model changes.** A model redraws its whole crop; only the painted area (and its feather) is kept.
- **Missing files.** A patch file that is gone (library moved without its `genfill` folder, or the
  XMP opened elsewhere) is never a crash: the photo shows through and the panel says to generate
  it again.

### Tested with a real account (2026-10-16)

The first real upload failed with "secure connection failed: failed to write whole buffer": the
pure-Rust HTTPS client handed rustls the whole multi-megabyte body at once, and rustls takes 64 KiB
at a time. It now feeds it in pieces (`crates/fetch/src/http.rs`, test: a 6 MB POST to a local
rustls server). Then, with OpenAI (gpt-image-1.5) on wedding photos (a test copy, the user's own key
and consent): a guest in the background removed (one request, 1270 px crop sent at 81 %, 46 s), and
a striped flag across the full height of the frame (then sent as 4 tiles at 50 %, about 4 minutes;
two of the four didn't match, which is why fills are no longer split); both blend with the photo's colour and grain, and white balance and exposure
changed afterwards apply to the patch. `cargo run --release -p lcc-engine --example
genfill_check` with `GENFILL_REAL=1` repeats such a test (each run is a paid request).

### Trying it without an account

`chromaforge-cli genfill-mock --port 18510` serves the four providers' request and response shapes on
127.0.0.1 and fills holes with Chromaforge's own content-aware fill. Start Chromaforge with
`CHROMAFORGE_GENFILL_MOCK=http://127.0.0.1:18510`, save any key, and Generate goes to the mock. Only
loopback addresses are accepted there, so a key can't be sent elsewhere by mistake.

## Commands

| Command | Params | Result |
|---|---|---|
| `spot.add` | `{mode: generate, points, size, …}` | a Generative spot (renders as Fill until generated) |
| `spot.fromMask` | `{mask, mode?: fill\|generate, deleteMask?}` | a spot covering the mask |
| `genfill.providers` | `{}` | providers, key status (never the key), consent, policy, price |
| `genfill.setKey` | `{provider, key \| null}` | stores or forgets your key |
| `genfill.consent` | `{provider, accept}` | records or withdraws consent |
| `genfill.plan` | `{index?, provider?, variations?, prompt?, previewPath?}` | requests, cost, the crop, scale, warnings; sends nothing; an error for an area too large for one request |
| `spot.generate` | `{index?, provider?, variations?, prompt?}` | generates (background in the app, activity row with ✕) |
| `spot.variation` | `{index?, variant \| result \| delta}` | which result a spot shows (`result`, `delta`: across every generation kept) |
| `spot.putBack` | `{index?}` | a moved or resized generated spot back where its fill was made |
| `genfill.results` | `{}` | every generation in the library for the photo: id, service, prompt, when, the spot that keeps it |
| `spot.restoreGenerated` | `{id}` | shows that generation again (its spot, or a new spot where it was made) |
| `genfill.status`, `genfill.cancel` | `{}` | the running generation |

## Remove's own selection

Remove has its own selection, stored on the spot (`Spot.selection`). It is never a mask: it is not in the mask list and
mask sync, copy and paste never see it. It is a list of parts, each adding or subtracting an area (one undo step each):

| Command | Params | What it does |
|---|---|---|
| `spot.selection` | `{index?, op: add\|subtract, kind: brush\|subject\|sky\|background\|clothing\|people\|object\|colour, points?, size?, at?, box?, rgb?, tolerance?}` | adds a part; makes a spot when none is selected. Subject, Sky, Clothing, People, Object and Background run Masking's models into the selection; `colour` keys a green, blue or grey screen (`at` or `rgb`, `tolerance` 0..100) |
| `spot.selection.undo` | `{index?}` | takes the last part back |
| `spot.selection.clear` | `{index?, keepSpot?}` | drops the selection |

The selection is compiled into the spot's fill strokes (at most 900 dabs), so Content-Aware, Heal and Clone read one thing.

With a selection, **Remove** erases what it covers. With text in the prompt box it edits by instruction (`spot.generate`
with `instruction: true`): OpenAI's image edit, or FLUX Kontext for Black Forest Labs, which takes no mask, so the result is
taken only inside the spot. **Generate** paints what the text describes (an inpaint). Stability and fal have no instruction
edit here and say so.
