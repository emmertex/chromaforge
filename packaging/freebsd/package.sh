#!/usr/bin/env bash
# Build/package FreeBSD .tar.gz (/usr/local tree). Usage: packaging/freebsd/package.sh [--skip-build] [--dry-run]
set -euo pipefail
# shellcheck source=../env.sh
. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"
LINUX="$ROOT/packaging/linux"
APP_ID=$BRAND_APP_ID
APP=$BRAND_BINARY
CLI=$BRAND_CLI_BINARY

SKIP_BUILD=0
DRY_RUN=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1; shift ;;
    --dry-run) DRY_RUN=1; SKIP_BUILD=1; shift ;;
    -h | --help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

# FreeBSD uname=amd64; release names use x86_64
MACHINE="$(uname -m)"
case "$MACHINE" in
  amd64 | x86_64) ARCH=x86_64 ;;
  arm64 | aarch64) ARCH=aarch64 ;;
  *) echo "unsupported architecture $MACHINE" >&2; exit 2 ;;
esac
if [[ "$DRY_RUN" = 0 ]] && [[ "$(uname -s)" != FreeBSD ]]; then
  echo "error: build on FreeBSD (or pass --dry-run to check the tree layout)" >&2
  exit 2
fi
BASENAME="$APP-$VERSION-freebsd-$ARCH"

echo "==> $BRAND_DISPLAY_NAME $VERSION for FreeBSD $ARCH"

# 12 GB VM; cap jobs to avoid OOM
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
if [[ "$SKIP_BUILD" = 0 ]]; then
  (cd "$ROOT" && cargo build --profile "$PACKAGE_PROFILE" --locked -p lcc-app --features lcc-app/heif)
fi
WORK="$CARGO_TARGET_DIR/freebsd-package"
STAGE="$WORK/$BASENAME"
rm -rf "$WORK"
mkdir -p "$WORK"

BIN="$CARGO_TARGET_DIR/$PACKAGE_PROFILE"
OUT_DIR="$DIST"
if [[ "$DRY_RUN" = 1 ]]; then
  BIN="$WORK/stub-bin"
  OUT_DIR="$WORK"
  mkdir -p "$BIN"
  printf '#!/bin/sh\necho "app %s (dry-run stub)"\n' "$VERSION" >"$BIN/app"
  chmod 755 "$BIN/app"
fi

# FreeBSD install(1) has no -D
mkdir -p "$STAGE/bin" "$STAGE/share/applications" "$STAGE/share/mime/packages" \
  "$STAGE/share/metainfo" "$STAGE/share/icons" "$STAGE/share/doc/$APP"
stage_binaries "$BIN" "$STAGE/bin"
chmod 755 "$STAGE/bin/$APP"
strip "$STAGE/bin/$APP" 2>/dev/null || true
brand_render "$LINUX/{app_id}.desktop.in" "$STAGE/share/applications/$APP_ID.desktop"
brand_render "$LINUX/{app_id}.mime.xml.in" "$STAGE/share/mime/packages/$APP_ID.xml"
brand_render "$LINUX/{app_id}.metainfo.xml.in" "$STAGE/share/metainfo/$APP_ID.metainfo.xml"
install_icons "$STAGE/share/icons"
reflink_probe "$STAGE"
copy_docs "$STAGE/share/doc/$APP"

for f in "bin/$APP" "bin/$CLI" "share/applications/$APP_ID.desktop" \
  "share/icons/hicolor/256x256/apps/$APP_ID.png" "share/icons/hicolor/scalable/apps/$APP_ID.svg" \
  "share/doc/$APP/NOTICE"; do
  if [[ ! -e "$STAGE/$f" ]]; then echo "error: $f is missing from the package" >&2; exit 1; fi
done

mkdir -p "$OUT_DIR"
tar -C "$WORK" -czf "$OUT_DIR/$BASENAME.tar.gz" "$BASENAME"
echo "wrote $OUT_DIR/$BASENAME.tar.gz"

"$STAGE/bin/$CLI" --version
if [[ "$DRY_RUN" = 1 ]]; then
  echo "==> dry run: tarball contents"
  tar -tzvf "$OUT_DIR/$BASENAME.tar.gz"
fi
echo "==> done"
