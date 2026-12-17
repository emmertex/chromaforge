# SIL testing (software in the loop)

Drives the real app end-to-end through photographer workflows and checks state invariants after every step (no exact-pixel assertions).

## Architecture & scenarios

- **App harness** (`apps/cli/tests/sil.rs`): spawns `app-cli snapshot --library DIR --script -` (headless CPU desktop app + UI + engine + catalog) using [control-protocol.md](control-protocol.md) on stdin/stdout, isolated `CHROMAFORGE_CONFIG_DIR`, temp library, procedural `lcc-scenes` JPEGs, and optional `corpus/raw`. "Reopen" = EOF exit + restart on same library.

| Test | Scope |
|---|---|
| `sil_workflow` | import → cull (rate, flag, reject, label, filter) → develop (Auto, sliders, WB picker, crop, radial mask, preset) → copy/paste & Synchronize → Match Total Exposures & Match Look (1 undo) → virtual copy, history → albums & smart collection → keywords/metadata → export JPEG/TIFF/Original+Settings → XMP read/write → print render → slideshow export (foreground PDF, background JPEG, bad format rejected) → reopen |
| `sil_video` | synthetic H.264 (`lcc_video::test_util`): import, grade, lens vignetting, Rotate, Upright Level, poster frame, undo/redo, decodable movie export, reopen |
| `sil_raw_workflow` | corpus raws (skipped if absent): import, Auto, sliders, WB, export JPEG/DNG, XMP, reopen |
| `sil_adaptive_presets` | built-in adaptive preset on 3 photos (look + 2 scene masks each), re-apply replaces masks, user preset transfer, invalid preset/ids refused, undo/redo, reopen |
| `sil_monkey` | seeded random actions (~8% hostile: bogus ids, huge/out-of-range numbers, control chars); reopens every 100 steps and at end; caps virtual copies at `MONKEY_MAX_PHOTOS` (64) |

- **Engine roundtrip** (`crates/engine/tests/it/roundtrip.rs`, `cargo test -p lcc-engine --test it roundtrip`):
  - `import_develop_export_reimport_keeps_settings_metadata_and_sane_pixels`: JPEG import → metadata/edits → JPEG export + XMP → fresh library re-import (settings/metadata preserved; pixel size/decodability/non-blank/brightness monotonicity).
  - `exporting_a_photo_whose_original_is_gone_is_an_error_not_a_panic`: missing original returns error, never panics.
- **Sync properties** (`crates/sync/src/proptests.rs`, `cargo xtask sil sync`): group/collection/LWW merges are commutative, associative, idempotent; convergent across write orders; owner grant bounds enforced. `PROPTEST_CASES=5000` for deep runs.

## Invariants (checked every step)

- **Liveness**: reply within 180 s (else deadlock), no `panicked at` or signal crash, clean EOF exit.
- **Clean errors**: every reply has `ok`; errors contain non-panic messages.
- **Catalog consistency**: selection contains valid IDs + active photo, `visibleCount` matches listed photos, `library.info` matches catalog, album counts ≤ library total.
- **Undo/redo**: restores exact catalog fields, develop settings, and albums.
- **Reopen**: identical state fingerprint before quit and after restart.
- **Export / Slideshow**: 1 decodable file per photo (`lcc-codecs`); Original+Settings writes XMP; slideshow PDF starts with `%PDF`, 1 JPEG per slide, background activity drains without error or leftover `.part`.
- **XMP**: read-back settings equal written settings.
- **Activity stack**: empties cleanly.

## Commands & environment

```sh
cargo xtask sil                                  # all scenarios
cargo xtask sil monkey --seed 42 --steps 2000    # deep monkey run
SIL_CORPUS=/path/to/raws cargo xtask sil raw     # raw workflow
```

- Env vars: `SIL_SEED`, `SIL_STEPS` (default 200), `SIL_CORPUS`, `SIL_OUT` (default temp dir), `SIL_KEEP=1` (preserve passing dir).
- Nightly corpus CI ([`ci.md`](ci.md#nightly)) runs `sil_raw_workflow` against pinned raw corpus; skips count against `ci/skip-allowlist.toml`.

## Render fidelity suite

Numeric regression suite (`crates/pipeline/tests/it/fidelity.rs`, `crates/fidelity`):
- **Inputs**: 4 procedural `lcc-scenes` + up to 4 CC0 JPEGs from `corpus/images/` at 128 px long edge.
- **Tools**: unedited + Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Vibrance, Saturation, Temp, Texture, Clarity, Dehaze, Sharpening, Luminance NR across all process versions.
- **References**: local gitignored `fidelity-refs/` (`--refs DIR` or `CHROMAFORGE_FIDELITY_REFS`). Never committed.
- **Metrics**: per-render mean & p95 CIEDE2000 (sRGB → L\*a\*b\* D50) and luma SSIM; aggregated to `fidelity-refs/report.json` and checked against `crates/pipeline/tests/fidelity/tolerances.json` (`"*"` default). Missing refs record an `Input` skip.

```sh
cargo xtask fidelity --regen        # write refs from current renderer
cargo xtask fidelity                # compare against refs (also in `cargo xtask sil`)
cargo xtask fidelity --refs DIR
cargo xtask fidelity --baseline     # update process-baseline.json after adding a process
```

- **Process baseline (CI gate)**: `frozen_processes_keep_their_committed_baseline` (`cargo test -p lcc-pipeline`, no refs needed) checks non-latest processes stay within `crates/pipeline/tests/fidelity/process-baseline.json` (±`tolerance` ΔE / L\*a\*b\*). Process-version retunes ([process-versions.md](process-versions.md)) must keep frozen processes within tolerance.
- **ColorChecker chart**: `lcc_fidelity::chart` (X-Rite `COLORCHECKER_CLASSIC` in linear RGB) + `lcc_fidelity::measure_chart` → `the_colorchecker_chart_survives_the_unedited_pipeline` bounds mean ΔE2000 via `colorchecker_mean_de2000` and checks `Saturation = -100` shifts it.

## Failure debugging

Failure output provides `report.txt` (step timings/requests/outcomes), `replay.jsonl` (`# --- start` / `# --- quit` reopen markers), kept library/shoot dirs, and `SIL_SEED=… cargo xtask sil monkey`. Replay with `chromaforge-cli snapshot --library NEW_DIR --script part.jsonl` (split at `# --- quit`), minimize, and add a regression test.

## Fuzz targets

Pure-Rust `lcc-fuzzkit` seeded mutators (`fuzz_target` tests):

| Target | Test | Coverage |
|---|---|---|
| `raw` | `crates/raw/tests/fuzz_target.rs` | DNG (uncompressed, LJ92, lossy), corpus raws → probe, preview, decode, develop |
| `tiff` | `crates/tiff/tests/fuzz_target.rs` | classic/BigTIFF, LE/BE → parse, IFDs, layout |
| `codecs` | `crates/codecs/tests/fuzz_target.rs` | JPEG, PNG, TIFF, WebP, corpus → decode, headers, thumbs, ICC, gain maps |
| `meta` | `crates/meta/tests/fuzz_target.rs` | EXIF/XMP → extract, EXIF, IPTC, XMP parse/merge |
| `develop` | `crates/develop/tests/fuzz_target.rs` | untrusted JSON → `from_untrusted_json`, `merged` |
| `lightroom` | `crates/engine/src/tests_fuzz_lightroom.rs` | SQLite / `.lrcat` → reader, import |
| `peer` | `crates/peer/tests/fuzz_target.rs` | mDNS packets, beacon TXT, loopback handshake frames |

```sh
cargo xtask fuzz
cargo xtask fuzz raw lightroom --secs 1800 --rng 7
cargo xtask fuzz --list
```

Env: `LCC_FUZZ_SECS`, `LCC_FUZZ_RNG`, `LCC_FUZZ_CORPUS`, `LCC_FUZZ_CRASH_DIR`. Crashes save to `target/fuzz/crashes/<target>/<target>-<hash>.bin` (fold minimized bytes inline into format hostile-input tests, never media files). Nightly `.github/workflows/fuzz.yml` runs 30 min per target.

## Adding scenarios & hostile-input tables

- New scenario in `apps/cli/tests/sil.rs`: `Sil::new` → `shoot` → `start` → `import` → `ok`/`cmd`/`request` → `consistent()` → `undo_redo_roundtrip()` → `reopen_keeps_everything()` → `finish()`. Extend monkey via `random_action`.
- Compressed raw containers (CR3 lossless/C-RAW, ARW6, GoPro VC-5, Fujifilm compressed Bayer/X-Trans RAF, Nikon HE) share table in `crates/raw/src/vendor/container_robust.rs`: builds valid seeds via procedural encoders, runs full truncations + `lcc-fuzzkit` mutations under strict runtime deadlines and sample-count caps. DNG/vendor TIFF stay in `crates/raw/tests/it/robust.rs` and `vendor_robust.rs`. Raise iterations via `LCC_FUZZ_ITERS=N` (e.g. `LCC_FUZZ_ITERS=30000 cargo test -p lcc-raw --lib container_robust`); append failing cases to `regressions`.
