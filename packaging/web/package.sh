#!/usr/bin/env bash
# Build/zip browser bundle -> $DIST/<binary>-web-<version>.zip. Usage: packaging/web/package.sh [--skip-build]
set -euo pipefail
# shellcheck source=../env.sh
. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"
HERE="$ROOT/packaging/web"

if [[ "${1:-}" != "--skip-build" ]]; then
  (cd "$ROOT" && cargo xtask web)
fi

SITE="$CARGO_TARGET_DIR/web-site"
[[ -f "$SITE/index.html" ]] || { echo "error: $SITE/index.html missing; run without --skip-build" >&2; exit 1; }
# Fail if Cargo host build artifacts leaked into SITE (#793)
for d in deps build .fingerprint; do
  if [[ -e "$SITE/$d" ]]; then
    echo "error: $SITE/$d exists — $SITE holds Cargo build artifacts, not just the site (issue #793)" >&2
    exit 1
  fi
done
# Require relative URLs for sub-path hosting
if grep -Eq '(src|href)="/[^/]' "$SITE/index.html"; then
  echo "error: $SITE/index.html has root-absolute URLs; it would break when served from a sub-path" >&2
  exit 1
fi

NAME="$BRAND_BINARY-web-$VERSION"
WORK="$CARGO_TARGET_DIR/web-package"
rm -rf "$WORK"
mkdir -p "$WORK/$NAME"
cp -R "$SITE/." "$WORK/$NAME/"
cp "$HERE/_headers" "$HERE/.htaccess" "$WORK/$NAME/"
brand_render "$HERE/HOSTING.md.in" "$WORK/$NAME/HOSTING.md"
copy_docs "$WORK/$NAME"
rm -f "$DIST/$NAME.zip"
if command -v zip >/dev/null; then
  (cd "$WORK" && zip -qr9 "$DIST/$NAME.zip" "$NAME")
else
  (cd "$WORK" && python3 - "$DIST/$NAME.zip" "$NAME" <<'PY'
import os, sys, zipfile
out, top = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for d, _, files in os.walk(top):
        z.write(d)
        for f in sorted(files):
            z.write(os.path.join(d, f))
PY
  )
fi
echo "wrote $DIST/$NAME.zip"
ls -lh "$DIST/$NAME.zip"
