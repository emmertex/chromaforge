# Upstream: ideas only, no PRs or commits

> **Policy from 2026-11-30.** Never take an upstream pull request, commit, patch or merge — not whole, not
> cherry-picked, not "ported by hand". Upstream is read for ideas and learnings only, and the result is rewritten
> as Chromaforge's own code. The old intake runbook is retired.

## Allowed

- Read upstream for ideas, behaviour, architecture, tests, issue reports and design discussion.
- Rewrite what you learn in Chromaforge's own structure, names, style and tests. No copied code, comments or test
  data.
- When the inspiration matters, say so in the commit or module docs ("idea from upstream #<n>") **without** implying
  code was taken. The clean-room rules in [`AGENTS.md`](../AGENTS.md) still apply.

## The one exception: GPL-licensed material

Exact upstream material may be used when **the files themselves** are licensed under a GPL-3.0-compatible GPL
licence. "The project is GPL" is not enough — check the files and their headers, not the repository label.

- GPL-3.0-or-later is compatible with this project's GPL-3.0-or-later work. GPL-2.0-only is not.
- Record the exact source (repository, commit, files), copyright and licence in the module docs and `NOTICE`.
- Keep the GPL notice with the material; do not relicense someone else's GPL code as MIT or Apache-2.0.
- It still has to pass the normal gates: brand, never-crash, layering, hostile-input tests, docs and manual.
- MIT, Apache-2.0, BSD and other permissive upstream code is **not** an exception: ideas only, rewrite.

If the licence or provenance is unclear, treat it as unavailable. Ask before taking anything.

## Material adopted before this policy

Code taken before 2026-11-30 stays under its original licence and `NOTICE` entry; this policy does not require
removing it. The historical pages [`docs/upstream-merge.md`](upstream-merge.md) and the old ledger under
[`docs/upstream-pr-reviews/`](upstream-pr-reviews/) are provenance only — do not run or extend them.

## Tools

`cargo xtask upstream-*`, `tools/upstream_intake.py`, `upstream-owned.txt` and `upstream-reviewed.txt` are
historical. Do not use them to fetch, enumerate, cherry-pick, merge or port upstream work.
