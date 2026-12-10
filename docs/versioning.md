# Release versions

ISO-week calendar versioning (last `0.x` release was `0.9.6`).

## Format: `vYY.WW.B`

- `YY`: 2-digit ISO week-numbering year (**not** calendar year — e.g. 2027-01-01 is `v26.53.n`; 2025-12-30 is `v26.1.n`; obtain via `date +%G.%V`).
- `WW`: ISO week `1–53`, no leading zeros.
- `B`: 1-based release counter within that week.
- Tag: `vYY.WW.B`; version string: `YY.WW.B`; prerelease: `-rcN` (e.g. `v26.43.4-rc1`); changelog: `docs/changelog/<version>.md`.
- Sort numerically (`git tag --sort=v:refname`), not lexicographically (`26.9` vs `26.10`).

| Example | Tag | Version |
|---|---|---|
| First in week 43 of 2026 | `v26.43.1` | `26.43.1` |
| Fourth in week 43 of 2026 (22 Oct 2026) | `v26.43.4` | `26.43.4` |
| First in week 1 of 2027 | `v27.1.1` | `27.1.1` |

## Package compatibility

- **Windows MSI** `ProductVersion` (`major≤255`, `minor≤255`, `build≤65535`): compatible.
- **Android**: `versionName` = version; `versionCode = YY·10⁶ + WW·10⁴ + B·100 + 99` (uses `N` instead of `99` for `-rcN`, e.g. `26.43.4` → `26430499`). Supports ≤99 releases/week, stays under `2,100,000,000` until 2099.
- **macOS** (`CFBundleShortVersionString` / `CFBundleVersion`), Cargo, updater, `.deb`, `.rpm`, Flatpak/AppStream: standard 3-int `X.Y.Z`.

## Release steps

1. Run `date +%G.%V` → `YY.WW` (strip century and leading week zero).
2. Set `B` = latest `vYY.WW.*` tag + 1 (or `1` if none).
3. Update `version` in root `Cargo.toml` and run `cargo xtask notes --release <version>`.
