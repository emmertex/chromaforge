# shellcheck shell=bash

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export ROOT

# awk avoids compiling xtask
workspace_version() {
  awk '
    /^\[/ { in_pkg = ($0 == "[workspace.package]") ; next }
    in_pkg && $1 == "version" { gsub(/[" ]/, "", $3); print $3; exit }
  ' "$ROOT/Cargo.toml"
  return $?
}

VERSION="${PACKAGE_VERSION:-$(workspace_version)}"
if [[ -z "$VERSION" ]]; then
  echo "error: could not read [workspace.package] version from $ROOT/Cargo.toml" >&2
  exit 1
fi
export VERSION

DIST="${DIST:-$ROOT/dist/release}"
mkdir -p "$DIST"
export DIST

if [[ -z "${BUILD_SHA:-}" ]]; then
  BUILD_SHA="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || true)"
fi
export BUILD_SHA
export BUILD_DATE="${BUILD_DATE:-$(date -u +%Y-%m-%d)}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
export PACKAGE_PROFILE="${PACKAGE_PROFILE:-dist}"

# brand.toml [product]/[identity]/[stable] -> BRAND_<KEY>
BRAND_FILE_PATH="$ROOT/${BRAND_FILE:-brand.toml}"
case "${BRAND_FILE:-}" in /*) BRAND_FILE_PATH="$BRAND_FILE" ;; esac
[ -f "$BRAND_FILE_PATH" ] || { echo "error: brand file $BRAND_FILE_PATH not found" >&2; exit 1; }
brand_vars() {
  awk '
    /^[ \t]*\[/ { s = $0; gsub(/[][ \t]/, "", s); next }
    s != "product" && s != "identity" && s != "stable" { next }
    /^[ \t]*[A-Za-z0-9_]+[ \t]*=[ \t]*"/ {
      key = $0; sub(/^[ \t]*/, "", key); sub(/[ \t]*=.*/, "", key)
      val = $0; sub(/^[^"]*"/, "", val)
      out = ""
      while (length(val) > 0) {
        c = substr(val, 1, 1)
        if (c == "\\") { out = out substr(val, 2, 1); val = substr(val, 3); continue }
        if (c == "\"") break
        out = out c; val = substr(val, 2)
      }
      print key "\t" out
    }
  ' "$BRAND_FILE_PATH"
}
while IFS="$(printf '\t')" read -r key val; do
  upper="$(printf '%s' "$key" | tr '[:lower:]' '[:upper:]')"
  export "BRAND_$upper=$val"
done <<EOF_BRAND
$(brand_vars)
EOF_BRAND
for required in DISPLAY_NAME BINARY CLI_BINARY APP_ID ENV_PREFIX VENDOR HOMEPAGE REPOSITORY TAGLINE; do
  eval "v=\${BRAND_$required:-}"
  # shellcheck disable=SC2154
  [ -n "$v" ] || { echo "error: $BRAND_FILE_PATH has no $(printf '%s' "$required" | tr '[:upper:]' '[:lower:]')" >&2; exit 1; }
done

sed_escape() { printf '%s' "$1" | sed -e 's/[\\|&]/\\&/g'; }

# Render *.in template; fails if any {{key}} remains.
brand_render() {
  local in="$1" out="$2" args=() key val
  while IFS="$(printf '\t')" read -r key val; do
    args+=(-e "s|{{$key}}|$(sed_escape "$val")|g")
  done <<EOF_RENDER
$(brand_vars)
app	${BRAND_DISPLAY_NAME}
version	${VERSION}
short_version	${VERSION%%-*}
date	${BUILD_DATE}
build_sha	${BUILD_SHA:-unknown}
EOF_RENDER
  mkdir -p "$(dirname "$out")"
  sed "${args[@]}" "$in" >"$out"
  if grep -n '{{[a-z0-9_]*}}' "$out" >&2; then
    echo "error: unknown placeholder(s) left in $out (from $in)" >&2
    exit 1
  fi
}

# CLI is a symlink to app binary; argv[0] selects mode (docs/packaging.md).
stage_binaries() {
  local dir="$1" out="$2"
  mkdir -p "$out"
  cp "$dir/app" "$out/$BRAND_BINARY"
  ln -s "$BRAND_BINARY" "$out/$BRAND_CLI_BINARY"
}

warn() {
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::warning::$*"; else echo "warning: $*" >&2; fi
  return 0
}

CP_CLONE=()
cp_clone() { cp ${CP_CLONE[@]+"${CP_CLONE[@]}"} "$@"; }
clone_probe() {
  local dst="$1" probe src
  shift
  CP_CLONE=()
  [[ "$(uname -s)" = Darwin ]] || return 0
  mkdir -p "$dst" || return 0
  probe="$dst/.clone-probe.$$"
  for src in "$@"; do
    rm -f "$probe"
    if ! cp -c "$src" "$probe" 2>/dev/null; then
      rm -f "$probe"
      return 0
    fi
  done
  rm -f "$probe"
  CP_CLONE=(-c)
}
# Linux and FreeBSD: --reflink=auto where this cp accepts it (GNU coreutils), so a copy shares blocks on a
# filesystem that can clone. macOS is left to clone_probe. Usage: reflink_probe DST_DIR
reflink_probe() {
  local dst="$1" probe
  [[ "$(uname -s)" = Darwin ]] && return 0
  CP_CLONE=()
  mkdir -p "$dst" || return 0
  probe="$dst/.reflink-probe.$$"
  printf 'x' 2>/dev/null >"$probe" || return 0
  if cp --reflink=auto "$probe" "$probe.copy" 2>/dev/null; then
    CP_CLONE=(--reflink=auto)
  fi
  rm -f "$probe" "$probe.copy"
}
copy_docs() {
  local dest="$1" f
  for f in README.md LICENSE LICENSE-MIT LICENSE-APACHE COPYRIGHT NOTICE; do
    if [[ -f "$ROOT/$f" ]]; then cp_clone "$ROOT/$f" "$dest/"; fi
  done
  copy_font_licences "$dest"
  return 0
}

copy_font_licences() {
  local dest="$1" lic family
  [[ -n "${CRAFT_FONTS_DIR:-}" ]] || return 0
  for lic in "$CRAFT_FONTS_DIR"/fonts/*/OFL.txt; do
    [[ -f "$lic" ]] || continue
    family="$(basename "$(dirname "$lic")")"
    cp_clone "$lic" "$dest/OFL-$family.txt"
  done
}

sha256() {
  local file="$1"
  if command -v sha256sum >/dev/null; then sha256sum "$file" | cut -d' ' -f1; else shasum -a 256 "$file" | cut -d' ' -f1; fi
  return $?
}

install_icons() {
  local dest="$1" f size
  for f in "$ROOT"/assets/app-icon/hicolor/*/apps/*; do
    [ -f "$f" ] || continue
    size="$(basename "$(dirname "$(dirname "$f")")")"
    mkdir -p "$dest/hicolor/$size/apps"
    cp "$f" "$dest/hicolor/$size/apps/$BRAND_APP_ID.${f##*.}"
  done
}
