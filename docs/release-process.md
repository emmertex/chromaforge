# Release process

How a release goes from `main` to a published GitHub release, how updates are signed, and the problems earlier
releases hit. Pipeline: [`.github/workflows/release.yml`](../.github/workflows/release.yml) (runs on every push to
`release`). CI mechanics: [`ci.md`](ci.md). Changelog entries: [`changelog/unreleased/README.md`](changelog/unreleased/README.md).

## Who can start a release

Repository settings, not code:

- The `release` environment (every signing secret) is limited to the `release` branch.
- The `release` ruleset forbids deletion and force pushes and takes changes only through a PR approved by someone
  other than its author, so a release takes two people. The repository admin (emmertex) can bypass it
  (`gh pr merge --admin`).
- [`.github/CODEOWNERS`](../.github/CODEOWNERS) owns `.github/workflows/`, `.github/scripts/`, `packaging/` and `xtask/`;
  `main` requires their review. Caveat: platform builds compile the workspace with secrets set, so a `build.rs` or
  dependency could read them; the PR into `release` is the check for that.

A manual dispatch is a **dry run** unless `dry_run=false` (`gh workflow run release.yml --ref <branch> -f
dry_run=true`): everything builds unsigned, no draft, nothing uploaded. Only `release` may run with `dry_run=false`.
`-f only=android` (comma list: `macos`, `windows`, `linux`, `flatpak`, `android`, `web`, `riscv64`, `freebsd`)
limits a dry run; a real run builds every platform.

## Steps

1. **Prep branch** `prep/release-<ver>` from latest `main`: `cargo xtask version set <ver>` (versions with a hyphen
   are prereleases), then `cargo xtask notes --release <ver>` (gathers `docs/changelog/unreleased/*` into
   `docs/changelog/<ver>.md`; `--dry-run` previews). Edit the changelog; `## Upstream` lines are only for
   material adopted before 2026-11-30 (`(upstream #N, <author>)`, unlinked: the brand check rejects the upstream
   name). Run `cargo xtask docs` if the README names the version. If `main` moves before the PR merges, merge it
   in and re-run `notes --release`.
   **Check the manual against the changelog:** every changelog feature has its page in `docs/manual-site/`, nothing
   describes removed behaviour, install/signing statements still hold. Commit `Release <ver>: changelog and version`.
2. **Local checks:** `cargo xtask ci --quick`, `cargo test -p lcc-engine --lib`, and
   `cargo test -p lcc-ui-egui --features lcc-engine/sam,lcc-engine/own-model,lcc-engine/rawnind-model`. Also check
   the craft-fonts pin (below).
3. **Prep PR** to `main`; **dispatch full CI** on the commit (`gh workflow run CI --ref prep/release-<ver>`, ~2.5 h;
   from a fork, dispatch on `main` after merge). All three OSes green apart from the known Windows noise below.
4. **Fix failures** on `fix/release-<ver>-ci` from `main`, PR to `main`: never on `release`. Afterwards sync back
   through `sync/main-to-staging-<date>`, never a PR with head `main` ([`ci.md`](ci.md)).
5. **main → release:** branch `prep/release-<ver>-to-release` from `origin/release`, merge `origin/main`, PR to
   `release`, `gh pr merge --admin --merge`. The **Release source** check must be green (it fails when the merged
   tree isn't `main`'s tip tree). The Release workflow also refuses to start when the newest completed Nightly is
   red (`gh run list --workflow nightly.yml -L 3`); fix on `main`, dispatch Nightly, retry from a fresh
   `-to-release-2` branch.
6. **Set notes while it builds:** once the draft exists,
   `.github/scripts/release-contributors.sh v<ver> docs/changelog/<ver>.md > notes.md`, then
   `gh release edit v<ver> --notes-file notes.md` (before the final job, which copies the notes into
   `latest.json`). The script adds `## Contributors` with every PR author since the previous release, taken from
   GitHub's generated notes (bots left out; a third argument names the previous tag): the release page's
   Contributors row lists the people @mentioned in the notes, not the commit authors, and the changelog names
   almost nobody. Set later, edit `latest.json`'s `notes` and `releases[0].notes` and re-upload with
   `gh release upload v<ver> latest.json --clobber` (not in `SHA256SUMS.txt`, so the signature holds).
7. **Check the run:** the log's *Sign the checksums* step must say `SHA256SUMS.txt.sig verified`; a warning means
   the app will not install the release by itself. Each packaging job runs `cargo xtask package-size dist/release/*`,
   failing on > 10 % growth over `packaging/size-budget.toml`; raise a deliberate growth with
   `cargo xtask package-size --update <files>` in a commit that says why. A new or renamed file needs an entry.
8. **Publish** when all assets are present (19 in 26.46.2; compare with the previous release):
   `gh release edit v<ver> --draft=false --latest`. Then delete prep branches, worktrees and scratch/target dirs.

A real run: **version** creates (or reuses and clears) the draft `v<ver>` and stops if it is already published;
each platform job uploads to the draft with `--clobber` and posts its checksums; **release** writes and signs
`SHA256SUMS.txt`, uploads it with `latest.json`, and leaves the release a draft.

## Artifacts

macOS `-macos-arm64.dmg` and `-macos-x64.dmg` (the universal image was dropped in 26.49.0, #1269); Windows MSI +
portable ZIP per architecture (x64, ARM64); Linux AppImage (+ `.zsync`), `.deb`, `.rpm`, `.tar.gz` (x86_64;
aarch64 paused); per-architecture `.flatpak` bundles repackaged from the Linux tarball; web ZIP; Android APK per ABI
plus an `.aab`. The riscv64 and FreeBSD jobs are disabled (repository variables `RELEASE_RISCV64`,
`RELEASE_FREEBSD`). Names are `chromaforge-<version>-<os>-<arch>…`: the updater relies on that. Scripts live in
[`packaging/`](../packaging/); the Linux build targets glibc 2.35+. Only macOS, Windows, Android and the draft job
use the `release` environment. Runners: [`ci.md`](ci.md) → *Where the jobs run*.

**craft-fonts pin:** release builds fetch a pinned [craft-fonts](https://github.com/storytold/craft-fonts) revision
and require it (`CRAFT_FONTS_REQUIRED=1`). Bump it (`release.yml` ×5, `freebsd.yml`, `packaging/fonts.sh`,
`packaging/windows/fonts.ps1`) whenever craft-fonts adds a face a shipped language needs; a stale pin builds but
ships tofu (#319). Check with `CRAFT_FONTS_DIR=../craft-fonts cargo test -p lcc-ui-egui i18n`.

## The update feed

Help ▸ Check for Updates… reads `latest.json` from the release (falling back to the Releases API): version, date and
per-artifact name, URL, size, SHA-256. The `release` job builds it from the draft's assets, so only attached files
are offered; prerelease tags get one with `prerelease: true`, offered only when "Include prereleases" is ticked.
The app downloads only from `<repository>/releases/download/` over https and checks every file against the signed
`SHA256SUMS.txt`, not the feed's own hashes.

## Update signing key

The updater installs a release only when `SHA256SUMS.txt` carries a valid ed25519 signature
(`SHA256SUMS.txt.sig`) from a key pinned in `brand.toml` (`[updates] public_keys`), the file matches its recorded
SHA-256, and its name carries the offered version. Anything else means no install, with a sentence saying why. A build
with no pinned key only links to the release.

The release job signs with `cargo xtask update-key sign` (`.github/scripts/sign-checksums.sh`) and verifies with
`update-key verify` before uploading. The signing tool is built in its own step with `UPDATE_SIGNING_KEY` and
`GH_TOKEN` unset, in fresh folders; the signing step compiles nothing, so build scripts never run with the key in
the environment.

### Runner trust

The key is only as safe as the self-hosted runner, which also builds other PRs as the same user: a parent-folder
`.cargo/config.toml` or the shared `~/.rustup` / `~/.cargo/bin/cargo` can reach the signing step. Moving the
`release` job to a GitHub-hosted runner is the stronger option (maintainer's call).

### Credentials, creating, checking and rotating the key

Secrets live in the `release` environment; all are optional (missing ones give unsigned artifacts and warnings):
macOS `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD` (+ `APPLE_ID`, `APPLE_PASSWORD`,
`APPLE_TEAM_ID` to notarize); Windows `WINDOWS_CERTIFICATE` + `_PASSWORD`, or Azure Trusted Signing
(`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`,
`AZURE_CERT_PROFILE`); `UPDATE_SIGNING_KEY`.

- **Create (once):** `cargo xtask update-key new --out <file outside the repo>`; store it safely; paste its contents
  into the `UPDATE_SIGNING_KEY` secret; put the printed **public** key in `brand.toml`. Never commit the private key.
- **Check a draft by hand:** put `SHA256SUMS.txt`, its `.sig` and some installers in an empty folder and run
  `cargo xtask update-key verify <folder>` on the release's checked-out commit.
- **Rotate:** add the new public key beside the old (`["<new>", "<old>"]`), keep the old private key in the secret,
  and release; after users have had a few releases to update, switch the secret to the new key and drop the old
  public key. A build older than the rotation trusts only the old key.
- **Leaked or lost:** make a new key, pin only it, release, and say in the notes that installed builds update once by
  hand from the release page.

## Known problems

- **`gh release …` says "release not found"** when the checkout has an `upstream` remote: `gh` picks it as the
  default repository. Add `--repo` with `brand.toml`'s `repository`, or run `gh repo set-default` once.
- **Full CI only runs on dispatch**, so a behaviour change merged without updating the tests that call it stays
  hidden until release day. A change to a command's semantics must run the tests that use it in the same PR.
- **Vulkan validation text on stdout** (`VUID-StandaloneSpirv-None-10684`) failed the Windows CLI/MCP tests in
  26.46.x; fixed by the patched `vendor/naga` (vendor/README.md). If it returns after a wgpu upgrade, re-apply the
  patch and check with `WGPU_BACKEND=vulkan cargo test -p lcc-gpu --lib`.
- **`exports_are_atomic_without_a_sync`** counts syncs on the exporting thread, so any other durable write there
  fails it; recreatable caches use `write_atomic_nosync`.
- **Tests that press a toggling command** (`panel.presets`) must first set the panel state they expect.
- **Never `pkill -f <run id>`** from the agent shell: it kills the shell. Stop background tasks properly.
- `gh pr merge --auto` into `release` waits for approval; use `--admin`.
- **The Nightly's WARP job** (DX12 software adapter) catches shader bugs real GPUs hide (26.48.1: a `continue` in
  `finish.wgsl`). Reproduce: `WGPU_BACKEND=dx12 CHROMAFORGE_GPU_SOFTWARE=1 CHROMAFORGE_GPU_BACKEND=dx12 cargo test
  -p lcc-gpu --release --test it -- equivalence --test-threads=1`; `git bisect --first-parent` finds the PR.
- `[skip ci]` PRs bundled into another PR have no changelog entries; cross-check the generated PR list.
- Merging several PRs in a row: each merge leaves the others behind `main`; `gh pr update-branch N` and wait for
  checks. Merge a waiting intake PR early.
