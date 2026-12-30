# Release process

Workflow: [`.github/workflows/release.yml`](../.github/workflows/release.yml) (runs on push to `release`). CI details: [`ci.md`](ci.md). Changelog format: [`changelog/unreleased/README.md`](changelog/unreleased/README.md).

## Permissions & Rules

- `release` environment (all signing secrets) is restricted to `release` branch; `release` ruleset forbids deletion/force-push and requires PR review (admin `emmertex` can bypass via `gh pr merge --admin`).
- [`.github/CODEOWNERS`](../.github/CODEOWNERS) owns `.github/workflows/`, `.github/scripts/`, `packaging/`, `xtask/` (review required on `main` and `staging`).
- Manual dispatch: `gh workflow run release.yml --ref <branch> -f dry_run=true` (`-f only=<comma-list>` from `macos,windows,linux,flatpak,android,web,riscv64,freebsd`) runs unsigned with no draft/upload. `dry_run=false` works only on `release`.

## Release Steps

1. **Prep branch `prep/release-<ver>` from `main`:**
   - `cargo xtask version set <ver>` (hyphen = prerelease).
   - `cargo xtask notes --release <ver>` (`--dry-run` previews; gathers `docs/changelog/unreleased/*` into `docs/changelog/<ver>.md`, titled `# <ver> (<date>)`: today, UTC, or `--date <YYYY-MM-DD>` for the day it is published; give it again on a second run). It stops while `notes --check` has warnings: shorten a long bullet, and rewrite an entry left in the former `docs/whats-new/` as one in `unreleased/`. The app shows this file too (short bullets only), so an edit by hand keeps its form. `## Upstream` entries allowed only for pre-2026-11-30 material as `(upstream #N, <author>)` (unlinked; brand check rejects upstream name).
   - Run `cargo xtask docs` if README names version; verify `docs/manual-site/` against changelog; check `craft-fonts` pin. Commit `Release <ver>: changelog and version`.
2. **Local checks:** `cargo xtask ci --quick`, `cargo test -p lcc-engine --lib`, `cargo test -p lcc-ui-egui --features lcc-engine/sam,lcc-engine/own-model,lcc-engine/rawnind-model`.
3. **Prep PR to `main` & full CI:** `gh workflow run CI --ref prep/release-<ver>` (~2.5 h).
4. **Fix CI failures** via `fix/release-<ver>-ci` PRs to `main` (never directly on `release`). Sync `main` → `staging` via `sync/main-to-staging-<date>` PR (never head `main`, [`ci.md`](ci.md)).
5. **Merge `main` → `release`:** Branch `prep/release-<ver>-to-release` from `origin/release`, merge `origin/main`, PR to `release`, `gh pr merge --admin --merge`. **Release source** check requires tree identical to `main` tip; workflow aborts if newest completed Nightly is red (`gh run list --workflow nightly.yml -L 3` → fix on `main`, rerun Nightly, retry from `-to-release-2`).
6. **Release notes:** Once draft `v<ver>` exists, run `.github/scripts/release-contributors.sh v<ver> docs/changelog/<ver>.md > notes.md`, then `gh release edit v<ver> --notes-file notes.md` before the final `release` job builds `latest.json` (if late, patch `notes` + `releases[0].notes` in `latest.json` and `gh release upload v<ver> latest.json --clobber` — not in `SHA256SUMS.txt`). The script appends GitHub's `## New Contributors` section (first-time PR authors, omitted when there are none) and `## Contributors` (@mentions of every PR author since the previous release, from GitHub's generated notes, bots excluded; optional third arg names the previous tag) — the release page's Contributors row is built from @mentions in the notes, which the changelog lacks.
7. **Verify run:** Confirm *Sign the checksums* prints `SHA256SUMS.txt.sig verified`. Size gate `cargo xtask package-size dist/release/*` fails on > 10% growth vs `packaging/size-budget.toml` (update via `cargo xtask package-size --update <files>`). The nightly's *Package size* job runs the same check on the Linux x86_64 packages, so Linux growth shows up there first: investigate the growth or re-seed with `--update` and say why, then dispatch the *Package size* workflow on the fix's branch to confirm (`gh workflow run package-size.yml --ref <branch>`).
8. **Publish:** Verify asset count (19 in 26.46.2) → `gh release edit v<ver> --draft=false --latest`. Delete prep branches, worktrees, scratch/target dirs.

## Artifacts & `craft-fonts`

- **Built artifacts (`chromaforge-<version>-<os>-<arch>…`, required by updater):** macOS `-macos-arm64.dmg`, `-macos-x64.dmg` (universal dropped in 26.49.0, #1269); Windows MSI + portable ZIP (x64, ARM64); Linux AppImage (+ `.zsync`), `.deb`, `.rpm`, `.tar.gz` (x86_64; aarch64 paused; glibc 2.35+), `.flatpak`; web ZIP; Android APKs + `.aab`. `RELEASE_RISCV64` / `RELEASE_FREEBSD` repo vars disabled. Scripts in [`packaging/`](../packaging/). Only macOS, Windows, Android, and `release` jobs use `release` environment.
- **`craft-fonts` pin:** Builds set `CRAFT_FONTS_REQUIRED=1`. Update pin in `release.yml` (×5), `freebsd.yml`, `packaging/fonts.sh`, `packaging/windows/fonts.ps1` when new language faces are added (stale pin ships tofu, #319). Test: `CRAFT_FONTS_DIR=../craft-fonts cargo test -p lcc-ui-egui i18n`.

## Update Feed & Signing Key

- **Feed (`latest.json`):** Read by *Help ▸ Check for Updates…* (fallback: Releases API). `prerelease: true` shown only when opted in. Downloads strictly from `<repository>/releases/download/` over HTTPS and verifies against signed `SHA256SUMS.txt`.
- **Feed and name contract:** `packaging/latest-json.sh` writes the feed (the `release` job calls it); `crates/updater/tests/release_contract.rs` runs it on a fixture release and reads it back with the updater, checks `brand.toml`'s `release_repository` is one the updater accepts, and checks each platform picks only its own `<binary>-<version>-<os>-<arch>[-portable]<ext>` file. Renaming a key, a repository or an artifact name means changing that test too.
- **Verification:** Requires valid ed25519 `SHA256SUMS.txt.sig` matching a key in `brand.toml` (`[updates] public_keys`), matching SHA-256, and offered version in filename.
- **Signing isolation:** `.github/scripts/sign-checksums.sh` (`cargo xtask update-key sign` / `verify`). Signing binary built with `UPDATE_SIGNING_KEY` and `GH_TOKEN` unset; signing step compiles nothing. Note: self-hosted runners share user state (`.cargo/config.toml`, `~/.cargo`); moving `release` job to GitHub-hosted runner is a pending option.
- **Secrets (all optional in `release` env):** macOS `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`; Windows `WINDOWS_CERTIFICATE`, `_PASSWORD` or Azure (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_CERT_PROFILE`); `UPDATE_SIGNING_KEY`.
- **Key ops:**
  - Create: `cargo xtask update-key new --out <outside-repo>`, paste secret into `UPDATE_SIGNING_KEY`, public key into `brand.toml`.
  - Verify draft: `cargo xtask update-key verify <dir-with-sums-sig-installers>`.
  - Rotate: ship release with `["<new>", "<old>"]` in `brand.toml` signed by `<old>`, then switch secret to `<new>` and drop `<old>` later.
  - Lost/leaked: release with new key only; users update manually once.

## Known Pitfalls

- `gh release …` says "release not found" when the checkout has an `upstream` remote (`gh` defaults to it): pass `--repo` (brand.toml `repository`) or `gh repo set-default` once.
- Full CI runs only on dispatch: run affected integration tests locally when changing command semantics.
- Vulkan validation stdout (`VUID-StandaloneSpirv-None-10684`): patched in `vendor/naga` (`vendor/README.md`); check `WGPU_BACKEND=vulkan cargo test -p lcc-gpu --lib` after wgpu bumps.
- `exports_are_atomic_without_a_sync`: counts syncs on export thread; use `write_atomic_nosync` for recreatable caches.
- Toggle commands (e.g. `panel.presets`) in tests must set explicit initial state.
- Never run `pkill -f <run id>` in agent shells.
- Use `gh pr merge --admin` for `release` PRs (`--auto` waits for approval).
- Nightly WARP (DX12 software) catches shader bugs (`finish.wgsl` `continue` in 26.48.1). Repro: `WGPU_BACKEND=dx12 CHROMAFORGE_GPU_SOFTWARE=1 CHROMAFORGE_GPU_BACKEND=dx12 cargo nextest run -p lcc-gpu --release --test it --profile gpu-software equivalence`.
- Cross-check `[skip ci]` bundled PRs for missing changelog entries; run `gh pr update-branch N` when merging sequential PRs.
