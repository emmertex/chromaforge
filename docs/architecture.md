# Architecture

Committed summary of current build (`plan/architecture.md` is gitignored). Rust LOC (2026-10-10): ≈202k lines, 505 files, 24 library crates, 3 apps, `xtask`.

## Layers

Enforced by `cargo xtask layers` (`xtask/src/layers.rs`, in `cargo xtask ci`): nothing below L5 depends on `egui`/`eframe`/`winit`/`rfd`; crates depend only on lower layers.

| Layer | Crates (LOC) | Role |
|---|---|---|
| L0 | `geom` (1.4k), `color` (0.9k), `raster` (0.8k), `tiff` (2.0k), `fetch` (1.4k), `sysmem` (0.1k) | Matrices/warps, color spaces/transfer fns, float buffers, TIFF/IFD R/W, pinned HTTPS downloads, `unsafe` FFI (`malloc_zone_pressure_relief` macOS, `malloc_trim` glibc Linux, `fsync`), cgroup memory limits |
| L1 | `raw` (22.3k), `codecs` (7.3k), `meta` (4.3k), `develop` (2.5k), `denoise-core` (2.2k), `denoise` (2.7k), `faces` (5.3k), `scenes` (1.0k), `heif` (2.1k, optional) | Raw decoders/demosaic, DNG color model; codecs/encoders; EXIF/XMP/IPTC; edit model/control specs; AI denoise; face detect/recognize; procedural demo photos; HEIC |
| L2 | `pipeline` (9.8k) | Scene-referred float resolution-independent develop pipeline; CPU oracle |
| L3 | `catalog` (11.0k), `gpu` (5.1k), `preview` (1.3k), `merge` (3.8k), `segment` (2.3k) | Library model/persistence; wgpu compute twin; thumbnail/preview cache & job pool; HDR/pano merge; SAM 3 segmentation |
| L4 | `engine` (53.2k) | Session, command registry, history, render/export jobs, import, Lightroom `.lrcat`/preset import, faces index, view-models |
| L5 | `ui-egui` (46.9k), `mcp` (2.3k) | Swappable Lightroom-style egui UI; MCP server |
| L6 | `apps/lcc-app` (2.8k), `apps/lcc-cli` (1.5k), `apps/lcc-web` (3.4k), `xtask` (3.4k), `testkit` (0.2k, dev-dep) | Desktop app (`eframe`+`wgpu`, native menus, control server), CLI, WASM build, tooling, test skip helpers |

## Data model

- **Photo** (`catalog`): original path, content hash, metadata, ratings, flags, labels, keywords, faces, `develop::Settings`; plus albums, smart albums (rule trees), stacks, virtual copies, versions, folder records.
- **Persistence** (`crates/catalog/src/journal.rs`): append-only human-readable op journal + periodic snapshots compacted in background; lock file guards single writer. Torn-append/crash tests: `tests_torn_append.rs`, `tests_journal.rs`.
- **Edits**: `develop::Settings` (controls have id, range, default), normalized coords (previews == exports). Process versions (`docs/process-versions.md`) preserve old renders.
- **Sidecars**: Adobe `crs:` XMP R/W (`docs/xmp-interop.md`); Lightroom Classic `.lrcat` import via pure-Rust SQLite reader (`docs/lightroom-catalog-import.md`).

## Rendering

1. **Decode** (`raw`, `codecs`): raw → linear camera RGB (demosaic, black/white levels, opcodes, highlight handling) + camera-to-XYZ; standard images → linear light via ICC.
2. **Develop** (`pipeline`): WB, profile, exposure/tone (local Laplacian highlights/shadows), curves, HSL/color mixer, point color, color grading, texture, clarity, dehaze, detail (sharpening, NR, AI denoise), optics (lens profile, CA, defringe, vignette), geometry (crop, Upright, transforms), masks/local adjustments, heal/clone, grain, effects. Stage caching + source pyramid accelerate slider drags.
3. **GPU** (`gpu`): WGSL twin on Metal/DX12/Vulkan, checked against CPU within `1/255`; errors fall back to CPU (`docs/gpu-pipeline.md`).
4. **Display & export**: display-profile conversion (`docs/display-profiles.md`); unified export encoder (`lcc_engine::export`) across app/CLI/MCP/web.

## Agent control

Every action is an engine command (`id`, `label`, `menu path`, `shortcut`, `params`, `enabled`, `run`). UI, CLI, JSON-lines control channel (`docs/control-protocol.md`), and MCP (`docs/mcp.md`) dispatch by id. Headless snapshots render UI without a window.

## Quality gates

- `cargo xtask ci`: `fmt`, `clippy -D warnings` (never-crash lints), HEIF build, tests, `parity` (`parity-checklist.md` ids/paths exist), `layers`, `assets` (attributed, no Adobe formats), WASM `cargo check --target wasm32-unknown-unknown --keep-going` over wasm-safe crates. Other workflows: FreeBSD, Windows ARM64, packaging lint, releases.
- **Test runner**: locally, xtask builds the test programs (`cargo test --no-run`) and runs each one, with the run-alone list ([`ci.md`](ci.md)); the scene cache kept on disk avoids regenerating procedural scenes. CI, or `XTASK_NEXTEST=1`, uses `cargo nextest run` when installed; doctests run via `cargo test --workspace --doc`. Examples excluded from test build (`clippy --all-targets` checks them).
- **Integration test layout**: one binary per crate `tests/it/main.rs` (`cargo test -p <crate> --test it <module>::`); process-global-state tests (allocator, GPU close) get separate binaries in `tests/`.
- **Machine probe & skips**: `ci` logs OS, CPUs, RAM, GPU adapters (ignored `gpu_probe` in `lcc-gpu`), corpus, `CRAFT_FONTS_DIR`. `lcc_testkit::skip!(need, reason)` appends JSON line to `CHROMAFORGE_SKIP_LOG`. Outputs `target/ci/report.json` (commit, dirty, machine, capabilities, step results/times, skips; no hostname/username/abs paths; never uploaded) and `target/ci/summary.md` (`--summary-md`). `--hardware` runs `lcc-gpu` tests per backend (`CHROMAFORGE_GPU_BACKEND`).
