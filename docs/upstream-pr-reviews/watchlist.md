# Upstream PRs on watch

`WATCH` rows in [`ledger.md`](ledger.md) are the live list.

**Rule:** On upstream approval or merge, port without a fresh full review, subject to [`docs/upstream-pr-intake.md`](../upstream-pr-intake.md) gates (clean-room, brand, never-crash, assets, regression) and GitHub CI. Open + unapproved stays `WATCH`; closed unmerged becomes `SKIP` with reason.

**Cadence:** Every 15m during a release/merge round; otherwise each intake round.

**Check (`UP` from `upstream` remote):**
```sh
gh pr view <n> --repo "$UP" --json state,isDraft,reviewDecision,mergedAt,headRefOid
```
Record the reviewed `headRefOid` in the ledger row; re-read if head moves.
