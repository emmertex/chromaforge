# Upstream (LightCraft): historical merge & port notes

> **Retired 2026-11-30.** Upstream is ideas-only; never take upstream code regardless of licence. Current policy: [`docs/upstream-pr-intake.md`](upstream-pr-intake.md).

- Forked from LightCraft at tag `fork-base`. Last merge: `9601cbbc6` (PR #486, upstream `38f8d2508`, 2026-10-25, 281 commits, 88 conflicted files due to Modern UI/dialog divergence). Manual weekly ports ran through 2026-11-30, then stopped.
- Frozen provenance ledger: [`upstream-pr-reviews/ledger.md`](upstream-pr-reviews/ledger.md) and archive in `upstream-pr-reviews/` (read-only).
- Retired tooling (do not run): `cargo xtask upstream-*`, `tools/upstream_intake.py`.
- Pre-2026-11-30 adopted upstream code stays under its original licence (`MIT OR Apache-2.0` → `MIT`, upstream copyright kept in `LICENSE`/`NOTICE`; `crates/segment` and `crates/fetch` remain `Apache-2.0`).
