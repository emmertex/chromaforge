# Instructions for agents

Chromaforge: clean-room, Rust-first photo library + non-destructive raw developer, targeting Lightroom parity.
Native macOS/Windows/Linux, web via WASM. Fork of an upstream project (`NOTICE`); "Lightroom" parity target only.
Upstream is **ideas-only** (2026-11-30): no upstream code is taken — no pull requests, commits, patches or merges,
ever, whatever the licence. Use it for ideas and observed behaviour, then write original work. Adopted code from
other sources follows the licence rules below; adopted third-party material keeps its original licence and
`NOTICE` entry. Chromaforge's rules diverge from upstream's (2026-11-27): Rust-first
instead of pure Rust, and black-box measurement of other apps (Lightroom included) may ship as fitted data.
There is no upstream outbound lane; all work is Chromaforge-only.

This is the one rulebook for agents and humans; `CLAUDE.md` only imports it. Claiming issues / opening PRs:
[`CONTRIBUTING.md`](CONTRIBUTING.md).

## Brand: `brand.toml` only
- Name, binary names, app id, settings dir, env prefix, MCP id, URL scheme, extensions live in [`brand.toml`](brand.toml)
  → `lcc-brand`. Never write the product or legacy name in code/UI/tests: `{app}`/`{cli}`/`{env}` in i18n catalogs,
  `lcc_brand::…` in code. Docs say "Chromaforge" (display name only, never "this fork").
- `cargo xtask brand check` (in `ci`) enforces; exceptions: `brand.toml`, `[legacy]` handling, `NOTICE`, `LICENSE`,
  `assets/ATTRIBUTION.md`, `docs/upstream-merge.md`, Markdown, `.md.in`.
- Docs (Markdown) just write the real names: Chromaforge, `chromaforge`, `chromaforge-cli`, `CHROMAFORGE_*`. Templates
  (`README.md.in`, `calibrate-lightroom.md.in`) use `{{…}}` fields where a value must be rendered (`{{website}}`,
  `{{cli_binary}}`, …), rendered by `cargo xtask docs`.
- Crates `lcc-*`; binaries `lcc-app`/`lcc-cli`/`lcc-web`; in `target/` always `app`/`app-cli` (brand names via
  `cargo xtask run|package|install`). Env vars `CHROMAFORGE_X` (e.g. `CHROMAFORGE_PROFILE`); legacy prefix still read.

## Session start
1. [`docs/status.md`](docs/status.md) (tracked: milestone, next task, blockers, metrics) → the local plan it names
   (`plan/` is gitignored: `plan/completion-plan-*.md`, `plan/architecture.md`, `plan/lightroom/` with
   `10-observed-ui.md` + screenshots) when you have it + crate docs. Don't ask unless the plan says it's the user's
   call.
2. `ROADMAP.md` + [`docs/target-app-parity.md`](docs/target-app-parity.md). The checklist counts existence; real gaps
   are quality/coverage (camera colour, CR3/compressed raws, per-model verification, render fidelity, AI, HDR/video/
   Classic; raw detail: [`docs/raw-parity.md`](docs/raw-parity.md)). A wrong ✅ row gets downgraded to 🟡.
3. Pick work from [`docs/gaps.md`](docs/gaps.md) (impact-ranked, `B` = beta blocker); row tracker:
   [`docs/parity-checklist.md`](docs/parity-checklist.md). Landing a feature updates its rows + gap entry + ROADMAP/
   target-app-parity numbers + *Last updated* lines in the same commit — except parity-checklist.md, which never
   carries a *Last updated*/*Change* line. `cargo xtask parity` (in `ci`) verifies cited ids/paths and gap uniqueness;
   `--write` refreshes the summary.
4. `plan/observations/` (Adobe notes) is gitignored, local-only.

**Branches:** PRs target `staging` (the default branch), not `main`; start from latest `staging`, re-merge
`origin/staging` before pushing and whenever `staging` moves (auto-merge doesn't update the branch;
`gh pr update-branch N` does). PRs to `staging` run the fast gate only — no tests; the full suite gates the
periodic batch PR `staging` → `main`, which lands once green and is what keeps `main` tested (nightly and
fuzzing guard it afterwards; [docs/ci.md](docs/ci.md)). Merge agent branches one at a time with
`cargo xtask ci --quick` + targeted tests between (two green branches can still conflict). Resuming after a crash:
check `git status` on staging, `git worktree list`, `staging..HEAD` per worktree; commit small and often.

**Permanent branches:** `staging`, `main` and `release` are never deleted, renamed or force-pushed, and none of
them is ever the head of a PR except `staging` in the batch PR `staging` → `main` (the repository deletes a merged
PR's head branch: a PR with head `main` deleted `main` on 2026-11-28). Flow, one direction only:
PR → `staging` (fast gate, no tests) → batch PR → `main` (full tests) → `release` (packaging only). A fix the full
gate asks for is a PR to `main`; afterwards bring it back with a throwaway branch
(`git switch -c sync/main-to-staging-<date> origin/main`, PR to `staging`). Nothing is ever fixed on `release`:
it takes only what `main` already tested (the "Release source" check compares the trees). Never pass
`--delete-branch` on a PR whose head is one of the three. [`docs/ci.md`](docs/ci.md).

## Never crash (outranks features)
Malformed raw/JPEG/XMP, bad command/control/MCP argument, corrupt catalog/settings, full disk → actionable error,
never a panic. Never ship a panic path; fix crashes before building on them. This section is the full standard.
- Non-test code: no `unwrap()`/`expect()`/`panic!`/`unreachable!`/`todo!`/`unimplemented!`, no `unsafe`. `Result`+`?`,
  `ok_or(..)?`, `let…else`, `if let`; `unwrap_or…` only where it can't silently corrupt. Unfinished feature →
  "unsupported" error or disabled. Sole exception: provably infallible literal with
  `#[allow(clippy::expect_used)]` + `.expect("why")`.
- `unsafe` lives only in: `crates/sysmem` (Win: `GetCurrentThread`+`SetThreadPriority` for render workers,
  `GetDiskFreeSpaceExW` for cache sizing; macOS: `malloc_zone_pressure_relief` after raw decodes, `fsync` for SMB; glibc Linux: `malloc_trim` after raw
  decodes and preview builds; Android: bionic `mallopt(M_PURGE_ALL)` on entering Develop;
  free space elsewhere = POSIX `df`), `crates/hdrmeta` (wgpu-hal: `VK_EXT_hdr_metadata` + `vkSetHdrMetadataEXT` on
  Linux/BSD Wayland), `crates/gpumem` (wgpu-hal GPU memory budget for the HDR zoom cache), `crates/android-host`
  (JNI VM/activity adoption), `crates/winspool` (Win32 print spooler), `crates/winmsi` (`MsiEnumClientsW` +
  `MsiGetComponentPathW` for the updater), `crates/winjob` (a kill-on-close job object, so the Windows CLI
  launcher's app ends with it), `crates/firstclick` (macOS: replaces `acceptsFirstMouse:` and wraps `rightMouseDown:` / `rightMouseDragged:` /
  `rightMouseUp:` on winit's window view, with `window`, `isKeyWindow`, `canBecomeKeyWindow`, `makeKeyAndOrderFront:`
  and `activateIgnoringOtherApps:` sent to raise a background window, for the background-click setting), `crates/opendocs` (macOS: adds `application:openURLs:` to winit's application
  delegate, so photos opened from Finder, the Dock or Open With reach the app), `crates/quitrequest` (macOS: adds
  `applicationShouldTerminate:` to that delegate, so Dock ▸ Quit, logout and shutdown run the quit questions),
  `crates/libraw` (FFI into its C shim over LibRaw, opt-in, see Non-negotiables), and `apps/android`'s `#[unsafe(no_mangle)] android_main`. Every other
  production crate root has `#![forbid(unsafe_code)]`. New unsafe need → isolated, well-tested helper crate:
  `// SAFETY:` everywhere, safe API, safe fallback, and a line here naming it.
- Input-derived numbers are hostile: `get()` not `[i]`/`[a..b]`; checked/saturating math; no division by zero,
  NaN/inf, negative→`usize`; cap input-sized allocations; slice strings at char boundaries.
- Bound recursion (depth limits/seen-sets: IFD chains, nested metadata). Poisoned locks:
  `lock().unwrap_or_else(PoisonError::into_inner)` or error; thread joins are `Result`s.
- Last-resort guard: panic hook + `catch_unwind` around command dispatch and import/export → error dialog, document
  kept. Safety net, not a licence; keep `panic = "unwind"` on native.
- Every crash fix lands with a hostile-input no-panic check, folded into the format's table-driven hostile-input test
  where one exists.
- Enforced by clippy: `clippy.toml` allows unwrap/expect/panic/indexing in tests only; every production crate root
  (`lib.rs`, each `main.rs`) has `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic,
  clippy::unimplemented, clippy::todo, clippy::unreachable)]` — deliberately not `[workspace.lints]` (that would hit
  tests/examples/benches). New crates start with it.

## Non-negotiables
- **Third-party material** — see the licence/derivation policy below.
- **Rust first (2026-11-27; was pure Rust).** Our crates are Rust. A C/C++ library may be used when no good Rust
  option exists, on these terms: behind a cargo feature in one crate, reached through a maintained safe wrapper crate
  or an FFI helper crate that follows the `unsafe` rules under "Never crash"; every target it doesn't build on (always
  the web build) still builds and works without it, with the feature greyed out and a note saying why; its licence
  passes `deny.toml`; `NOTICE` credits it; and it is listed here. Hostile input reaching it gets the same no-panic,
  no-crash tests as our own decoders. Approved: LibRaw (raw decode, opt-in), libwebp (lossy WebP export, #1482),
  ONNX Runtime + its WebGPU plug-in (AI models on the GPU, #491: `crates/onnxrt`, feature `ort`, loaded at run time,
  [`docs/onnxruntime.md`](docs/onnxruntime.md)).
  **Plug-ins are exempt:** third-party WASM modules (ABI v1, `wasmi`-sandboxed, [`docs/plugins.md`](docs/plugins.md)),
  any language that compiles to WASM, own licence, untrusted input to the host.
- **Layering** (`plan/architecture.md` §3, `cargo xtask layers`): nothing below L5 depends on egui/eframe/winit/rfd.
- **Everything is a command** (`crates/engine`): id, label, menu path, shortcut, params, `enabled()`, `run()`. UI,
  CLI, control channel, MCP all dispatch by id. Every slider is a `develop` control spec.
- **Activity stack** ([`docs/background-tasks.md`](docs/background-tasks.md)): off-UI-thread work longer than a moment
  holds a `TaskGuard` from `session.activity.start(kind, label, cancel)`; adopts the job's `Cancel::Flag`. Rarely
  uncancellable: `Cancel::MustFinish(why)` / `Cancel::Drop(why)` only when stopping between steps would do harm (when:
  that doc → Cancel). No own progress UI; tests assert the row.
- **Resolution independence:** normalized image coordinates, relative radii; previews == exports.
- **Time via `chrono`.** Never hand-roll calendar math. One exception: past chrono's range, shift by whole 400-year
  Gregorian cycles (146,097 days), let chrono compute, add cycles back.
- **Localized UI text:** `tr`/`tr_format!`; fork messages in `crates/ui-egui/locales/fork/`, complete in every
  language (tests fail on gaps). [`docs/localization.md`](docs/localization.md).
- **Release notes:** one file per change: `docs/whats-new/<YYYY-MM-DD>-<slug>.md` (one `### Title` + bullets) and,
  if the changelog should mention it, `docs/changelog/unreleased/<YYYY-MM-DD>-<slug>.md` (one `## Section` + bullets);
  READMEs there say how. Never touch `docs/whats-new.md` (frozen) or released `docs/changelog/<version>.md`;
  `cargo xtask notes --check` (in `ci`) fails if `docs/whats-new.md` changes.
- **The manual moves with the product:** any change a user can notice (new/changed/removed feature, command, menu item,
  panel, slider, setting, shortcut, default, file format, platform or install step, or a screenshot that no longer
  matches) updates the manual **in the same commit**. The manual is the page-per-feature site in
  `docs/manual-site/src/content/docs/` (picture-first; rules and screenshot runner in
  [`docs/manual-site/AUTHORING.md`](docs/manual-site/AUTHORING.md)). Edit the
  page that names the feature, or add one; fix every sentence the change makes false; retake affected shots
  (`scripts/shots.d/<area>.json`) or mark them `<NeedsImage>`; add a row to `reference/` when it adds a menu item or
  shortcut. Removing a feature removes its manual text. Mention "Manual: <pages>" (or "Manual: none, no user-visible
  change") in the commit/PR. A release is not cut with a changelog entry that has no manual page behind it.
- **Releases:** follow [`docs/release-process.md`](docs/release-process.md) (steps and known problems).
- **Quality gates (2026-11-24):** *before pushing*, run `cargo xtask ci --quick` (fmt, brand, docs, layers, assets;
  clippy -D warnings on the changed crates and their dependents; the changed crates' tests; parity / wasm / heif when
  the changes touch them) and `cargo xtask sil` when pipeline/develop changed. Don't also run `ci --fast` or the
  full `ci` locally: PRs to `staging` (the default branch) run the fast gate only, with no tests — the full suite
  gates the periodic batch PR `staging` → `main`, runs nightly, and on a manual dispatch (releases). Open a PR once,
  when the work is ready (every push to an open PR starts a CI run on CPU-bound self-hosted runners; branch pushes
  and pushes to `staging` run nothing). [`docs/ci.md`](docs/ci.md).
- **Commits:** one task id per commit (`M2.3: local Laplacian highlights/shadows`); green states only; end messages
  with the environment's attribution line.

## Third-party sources: licence and derivation policy
One rule (2026-11-10): **use only material you may legally derive from.**
- **In, external dependencies:** licences allowing derivatives + sharing + commercial use — GPL, LGPL, AGPL,
  Apache-2.0, MIT, BSD, ISC, Zlib, CC BY, CC BY-SA, CC0/public domain. Dependencies are complete modules/libraries.
- **In, code copied into this repository:** adopted code must be GPL-3.0-compatible GPL or Apache-2.0. MIT is
  allowed only as a complete, isolated module/library or a plugin; never merged into core. Core code is
  `GPL-3.0-or-later` only.
- **Out:** CC BY-NC, CC BY-ND, "research only"/"non-commercial", no licence, Adobe's own files (DCP/LCP, presets,
  assets — proprietary).
- Share-alike code in a distributed binary puts the binary under those terms; our GPL-3.0-or-later licence and
  `NOTICE` say what shipped.
- **Provenance:** every port names its source — commit **Sources:** line, module docs saying "translated from"/"read
  as a reference" (never "no code copied" when structure follows a source), `NOTICE` credit + licence text next to the
  material.
- **Adobe boundaries (absolute; these are copyright, licence and user-safety limits, not upstream policy):** never
  open/disassemble Adobe app bundles (file/symbol names and listings are the limit); observing installed Lightroom is
  read-only (it syncs the user's library — never write); imitating layout and behaviour is allowed, Adobe assets
  never ship; no camera matrices from Adobe-converted DNGs (check `Software` tag; camera-native DNGs fine);
  Adobe-rendered images are never committed or shipped (measure them, keep only the numbers); users' own `.dcp`/XMP
  import at run time (`camera.importDcp`, `profile.import`) but are never committed, bundled or used as fixtures
  (tests build bytes).
- **Black-box measurement of any app, Lightroom included (2026-11-27; was non-Adobe only, 2026-11-17):** we may
  measure another app's output (slider responses, tone and colour curves, process-version behaviour) on our own
  synthetic charts or on photos whose owner agrees, fit our own models to it, and ship the fitted parameters or
  tables as data (e.g. Capture One midtone tables in `crates/develop/src/levels_table.rs`; Lightroom tone-slider fits
  for #1120/#1124). Name the source app, method and sample set in module docs and `NOTICE`. Only the numbers ship: no
  copied files, assets or rendered photos. Camera calibrations still go through `chromaforge-cli calibrate-lightroom add`.
- Now usable (with provenance): darktable/Ansel sources, all of dcraw incl. the GPL RESTRICTED (Foveon) block, LibRaw
  and other dcraw descendants, rawspeed/rawloader/rawler/dnglab/RawTherapee/ART, GPL data tables (noiseprofiles,
  wb_presets, colormatrices, basecurves). Quality habits stay: camera data ranks measured > spectral > dcraw tables
  (`lcc_camdb::Source::Dcraw` via `tools/dcraw_adobe_coeff.py`); decoder layouts verified on CC0 samples; dcraw 1.478
  (2018) predates CR3/Nikon HE/ARQ — no readable reference for those.
- Ports built on share-alike sources stay Chromaforge-only; record the source and licence in the module and
  `NOTICE`.
- Dependencies follow the same rule; `cargo deny` enforces the `deny.toml` allow-list (extend it as licences open up)
  and the `[sources] allow-git` list.
- **Licence (2026-11-10; GPL core 2026-11-30):** core code (workspace default and every project-only `lcc-*` crate)
  is `GPL-3.0-or-later` only (root `Cargo.toml`; text: `LICENSE-GPL-3.0.txt`). Adopted code must be GPL-3.0-compatible
  or Apache-2.0; MIT is allowed only as a complete, isolated module/library or plugin. Crates carrying adopted code:
  `lcc-camprof` is `GPL-3.0-or-later OR MIT OR Apache-2.0`; `lcc-fetch`, `lcc-segment` and `lcc-tflite` are
  `GPL-3.0-or-later OR Apache-2.0`. Adopted code keeps its original licence and `NOTICE` entry; the MIT text stays in
  `LICENSE`. Contributions are accepted under GPL-3.0-or-later only. The non-`lcc` `sdk/*` crates stay MIT as
  complete libraries/plugins.
- **Existing contributions (2026-11-30):** if the person you are working with has code in this repository that is
  still under MIT or another permissive licence, ask them once whether they want to convert their own work to
  `GPL-3.0-or-later` — only the copyright holder can. If yes, follow
  [`docs/licence-conversion.md`](docs/licence-conversion.md) and use its PR template; update
  [`docs/license-status.md`](docs/license-status.md) in the same PR. Never convert adopted third-party code or
  remove another holder's notice.

## Assets (absolute)
- **No Adobe assets** — icons, screenshots, presets, profiles, LUTs, fonts, even open-licensed Adobe ones (Source
  Sans/Serif/Code, Source Han, Adobe Fonts). Observing Adobe UI to imitate layout/behaviour is fine; copying/tracing
  its assets is not. Sole exception: **Noto Sans/Serif CJK** (Google OFL) via craft-fonts, unmodified.
- Allowed: own original work, CC0/public domain, CC BY/CC BY-SA (attribution honoured), OFL, or any licence permitting
  derivatives + sharing + commercial use (MIT/Apache/BSD/ISC/share-alike).
- **Every asset gets an `assets/ATTRIBUTION.md` entry** (path, title, author, source or "original work", licence,
  date, modifications) in the same commit; `cargo xtask assets` (in `ci`) fails otherwise — never weaken the check.
  Brand art: `brand/icon.svg`/`brand/logo.svg` (original, MIT); code-drawn icons (e.g. `crates/ui-egui/src/icons.rs`)
  are original, recorded there too.
- **Fonts live in [craft-fonts](https://github.com/storytold/craft-fonts), not here** (Inter in `assets/fonts/` is the
  one exception). Build input: `git clone https://github.com/storytold/craft-fonts ../craft-fonts` +
  `CRAFT_FONTS_DIR=../craft-fonts` on any cargo/xtask command; `crates/engine/build.rs` embeds them, read through
  `lcc_engine::craft_fonts()` (wasm32: BIZ UDPGothic only). Without `CRAFT_FONTS_DIR` everything builds/runs but CJK
  glyphs are missing; releases always build with it (`CRAFT_FONTS_REQUIRED=1`) and ship OFL licences; tests needing
  the fonts skip without them. With `CRAFT_FONTS_EMBED=0` the package carries them as files instead of embedding
  them (macOS: `Contents/Resources/fonts/`, one copy for the app and the CLI). Ship fonts unmodified with their
  licence files, credited in `assets/ATTRIBUTION.md`.
- Demo/test images: procedural (`lcc-scenes`) or CC0 in the gitignored `corpus/`. Adobe screenshots live only in
  gitignored `plan/`. When in doubt about a licence: don't use it.

## Running the app
- `cargo xtask run -- --control 7980` = desktop app + JSON-lines control server (`docs/control-protocol.md`).
  Drive it only via the control channel (`ui.key`, `ui.pointer`, `ui.clickWidget`, `ui.menu.invoke`) or headless
  snapshots — **never OS-level synthetic input** (osascript/cliclick/accessibility): it hits whatever window is
  frontmost.
- UI work: look at the result — control-channel script + `ui.screenshot`, compare with `plan/lightroom/screenshots/`.
  Unattended/headless: `cargo run --release -p lcc-cli -- snapshot --demo --script tour.jsonl -o out.png --size
  1600x1000`; `ui.screenshot {"path":…, "headless": true}`.
- MCP: `cargo run -p lcc-cli -- mcp` (`--demo` for procedural library, `--connect` for the running app;
  `docs/mcp.md`). Quick non-UI check: `cargo run -p lcc-cli -- render in.jpg -o out.jpg --set light.exposure=1`.
- Export always goes through `lcc_engine::export`; UI-only commands live in `crates/ui-egui/src/menus.rs`.
- Text boxes: `crates/ui-egui/src/text_field.rs` (`TextField`), not `egui::TextEdit` (context menu, Esc restore,
  edit-end reporting); widget ids unique on screen.
- A new `egui::Window` goes on `crates/ui-egui/windows.json` as a modal (counted in `keyboard::modal_open`, holding the
  modal layer, a row in `tests_dialogs.rs`'s survey) or an exception with its reason; `cargo xtask windows` (in `ci`) checks.
- Shell: `mv`/`cp` are interactive aliases here — use `/bin/mv -f`/`/bin/cp -f`.
- Parallel agents: own git worktree + `CARGO_TARGET_DIR=target/agent-<name>`; own control port (18000–19999, never
  7980); own scratch subfolder; never `rm -rf` shared paths; delete your target dir after; keep every `Cargo.toml`
  valid (`crates/*` glob).
- Corpora: `cargo xtask corpus --download` → gitignored `corpus/` (CC0 only). Shared real-file corpora:
  [photocraft-corpus](https://github.com/storytold/photocraft-corpus), fetched pinned + sha256-verified. Never commit
  media or large fixtures.

## Testing & performance
- Tests check behaviour and invariants, not implementation: no change-detector tests (exact sizes/positions/counts/
  labels), no *exact*-pixel goldens. Reference comparison with numeric tolerance (SSIM/mean ΔE) is allowed and
  encouraged where stored references exist — not yet required anywhere (no reference images yet).
- Pyramid: unit/property tests next to the code (every hostile-input path) → SIL harness (`cargo xtask sil`,
  `docs/testing-sil.md`; pipeline/develop without a window) → e2e driving real binaries (`crates/mcp/tests/it/e2e.rs`,
  `apps/cli/tests/`) → app smoke (control script + `ui.screenshot`). Land at the lowest level that catches the
  regression, plus the level above when behaviour spans layers. Crash fixes always get the hostile-input check.
- After every user-visible change: run the app, screenshot, look; `ui.inspect` → `perf`.
- Measure, don't guess: `CHROMAFORGE_PROFILE=1` prints per-stage timings to stderr; `/usr/bin/time` for CLI renders;
  record numbers in `docs/status.md` → Metrics. Budgets: slider ≤ 16 ms (draft), loupe ≤ 60 ms @ ~2.5 MP, export
  ≤ 1 s per 24 MP JPEG.
- Perf workflow: measure before (`cargo xtask bench` or `CHROMAFORGE_PROFILE=1`), change one thing, measure again,
  record both. Bench numbers compare only as same-machine, controlled-environment before/after pairs — never across
  machines or unrelated runs; `cargo xtask bench` (24 MP raw, CPU+GPU columns) flags > 20 % CPU regressions
  (`--strict` fails). No speed-up claims from single noisy runs; complexity must earn its cost.
- Unrunnable tests (no GPU/corpus/fonts/model) call `lcc_testkit::skip!(Gpu, "why")`, not `eprintln!`; `ci` reports
  skips in `target/ci/report.json` + `summary.md`.

## Map of the code
`geom`, `color`, `raster`, `tiff`, `sync` (device-sync model) (L0) → `raw`, `codecs`, `meta`, `develop` (L1) → `pipeline` → `catalog` → `engine`
→ `ui-egui`, `mcp` (L5) → apps `lcc-app` (desktop), `lcc-cli` (render/commands/MCP), `lcc-web`; `brand` carries
`brand.toml`; `scenes` = demo photos; `xtask` = tooling (`ci`, `layers`, `assets`, `parity`, `wasm`, `corpus`,
`stats`, `brand check`, `docs`, `run`, `package`, `install`); `testkit` = test helpers (dev-dep only).
Nix: `nix build` (binaries + fonts + desktop metadata; community-maintained, CI only evaluates it),
`nix develop` = dev shell.
