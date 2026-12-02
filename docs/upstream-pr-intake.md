# Upstream: ideas only, no code ever

> **Policy from 2026-11-30.** Never take upstream code — no pull request, commit, patch, merge, cherry-pick or
> "port by hand", whatever its licence. Upstream is read for ideas and learnings only, and the result is rewritten
> as Chromaforge's own code. The old intake runbook is retired.

## Allowed

- Read upstream for ideas, behaviour, architecture, tests, issue reports and design discussion.
- Rewrite what you learn in Chromaforge's own structure, names, style and tests. No copied code, comments or test
  data.
- When the inspiration matters, say so in the commit or module docs ("idea from upstream #<n>") **without** implying
  code was taken. The clean-room rules in [`AGENTS.md`](../AGENTS.md) still apply.

## No upstream code, whatever the licence

- No upstream code enters this repository: not GPL, not Apache-2.0, not MIT.
- If an idea cannot be rewritten independently, it stays out.
- Adopted code from sources **other than upstream** follows [`AGENTS.md`](../AGENTS.md): it must be
  GPL-3.0-compatible or Apache-2.0, with provenance in `NOTICE`. MIT is allowed only as a complete, isolated
  module/library or a plugin, never merged into core.
- Core Chromaforge code is `GPL-3.0-or-later` only.

## Material adopted before this policy

Code taken before 2026-11-30 stays under its original licence and `NOTICE` entry; this policy does not require
removing it. The historical pages [`docs/upstream-merge.md`](upstream-merge.md) and the old ledger under
[`docs/upstream-pr-reviews/`](upstream-pr-reviews/) are provenance only — do not run or extend them.

## Tools

`cargo xtask upstream-*`, `tools/upstream_intake.py`, `upstream-owned.txt` and `upstream-reviewed.txt` are
historical. Do not use them to fetch, enumerate, cherry-pick, merge or port upstream work.
