#!/usr/bin/env bash
# Prints a release's notes with a "## Contributors" section listing every PR author since the
# previous release, after GitHub's "## New Contributors" section when someone's first PR is in it (docs/release-process.md → Steps → Release notes).
#
#   .github/scripts/release-contributors.sh <tag> <notes file> [<previous tag>] > notes.md
#
# Why: the Contributors row on a GitHub release page is built from the @mentions in its notes, not
# from its commits. The draft's generated notes say "by @author" on every PR, so the draft shows
# the right people; docs/changelog/<ver>.md names almost nobody, so after `gh release edit
# --notes-file` the row was empty or listed only people thanked in the changelog.
#
# The authors come from GitHub's own release-notes generator (the same list the draft started
# with); bot accounts are left out. Without <previous tag> GitHub picks the previous release itself.
# The generated lines of earlier "## New Contributors" and "## Contributors" sections are
# replaced, so a second run changes nothing; hand-written text is kept. Reads the repository from brand.toml (`$BRAND_FILE` if set), because the
# checkout's `gh` default may be the upstream repository.
set -euo pipefail
tag="${1:?usage: release-contributors.sh <tag> <notes file> [<previous tag>]}"
notes="${2:?usage: release-contributors.sh <tag> <notes file> [<previous tag>]}"
prev="${3:-}"
[ -r "$notes" ] || { echo "error: cannot read notes file $notes" >&2; exit 1; }

brand="${BRAND_FILE:-$(git rev-parse --show-toplevel)/brand.toml}"
repo=$(sed -n 's|^repository *= *"https://github.com/\([^"]*\)".*|\1|p' "$brand" | head -n 1)
repo="${repo%/}"
[ -n "$repo" ] || { echo "error: no github.com repository in $brand" >&2; exit 1; }

args=(-f tag_name="$tag")
[ -n "$prev" ] && args+=(-f previous_tag_name="$prev")
generated=$(gh api -X POST "repos/$repo/releases/generate-notes" "${args[@]}" --jq .body)

# "* <title> by @<login> in https://…/pull/N" — logins are letters, digits and hyphens; bots end in [bot]
authors=$(printf '%s\n' "$generated" \
  | sed -n 's|.* by @\([A-Za-z0-9-]*\)\(\[bot\]\)\{0,1\} in https://.*|\1 \2|p' \
  | awk '$2 == "" { print $1 }' \
  | sort -fu)
if [ -z "$authors" ]; then
  echo "error: GitHub listed no pull-request authors for $tag; check the tags (previous: ${prev:-chosen by GitHub})" >&2
  exit 1
fi

# GitHub's "* @<login> made their first contribution in <url>" lines, bots left out
newcomers=$(printf '%s\n' "$generated" | awk '
  { sub(/\r$/, "") }
  /^## / { on = /^## New Contributors[[:space:]]*$/; next }
  on && /^\* @[A-Za-z0-9-]+ made their first contribution/')

# The notes without earlier contributor sections. Only what this script or GitHub writes is removed
# (the heading, blank lines, the @mention lines): hand-written text stays, whatever follows it.
body=$(awk '
  function flush(   i) {
    if (!generated) for (i = 1; i <= n; i++) out[++total] = held[i]
    n = generated = 0; open = ""
  }
  { text = $0; sub(/\r$/, "", text) }
  open != "" {
    if (text ~ /^[[:space:]]*$/) { held[++n] = $0; next }
    if ((open == "new" && text ~ /^\* @[A-Za-z0-9-]+(\[bot\])? made their first contribution/) ||
        (open == "all" && text ~ /^@[A-Za-z0-9-]+(, @[A-Za-z0-9-]+)*$/)) { held[++n] = $0; generated = 1; next }
    flush()
  }
  text ~ /^## (New )?Contributors[[:space:]]*$/ { open = text ~ /New/ ? "new" : "all"; held[++n] = $0; next }
  { out[++total] = $0 }
  END {
    flush()
    while (total && out[total] ~ /^[[:space:]]*$/) total--
    for (i = 1; i <= total; i++) print out[i]
  }' "$notes")
list=$(printf '%s\n' "$authors" | sed 's/^/@/' | paste -sd, - | sed 's/,/, /g')
printf '%s\n' "$body"
[ -z "$newcomers" ] || printf '\n## New Contributors\n\n%s\n' "$newcomers"
printf '\n## Contributors\n\n%s\n' "$list"
