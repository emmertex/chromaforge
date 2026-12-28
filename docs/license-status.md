# Licence status

Snapshot: 2026-12-26 (translation catalogs merged; post-GPL conversion; Open questions added 2026-12-05; GPL-compatible adoption in core 2026-12-11, #2043). Source of truth: `Cargo.toml`, `NOTICE`, `LICENSE*`, per-file headers. Inventory only, not legal advice.

## Rules

- **Core code:** `GPL-3.0-or-later` only (not MIT); new contributions `GPL-3.0-or-later` only.
- **Why GPL:** protect contributors from a rug pull: GPL outbound, no CLA or copyright assignment, no relicensing a contribution without its author's consent.
- **Adopted code:** any GPL-3.0-compatible licence (GPL, LGPL, Apache-2.0, MIT, BSD, ISC, Zlib) may go into core, keeping its original notice (file header/module docs + `NOTICE` with licence text). Package/file mismatches below are then documentation gaps, not violations.
- **Upstream:** ideas-only regardless of licence ([`docs/upstream-pr-intake.md`](upstream-pr-intake.md)).
- **Self-conversion:** follow [`docs/licence-conversion.md`](licence-conversion.md) and update this page in the same PR.
- **Package vs file:** `Cargo.toml` licence is package-level; adopted files keep original licence in `NOTICE`/header (flagged **ambiguous** below).

## Contributor consent

- `@Kaan88`: consents to `GPL-3.0-or-later` for own original contributions.
- `@blwfish`: consents to `GPL-3.0-or-later` for own original contributions.

## Workspace crates

All workspace crates are `GPL-3.0-or-later` unless listed in the dual-licence table below.

- **Apps (GPL-only):** `lcc-android`, `lcc-app`, `lcc-cli`, `lcc-cli-launcher`, `lcc-web`
- **Tooling (GPL-only):** `xtask`
- **Core crates (package-level GPL-only):** `lcc-actions`, `lcc-android-host`, `lcc-audio-out`, `lcc-book`, `lcc-brand`, `lcc-camdb`, `lcc-catalog`, `lcc-classic-slideshow`, `lcc-codecs`, `lcc-color`, `lcc-colourfit`, `lcc-credentials`, `lcc-denoise`, `lcc-denoise-core`, `lcc-develop`, `lcc-diag`, `lcc-engine`, `lcc-faces`, `lcc-fidelity`, `lcc-filters`, `lcc-firstclick`, `lcc-fuzzkit`, `lcc-genfill`, `lcc-geo`, `lcc-geom`, `lcc-gpu`, `lcc-gpumem`, `lcc-hash`, `lcc-hdrmeta`, `lcc-heif`, `lcc-immich`, `lcc-inpaint`, `lcc-layout`, `lcc-lensdb`, `lcc-mcp`, `lcc-merge`, `lcc-meta`, `lcc-ml`, `lcc-net`, `lcc-notes`, `lcc-onnxrt`, `lcc-opendocs`, `lcc-pdf`, `lcc-peer`, `lcc-pipeline`, `lcc-pluginkit`, `lcc-plugins`, `lcc-preview`, `lcc-print`, `lcc-psd`, `lcc-publish`, `lcc-raster`, `lcc-raw`, `lcc-readcap`, `lcc-scenes`, `lcc-surface`, `lcc-sync`, `lcc-sysmem`, `lcc-testkit`, `lcc-tether`, `lcc-text`, `lcc-tiff`, `lcc-ui-egui`, `lcc-updater`, `lcc-video`, `lcc-video-export`, `lcc-watch`, `lcc-webgallery`, `lcc-winjob`, `lcc-winmsi`, `lcc-winspool`, `lcc-zipread`

### Crates with adopted licence options

| Crate | Manifest licence | Adopted material | Status |
|---|---|---|---|
| `lcc-camprof` | `GPL-3.0-or-later OR MIT OR Apache-2.0` | RADcamProfiles engine, MIT/Apache | Package tri-license; whole crate also under MIT/Apache |
| `lcc-fetch` | `GPL-3.0-or-later OR Apache-2.0` | Apache-2.0 model-download code | Package dual-license |
| `lcc-segment` | `GPL-3.0-or-later OR Apache-2.0` | SAM 2/3, DINOv2, OWLv2, Depth Anything, EoMT ports, Apache-2.0 | Package dual-license |
| `lcc-tflite` | `GPL-3.0-or-later OR Apache-2.0` | TFLite schema/behaviour & MediaPipe data, Apache-2.0 | Package dual-license |
| `lcc-libraw` | `GPL-3.0-or-later` | LibRaw LGPL-2.1 (or CDDL-1.0), opt-in link | GPL-only wrapper; LGPL notice stays |
| `lcc-dnglab` | `GPL-3.0-or-later` | dnglab `rawler` crate LGPL-2.1 (crates.io, opt-in `dnglab` feature) | GPL-only wrapper; LGPL notice stays |

## Modules with file-level licences

| Module | Original licence | Crate package | Note |
|---|---|---|---|
| `crates/camprof/src/*` | MIT or Apache-2.0 (RADcamProfiles) | `lcc-camprof` GPL/MIT/Apache | Package carries both options |
| `crates/segment/src/*` | Apache-2.0 (Hugging Face/Meta, OneSlips ports) | `lcc-segment` GPL/Apache | Package carries Apache |
| `crates/tflite/src/*` | Apache-2.0 (TensorFlow/MediaPipe-derived) | `lcc-tflite` GPL/Apache | Package carries Apache |
| `crates/fetch` | Apache-2.0 | `lcc-fetch` GPL/Apache | Package carries Apache |
| `crates/inpaint/src/*` | MIT or Apache-2.0 (PhotoCraft port) | `lcc-inpaint` GPL-only | **Ambiguous:** MIT/Apache in `NOTICE`, omitted from manifest |
| `crates/surface/src/tactilebridge.rs` | MIT (RAD Films / TactileBridge) | `lcc-surface` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/raw/src/demosaic/mod.rs` (`remosaic_rggb`) | MIT (upstream PR #1828, pre-2026-11-30) | `lcc-raw` GPL-only | Compatible; notice in `NOTICE` (#2043) |
| `crates/raw/src/vc5.rs` | Apache-2.0 or MIT (GoPro GPR SDK) | `lcc-raw` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/raw/src/spectral_table.rs` | Apache-2.0 (rawtoaces-data) + CC-BY-4.0 CIE data | `lcc-raw` GPL-only | **Ambiguous:** package/file mismatch; attribution required |
| `crates/raw/src/vendor/crx.rs` | LGPL-2.1 (LibRaw) | `lcc-raw` GPL-only | Compatible; LGPL notice must stay |
| `crates/raw/src/highlight/opposed.rs`, `laplacian.rs` | GPL-3.0-or-later (darktable) | `lcc-raw` GPL-only | Compatible |
| `crates/raw/src/demosaic/rcd.rs` | GPL-3.0-or-later (RawTherapee) | `lcc-raw` GPL-only | Compatible |
| `crates/pipeline/src/tone_eq.rs` | GPL-3.0-or-later (darktable) | `lcc-pipeline` GPL-only | Compatible |
| `crates/ui-egui/locales/*` | Mixed: original translations MIT or Apache-2.0; messages merged from `locales/fork/` as contributed (MIT or GPL-3.0-or-later, by date); new ones GPL-3.0-or-later; each file as a whole GPL-3.0-or-later | `lcc-ui-egui` GPL-only | **Ambiguous:** package/file mismatch, in `assets/ATTRIBUTION.md` |
| `crates/ui-egui/src/icons.rs` (Lucide subset) | ISC (Lucide; portions Feather/MIT) | `lcc-ui-egui` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/ui-egui/src/eyedropper.rs` | MIT (OneSlips) | `lcc-ui-egui` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/pipeline/src/mask_space.rs` | Unstated (OneSlips' MIT fork design; see `NOTICE`) | `lcc-pipeline` GPL-only | **Ambiguous:** no file licence; maintainer decision needed (project vs MIT port) |
| `crates/camdb/src/calibration.rs` | Data constant `MIT OR Apache-2.0` | `lcc-camdb` GPL-only | **Ambiguous:** code MIT/Apache, manifest GPL-only |
| `crates/camdb/data/cameras/libraw.toml` | LGPL-2.1 (LibRaw) | `lcc-camdb` GPL-only | Compatible; LGPL notice stays |
| `crates/camdb/data/cameras/dcraw.toml` | dcraw "free for all uses" (Foveon excluded) | `lcc-camdb` GPL-only | **Ambiguous:** non-SPDX licence |
| `crates/denoise-core/src/known.rs` | Weights MIT/Apache-2.0 or CC BY 4.0 (download-only) | `lcc-denoise-core` GPL-only | Metadata only; weights not shipped |
| `crates/scenes` (generated demo images) | Upstream contributor entries MIT/Apache-2.0 | `lcc-scenes` GPL-only | **Ambiguous:** asset entries differ from package licence |

## Outside the workspace

| Area | Licence | Status |
|---|---|---|
| `sdk/plugin`, `sdk/stamp`, `sdk/examples/*` | MIT | Separate libraries/plugins; allowed, not core |
| `tools/denoise-train/rawdump` | MIT OR Apache-2.0 | Dev tool, not product core |
| `vendor/candle-core`, `vendor/egui-wgpu`, `vendor/naga` | MIT OR Apache-2.0 | Vendored third-party deps |
| `assets/ATTRIBUTION.md` rows | MIT/Apache/CC/OFL | Assets, not core code; per-entry licences apply |
| `LICENSE` | MIT text | Kept for adopted MIT modules; core GPL is `LICENSE-GPL-3.0.txt` |
| `LICENSE-APACHE` in `crates/segment`, `crates/fetch` | Apache-2.0 | Adopted-module notices |
| `LICENSE-LibRaw-LGPL-2.1.txt` | LGPL-2.1 | LibRaw notice |
| `crates/dnglab/LICENSE-rawler-LGPL-2.1.txt` | LGPL-2.1 | rawler (dnglab) notice |
| `craft-fonts` (external build input) | OFL | Fetched by packaging scripts; not MIT core code |

## Ambiguities

1. **Dual-licensed crates cover project-authored edits:** `lcc-camprof`, `lcc-fetch`, `lcc-segment`, `lcc-tflite` carry original option at package level; strict GPL-only core requires per-file headers or crate split.
2. **GPL-only crates with MIT/Apache modules:** `lcc-inpaint`, `lcc-surface`, `lcc-raw`, `lcc-ui-egui`, `lcc-camdb` have file notices absent from `Cargo.toml`.
3. **`LICENSE` vs `LICENSE-GPL-3.0.txt`:** Root `LICENSE` is MIT (for adopted modules); core licence is `LICENSE-GPL-3.0.txt`.
4. **dcraw data:** `dcraw.toml` uses non-SPDX "free for all uses" (GPL RESTRICTED Foveon block excluded).
5. **CIE data:** `spectral_table.rs` carries CC-BY-4.0 attribution obligations.
6. **Translations & icons:** Permissive entries in `assets/ATTRIBUTION.md` inside GPL `lcc-ui-egui`.
7. **`sdk/*`:** MIT by design (library/plugin surface); still part of shipped MIT inventory.
8. **`assets/ATTRIBUTION.md`:** Retains MIT/Apache entries for original non-core assets.

## Open questions

Unresolved; no compliance claim made until resolved:

1. **Lightroom black-box fits on unrecorded-owner photos:** `lc.eboda` (`crates/pipeline/src/profiles.rs`, 1 Leica SL photo) and Whites/Blacks tables (`crates/pipeline/src/tone.rs`, 1 Sony A7 V raw; also fitted Highlights/Shadows weights in `finish.rs`). `NOTICE` and module docs record neither owner nor agreement. Question: who owns each photo and did they consent?
2. **`Ported from OneSlips' fork` files in GPL-only crates:** Fork is MIT; files record no licence (original GPL work vs isolated MIT port). Affected: `crates/pipeline/src/mask_space.rs` (`lcc-pipeline`; later review fixes adapted from upstream PR #3550 before 2026-11-30 ideas-only rule), `crates/develop/src/recipe.rs`, `crates/develop/src/retouch.rs` (`lcc-develop`), `crates/segment/src/identity.rs` (`lcc-segment`, `GPL-3.0-or-later OR Apache-2.0`), and others matching `git grep 'Ported from OneSlips'`.

## Next: MIT / storytold inventory (candidate list)

- Ambiguous MIT/Apache modules above.
- `sdk/*`, `tools/denoise-train/rawdump`, `vendor/*`, `assets/ATTRIBUTION.md`.
- Storytold references: `NOTICE`, `README`, `docs/upstream-*`, `assets/ATTRIBUTION.md` links, `packaging/fonts.sh`, `packaging/windows/fonts.ps1`, `storytold/photocraft-corpus`.
- MIT/Apache/BSD/ISC Cargo deps (separate libraries; track in dependency inventory).

## Updating

Update this page + snapshot date in the same PR as any licence change, adopted-code addition, or contributor conversion (crate/module row, **Ambiguities**, **Next**).
