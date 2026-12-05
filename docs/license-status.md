# Licence status

Snapshot: 2026-12-05, after the GPL conversion (2026-12-05: the Open questions section was added). Source of truth: each crate's
`Cargo.toml`, `NOTICE`, `LICENSE*`, and the per-file notices named below. This
document is an inventory, not legal advice.

## Rules this inventory applies

- **Core Chromaforge code is `GPL-3.0-or-later` only.** It is not MIT.
- **Adopted code must be GPL-3.0-compatible or Apache-2.0.** MIT is allowed only
  as a complete, isolated module/library or a plugin, with provenance in `NOTICE`.
- **No upstream code is taken, whatever the licence.** Upstream is ideas-only;
  see [`docs/upstream-pr-intake.md`](upstream-pr-intake.md).
- New contributions are accepted under `GPL-3.0-or-later` only.
- **A contributor converting their own code follows [`docs/licence-conversion.md`](licence-conversion.md)** and
  updates this page in the same PR.
- A crate's manifest licence is **package-level**. An adopted file can still be
  under its original licence, named in `NOTICE` or its file header. That is why
  some entries below are marked **ambiguous**.

## Contributor consent

- @Kaan88: I consent to licensing my own original contributions to Chromaforge
  under the GNU General Public License, version 3 or any later version
  (GPL-3.0-or-later).

## Workspace crates

All workspace crates below are `GPL-3.0-or-later` unless the next table says
otherwise.

### Apps

`lcc-android`, `lcc-app`, `lcc-cli`, `lcc-cli-launcher`, `lcc-web` — core
application code, GPL-only.

### Tooling

`xtask` — core tooling, GPL-only.

### Core crates

`lcc-actions`, `lcc-android-host`, `lcc-audio-out`, `lcc-book`, `lcc-brand`,
`lcc-camdb`, `lcc-catalog`, `lcc-classic-slideshow`, `lcc-codecs`, `lcc-color`,
`lcc-colourfit`, `lcc-credentials`, `lcc-denoise`, `lcc-denoise-core`,
`lcc-develop`, `lcc-diag`, `lcc-engine`, `lcc-faces`, `lcc-fidelity`,
`lcc-filters`, `lcc-firstclick`, `lcc-fuzzkit`, `lcc-genfill`, `lcc-geo`,
`lcc-geocode`, `lcc-geom`, `lcc-gpu`, `lcc-gpumem`, `lcc-hash`, `lcc-hdrmeta`,
`lcc-heif`, `lcc-immich`, `lcc-inpaint`, `lcc-layout`, `lcc-lensdb`, `lcc-mcp`,
`lcc-merge`, `lcc-meta`, `lcc-ml`, `lcc-net`, `lcc-notes`, `lcc-onnxrt`,
`lcc-opendocs`, `lcc-pdf`, `lcc-peer`, `lcc-pipeline`, `lcc-plugins`,
`lcc-preview`, `lcc-print`, `lcc-psd`, `lcc-publish`, `lcc-raster`, `lcc-raw`,
`lcc-scenes`, `lcc-slideshow`, `lcc-surface`, `lcc-sync`, `lcc-sysmem`,
`lcc-testkit`, `lcc-tether`, `lcc-text`, `lcc-tiff`, `lcc-ui-egui`, `lcc-updater`,
`lcc-video`, `lcc-video-export`, `lcc-webgallery`, `lcc-winjob`, `lcc-winmsi`,
`lcc-winspool` — GPL-only at package level.

Several of these contain adopted permissive modules; see
[Modules with file-level licences](#modules-with-file-level-licences).

### Crates that also carry an adopted option

| Crate | Manifest licence | Adopted material | Status |
|---|---|---|---|
| `lcc-camprof` | `GPL-3.0-or-later OR MIT OR Apache-2.0` | RADcamProfiles engine, MIT/Apache | Package tri-license; whole crate is also available under MIT/Apache |
| `lcc-fetch` | `GPL-3.0-or-later OR Apache-2.0` | Apache-2.0 model-download code | Package dual-license |
| `lcc-segment` | `GPL-3.0-or-later OR Apache-2.0` | SAM 2/3, DINOv2, OWLv2, Depth Anything, EoMT ports, Apache-2.0 | Package dual-license |
| `lcc-tflite` | `GPL-3.0-or-later OR Apache-2.0` | TensorFlow Lite schema/behaviour and MediaPipe data, Apache-2.0 | Package dual-license |
| `lcc-libraw` | `GPL-3.0-or-later` | LibRaw itself is LGPL-2.1 (or CDDL-1.0), linked opt-in | GPL-only wrapper; LGPL notice stays |
| `lcc-dnglab` | `GPL-3.0-or-later` | dnglab's `rawler` crate is LGPL-2.1, a crates.io dependency (opt-in `dnglab` feature) | GPL-only wrapper; LGPL notice stays |

## Modules with file-level licences

These are the main adopted modules inside the repository. Unless noted, the
crate package stays GPL-only and the file/header carries the original licence.

| Module | Original licence | Crate package | Note |
|---|---|---|---|
| `crates/camprof/src/*` | MIT or Apache-2.0 (RADcamProfiles) | `lcc-camprof` GPL/MIT/Apache | Package already carries both options |
| `crates/segment/src/*` | Apache-2.0 (Hugging Face/Meta, OneSlips ports) | `lcc-segment` GPL/Apache | Package already carries Apache |
| `crates/tflite/src/*` | Apache-2.0 (TensorFlow/MediaPipe-derived) | `lcc-tflite` GPL/Apache | Package already carries Apache |
| `crates/fetch` | Apache-2.0 | `lcc-fetch` GPL/Apache | Package already carries Apache |
| `crates/inpaint/src/*` | MIT or Apache-2.0 (PhotoCraft port) | `lcc-inpaint` GPL-only | **Ambiguous:** file-level MIT/Apache is in `NOTICE` but the package does not advertise it |
| `crates/surface/src/tactilebridge.rs` | MIT (RAD Films / TactileBridge) | `lcc-surface` GPL-only | **Ambiguous:** same package/file mismatch |
| `crates/raw/src/vc5.rs` | Apache-2.0 or MIT (GoPro GPR SDK) | `lcc-raw` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/raw/src/spectral_table.rs` | Apache-2.0 (rawtoaces-data) + CC-BY-4.0 CIE data | `lcc-raw` GPL-only | **Ambiguous:** package/file mismatch; attribution required |
| `crates/raw/src/vendor/crx.rs` | LGPL-2.1 (LibRaw) | `lcc-raw` GPL-only | Compatible; LGPL notice must stay |
| `crates/raw/src/highlight/opposed.rs`, `laplacian.rs` | GPL-3.0-or-later (darktable) | `lcc-raw` GPL-only | Compatible |
| `crates/raw/src/demosaic/rcd.rs` | GPL-3.0-or-later (RawTherapee) | `lcc-raw` GPL-only | Compatible |
| `crates/pipeline/src/tone_eq.rs` | GPL-3.0-or-later (darktable) | `lcc-pipeline` GPL-only | Compatible |
| `crates/ui-egui/locales/*` | MIT or Apache-2.0 (contributor translations) | `lcc-ui-egui` GPL-only | **Ambiguous:** package/file mismatch, listed in `assets/ATTRIBUTION.md` |
| `crates/ui-egui/src/icons.rs` (Lucide subset) | ISC (Lucide; portions Feather/MIT) | `lcc-ui-egui` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/ui-egui/src/eyedropper.rs` | MIT (OneSlips) | `lcc-ui-egui` GPL-only | **Ambiguous:** package/file mismatch |
| `crates/pipeline/src/mask_space.rs` | Not stated: OneSlips' own design from his fork, which is MIT like the upstream app (see `NOTICE`) | `lcc-pipeline` GPL-only | **Ambiguous:** no file-level licence recorded; a maintainer must say whether it is original work under the project licence or an MIT port |
| `crates/camdb/src/calibration.rs` | Data constant `MIT OR Apache-2.0` | `lcc-camdb` GPL-only | **Ambiguous:** code says MIT/Apache, package says GPL-only |
| `crates/camdb/data/cameras/libraw.toml` | LGPL-2.1 (LibRaw) | `lcc-camdb` GPL-only | Compatible; LGPL notice stays |
| `crates/camdb/data/cameras/dcraw.toml` | dcraw's own "free for all uses" statement, Foveon block excluded | `lcc-camdb` GPL-only | **Ambiguous:** not an SPDX licence |
| `crates/denoise-core/src/known.rs` | Model weights MIT/Apache-2.0 or CC BY 4.0, download only | `lcc-denoise-core` GPL-only | Weights are not shipped; metadata only |
| `crates/scenes` (generated demo images) | Entries say MIT/Apache-2.0 for the upstream contributors | `lcc-scenes` GPL-only | **Ambiguous:** asset entries and package licence differ |

## Outside the workspace

| Area | Licence | Status |
|---|---|---|
| `sdk/plugin`, `sdk/stamp`, `sdk/examples/*` | MIT | Separate libraries/plugins; allowed as complete modules, not core |
| `tools/denoise-train/rawdump` | MIT OR Apache-2.0 | Development tool, not product core |
| `vendor/candle-core`, `vendor/egui-wgpu`, `vendor/naga` | MIT OR Apache-2.0 | Vendored third-party dependencies |
| `assets/ATTRIBUTION.md` rows | Many MIT/Apache/CC/OFL entries | Assets are not core code; per-entry licences still apply |
| `LICENSE` | MIT text | Deliberately kept for adopted MIT modules; core GPL text is `LICENSE-GPL-3.0.txt` |
| `LICENSE-APACHE` in `crates/segment` / `crates/fetch` | Apache-2.0 | Adopted-module notices |
| `LICENSE-LibRaw-LGPL-2.1.txt` | LGPL-2.1 | LibRaw notice |
| `crates/dnglab/LICENSE-rawler-LGPL-2.1.txt` | LGPL-2.1 | rawler (dnglab) notice |
| craft-fonts (external build input) | OFL | Fetched by packaging scripts; not MIT core code |

## Ambiguities

1. **Package-level dual licences also cover project-authored changes.** The four
   adopted-code crates (`lcc-camprof`, `lcc-fetch`, `lcc-segment`, `lcc-tflite`)
   are licensed as whole crates under the original option. Strict GPL-only core
   inside those crates would need per-file headers or splitting the adopted code
   into separate crates.
2. **Several GPL-only crates contain MIT/Apache modules.** `lcc-inpaint`,
   `lcc-surface`, `lcc-raw`, `lcc-ui-egui` and `lcc-camdb` have file-level
   notices that are not reflected in the package manifest. The file licence
   survives, but a scanner reading only `Cargo.toml` will report the crate as
   GPL-only.
3. **`LICENSE` is MIT while the project is GPL.** That is intentional for adopted
   modules, but it is easy to misread. `LICENSE-GPL-3.0.txt` is the core licence.
4. **dcraw data is not under an SPDX licence.** `dcraw.toml` relies on dcraw's
   "free for all uses" statement; the GPL RESTRICTED (Foveon) block is excluded.
5. **CIE data is CC-BY-4.0.** `spectral_table.rs` carries attribution obligations
   separate from the crate's GPL licence.
6. **Translation data and icons are permissive inside a GPL crate.** See
   `assets/ATTRIBUTION.md`; the package manifest does not show this.
7. **`sdk/*` is MIT by design.** It is a separate library/plugin surface, not
   core, and is allowed by the current rule. It is still part of any future MIT
   inventory because it ships in the repository.
8. **`assets/ATTRIBUTION.md` still has MIT/Apache entries for original assets.**
   Those are not core code, but they remain shipped material.

## Open questions

Recorded as the repository states them; none is resolved here, and nothing on this page claims that it is.

1. **Black-box measurements of Lightroom on photos whose owner's agreement is not recorded.** AGENTS.md allows
   black-box measurement of another app on our own synthetic charts or on photos whose owner agrees, and shipping the
   fitted numbers. Two shipped fits used a photograph: the `lc.eboda` look (`crates/pipeline/src/profiles.rs`, one Leica
   SL photograph) and the Whites / Blacks response tables (`crates/pipeline/src/tone.rs`, one Sony A7 V raw; they also
   fitted the Highlights / Shadows weights in `finish.rs`). `NOTICE` and the module docs say the repository records neither the
   owner nor an agreement. Question: who owns each photo, and did they agree? (Until answered, the fits are kept and the
   claim of compliance is not made.)
2. **Files marked "Ported from OneSlips' fork (own design there)" in GPL-only crates.** The fork is MIT-licensed like the
   upstream app, and the files record no other licence, so each is either original work that may be licensed
   `GPL-3.0-or-later` or an MIT port that AGENTS.md allows only as a complete, isolated module, library or plugin. Not
   decided for: `crates/pipeline/src/mask_space.rs` (`lcc-pipeline`; its later review fixes are adapted from upstream pull
   request #3550, which is upstream code taken before the 2026-11-30 ideas-only rule), `crates/develop/src/recipe.rs` and
   `crates/develop/src/retouch.rs` (`lcc-develop`), `crates/segment/src/identity.rs` (`lcc-segment`, package
   `GPL-3.0-or-later OR Apache-2.0`), and the other files with the same header (`git grep 'Ported from OneSlips'`).
   Question for the maintainer: original work under the project licence, or MIT ports to list here and isolate?

## Next: MIT / storytold inventory

This is the candidate list for the rewrite/isolation pass, not a conclusion:

- The MIT/Apache modules in the table above, especially those marked
  **ambiguous**.
- `sdk/*`, `tools/denoise-train/rawdump`, `vendor/*` and `assets/ATTRIBUTION.md`
  entries (allowed, but to be listed and consciously kept or replaced).
- Storytold references: `NOTICE` (upstream project attribution), `README`
  fork statement, `docs/upstream-*`, `assets/ATTRIBUTION.md` links,
  `packaging/fonts.sh` / `packaging/windows/fonts.ps1` craft-fonts checkout, and
  the `storytold/photocraft-corpus` test data reference.
- Cargo dependencies under MIT/Apache/BSD/ISC do not make core code MIT; they are
  separate modules/libraries. They still belong in the dependency inventory.

## Updating this page

Change this page in the same PR that changes a licence, adds adopted code, or
converts a contributor's code. Update the crate or module row, the
**Ambiguities** it clears, and the **Next** list; move the snapshot date in the
header. A licence change that leaves this page stale is an incomplete change.

## Summary

- **Core/project-only crates:** GPL-3.0-or-later only.
- **Adopted-code crates:** GPL plus their original option, at package level.
- **GPL-only crates with adopted permissive modules:** compatible, but the
  package/file split is the main ambiguity to clean up.
- **MIT outside core:** `sdk/*`, tools, vendor, assets, and the adopted modules
  listed above.
