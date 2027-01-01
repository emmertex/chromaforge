# Contributing

Rules: [`AGENTS.md`](AGENTS.md). Discord: [server](https://discord.gg/c3dfYATzsQ) / [channel](https://discord.com/channels/1359579021108842617/1559361045468942346).

## Pick & Claim
- **Sources:** [`docs/gaps.md`](docs/gaps.md) (`B` = beta blocker), [`docs/parity-checklist.md`](docs/parity-checklist.md), or GitHub issues.
- **Unclaimed:** check issue comments and open PRs (issue # / checklist id).
- **Claim:** comment on issue (or open one with what's wrong/missing and how you know); update if stopping. Checklist rows without an issue go in the PR title.
- **Before building, and again before opening the PR:** search open and recently merged PRs for the same fix or feature.
- **Features:** write down what "done" means first, as a short list of things a test or a run of the app can confirm (in the issue; with no issue, in the PR). Small fixes don't need it.
- **Upstream:** never copy upstream code/PRs/patches/merges (ideas/behaviour only, rewrite original). Adopted code: any `GPL-3.0`-compatible licence (incl. `Apache-2.0`, `MIT`, BSD), notice kept in file + `NOTICE`; no CLA or copyright assignment ([`docs/upstream-pr-intake.md`](docs/upstream-pr-intake.md)).

## Pull Requests
- **Branch:** from a fork off latest `staging` → target `staging` (the default), never `main`. Merging `staging` in again before pushing is best-effort, needed for a conflict (merge, never rebase); re-run checks if you do. Full flow: [`docs/ci.md`](docs/ci.md).
- **Permanent branches:** `staging`, `main` and `release` are never your PR's head; the one exception is the maintainers' `staging` → `main` batch PR. Deleting and force-pushing: [`AGENTS.md`](AGENTS.md).
- **Pre-push checks:** `cargo xtask ci --quick` (+ `cargo xtask sil` if pipeline/develop changed); don't run the full suite locally. Features and code fixes need a test that fails without the change: run it without the change, see it fail, and say so in the PR; crash fixes need a hostile-input no-panic test. PRs to `staging` run no tests in CI, so your local run is the only one before the batch PR. CI is maintainer-run and may lag hours.
- **Commits:** one task id per commit (`M2.3: local Laplacian highlights/shadows`), or `Area: summary` when there is none; green states only; end with the environment's attribution line. The [release-note entry](docs/changelog/unreleased/README.md) (one file per user-visible change), manual, parity rows and asset attribution go in the same commit ([`AGENTS.md`](AGENTS.md)).
- **On-screen text:** new or changed text needs an entry in every language in the same PR. A best-effort (machine) translation is enough; no native review is needed ([`docs/localization.md`](docs/localization.md)).
- **Second reader:** before opening, run the [review prompt](docs/review-prompt.md) with a reader that didn't write the change, and say in "How it was checked" what it found and what you did about it. A translation or one-line fix may skip it.
- **Opening:** once, when ready (unfinished work is a draft). One change per PR: unrelated fixes and clean-ups go in their own.
- **Title:** `<task/checklist-id>: …` (e.g. `LR-IMP-FORMATS: …`), `Issue #<n>: …`, or with neither `Area: summary`.
- **Body:** fill the [template](.github/PULL_REQUEST_TEMPLATE.md) (licence conversion: [`licence-conversion.md`](.github/PULL_REQUEST_TEMPLATE/licence-conversion.md)), with `Fixes #<n>` or `Part of #<n>` when there is an issue (always with an `Issue #<n>:` title; delete the line when there is none); a translation or one-line fix needs only Problem, Change and How it was checked.
- **Sources:** algorithm PRs include `Sources:` (paper, spec, or `"own design"`).
- **Licence:** core contributions are `GPL-3.0-or-later` ([`LICENSE`](LICENSE)). Adopted code keeps its licence + `NOTICE` entry. Pre-2026-11-30 own code conversion: [`docs/licence-conversion.md`](docs/licence-conversion.md).

## Reviewing
Reviewing or merging someone's pull request: [`docs/reviewing.md`](docs/reviewing.md).

## Agents
Agents follow [`AGENTS.md`](AGENTS.md) and this file. The human submitter is responsible for reviewing the PR and answering review comments.
