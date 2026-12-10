# Upstream: ideas only, no code ever

> **Policy from 2026-11-30.** Never take upstream code (PRs, commits, patches, merges, cherry-picks, or "port by hand"), regardless of licence. Read upstream for ideas only and rewrite independently.

## Allowed

- Read upstream for ideas, behaviour, architecture, tests, issues, and design discussions.
- Rewrite independently using Chromaforge's own structure, names, style, and tests (no copied code, comments, or test data).
- Cite inspiration in commits or module docs as `"idea from upstream #<n>"` without implying code reuse. Clean-room rules in [`AGENTS.md`](../AGENTS.md) apply.

## Licence & derivation rules

- Zero upstream code enters the repository (not GPL, Apache-2.0, or MIT). If an idea cannot be rewritten independently, omit it.
- Non-upstream adopted code follows [`AGENTS.md`](../AGENTS.md): `GPL-3.0-compatible` or `Apache-2.0` with `NOTICE` provenance; `MIT` only as a complete, isolated module/library/plugin, never merged into core.
- Core Chromaforge code is `GPL-3.0-or-later` only.

## Pre-policy & retired tooling

- Code adopted before 2026-11-30 remains under its original licence and `NOTICE` entry.
- Historical provenance only (do not run or extend): [`docs/upstream-merge.md`](upstream-merge.md), [`docs/upstream-pr-reviews/`](upstream-pr-reviews/).
- Retired (do not invoke): `cargo xtask upstream-*`, `tools/upstream_intake.py`, `upstream-owned.txt`, `upstream-reviewed.txt`.
