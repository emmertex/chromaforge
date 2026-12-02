# Contributing to Chromaforge

Humans and agents follow the same rules: [`AGENTS.md`](AGENTS.md) has them; this page is the workflow.
Questions/ideas: [the Discord](https://discord.gg/c3dfYATzsQ), [project channel](https://discord.com/channels/1359579021108842617/1559361045468942346).

## Pick something

- [`docs/gaps.md`](docs/gaps.md) (impact-ranked; `B` = beta blocker), [`docs/parity-checklist.md`](docs/parity-checklist.md)
  (one row per feature/menu item/shortcut), or a GitHub issue.
- **Check nobody has it:** claims live in issue comments; search open PRs for the issue number and checklist id.
- **Upstream:** no code is taken, ever — no PRs, commits, patches or merges, whatever the licence. Use it for ideas
  and observed behaviour, then rewrite; do not copy code or open intake PRs. Adopted code from other sources must
  be GPL-3.0-compatible or Apache-2.0; MIT only as a complete, isolated module/library or plugin
  ([`docs/upstream-pr-intake.md`](docs/upstream-pr-intake.md)).

## Claim it

Comment on the issue; if none exists, open one (what's wrong/missing, how you know). If you stop, say so in the
issue. A checklist row with no issue is named in the PR title instead.

## Open a pull request

- **From a fork**, branched from latest `staging`, targeted at `staging` (the default branch; PRs never
  target `main` directly — batches of `staging` land there together, see [`docs/ci.md`](docs/ci.md); `staging`,
  `main` and `release` are permanent and never a PR's head). GitHub merges
  only up-to-date branches: when `staging` moves, merge it in, re-run the checks, push.
- **Template** ([`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md)); a licence conversion uses
  [`licence-conversion.md`](.github/PULL_REQUEST_TEMPLATE/licence-conversion.md). One change per PR.
- **Title:** task/checklist id first, as commits do (`LR-IMP-FORMATS: …`), or `Issue #123: …`.
- **Description:** `Fixes #123` (or `Part of #123`); what you changed and how you checked it (tests, app,
  screenshots for UI).
- **Green first** ([`docs/ci.md`](docs/ci.md)): *before pushing*, run `cargo xtask ci --quick` (what your
  changes can break: clippy on the changed crates and their dependents, their tests) and `cargo xtask sil` when
  pipeline/develop changed. Cloud CI runs the fast gate on the PR to `staging`, with no tests — the full suite
  gates the batch PR `staging` → `main` and the nightly; open the PR when the work is ready.
  New features ship with a test that fails without them; crash fixes with a hostile-input no-panic check.
- **One task id per commit**, with the docs it moves (parity-checklist rows, gaps entry, ROADMAP/target-app-parity
  numbers) in the same commit.
- **Manual:** a user-visible change (feature, menu item, setting, shortcut, default, platform, screenshot) updates the
  matching page in `docs/manual-site/src/content/docs/` in the same commit; see
  [`docs/manual-site/AUTHORING.md`](docs/manual-site/AUTHORING.md). The PR says which pages, or "none".
- **Release notes:** user-visible changes add `docs/whats-new/<date>-<slug>.md` (+ `docs/changelog/unreleased/…`);
  the READMEs there say how.
- **Sources:** an algorithm PR names what it was built from on a `Sources:` line (paper, prose spec, "own design").
  What may be read: [`AGENTS.md`](AGENTS.md) → third-party policy.
- **Assets:** every image/icon/font gets an [`assets/ATTRIBUTION.md`](assets/ATTRIBUTION.md) entry in the same
  commit. New fonts go to [craft-fonts](https://github.com/storytold/craft-fonts), not here.
- **Licence:** core contributions are offered under `GPL-3.0-or-later` only
  ([`LICENSE-GPL-3.0.txt`](LICENSE-GPL-3.0.txt)). Adopted code must be GPL-3.0-compatible or Apache-2.0; MIT only as
  a complete, isolated module/library or plugin. Adopted code keeps its original licence and `NOTICE` entry.
  If you contributed your own code before 2026-11-30, you can convert it to `GPL-3.0-or-later`: see
  [`docs/licence-conversion.md`](docs/licence-conversion.md).
- CI is maintainer-run; a fork PR's result can come back hours after push.

## Working with an agent

Your agent follows [`AGENTS.md`](AGENTS.md) and this page; you are the author of what it submits — read its PR
before opening it and answer review comments yourself.
