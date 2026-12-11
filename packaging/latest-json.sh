#!/usr/bin/env bash
# Write a release's update feed, latest.json: what Help ▸ Check for Updates… reads (crates/updater).
#
# Usage: packaging/latest-json.sh <dir>
#
# <dir> holds SHA256SUMS.txt (`<sha256>  <file>` lines) and assets.txt (`<file> <bytes>` lines, the
# release's files without SHA256SUMS.txt, its .sig and latest.json); latest.json is written there.
# Environment: VERSION, TAG, PRERELEASE (true/false), DISPLAY_NAME, NOTES_FILE (the release notes;
# empty or unset: none), REPO (owner/name, used when brand.toml has no release_repository),
# BRAND_TOML (default: the checkout's brand.toml), PUB_DATE (default: now, UTC).
#
# The release workflow runs this, and crates/updater's tests run it on a fixture release and read
# the output back with the updater's own parser: a key renamed on either side fails CI.
set -euo pipefail

dir="${1:?usage: latest-json.sh <dir>}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BRAND_TOML="${BRAND_TOML:-$ROOT/brand.toml}"
: "${VERSION:?VERSION is not set}"
: "${TAG:?TAG is not set}"
: "${DISPLAY_NAME:?DISPLAY_NAME is not set}"
PRERELEASE="${PRERELEASE:-false}"
case "$PRERELEASE" in true | false) ;; *) echo "error: PRERELEASE is '$PRERELEASE', expected true or false" >&2; exit 1 ;; esac
PUB_DATE="${PUB_DATE:-$(date -u +%Y-%m-%dT%H:%M:%SZ)}"

# the files are named under brand.toml's release_repository when set (the old name, after a
# rename: what installed builds accept; GitHub redirects it), else this repository
release_repo="$(awk -F'"' '/^\[/ { in_product = ($0 == "[product]") } in_product && $1 ~ /^release_repository *= */ { print $2; exit }' "$BRAND_TOML")"
if [ -n "$release_repo" ]; then
  REPO="${release_repo#https://github.com/}"
  REPO="${REPO%/}"
fi
: "${REPO:?REPO is not set and brand.toml has no release_repository}"

notes=""
if [ -n "${NOTES_FILE:-}" ]; then
  notes="$(cat -- "$NOTES_FILE")"
fi

cd "$dir"
rm -f latest.json latest.json.new
jq -n --arg version "$VERSION" --arg name "$DISPLAY_NAME v$VERSION" \
      --arg date "$PUB_DATE" \
      --arg tag "$TAG" --arg notes "$notes" \
      --argjson pre "$PRERELEASE" '{
  version: $version,
  name: $name,
  pub_date: $date,
  notes: $notes,
  releases: [{
    tag: $tag,
    name: $name,
    notes: $notes,
    date: $date,
    prerelease: $pre,
    assets: []
  }]
}' > latest.json
# every asset on the draft (the platforms' files) becomes an entry, with its size and SHA-256
while read -r f size; do
  [ -n "$f" ] || continue
  sha="$(awk -v name="$f" '$2 == name { print $1; exit }' SHA256SUMS.txt)"
  [ -n "$sha" ] || { echo "::error::no checksum for $f" >&2; exit 1; }
  jq --arg name "$f" --arg url "https://github.com/$REPO/releases/download/$TAG/$f" \
     --arg sha "$sha" --argjson size "$size" \
     '.releases[0].assets += [{name: $name, url: $url, size: $size, sha256: $sha}]' \
     latest.json > latest.json.new
  /bin/mv -f latest.json.new latest.json
done <assets.txt
jq -e '.version != "" and (.releases[0].assets | length) > 0' latest.json >/dev/null
jq -r '.releases[0].assets[] | "\(.name) \(.size) \(.sha256)"' latest.json
