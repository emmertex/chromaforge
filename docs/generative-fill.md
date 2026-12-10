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

Ported from PhotoCraft; coarse-to-fine PatchMatch completion:
- **Structure guides:** Detects straight edges/thin lines on an annulus around the hole (Hough votes kept when both sides match), refines sub-pixel, adds signed-distance guide channels to patch distance, and tries band copies along the line.
- **Seamless boundary:** Fills a 2 px known ring around the hole and spreads the smoothed mismatch across the fill as a Poisson membrane.
- **Scale & exclusions:** Structure scale follows spot size (preview matches export). Excludes other spots and face regions at all pyramid levels.
- **Padding & distance:** Expands painted radius by `12% + 1 px` (+1 px completion margin). Compares patches on `√(linear RGB)` so highlights do not dominate.
- **Measured (synthetic 200×200 box, radius 32, hole error before → after):** diagonal edge `0.030 → 0.0007`, power line `0.100 → 0.015`, horizon `0.064 → 0.037`, stripes `0 → 0`, excluded red block `1,749 → 0 px`. Release runtime: 400 px box / 60 px hole `60–150 ms`; 1200 px box / 200 px hole `0.26–0.45 s`. Max spot radius: `25%` of long edge.

## Generative Fill

### Providers (Pricing/Policies Checked 2026-10-14)

| Provider | Model | Mask | Native crop | Approx. price | Trains on API uploads |
|---|---|---|---|---|---|
| **OpenAI** (default) | `gpt-image-1.5` edits | Yes | 1024², 1536×1024, 1024×1536 | $0.13–0.20 / image (high) + tokens | No (30-day abuse retention) |
| Stability AI | Inpaint / Erase | Yes | ≤ 3072 px/side | $0.05 | **Yes unless opted out** in account |
| Black Forest Labs | FLUX.1 Fill [pro] / Erase | Yes | ≤ 2048 px | $0.05 | **Terms allow**; no minors (<18) |
| fal.ai | FLUX Fill / object removal | Yes | ≤ 2048 px | $0.05 / MP | Unstated (app sends no-store flag) |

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

### Crop & Scene-Linear Integration
- **Payload:** Context crop + mask only (never full photo unless smaller; never metadata). Single request per fill (no multi-tile seams). Downscaled if larger than provider's native crop (panel warns e.g. `"generated at 72 %"` and smooths model grain before re-graining); refused without charge below `MIN_SCALE` (`0.5` in `crates/engine/src/genfill.rs`). Edge feathered to 0 over spot feather.
- **Pixel pipeline:**
  1. **Encode (`lcc_genfill::encode`):** Demosaicked scene-linear raw at as-shot WB → fixed per-request gain + linear sRGB + flat log curve with 2 stops highlight headroom (8-bit).
  2. **Match & store:** Inverted back to scene-linear as-shot; smoothed per-channel boundary ratio (±2 stops max) matches surrounding tone/colour; saved at native crop resolution in normalized source coordinates as `.lcpatch` (32-bit float RGB + weight, zlib). Develop/XMP stores reference `{id, variants, variant, provider, prompt, stroke, scale}`.
  3. **Render (`crates/pipeline/src/genpatch.rs`):** Applied first in scene-linear stage (before local tone map, WB, defringe, spots, NR, exposure/tone/colour/masks), resampled through render warp/crop/zoom. Subsequent edits apply non-destructively to the patch.
  4. **Grain matching:** Measures Poisson-Gaussian noise (`variance = a·L + b` per channel from high-pass residual) around hole and synthesizes matching noise onto patch before NR.
- **Pending/missing state:** Displays original photo (no heal/fill fallback) while generating, moved, or if `.lcpatch` missing (never crashes).
- **Known limits:** Highlights >4× crop white clip; out-of-sRGB hues clip on send; downscaled fills are softer; whole crop is redrawn but only feathered mask kept.

### Testing & Mock Server
- **Live check (paid):** `GENFILL_REAL=1 cargo run --release -p lcc-engine --example genfill_check` (verified 2026-10-16 with OpenAI `gpt-image-1.5` on wedding photos: 1270 px crop at 81% in 46 s).
- **Local mock:** `chromaforge-cli genfill-mock --port 18510` + `CHROMAFORGE_GENFILL_MOCK=http://127.0.0.1:18510` (loopback-only; uses local content-aware fill).

## Commands

| Command | Params | Result |
|---|---|---|
| `spot.add` | `{mode: generate, points, size, …}` | Generative spot (renders as Fill until generated) |
| `spot.fromMask` | `{mask, mode?: fill\|generate, deleteMask?}` | Spot covering mask |
| `genfill.providers` | `{}` | Providers, key source/last-4, consent, policy, price |
| `genfill.setKey` | `{provider, key \| null}` | Save or clear key |
| `genfill.consent` | `{provider, accept}` | Set or withdraw consent |
| `genfill.plan` | `{index?, provider?, variations?, prompt?, previewPath?}` | Dry-run cost, crop, scale, warnings; errors if > `MIN_SCALE` |
| `spot.generate` | `{index?, provider?, variations?, prompt?}` | Async generate (activity row with `✕`) |
| `spot.variation` | `{index?, variant \| result \| delta}` | Select variant/generation |
| `spot.putBack` | `{index?}` | Restore moved/resized spot to original stroke |
| `genfill.results` | `{}` | List stored generations for photo |
| `spot.restoreGenerated` | `{id}` | Re-attach stored generation |
| `genfill.status`, `genfill.cancel` | `{}` | Active job status / cancel |
