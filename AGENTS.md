# Agent Instructions

Chromaforge: clean-room, Rust-first photo library + non-destructive raw developer (Lightroom parity). Native macOS/Windows/Linux + WASM. Fork of upstream (`NOTICE`). Single rulebook (`CLAUDE.md` imports this). Issues/PRs: `CONTRIBUTING.md`.

- **Upstream is ideas-only:** never take upstream code/PRs/commits/patches/merges regardless of licence. Write original code. Divergences: Rust-first (not pure Rust), black-box measurement of other apps (incl. Lightroom) may ship as fitted data.

## Session start
1. [`docs/status.md`](docs/status.md) + the crate docs.
2. [`docs/target-app-parity.md`](docs/target-app-parity.md) + [`docs/raw-parity.md`](docs/raw-parity.md): downgrade wrong ✅ rows to 🟡.
3. Pick work from [`docs/gaps.md`](docs/gaps.md) (`B` = beta blocker); tracker: [`docs/parity-checklist.md`](docs/parity-checklist.md). Update rows + gap + parity numbers in the same commit; `cargo xtask parity` verifies.

## How work lands
- Before building, read [`CONTRIBUTING.md`](CONTRIBUTING.md) → Pick & Claim; before opening a PR, → Pull Requests, and fill the [PR template](.github/PULL_REQUEST_TEMPLATE.md) (title, `Fixes #<n>`, what was checked).
- PRs target `staging` (default branch), never `main`. Start from latest `staging`; merging it in again before pushing is best-effort, needed for a conflict (merge, never rebase). Full flow: [`docs/ci.md`](docs/ci.md).
- Never delete, rename, or force-push `staging`/`main`/`release`; never `--delete-branch` on a PR headed by one.
- Pre-push: `cargo xtask ci --quick` (+ `cargo xtask sil` if pipeline/develop changed). Don't run full suite locally.
- Open PR once when ready. Commits: one task id (`M2.3: local Laplacian highlights/shadows`), or `Area: summary` when there is none, green states only, end with environment attribution line.

## Never crash (outranks features)
Malformed inputs, bad args, corrupt catalog/settings, full disk → actionable error, never panic. Fix crashes before building on them.
- Non-test code: no `unwrap()`/`expect()`/`panic!`/`unreachable!`/`todo!`/`unimplemented!`, no `unsafe`. Use `Result`+`?`, `ok_or(..)?`, `let…else`. Unfinished feature → "unsupported" error or disabled. Sole exception: provably infallible literal with `#[allow(clippy::expect_used)]` + `.expect("why")`.
- `unsafe` only in small isolated helper crates (`// SAFETY:` everywhere, safe API, safe fallback); all other production crate roots have `#![forbid(unsafe_code)]`.
- Hostile input numbers: `get()` not indexing; checked/saturating math; no div-by-zero, NaN/inf, negative→`usize`; cap input-sized allocations; slice strings at char boundaries; bound recursion; poisoned locks → `unwrap_or_else(PoisonError::into_inner)` or error; thread joins are `Result`s.
- Keep `panic = "unwind"` on native (panic hook + `catch_unwind` around command dispatch & import/export). Every crash fix needs a hostile-input no-panic check.
- Clippy enforces bans via `#![deny(...)]` at every production crate root.

## Non-negotiables
- **Rust first.** C/C++ only if no good Rust option exists: behind a cargo feature in one crate, safe wrapper/FFI crate, builds/works without it on all targets (always web, greyed out with note), passes `deny.toml`, credited in `NOTICE`, listed here, hostile-input tested. Approved: LibRaw (opt-in), libwebp (#1482), ONNX Runtime + WebGPU (`crates/onnxrt`, feature `ort`, [`docs/onnxruntime.md`](docs/onnxruntime.md)). Plug-ins exempt: third-party WASM (ABI v1, `wasmi`-sandboxed, [`docs/plugins.md`](docs/plugins.md)).
- **Layering** (`cargo xtask layers`): nothing below L5 depends on egui/eframe/winit/rfd.
- **Everything is a command** (`crates/engine`): id, label, menu path, shortcut, params, `enabled()`, `run()`. UI/CLI/control/MCP dispatch by id. Every slider is a `develop` control spec.
- **Activity stack** ([`docs/background-tasks.md`](docs/background-tasks.md)): off-UI-thread work > a moment holds `TaskGuard` from `session.activity.start(kind, label, cancel)`. No own progress UI.
- **Resolution independence:** normalized image coordinates, relative radii; previews == exports.
- **Time via `chrono`** (no hand-rolled calendar math). Past chrono's range: shift by whole 400-year Gregorian cycles (146,097 days), compute, add cycles back.
- **Localized UI text:** `tr`/`tr_format!`; fork messages in `crates/ui-egui/locales/fork/`, complete in every language ([`docs/localization.md`](docs/localization.md)).
- **Release notes:** one file per change in `docs/whats-new/` (+ `docs/changelog/unreleased/` if notable); never touch frozen `docs/whats-new.md` or released changelogs (`cargo xtask notes --check`).
- **Manual moves with product:** user-visible changes update `docs/manual-site/src/content/docs/` in the same commit ([`docs/manual-site/AUTHORING.md`](docs/manual-site/AUTHORING.md)); fix false sentences, retake/`<NeedsImage>` shots, mention `"Manual: <pages>"` in commit/PR. Releases: [`docs/release-process.md`](docs/release-process.md).

## Licence and derivation
- **Dependencies:** GPL, LGPL, AGPL, Apache-2.0, MIT, BSD, ISC, Zlib, CC BY, CC BY-SA, CC0/public domain (`cargo deny` enforces `deny.toml`).
- **Why GPL (anti-rug-pull):** contributors' work must never be taken closed. Core is `GPL-3.0-or-later`; no CLA, no copyright assignment, never relicense anyone's contribution without their consent.
- **Adopted code:** any GPL-3.0-compatible licence (GPL, LGPL, Apache-2.0, MIT, BSD, ISC, Zlib) may go into core; the file keeps its original notice (header + `NOTICE` entry with licence text) and the combined work is GPL. Upstream stays ideas-only (above).
- **Forbidden:** CC BY-NC, CC BY-ND, research-only/non-commercial, no licence, Adobe files (DCP/LCP, presets, assets).
- **Provenance:** name source in commit `Sources:` line, module docs (`translated from`/`read as a reference`), `NOTICE` credit + licence text.
- **Adobe boundaries (absolute):** never open/disassemble Adobe app bundles; observing installed Lightroom is read-only; never ship Adobe assets, Adobe-converted DNG camera matrices (check `Software` tag), or Adobe-rendered images; user `.dcp`/XMP import at runtime only (never commit/bundle/fixture).
- **Black-box measurement:** measure output on own synthetic charts or consented photos, fit own models, ship only fitted numbers. Name source app, method, sample set in module docs + `NOTICE`. Camera calibrations via `chromaforge-cli calibrate-lightroom add`.
- **Usable with provenance:** darktable/Ansel, dcraw (incl. GPL RESTRICTED Foveon), LibRaw, dcraw descendants, rawspeed/rawloader/rawler/dnglab/RawTherapee/ART, GPL data tables. Camera data rank: measured > spectral > dcraw tables.
- **Adopted-code crates:** `lcc-camprof` (+MIT), `lcc-fetch`/`lcc-segment`/`lcc-tflite` (+Apache-2.0); non-`lcc` `sdk/*` stay MIT.
- **Permissive-era contributions:** ask holder once to convert own work to `GPL-3.0-or-later`; if yes follow [`docs/licence-conversion.md`](docs/licence-conversion.md) + update [`docs/license-status.md`](docs/license-status.md) in same PR. Never convert adopted third-party code.

## Assets
- **No Adobe assets** (icons, screenshots, presets, profiles, LUTs, fonts — even open-licensed). Sole exception: Noto Sans/Serif CJK (Google OFL) via `craft-fonts`, unmodified. Allowed: original, CC0, CC BY, CC BY-SA, OFL, or derivative+sharing+commercial licences.
- **Attribution:** every asset needs an `assets/ATTRIBUTION.md` entry in the same commit (`cargo xtask assets`).
- **Fonts:** [craft-fonts](https://github.com/storytold/craft-fonts) (Inter in `assets/fonts/` is sole in-tree exception). Set `CRAFT_FONTS_DIR=../craft-fonts` on cargo/xtask commands. Ship unmodified with licences.
- **Demo/test images:** procedural (`lcc-scenes`) or CC0 in gitignored `corpus/` (`cargo xtask corpus --download`). Adobe screenshots only in gitignored `plan/`. Never commit media or large fixtures.

## Brand
[`brand.toml`](brand.toml) → `lcc-brand` (`cargo xtask brand check`). Never write product or legacy name in code/UI/tests (`{app}`/`{cli}`/`{env}` in catalogs, `lcc_brand::…` in code); docs use real names. Crates `lcc-*`; `target/` uses `app`/`app-cli`; env vars `CHROMAFORGE_X`.

## Running the app
- `cargo xtask run -- --control 7980`: app + JSON-lines control server ([`docs/control-protocol.md`](docs/control-protocol.md)). Never use OS-level synthetic input (osascript/cliclick/accessibility).
- Headless: `cargo run --release -p lcc-cli -- snapshot --demo --script tour.jsonl -o out.png --size 1600x1000`.
- MCP: `cargo run -p lcc-cli -- mcp` (`--demo`/`--connect`; [`docs/mcp.md`](docs/mcp.md)). Quick render: `cargo run -p lcc-cli -- render in.jpg -o out.jpg --set light.exposure=1`.
- Export via `lcc_engine::export`; UI-only commands in `crates/ui-egui/src/menus.rs`; text boxes use `TextField` (`crates/ui-egui/src/text_field.rs`), not `egui::TextEdit`; unique widget ids; new `egui::Window`s in `crates/ui-egui/windows.json` (`cargo xtask windows`); a new thread start gets an activity row (`docs/background-tasks.md`) or an entry in `crates/engine/threads.json` saying why not (`cargo xtask threads`).
- Nix: `nix build` / `nix develop`.
- Parallel agents: own git worktree, `CARGO_TARGET_DIR=target/agent-<name>`, control port `18000–19999` (never `7980`), own scratch folder; never `rm -rf` shared paths; delete target dir after; keep every `Cargo.toml` valid (`crates/*` glob).

## Testing & performance
- Test behaviour/invariants, not implementation (no change-detector tests, no exact-pixel goldens; SSIM/mean ΔE with tolerance encouraged).
- Pyramid: unit/property tests (every hostile-input path) → SIL (`cargo xtask sil`, [`docs/testing-sil.md`](docs/testing-sil.md)) → e2e (`crates/mcp/tests/it/e2e.rs`, `apps/cli/tests/`) → app smoke (control script + `ui.screenshot`).
- User-visible changes: run app, screenshot, inspect; `ui.inspect` → `perf`. Measure (`CHROMAFORGE_PROFILE=1`, `cargo xtask bench`), record in `docs/status.md` → Metrics ([`docs/perf.md`](docs/perf.md)). Compare bench numbers only as same-machine before/after pairs.
- Unrunnable tests: `lcc_testkit::skip!(Gpu, "why")`, not `eprintln!`.
