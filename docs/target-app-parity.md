# Target-app parity: Chromaforge vs Adobe Lightroom

> **Last updated:** 2026-12-30 · **Change:** patch (CF-META-EMBEDDED-SYNC 🟡 added: metadata inside JPEG originals checked, read and written, #2258; P2 83.5% → 83.3%, headline 91.5% of 644 rows); patch (the older My Photos column and its sidebar layout removed: LR-BEHAV-SIDEBAR-STICKY ⬜, P2 83.9% → 83.5%, headline 91.7% → 91.5% of 643 rows); patch (CF-AI-AESTHETIC 🟡 added: AI aesthetic score on the CLIP embeddings, #488; P2 84.0% → 83.8%, headline 91.8% → 91.7% of 641 rows); patch (LR-EDIT-DETAIL-NR 🟡 → ✅: NR Contrast works from V11, gap 44 closed; P0 97.8% → 98.0%); patch (LR-EDIT-DETAIL-NR ✅ → 🟡: Noise Reduction Contrast slider has no reader, gap 44; P0 98.0% → 97.8%, headline unchanged); patch (plug-ins: background work, watched folders, timers, #1776); patch (plug-ins: publish run hooks, #1775); patch (plug-ins: HTTP transfers, trusted certs, SFTP, printing, #1774); patch (plug-ins: import hooks, queued work, program.run, DNG conversion, library.import, #1773); patch (plug-ins: files of any size, folder, host, secret settings, #1772); patch (FITS astrophotography decode, #1604); patch (Auto orient 🟡, #490); patch (Generative expand 🟡, #861); patch (feature-freeze parity pass; process recipes row); patch (Develop Glow effect row); minor (OpenEXR scene-linear export); minor (Lens Blur renders, LR-EDIT-LENSBLUR 🟡); patch (Capture One process recipes); patch (Export screen SDR/HDR preview); minor (HDR gain map AVIF/JXL, `hdrMode: gainMap`, HDR 85%); minor (SRF + S200 EXR RAF, 47 Olympus/OM verified: 92% decode, 45% verified); patch (Getting Started guide: 630 rows, P2 80.3%); patch (90.3% of 629 rows); minor (Assisted culling stars/Pick/Reject, #489); minor (AI Super Resolution/Sharpen opt-in upscaler, upstream #3493); minor (AI Denoise finished pictures, upstream #3279); minor (AI Denoise built-in BM3D, upstream #2982); minor (HDR 80% → 85%, GPU HDR, gap 14 closed; X11 SDR limit); minor (HDR 70% → 80%, HDR display in all views); minor (gap 29 narrowed to AI Denoise on merged DNGs); minor (2026-10-20 gaps audit: lens DB & CR3 variants non-blocking, beta ~330–585 → ~280–480 h); minor (upstream batch 40: ~62% / ~52% / ~65%); minor (83% decode, 38% verified #1327); minor (CRW/ERF/MEF: 90% → 91% decode, use-weighted 89% → 90%, RAW decode 80% → 81%); minor (LR-VIEW-ZOOM closed; compressed ORF: RAW decode 77% → 78%); minor (ARW v1, Z 6II packed NEF, 31 verified: RAW decode 78% → 80%); minor (pre-X SuperCCD RAF, 295 verified: 88% → 90% decode) · **Target:** Adobe Lightroom Classic 15.5 (August 2026) and Lightroom 9.6 (desktop)

Sub-docs: [parity-checklist.md](parity-checklist.md), [gaps.md](gaps.md), [raw-parity.md](raw-parity.md), [file-format-parity.md](file-format-parity.md), [ui-parity.md](ui-parity.md), [hardware-parity.md](hardware-parity.md), [localization-parity.md](localization-parity.md).

## Headline

| Metric | Value | Basis |
|---|---|---|
| **Feature breadth** (checklist) | **91.5%** of 644 in-scope rows (P0 98.0%, P1 95.6%, P2 83.3%; recounted 2026-12-30 after CF-META-EMBEDDED-SYNC #2258, 2026-12-26 after the sidebar layout was removed, 2026-12-22 after LRC-LIB-MULTISOURCE ✅ gap 46 closed, 2026-12-11 after CF-AI-AESTHETIC #488, 2026-12-09 after LR-EDIT-DETAIL-NR ✅ gap 44 closed, 2026-12-04 after LR-EDIT-DETAIL-NR 🟡 gap 44 & 2026-11-28 CF-AUTO-ORIENT #490) | **measured**: [parity-checklist.md](parity-checklist.md) (`cargo xtask parity`: ✅=1, 🟡=0.5, 🚫=excluded) |
| **Feature breadth** (use-weighted) | **~77%** | estimated (Features table) |
| **Ready for real work** (full target) | **~62%** (57–67%) | estimated (weighted dimension sum) |
| **Mainstream practitioner** | **~52%** (47–57%) | estimated (`75.6% × 0.804 × 0.85`) |
| **Essentials user** | **~65%** (60–70%) | estimated (`78.5% × 0.830`) |
| Remaining to **beta** | **~280–480 h** | estimated (~60% parallelizable) |
| Remaining to **full parity** | **~1,000–1,800 h** | estimated (~70% parallelizable) |
| **Stage** | **alpha** | see [Stage](#stage) |

## Measurement basis

- **Target**: Lightroom Classic 15.5 (August 2026; library/modules/depth) + Lightroom 9.6 desktop (`/Applications/Adobe Lightroom CC`; UI layout). Both share Camera Raw.
- **Target inspection (directory/plist listing only, never launched)**: `Info.plist` (31 raw extensions, jpg, tif, heic, xmp, catalog bundles), 16 `.lproj` localizations, `CameraProfiles` (1,500 Adobe Standard, 395 Camera Matching), `LensProfiles` (3,635 files, 56 makers), `ModelZoo` (37 AI model names).
- **App baseline (`origin/main` `b70ae174`, 2026-10-10)**: 226 engine commands, 143 UI commands, 122 + 10 develop controls, 2,561 tests, ≈202,000 Rust lines (24 crates + 3 apps).
- **Caveat**: ✅ rows reflect feature presence, not systematic Lightroom behavioural verification (bugs found in ✅ areas: CR2 colour-filter phase #85, duplicate Local entries #22, black GPU exports on Intel iGPU #78). ΔE figures in [raw-parity.md](raw-parity.md) come from earlier work.

## By dimension

| Dimension | Breadth | Ready | Remaining | Notes / Doc |
|---|---:|---:|---:|---|
| Features (weighted areas) | ~77% (checklist 81.1%) | ~61% | 600–1,100 h | [Features](#features) |
| ↳ RAW cameras, colour & lens profiles | 92% of 1,446 models decode (45% verified) | ~63% | 240–465 h | [raw-parity.md](raw-parity.md) |
| UI/UX fidelity | ~85% | ~70% | 40–70 h | [ui-parity.md](ui-parity.md) |
| File formats (non-raw) | ~85% | ~70% | 30–55 h | [file-format-parity.md](file-format-parity.md) |
| Hardware | ~50% | ~40% | 40–80 h (+ tether/print in Classic) | [hardware-parity.md](hardware-parity.md) |
| Localization (12 key languages) | 8 of 12 present | ~64% (mean of 12) | 130–210 h (+135–239 h hi/ar/vi/ko) | [localization-parity.md](localization-parity.md) |
| Performance | ~80% | ~70% | 30–50 h | 24 MP GPU slider 3.9 ms, export 0.3 s ([gpu-pipeline.md](gpu-pipeline.md)); 85k library 1.7–4.7 s; 100k pending |
| Stability | — | ~60% | 30–60 h | workspace panic/unsafe bans, journaled catalog, 2,561 tests; CI tests FreeBSD only |
| Platforms | macOS, Windows (x64/x86/ARM64), Linux (AppImage/deb/rpm/Flatpak/Nix), FreeBSD, web | ~60% | 25–45 h | macOS primary test target; Win x64 verified on Win 11 0.9.1 (except uninstall check #892); web experimental CPU-only |
| Ecosystem / plug-ins | ~25% | ~15% | 40–80 h + decision | no Lightroom SDK; beyond target: JSON-lines control, MCP (28 tools + commands), CLI |
| AI features | ~30% | ~20% | 120–220 h + decisions | [AI](#ai) (overlaps masking & Enhance; excluded from additive sum) |

## Features

| Area | Weight | Breadth | Ready | Remaining | Notes |
|---|---:|---:|---:|---:|---|
| Import & library | 15% | 90% | 80% | 25–45 h | checklist A–E 83–92%; journaled; 85k-photo tested |
| RAW decoding & cameras | 15% | 91% | 88% | 105–205 h | [raw-parity.md](raw-parity.md): 98% use-weighted × 0.9 bug factor; CR3 variants, HE NEF |
| Colour, profiles, render fidelity | 10% | 65% | 35% | 80–150 h | 11 bundled profiles vs 1,500; per-file median ΔE ~5 vs JPEG (~10% outliers); no fidelity suite |
| Global develop | 15% | 93% | 70% | 30–60 h | checklist F 91.7%; tuned by eye |
| Optics, lenses, crop, geometry | 6% | 80% | 50% | 40–80 h | no lens DB; crop/Upright complete |
| Masking | 8% | 67% | 45% | 60–110 h | checklist K 67.4%; heuristic AI or SAM 3 (no mirror) |
| Remove, heal, Enhance | 7% | 45% | 30% | 70–130 h | checklist I 75%, P 0% |
| Presets, profiles, versions, history, sync | 5% | 95% | 85% | 8–15 h | |
| Export | 6% | 89% | 75% | 15–30 h | checklist S 88.9% |
| Merge & HDR | 3% | 85% | 60% | 20–35 h | merge 88% (gap 29 AI Denoise on merged DNGs); HDR 85% (GPU + all views; X11 SDR limit) |
| Views, compare, zoom, culling | 5% | 90% | 70% | 10–25 h | LR-VIEW-ZOOM done |
| Classic output modules | 4% | 15% | 10% | 90–150 h | Classic extras recount 2026-11-23: 91% (106 ✅, 22 🟡 / 128); gap 16 verification remains |
| Video | 1% | 0% | 0% | 25–45 h | catalogued only in this baseline |
| **Weighted** | 100% | **~77%** | **~61%** (61.5%) | **600–1,100 h** | |

## AI

Lightroom 9.6 ships 37 on-device `ModelZoo` models + cloud generative remove. **Blocked on model strategy** (licensable weights or self-training; pure-Rust inference proven).

| Feature | Chromaforge | Status |
|---|---|---|
| Subject / Sky / Background masks | classical heuristics; DNG semantic mattes | 🟡 |
| People / Landscape masks | — | ⬜ |
| Object / Describe masks | pure-Rust SAM 3 (Metal/CPU); opt-in 3.4 GB download, no mirror | 🟡 |
| Depth range mask, Lens Blur | `crates/pipeline/src/depth_model.rs`, `crates/pipeline/src/lens_blur.rs` (depth model else subject fallback) | 🟡 |
| AI Denoise | Bayer + finished images (#3279); built-in classical/BM3D (#2982); opt-in RawNIND weights (CC BY 4.0, #1760, `rawnind-model`); pure-Rust CPU/GPU | 🟡 |
| Raw Details, Super Resolution, AI Sharpen | classical + opt-in Real-ESRGAN General v3 (BSD-3-Clause, #3493), pure-Rust CPU/GPU | 🟡 |
| Generative remove, distractions, reflections | — (cloud out of scope) | ⬜ |
| Dust detection | implemented | ✅ |
| Faces / People | YuNet + SFace/AuraFace (opt-in downloads), People view ([faces.md](faces.md)) | ✅ (MVP) |
| Assisted culling | focus, bursts, suggested stars & Pick/Reject (#489), classical eyes-open/aesthetics | 🟡 |
| Auto (tone), adaptive presets | Auto calibrated on Lightroom (#628); Smart Masks: Adaptive group; no adaptive profiles | 🟡 |
| Natural-language search | — | ⬜ |

## Audience readiness

| Audience | Ready | Agent hours to ~95% | Bottlenecks |
|---|---:|---:|---|
| Full target | **~62%** | **1,000–1,800 h** (~70% parallel) | raw colour, lens/camera data, AI models, Classic output modules, localization, plug-ins |
| Mainstream practitioner | **~52%** | **450–840 h** (~60% parallel) | camera colour & fidelity, CR3/ORF/HE NEF, lens DB, subject/sky masks, XMP exchange, stability |
| Essentials user | **~65%** | **160–300 h** (~50% parallel) | default raw look, launch stability, slider feel, CR3/HEIC compatibility |

### Full target breakdown (~62%)

| Dimension | Weight | Ready |
|---|---:|---:|
| Features (11 non-RAW areas) | 45% | 60.9% |
| RAW decoding & coverage | 9% | 88% (98% use-weighted × 0.9) |
| Camera colour & default rendering | 6% | 35% |
| UI/UX fidelity | 8% | 70% |
| File formats (non-raw) | 6% | 70% |
| Hardware | 3% | 40% |
| Localization | 3% | 64% |
| Performance | 6% | 70% |
| Stability | 8% | 60% |
| Platforms | 4% | 60% |
| Ecosystem / plug-ins | 2% | 15% |
| **Total** | 100% | **61.7% ≈ 62%** (57–67%) |

### Multiplicative discounts (2026-10-10 open issues)

| Factor | Mainstream | Essentials | Evidence |
|---|---:|---:|---|
| Interaction / UI clarity | ×0.95 | ×0.95 | brush preview/feather (#517, #518), crop artefacts (#731, #742, #770, #771), Compare WB (#743–#745), low-res slider previews (#330), oversized dialogs (#781), mouse-wheel (#714) |
| Stability on real machines | ×0.92 | ×0.92 | startup/quit crashes (#250, #315, #431, #260, #462, #783, #790 fixed 0.9.1); FreeBSD-only CI tests (gap 9) |
| File exchange / opening user files | ×0.92 | ×0.95 | XMP colour shifts (#290), ignored `CameraProfile`/Upright (#204, #205), catalog import fail (#599), Light scale mismatch (#523, #209), no `.lrcat` write-back; unverified CR3, HE NEF preview-only (#473, #485, #556), HEIC (#693) |
| **Product** | **×0.804** | **×0.830** | |

### Mainstream practitioner (~52%)

Scope: weekly raw workflow (import, cull, develop, masks, sync, export). Excludes Classic output, video, generative/cloud AI, plug-ins, tethering, extra languages.
Weights/depth: Import/library 18%/80%, Cull 12%/70%, RAW decode 27%/98%, Global develop 15%/70%, Crop/geometry/lens 6%/50%, Masking 8%/45%, Heal/denoise 5%/40%, Presets/sync 5%/85%, Export 4%/75% → **75.6%** weighted depth.
Colour fidelity discount **×0.85** (median ΔE ~5, ~10% ΔE ~18, no Adobe Standard calibration, 33 open colour issues). `75.6% × 0.804 × 0.85` = **~52%** (47–57%).

### Essentials user (~65%)

Weights/depth: Import 15%/80%, Browse 10%/85%, Rate/flag 5%/90%, Basic sliders 22%/70% (#196, #521), Auto 5%/65% (#318), Crop/straighten 10%/80%, Presets/profiles 8%/80%, Undo/history 5%/90%, RAW decode×look 10%/74% (98% × 0.75), Export JPEG 10%/85% → **78.5%** weighted depth. `78.5% × 0.830` = **~65%** (60–70%).

### User issue snapshot (2026-10-10, non-maintainers)

- 324 issues from 159 users (162 open); 8,719 stars, 2,698 forks.
- 162 open: ~92 core-path bugs (33 colour/render, 16 decoding, ~36 UI/workflow, 7 launch/stability), ~11 dev/test infra, ~59 feature requests. ~14 praise, 27 "thank you", 0 switch reports.

## Stage

- **Current**: **Alpha** (~62% vs ~75% beta bar). Alpha gate ([ROADMAP.md](../ROADMAP.md)) passes on macOS.
- **To beta (~280–480 h, ~13 pts)**: 5 `B` gaps in [gaps.md](gaps.md) (~170–310 h) + ~92 open core bugs (40–80 h) + stability: full sensor decode for CR3 variants & HE NEF, measured colour + scored fidelity suite for popular cameras, Subject/Sky/People masks, macOS/Windows/Linux CI test execution.

## Effort calibration

- Pace (2026-09-30 to 2026-10-10): 1,066 non-merge commits, 325 PRs, 159 clock hours (4–6 parallel agents). M0–M13: ≈25 active hours parallel vs 110–170 h sequential estimate.
- Small UI/library rows: ~6–12 min/row.
- Raw decoders: RW2 6.5 h (#215), compressed RAF 8.6 h (#282), CR3 CRX 10 h (#279), lossy NEF 4.7 h (#633), ORF 12.8 bpp 1.7 h (#651), HEIC 7 h (#609).
- Large features: AI RAW denoise 8.3 h (#384), SAM 3 14.9 h (#162), HDR edit/export 2.3 h (#646), German UI 13.8 h (#267). Long-tail verification multiplier: 1.3–1.5×.

## History of the numbers

| Date | Checklist (all / P0 / P1 / P2) | Ready for real work | Remaining to full parity | Source |
|---|---|---|---|---|
| 2026-10-15 | unchanged | ~62% full · ~52% mainstream · ~65% essentials | unchanged | `docs/raw/coverage.py` (98% use-weighted, 596 verified) |
| 2026-10-12 | 81.1% (unchanged) | ~61% full · ~51% mainstream · ~65% essentials | unchanged | 22 CR3 bodies verified |
| 2026-10-10 (RAW) | 81.1% (unchanged) | ~61% full · ~49% mainstream · ~64% essentials | unchanged | RAW measured model-by-model |
| 2026-10-10 (final) | 81.1% (unchanged) | ~59% full · ~51% mainstream · ~63% essentials | 1,000–1,800 h / 450–840 h / 160–300 h | additive dimension sum |
| 2026-10-10 (later) | 81.1% (unchanged) | ~46% full · ~51% mainstream · ~63% essentials | 1,000–1,800 h | full × discounts (superseded) |
| 2026-10-10 | 81.1% / 98.0% / 95.1% / 46.9% (517 rows) | ~55% | 1,000–1,800 h | re-measure |
| 2026-10-08 | 79.7% / 98.2% / 95.6% / 41.6% (509 rows) | 60–70% | — | ROADMAP *Where we stand* |
| 2026-10-02 | 75.6% | — | 270–505 h | ROADMAP *Parity estimate* |

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-11-30 | patch | FITS astrophotography decode (`crates/raw/src/vendor/fits.rs`, `crates/meta/src/fits.rs`, #1604) |
| 2026-11-25 | minor | OpenEXR scene-linear export (half/float, Rec. 2020 / ACEScg) |
| 2026-11-24 | patch | Export screen SDR/HDR preview of first photo |
| 2026-11-24 | minor | Sony SRF + upright S200 EXR RAF; 47 Olympus/OM verified (92% decode, 45% verified, 89% use-weighted verified) |
| 2026-11-24 | minor | Gain map AVIF/JXL export (`hdrMode: gainMap`); HDR stays 85% |
| 2026-11-05 | minor | AI Super Resolution/Sharpen opt-in Real-ESRGAN General v3 (upstream #3493) |
| 2026-11-05 | minor | AI Denoise for finished JPEG/PNG/TIFF (upstream #3279) |
| 2026-11-02 | patch | RawNIND weights CC BY 4.0 opt-in `rawnind-model` (upstream #1760) |
| 2026-10-26 | minor | Built-in BM3D Bayer denoiser without model (upstream #2982) |
| 2026-10-21 | minor | HDR 80% → 85% (GPU HDR render, gap 14 closed; X11/XWayland SDR limit) |
| 2026-10-20 | minor | HDR 70% → 80% (zoomed views, Before/After, Compare, Secondary Display, HDR Preview toggle) |
| 2026-10-20 | minor | Gap 29 narrowed to AI Denoise on merged DNGs (JPEG response curve + f16 frames done) |
| 2026-10-20 | minor | Gaps audit: gaps 2 & 8 non-blocking; 5 `B` gaps ~170–310 h; beta ~280–480 h |
| 2026-10-18 | minor | Minolta MRW sensor decode; 6 Konica Minolta verified |
| 2026-10-15 | minor | Batch 40 merge: RAW 98% use-weighted; full 61.7%, mainstream 75.6% (~52%), essentials 78.5% (~65%) |
| 2026-10-14 | minor | Localization ~52% → ~55% (de, es, fr, ja, uk) |
| 2026-10-14 | minor | Merge 100% → 88% (LR-MERGE-HDR 🟡 on 67 MP brackets, gap 29) |
| 2026-10-14 | minor | Gap 4 (full-res zoom) closed |
| 2026-10-14 | minor | Camera sweep #1327: 30 models / 40 CC0 files (`coverage_sweep_corpus.rs`, `coverage-sweep.tsv`, 515 → 545 verified) |
| 2026-10-14 | minor | RAW 82% decode, 36% verified (integration batch 36) |
| 2026-10-13 | minor | CRW/ERF/MEF decoded (91% decode, 22% verified, 90% use-weighted, RAW decode 81%) |
| 2026-10-13 | minor | Pre-X SuperCCD RAF, Z 8/Z 9 verified (90% decode, 20% verified, 89% use-weighted) |
| 2026-10-13 | minor | ARW v1, Z 6II packed NEF, 31 bodies verified (88% decode, 19% verified, 89% use-weighted, RAW decode 80%, readiness ~58%) |
| 2026-10-13 | minor | LR-VIEW-ZOOM ✅; views remaining 10–25 h |
| 2026-10-13 | minor | Compressed ORF decoded (86% decode, 87% use-weighted, RAW decode 78%, remaining 240–465 h; ORF non-blocking) |
| 2026-10-12 | minor | UI/UX remaining 34–58 h → 32–54 h (keyboard canvas tools) |
| 2026-10-12 | minor | UI/UX remaining 40–70 h → 34–58 h (accessibility audit) |
| 2026-10-12 | minor | 22 CR3 bodies verified (92% use-weighted, RAW decode 83%, full 61.2%) |
| 2026-10-12 | minor | 117 Nikon/Fujifilm bodies verified (86% use-weighted) |
| 2026-10-12 | minor | Mamiya MEF decoded (241 verified, 35 unsupported) |
| 2026-10-12 | minor | Epson ERF decoded (240 verified, 229 preview-only) |
| 2026-10-11 | minor | EOS R5 Mark II CR3 verified (85% use-weighted, RAW decode 77%) |
| 2026-10-10 | major/minor | Initial progress-docs measurement, audience breakdowns, and stage gate check |
