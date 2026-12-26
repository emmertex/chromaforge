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
- **Branch:** from a fork off latest `staging` → target `staging` (never `main`; `staging`/`main`/`release` are permanent, never your PR's head; the one exception is the maintainers' `staging` → `main` batch PR). Merging `staging` in again before pushing is best-effort, needed for a conflict (merge, never rebase); re-run checks if you do.
- **Template:** [`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md) (licence conversion: [`licence-conversion.md`](.github/PULL_REQUEST_TEMPLATE/licence-conversion.md)). One change per PR.
- **Title:** `<task/checklist-id>: …` (e.g. `LR-IMP-FORMATS: …`), `Issue #<n>: …`, or with neither `Area: summary` (e.g. `Catalog: a library opens again after a killed save`).
- **Body:** `Fixes #<n>` (or `Part of #<n>`), then the template's sections: Problem, Change, How it was checked, Screenshots for a visible change, Merging and Checklist (a translation or one-line fix needs only the first three).
- **Pre-push checks ([`docs/ci.md`](docs/ci.md)):** `cargo xtask ci --quick` (+ `cargo xtask sil` if pipeline/develop changed). Features and code fixes need a test that fails without the change: run it without the change, see it fail, and say so in the PR; crash fixes need a hostile-input no-panic test. PRs to `staging` run no tests in CI, so your local run is the only one before the batch PR. CI is maintainer-run and may lag hours.
- **Commits:** one task id per commit (`Area: summary` when there is none); update parity-checklist, gaps, and target-app-parity numbers in the same commit.
- **Manual:** user-visible changes update `docs/manual-site/src/content/docs/` in the same commit ([`docs/manual-site/AUTHORING.md`](docs/manual-site/AUTHORING.md)); state updated pages or `"none"` in PR.
- **Release notes:** user-visible changes add `docs/whats-new/<date>-<slug>.md`, and also `docs/changelog/unreleased/<date>-<slug>.md` if notable.
- **Sources:** algorithm PRs include `Sources:` (paper, spec, or `"own design"`).
- **Assets:** add [`assets/ATTRIBUTION.md`](assets/ATTRIBUTION.md) entry in the same commit. New fonts go to [craft-fonts](https://github.com/storytold/craft-fonts).
- **Licence:** core contributions are `GPL-3.0-or-later` ([`LICENSE`](LICENSE)). Adopted code keeps its licence + `NOTICE` entry. Pre-2026-11-30 own code conversion: [`docs/licence-conversion.md`](docs/licence-conversion.md).

## Agents
Agents follow [`AGENTS.md`](AGENTS.md) and this file. The human submitter is responsible for reviewing the PR and answering review comments.
