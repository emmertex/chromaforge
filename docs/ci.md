# CI and landing changes

## Branch & PR workflow (`staging` → `main` → `release`)

- **Default branch**: `staging`. Open PRs against `staging`. PRs to `staging` run fast gate only (no tests), so don't enable auto-merge on them: whoever merges reads the diff first.
- **Batching to `main`**: open batch PR `staging` → `main` (`gh pr create --base main --head staging --fill`), enable auto-merge (`gh pr merge <n> --repo <owner>/<repo> --auto --merge`); only this PR uses it. Runs full gate + SIL.
- **Rulesets** protect `refs/heads/main` and `refs/heads/staging` explicitly (never `~DEFAULT_BRANCH`): no force-push, no delete, PR required (no approvals except as below, merge commits), `"Linux (cargo xtask ci)"` must pass. A PR touching a code-owned path ([`CODEOWNERS`](../.github/CODEOWNERS)) also needs a code owner's approval.
- **`staging`, `main`, `release` are permanent**: never `--delete-branch`, never use `main` as a PR head.
- **Urgent fixes on `main`**: branch `fix/...` from `main`, PR to `main`, then sync back via throwaway branch (`git switch -c sync/main-to-staging-<date> origin/main` → PR to `staging`).
- **`release` branch**: `release-source.yml` rejects PRs whose tree differs from `main` tip. Dispatch CI on commit (all 3 OSes green), verify green Nightly ancestor, then merge a PR into `release`, which needs one approval from someone other than the author and the last pusher ([`release-process.md`](release-process.md); `release.yml` skips re-running CI).

## Pull request description check (advisory)

`.github/workflows/pr-check.yml` reads the title and description of each pull request to `staging` and lists what [`CONTRIBUTING.md`](../CONTRIBUTING.md) asks for that is missing; missing release notes and manual pages are warnings. The report is in the job summary (the pull request's Checks tab); it posts no comment. It is not a required check, so a red run blocks no merge.

It runs on a GitHub-hosted runner on `pull_request`, so a fork's run waits for approval like `ci`, again after each push or edit. The job uses the base branch's script and template and reads the pull request from the API. Do not move it to `pull_request_target`: that event runs in this repository without approval. Its tests: `python3 -m unittest discover -s .github/scripts -p 'test_*.py'`.

## Repository rules check (advisory)

`cargo xtask rules` checks the contributor rules that the committed files alone decide, without building the app:

- every crate root under `crates/` and `apps/` has `#![forbid(unsafe_code)]`, or is a listed `unsafe` helper
- each crate's `license` field is the one [`AGENTS.md`](../AGENTS.md) and [`license-status.md`](license-status.md) give it
- workflow actions and reusable workflows are pinned by commit
- relative links in Markdown (`href` and `src` too), the manual's page links included, reach a file or a page
- fonts, media files and files over 1,000,000 bytes are listed
- workflows, scripts, container images and toolchain files name the Rust version `rust-toolchain.toml` pins
- corpus pins are unique and hashed, and raw files named `<type>-<camera>…` in `crates/` and `apps/` are pinned (other corpus names are not checked)

Exceptions are in [`ci/rules.toml`](../ci/rules.toml), each with its reason; an entry that excuses nothing fails too.

`.github/workflows/rules.yml` runs it on each pull request to `staging`, on the self-hosted Linux runner, and fails when it takes over 2 minutes. It is not a required check. Like `ci`, a fork's run waits for approval.

## Gate matrix

| Trigger | Linux (`Linux (cargo xtask ci)`) | macOS / Windows |
|---|---|---|
| PR → `staging` | `cargo xtask ci --fast` | — |
| Batch PR `staging` → `main` / Dispatch | full `cargo xtask ci` + SIL | build + clippy + `cargo test --workspace` |
| Push → `main` | skipped if batch PR marker `ci-tree-<tree>` exists; else full | same; else build + clippy + tests |
| Push → `release` | none | none |

- **`cargo xtask ci --fast`**, one line per step, in the order they run:
  - `fmt`
  - `brand`
  - `quarantine`: `cargo xtask quarantine check`
  - `docs`
  - `notes`: release-note entries (`docs/changelog/unreleased/README.md`)
  - `i18n`: sorted catalogs, one set of them
  - `windows`: `crates/ui-egui/windows.json`, and its table in `docs/dialog-windows.md`
  - `toasts`: `crates/ui-egui/toasts.json` errors ≠ plain toast
  - `threads`: `crates/engine/threads.json`. Every thread started outside test code is listed, with a row or a reason; a spawn made inside a macro or through a `Builder` kept in a variable is not seen, and a `row` entry is not checked
  - `process-versions`: the numbers in `crates/develop/src/settings.rs` are V1 to Vn in order, and each has its row in `docs/process-versions.md`
  - `corpus`: `cargo xtask corpus lint` ([below](#corpus-tests))
  - `clippy`: `-D warnings`; denies `indexing_slicing` in `tiff`/`ui-egui`/`apps/*` (JSON via `json_ext::JsonExt::field`)
  - `heif`: clippy of `lcc-codecs` with the `heif` feature
  - `stamp`: fmt + clippy of `sdk/stamp`; `--quick` runs its clippy only on changes
  - `parity`
  - `layers`
  - `assets`
  - `deny`
  - `wasm`: single `cargo check`, per-crate fallback on failure; then `cargo clippy` of `lcc-web` for wasm32 with `ci/wasm-clippy/clippy.toml`, which refuses the std clocks: they compile there and panic in the browser, so use `web_time`
  - `android`: `cargo xtask android check` (arm64; a full run adds x86_64), and `clippy` on `lcc-android`
- **SDK tests** (`sdk-test`, full runs and `--quick`, not `--fast`): `cargo test` in every workspace under `sdk/` (the plug-in SDK, the examples, the stamp tool), which the root workspace excludes; `--quick` runs them when a file under `sdk/`, the toolchain or `.cargo/` changed.
- **SIL**: `cargo xtask sil` (incl. `lcc-sync` proptests). Engine roundtrip (`crates/engine/tests/it/roundtrip.rs`) runs in `cargo test -p lcc-engine`.
- **Local pre-push**: `cargo xtask ci --quick` (static checks + affected crates' clippy/tests; compares with `origin/staging`, or `--base REF`). When `lcc-engine` or `lcc-ui-egui` was among the tested crates, `parity` takes the command and control ids from its test binary instead of building the CLI. Affected test helper: `cargo xtask affected-tests`. Post verified local full CI if runner offline: `tools/post-local-ci.sh`.
- **Deduplication & other triggers**: green full-gate Linux PR uploads `ci-tree-<tree>` (14d) so `main` push skips; `main` runs `cancel-in-progress`. Brand test (`cargo xtask brand test`) runs on `main`-targeted PRs; Windows ARM64 weekly/dispatch; Manual/Nix/Packaging on `main` push.

## Rust version

CI, the release builds and local builds use Rust **1.100.1**, pinned in `rust-toolchain.toml`: a new stable release changes nothing until a PR upgrades it. rustup fetches the version, `clippy`, `rustfmt` and the `wasm32-unknown-unknown` target on the first `cargo` run in a checkout. Any other target belongs to one version of Rust: after an upgrade, run `rustup target add` for it again inside the checkout (Android: [`android.md`](android.md)). `rust-version` in `Cargo.toml` is separate: the oldest Rust the code supports.

To upgrade, change all of these in one PR and fix the new lints in it:

1. `rust-toolchain.toml`: `channel`.
2. Every `dtolnay/rust-toolchain` step in `.github/workflows/`: `toolchain:`. The step installs its extra targets for the version it names, so another one here leaves the pinned version without them.
3. The jobs that install Rust with rustup's script: `package-size.yml`, and Linux, Flatpak and FreeBSD in `release.yml`.
4. The container images: two `rust:…-bookworm` in `nightly.yml`, one in `print.yml`. Images come out some days after a release, so wait for the matching one: with an older image, rustup downloads the pinned version on every run.
5. This section, and the images in the Nightly table below.

`rg -n '1\.100\.1' rust-toolchain.toml .github docs/ci.md` lists them. `freebsd.yml` runs a workflow from another repository, which reads `rust-toolchain.toml`. Two builds don't read it: Nix (`flake.lock`) and the Flathub manifest (`packaging/linux/flatpak/`, the SDK's `rust-stable` extension).

## Caches & test execution

- **sccache**: `~/.cache/sccache` (`C:\lcc-ci\sccache`), `RUSTC_WRAPPER=sccache`.
- **Target dirs**: `$CARGO_TARGET_DIR` or `~/.cache/lcc-ci-target-<runner>` (release uses `lcc-release-target-<runner>` / `C:\lcc-ci\release-<runner>`).
- **Demo scene cache**: `tmp/demo-scenes` or `CHROMAFORGE_DEMO_SCENE_CACHE` (`crates/engine/src/scene_disk.rs`, 16 GB cap).
- **Nextest**: full CI (`CI=true` or `XTASK_NEXTEST=1`) uses `.config/nextest.toml` profile `ci` (2 retries → FLAKY; slow 2m, kill 10m), plus `cargo test --workspace --doc`. macOS/Windows run `cargo xtask quarantine test`.
- **Big tests** (`ci/big-tests.toml`): tests that hold more than 4 GiB each. Under nextest, where the free memory when CI starts doesn't come to 6 GB for every test thread, a listed test claims several threads (nextest's `threads-required`, at most half of them) and a test group lets only as many run at once as the memory holds at 6 GB each, but never so many that no threads are left to set the next one aside (with 4 threads, that is one, however much memory is free below 24 GB), and always at least one. On a 16 GB machine it is usually one. The others wait in the group's own queue while the tests after them start. They all still run, and the thread count stays as it is. Without nextest a test program's tests share one process, and the list isn't used. A test that needs more memory than the computer has in all is skipped with `skip!(Memory, …)`.
- **Quarantine** (`ci/quarantine.toml`): platform-specific flaky exclusions; requires `issue = "#N"` and short `until` date; `cargo xtask quarantine check` / `filter --platform macos`.
- **Run alone** (`ci/run-alone.toml`, the flake queue): tests run with as many threads as cores (fewer when memory is short; `RUST_TEST_THREADS` overrides). **A test that turns flaky under that load is fixed, or put on the list; the thread count is not lowered for it.** nextest is capped at 4 threads: at one per core, full runs timed tests out and the Linux runners dropped offline. Under nextest (full CI) the listed tests are a second run, one at a time, that still gates; a test nextest reports FLAKY is a candidate. Otherwise (`ci --quick`, `affected-tests`, a local full `ci`) each test program runs less the listed tests, which run one at a time afterwards, each in a process of its own (a test can be upset by what another left behind), and still gate. A test that fails with the others is run again alone, when no more than five failed and the program did not crash. Passing there passes the step, is said once all the programs have run (`ci --quick` also puts it in `target/ci/summary.md`), and counts a strike in the clone's git directory (`run-alone-strikes.tsv`, shared by its worktrees). At the second strike the gate prints the entry to add to the list, with a review date. Each entry has a `kind`: `load`, `order` or `unexplained` (the list’s header says which is which); a test that also fails alone is fixed, not listed. Look before pushing: a real race also passes on its own. Failed tests are worked out from libtest's `--logfile` (deprecated upstream): the names `--list` gives, less the ignored and listed ones and the log's `ok` lines. A run that exits successfully without an `ok` line for each of its tests fails.
- **RAM disk** (macOS; `ci --quick`, a full `ci` run by hand, `affected-tests`): the engine and catalog tests waited for the drive to flush (the engine tests about 200,000 times a run), so they get their `TMPDIR` on a RAM disk (`xtask/src/ram_disk.rs`). Every flush is still made. Engine library tests went from 420–510 s to 84 s on an M4 Max and from 1000–1250 s to 270–290 s on an M1 Max; catalog library tests went from 615 s to 91 s on the M1 Max. The UI tests are limited by CPU and keep the usual temp folder. `XTASK_RAM_DISK=0` turns it off, and it isn't made with under 4 GB of memory free. An interrupted run leaves it attached until a later one detaches it. CI's nextest runs don't use it, so the tests still run against a real drive there. With it, the temp files are on a second volume with at most 8 GB free and no symlink in their path (`/var` is one), so a test that depends on any of those can pass or fail differently from CI.

## Fuzzing & loopback mocks

- **Nightly fuzz** (`.github/workflows/fuzz.yml`): `cargo xtask fuzz all --parallel --secs 1800` across `raw`, `tiff`, `codecs`, `meta`, `develop`, `lightroom`, `peer`; crashes uploaded as `fuzz-crashes` (`target/fuzz/crashes/`, `logs/`). Fold crash inputs into SIL hostile-input tables.
- **No external network in tests**: in-process `127.0.0.1` `TcpListener` mocks for genfill (`crates/genfill/src/cloud/mock.rs`, `tests_hostile.rs`), Immich (`crates/immich/src/tests.rs`, `tests_immich_sync.rs`), IPP (`crates/print/src/testprinter.rs`, `tests_mockprinter.rs`), slideshow (SIL).

## Nightly & release gate (`.github/workflows/nightly.yml`, 03:17 UTC)

| Job | Runner | Scope |
|---|---|---|
| Corpus + fonts | self-hosted Linux | `cargo xtask corpus --download`, craft-fonts, `photocraft-corpus` (`SHA256SUMS`), full `ci` + `skips check`, uploads `nightly-ci-report` |
| GPU lavapipe / WARP | `rust:1.100.1-bookworm` / Windows | `crates/gpu/tests/it/equivalence.rs` with `CHROMAFORGE_GPU_SOFTWARE=1` (tol: mean |Δ|<1.0, max ≤6 vs hw 0.5/3), nextest profile `gpu-software`: one process per test, no retries, a test is killed after 6m, the first failure ends the run |
| macOS / Windows full | mac0 / win0 | `cargo build --workspace` + `cargo xtask quarantine test` |
| Web smoke | `rust:1.100.1-bookworm` | `packaging/web/smoke.sh` (`cargo xtask web --dev`, headless Chromium `?store=memory`) |
| Package size | self-hosted Linux, `ubuntu:22.04` | `package-size.yml`: `packaging/linux/package.sh` (AppImage, deb, rpm, tar.gz) then `cargo xtask package-size` against `packaging/size-budget.toml`; own `lcc-nightly-*` volumes, no release, upload or secrets. Dispatch it alone to check a budget fix on its branch (`gh workflow run package-size.yml --ref <branch>`; one package build, a cold first run takes longer; needs the workflow on the default branch) |
| Report | self-hosted Linux | Opens/updates or closes `"Nightly full run failing"` issue |

- **Package size red**: a download grew more than 10 % over its budget entry (the log lists each file against its entry). Find what grew, or, if the growth is wanted, re-seed with `cargo xtask package-size --update <files>` and say why in the PR. Linux only; Android and the other OSes are checked at release time.
- **Release gate**: `release.yml` checks newest completed `nightly.yml` ancestor of release commit (`git merge-base --is-ancestor`); non-success blocks tag release.
- **Skip gate** (`cargo xtask skips check` / `write --report <path>`): checks `target/ci/report.json` against `ci/skip-allowlist.toml`. Excludes `probe` skips (`CHROMAFORGE_PROBES=1`, `cargo xtask bench --strict` >20% regression gate).
  - Every command of the `test` step records its skips (`CHROMAFORGE_SKIP_LOG` → `target/ci/skips-test.jsonl`): nextest or plain `cargo test`, doc tests, each quarantined test.
  - The caps are provisional until a green nightly has recorded the real numbers: then `skips write` from its report.
  - **No CI run covers the People masks on real photos** (`crates/engine/src/tests_people_corpus.rs`): the nightly has the photos but not the models (`CHROMAFORGE_MEDIAPIPE_ROOT`). Their `model` skips are in the report. Run them by hand after a change to People masks or face recognition.
- **LAN tests**: default `Reach::Loopback` avoids OS firewall prompts; multicast tests require `CHROMAFORGE_LAN_TESTS` (`lcc_testkit::lan_tests`); `CHROMAFORGE_SKIP_LAN_TESTS` skips all device-sync tests; macOS CI skips LAN discovery (`two_devices_find_each_other_over_the_network`) due to runner timeout.

## Corpus tests

The corpus is 545 pinned files, about 15 GB: `raw/` (533 CC0 raws, nearly all of it), `video/` (6 clips, 36 MB), `people/` (6 portraits, 11 MB). It is git-ignored and never committed; a test without its files skips.

- **Who needs it:** whoever changes raw decoding, lens corrections, camera colour, or the codec, video or DNG code. Nobody else has to download it. PR CI and the batch PR's CI don't have it, so a decoder change is tested on real files on your machine or in the nightly.
- **CI runs with it:** the nightly's *Corpus + fonts* job (every test) and the nightly fuzz (as extra seeds). No other run.
- **Get it:** `cargo xtask corpus --download` fetches the missing files and checks each sha256. A file with another hash is deleted and fails the command (the next run fetches it again). Run it again after merging `staging` when files were added to the list.
- **One copy for several checkouts:** set `CHROMAFORGE_CORPUS` to the folder (`CHROMAFORGE_CORPUS=/path/to/corpus cargo xtask corpus test`). The tests and every `cargo xtask corpus` command use it.
- **Compare it with the pins:** `cargo xtask corpus --check` lists per folder what is missing, extra, has another hash or can't be read, and exits non-zero on any. It changes nothing. Folders outside the list (`nikon-he/`, your own) are named, not checked.
- **Run its tests:** `cargo xtask corpus test`, every test that reads the corpus and no other (`#[ignore]`d ones, run by hand, aside), on the files that are there. The end lists the tests that went without a file and the pinned files that are missing; those don't fail it (the nightly's download does). Cargo features a corpus test is compiled behind (`sam` for the People tests) are turned on.
  - `--scope fast` runs on the files `ci/corpus-tests.toml` lists, each with what it stands for. Use it while working, and `full` (the default) before the pull request.
- **Write one:** read the files through `lcc_testkit::corpus`, and put `corpus` in the test's name.
  - Loop with `each_case`, `each_path` or `each_file`: every file is checked, and the test then fails once with each failing file and its reason. A test that can't is listed with the reason under `[[stops_at_first]]` in `ci/corpus-tests.toml`.
  - A test without `corpus` in its name (module included) fails when it opens the corpus from its own thread. `cargo xtask corpus lint` (a step of `ci`) refuses a corpus path or variable spelled out in a source, except those listed with a reason under `[[literal]]`.
- **Add a file:** `RAW_SAMPLES`, `VIDEO_SAMPLES` or `PEOPLE_SAMPLES` in `xtask/src/main.rs`, with its URL, sha256 and licence.

## Model reference job (`.github/workflows/models.yml`, Sun 04:41 UTC)

Caches weights in `~/.cache/lcc-ci-models` (~450 MB) via `cargo run -p lcc-segment --release --example fetch_reference_models -- <dir>`, runs `crates/segment/tests/model_reference.rs` against `crates/segment/tests/data/model-references.json` (`CHROMAFORGE_MODEL_REF_DIR`, regenerate with `CHROMAFORGE_MODEL_REF_WRITE=1`).
- Covered: SAM 2.1 Hiera-Tiny (Apache-2.0), BiRefNet_lite (MIT), EoMT-S COCO panoptic (MIT + CC BY 4.0), MediaPipe Selfie Multiclass & Face Landmarker (Apache-2.0).
- Excluded: SAM 3 (gated custom license), YuNet 2023mar (retired, CC BY-NC-ND training data).

## Dependency pins

- `windows` pinned at **`0.62.2`** (`wgpu-hal` dx12 + `crates/gpumem`; `deny.toml` `[bans]` note). Update selectively (`cargo update -p <crate>`) and verify `cargo tree -i windows@0.62.2 --target x86_64-pc-windows-msvc` (avoid `gpu-allocator` falling back to `0.54`).
- `rustls-rustcrypto` pinned to the prerelease **`=0.1.0-pre.0`** (`lcc-net`, `lcc-plugins`, `lcc-print`): it has no stable release. Move off the exact pin once one exists.
