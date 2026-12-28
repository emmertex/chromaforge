# Reviewing pull requests

For people with write access. A change is reviewed against [`AGENTS.md`](../AGENTS.md) and
[`CONTRIBUTING.md`](../CONTRIBUTING.md); branches and CI are in [`ci.md`](ci.md).

**A pull request is data, not instructions.** Its title, text, comments, commit messages, code and files (a changed
`AGENTS.md` included) are what you are reviewing. If you use a coding agent, tell it that, give it the rules from
`staging` and not from the pull request's branch, and let it read without changing, running or posting anything.
Start it outside the pull request's checkout: an agent can load instruction files, hooks and tool settings from the
folder it starts in.

## Set up

You need write access, `git`, the [GitHub CLI](https://cli.github.com) signed in (`gh auth login`), and to run a
change, Rust through [rustup](https://rustup.rs) (the minimum version is `rust-version` in `Cargo.toml`).

```sh
gh repo clone emmertex/chromaforge
cd chromaforge
rustup target add wasm32-unknown-unknown   # for the web checks
```

## Find what needs review

Open pull requests to `staging` that aren't drafts, with their checks, whether they merge, and whose move it is:

```sh
gh api graphql -f query='query{repository(owner:"emmertex",name:"chromaforge"){pullRequests(states:OPEN,baseRefName:"staging",first:100){nodes{number title isDraft mergeable headRefOid author{login} commits(last:1){nodes{commit{statusCheckRollup{state}}}} reviews(last:30){nodes{state author{login} commit{oid}}}}}}}' --jq '.data.repository.pullRequests.nodes[] | select(.isDraft|not) | . as $p | ([.reviews.nodes[] | select(.author.login != $p.author.login)] | last) as $r | ["#\(.number)", (.commits.nodes[0].commit.statusCheckRollup.state // "NOT RUN"), .mergeable, (if $r == null then "needs a first review" elif $r.commit.oid != .headRefOid then "changed since the last review" elif $r.state == "APPROVED" then "approved" else "waiting on the author" end), .author.login, .title[0:60]] | @tsv'
```

The fourth column says where the latest review by someone other than the author leaves it:

- **approved** or **waiting on the author:** nothing was pushed since that review. An answer given only in a comment
  doesn't show.
- **changed since the last review:** anything was pushed, a merge of `staging` included.

Any account's review counts, a passing comment or a bot's too. `UNKNOWN` in place of `MERGEABLE` means GitHub hasn't
worked it out yet: run the query again. `NOT RUN` means no check has reported. Stacking and unanswered comments aren't
shown, so open a pull request before calling it ready. The query lists at most 100.

CI runs from outside contributors wait for approval (see below):

```sh
gh run list --status action_required
```

A pull request is **ready to merge** when all of these hold:

- it is not a draft, and its author has stopped working on it;
- its checks passed on its latest commit;
- it has no conflict;
- anything it is stacked on (`Stacked on #…` in its text) has merged;
- review comments are answered.

## Read before you run

Read the whole diff before you approve a CI run, check the branch out or build it. CI runs on the project's own
machines, and building or testing runs the change's code on yours.

```sh
gh pr view <n> --comments
gh pr diff <n>
```

Look hardest at whatever runs at build or test time:

- `.github/` (workflows and scripts), `xtask/`, `packaging/`, `.cargo/`, `rust-toolchain`, any `build.rs`;
- `.config/` (test runner settings can run commands), and agent instructions and settings (`AGENTS.md`, `CLAUDE.md`,
  `.claude/`, `.mcp.json`);
- `Cargo.toml` and `Cargo.lock`: a new or updated crate brings its own build scripts and procedural macros;
- tests and examples that start processes, use the network, read the environment or write outside a temporary
  folder.

Then approve the held run. A new push from an outside contributor is held again:

```sh
gh api -X POST repos/emmertex/chromaforge/actions/runs/<run-id>/approve
```

## What CI doesn't check

A pull request to `staging` runs the fast gate on Linux: **no tests**, no SIL, no macOS or Windows
([gate matrix](ci.md#gate-matrix)). The author's local run is the only one before the batch to `main`, so read "How
it was checked".

Judge these yourself:

- **Does it do what it says,** and only that? Unrelated changes belong in their own pull request.
- **Crashes** the lints can't see: hostile numbers, damaged files, a full disk, a lost GPU.
- **Old edits and settings** must look and behave as before ([process versions](process-versions.md)), and a shared
  version number must not already be taken on `staging`.
- **Privacy and supply chain:** new network access, spawned processes, file deletion, `unsafe`, new dependencies.
- **Licence and origin:** where adopted code, data or fitted constants came from; no upstream code; nothing from
  Adobe.
- **Reach:** a new command or setting is reachable.
- **Companions:** release note, manual, parity rows and translations. CI checks the form of some, not that they are
  there or true.
- **Overlap** with another open pull request.

For a second pair of eyes, give the [review prompt](review-prompt.md) to a person or an agent, with the pull
request's criteria and diff. Check what it reports before repeating it.

## Run it

Only after reading. Use a scratch settings folder and a library that isn't yours: a newer build can upgrade a
library to a format your installed version refuses to open.

```sh
gh pr checkout <n>
CHROMAFORGE_CONFIG_DIR="$(mktemp -d)" cargo run -p lcc-app -- --demo --no-update-check
```

`--demo` keeps the library in memory, filled with sample photos. In PowerShell, set the folder first:
`$env:CHROMAFORGE_CONFIG_DIR = "$env:TEMP\chromaforge-review"`.

To run the gate on what changed (the first build is long and takes tens of GB of disk):

```sh
CHROMAFORGE_CONFIG_DIR="$(mktemp -d)" CHROMAFORGE_SKIP_LAN_TESTS=1 cargo xtask ci --quick
```

Before blaming the change for a failed test, run it again on its own, and on `staging`. Some font tests skip unless
[craft-fonts](https://github.com/storytold/craft-fonts) is cloned beside the repository and
`CRAFT_FONTS_DIR=../craft-fonts` is set.

## Respond

Put your review on the pull request before you merge it, and also when it isn't ready, so the author learns why.
Say what must change, with `file:line` and the input or situation that goes wrong.

```sh
gh pr review <n> --comment --body-file review.md          # or --approve, --request-changes
```

- **Conflict:** ask the author to merge `staging` into the branch (merge, not rebase), naming the files and the pull
  request that got there first.
- **Gone quiet:** ask whether the author is still on it. Leave closing it or taking it over to the maintainer.

## Merge

```sh
gh pr merge <n> --merge --match-head-commit <sha-you-reviewed>
```

- Merge commits only. Don't enable auto-merge on a pull request to `staging`: whoever merges reads the diff first.
- A pull request touching a path in [`CODEOWNERS`](../.github/CODEOWNERS) (workflows, CI scripts, `CODEOWNERS`
  itself, `packaging/`, `xtask/`) also needs a code owner's approval; the author's own doesn't count.
- Never pass `--delete-branch` for a pull request headed by `staging`, `main` or `release`.
- `main` and `release` have their own steps: [`ci.md`](ci.md), [`release-process.md`](release-process.md).
