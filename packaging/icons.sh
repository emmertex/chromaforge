#!/usr/bin/env bash
# Regenerate app icons from brand.toml icon_svg -> assets/app-icon/. Needs resvg (or rsvg-convert); iconutil/Pillow for .icns.
set -euo pipefail
# shellcheck source=env.sh
. "$(dirname "${BASH_SOURCE[0]}")/env.sh"
DIR="$ROOT/assets/app-icon"
SVG="$ROOT/$BRAND_ICON_SVG"
[ -f "$SVG" ] || { echo "error: $SVG (brand.toml icon_svg) not found" >&2; exit 1; }
ID="app"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

if command -v resvg >/dev/null; then
  render() {
    local src="$1" size="$2" out="$3"
    resvg -w "$size" -h "$size" "$src" "$out" </dev/null
  }
elif command -v rsvg-convert >/dev/null; then
  render() {
    local src="$1" size="$2" out="$3"
    rsvg-convert -w "$size" -h "$size" -o "$out" "$src" </dev/null
  }
else
  echo "error: resvg (or rsvg-convert) not found (brew install resvg)" >&2
  exit 1
fi

# macOS icon: 824/1024 body (80.5%) via widened viewBox
MAC="$TMP/macos.svg"
N="$(sed -n 's/.*viewBox="0 0 \([0-9]*\) \1".*/\1/p' "$SVG" | head -n 1)"
[[ -n "$N" ]] || { echo "error: $SVG needs a square viewBox=\"0 0 N N\"" >&2; exit 1; }
M=$(((N * 1000 / 805 - N) / 2))
sed "s/viewBox=\"0 0 $N $N\"/viewBox=\"-$M -$M $((N + 2 * M)) $((N + 2 * M))\"/" "$SVG" >"$MAC"

render "$SVG" 1024 "$DIR/app-1024.png"
render "$MAC" 512 "$DIR/app-macos-512.png"

for s in 16 24 32 48 64 128 256 512; do
  mkdir -p "$DIR/hicolor/${s}x${s}/apps"
  render "$SVG" "$s" "$DIR/hicolor/${s}x${s}/apps/$ID.png"
done
mkdir -p "$DIR/hicolor/scalable/apps"
cp "$SVG" "$DIR/hicolor/scalable/apps/$ID.svg"

ICO_PNGS=()
for s in 16 20 24 32 40 48 64 128 256; do
  render "$SVG" "$s" "$TMP/ico-$s.png"
  ICO_PNGS+=("$TMP/ico-$s.png")
done
(cd "$ROOT" && cargo run -q -p xtask -- ico "$DIR/app.ico" "${ICO_PNGS[@]}")

if command -v iconutil >/dev/null; then
  SET="$TMP/app.iconset"
  mkdir -p "$SET"
  for s in 16 32 128 256 512; do
    render "$MAC" "$s" "$SET/icon_${s}x${s}.png"
    render "$MAC" $((s * 2)) "$SET/icon_${s}x${s}@2x.png"
  done
  iconutil -c icns -o "$DIR/app.icns" "$SET"
elif python3 -c 'import PIL' 2>/dev/null; then
  render "$MAC" 1024 "$TMP/icns-1024.png"
  python3 -c 'import sys; from PIL import Image; Image.open(sys.argv[1]).save(sys.argv[2], format="ICNS")' \
    "$TMP/icns-1024.png" "$DIR/app.icns"
else
  echo "warning: iconutil (macOS) or python3 Pillow not found; app.icns not regenerated" >&2
fi
echo "icons written to $DIR"
