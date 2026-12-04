#!/usr/bin/env bash
# Build, sign and (optionally) notarize the macOS release artifacts:
#
#   $DIST/<binary>-<version>-macos-<arch>.dmg          <display_name>.app on a drag-to-Applications DMG
# (names from brand.toml). The headless CLI is inside the app, Contents/MacOS/<cli_binary>: a link to
# the app's executable, which runs as the CLI when started under that name. The craft-fonts faces
# are files in Contents/Resources/fonts/, read by both.
#
# Usage: packaging/macos/package.sh --arch arm64|x64 [--skip-build]
#   arm64 (Apple silicon) and x64 (Intel) hold one build each. The names are arm64 and x64, never
#   aarch64 and x86_64: builds before the per-architecture images took any `-macos-aarch64` or
#   `-macos-x86_64` image as theirs and picked the smallest (issue #1228). No universal image is
#   built any more (issue #1269).
# Fonts: use CRAFT_FONTS_DIR or ../craft-fonts; download the pinned checkout if absent.
#
# Signing (env):
#   MACOS_SIGN_IDENTITY   codesign identity (name or SHA-1). Default "-" = ad-hoc (local testing;
#                         Gatekeeper will reject the result on other Macs). In CI, import-cert.sh sets it.
#   MACOS_KEYCHAIN        keychain holding the identity (optional)
# Notarization (env; all three needed, and a real identity):
#   APPLE_ID, APPLE_PASSWORD (app-specific password), APPLE_TEAM_ID
set -euo pipefail
# shellcheck source=../env.sh
. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"
HERE="$ROOT/packaging/macos"

ARCH=
SKIP_BUILD=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch) [[ $# -ge 2 ]] || { echo "--arch needs arm64 or x64" >&2; exit 2; }; ARCH="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    -h | --help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
# LIPO_ARCHS: what `lipo -archs` must print for each binary, sorted
case "$ARCH" in
  arm64) TARGETS=(aarch64-apple-darwin) LIPO_ARCHS="arm64" ;;
  x64) TARGETS=(x86_64-apple-darwin) LIPO_ARCHS="x86_64" ;;
  *) echo "unknown or missing --arch '${ARCH}' (arm64 or x64)" >&2; exit 2 ;;
esac

# Keep in sync with LSMinimumSystemVersion in Info.plist.in.
export MACOSX_DEPLOYMENT_TARGET=11.0
IDENTITY="${MACOS_SIGN_IDENTITY:--}"
WORK="$CARGO_TARGET_DIR/macos-package"
NAME="$BRAND_DISPLAY_NAME"
CLI="$BRAND_CLI_BINARY"
APP="$WORK/$NAME.app"
DMG="$DIST/$BRAND_BINARY-$VERSION-macos-$ARCH.dmg"

NOTARIZE=0
if [[ "$IDENTITY" = "-" ]]; then
  warn "macOS: ad-hoc signing (no MACOS_SIGN_IDENTITY); artifacts are not notarized"
elif [[ -n "${APPLE_ID:-}" ]] && [[ -n "${APPLE_PASSWORD:-}" ]] && [[ -n "${APPLE_TEAM_ID:-}" ]]; then
  NOTARIZE=1
else
  warn "macOS: APPLE_ID / APPLE_PASSWORD / APPLE_TEAM_ID incomplete; signed but not notarized"
fi

echo "==> $NAME $VERSION for macOS ($ARCH), identity: $IDENTITY, notarize: $NOTARIZE"

# ---- build -------------------------------------------------------------------------------------
# shellcheck source=../fonts.sh
. "$ROOT/packaging/fonts.sh"
# also with --skip-build: the bundle takes its fonts from the checkout
prepare_fonts
if [[ "$SKIP_BUILD" = 0 ]]; then
  # The fonts go into the bundle as files (below), not into the binary.
  export CRAFT_FONTS_EMBED=0
  args=()
  for t in "${TARGETS[@]}"; do args+=(--target "$t"); done
  (cd "$ROOT" && cargo build --profile "$PACKAGE_PROFILE" --locked -p lcc-app --features lcc-app/heif "${args[@]}")
fi

rm -rf "$WORK"
mkdir -p "$WORK/bin"
# neutral cargo name (app) -> brand name
bin=app out=$BRAND_BINARY
inputs=()
for t in "${TARGETS[@]}"; do inputs+=("$CARGO_TARGET_DIR/$t/$PACKAGE_PROFILE/$bin"); done
lipo -create -output "$WORK/bin/$out" "${inputs[@]}"
lipo -info "$WORK/bin/$out"
archs="$(lipo -archs "$WORK/bin/$out" | tr ' ' '\n' | sort | xargs)"
if [[ "$archs" != "$LIPO_ARCHS" ]]; then
  echo "error: $out holds '$archs', expected '$LIPO_ARCHS' for --arch $ARCH" >&2
  exit 1
fi
# Symbols out, as Linux and FreeBSD do, before signing (docs/packaging.md → Symbols).
# Apple's strip by path: a Homebrew binutils strip earlier on PATH can't read every Mach-O.
before="$(wc -c <"$WORK/bin/$out" | tr -d ' ')"
/usr/bin/strip "$WORK/bin/$out"
echo "==> stripped $out: $before -> $(wc -c <"$WORK/bin/$out" | tr -d ' ') bytes"

# ---- signing helpers ---------------------------------------------------------------------------
sign() {
  # Hardened runtime + secure timestamp for a real identity; ad-hoc can't be timestamped.
  local ts=(--timestamp)
  [[ "$IDENTITY" = "-" ]] && ts=(--timestamp=none)
  local kc=()
  [[ -n "${MACOS_KEYCHAIN:-}" ]] && kc=(--keychain "$MACOS_KEYCHAIN")
  codesign --force --sign "$IDENTITY" ${kc[@]+"${kc[@]}"} "${ts[@]}" "$@"
}

notarize() {
  local file="$1" out id status
  echo "==> notarizing $(basename "$file") (this can take a few minutes)"
  out="$(xcrun notarytool submit "$file" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" \
    --team-id "$APPLE_TEAM_ID" --wait --timeout 1h --output-format json)" || true
  echo "$out"
  id="$(printf '%s' "$out" | plutil -extract id raw -o - - 2>/dev/null || true)"
  status="$(printf '%s' "$out" | plutil -extract status raw -o - - 2>/dev/null || true)"
  if [[ "$status" != "Accepted" ]]; then
    if [[ -n "$id" ]]; then
      xcrun notarytool log "$id" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID" || true
    fi
    echo "error: notarization of $(basename "$file") failed (status: ${status:-unknown})" >&2
    exit 1
  fi
}

# ---- <display_name>.app ----------------------------------------------------------------------------
echo "==> assembling $APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# Executable and icon carry the display name (CFBundleExecutable / CFBundleIconFile).
mv "$WORK/bin/$BRAND_BINARY" "$APP/Contents/MacOS/$NAME"
ICNS="$(find "$ROOT/assets/app-icon" -maxdepth 1 -name '*.icns' | sort | head -n 1)"
# cp -c where it clones every source this build copies from (the icon, the craft-fonts checkout, the DMG files, the
# README and licences), into the build folder: tested once here, plain cp otherwise (packaging/env.sh).
# $CRAFT_FONTS_DIR is set by prepare_fonts above, so the probe's use of it is safe under set -u.
clone_probe "$WORK" "$ICNS" "$CRAFT_FONTS_DIR/fonts/manifest.txt" "$HERE/dmg/background.tiff" \
  "$HERE/dmg/dmg-layout.DS_Store" "$ROOT/README.md"
echo "==> cp: ${CP_CLONE[*]:-plain cp (no APFS clone here)}"
cp_clone "$ICNS" "$APP/Contents/Resources/$NAME.icns"
brand_render "$HERE/Info.plist.in" "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"
printf 'APPL????' >"$APP/Contents/PkgInfo"
# The CLI beside the app: a relative link to its executable, so covered by the bundle's signature
# and updated with it (the updater replaces the whole bundle).
ln -s "$NAME" "$APP/Contents/MacOS/$CLI"
# The craft-fonts faces, once, as the checkout lays them out (fonts/manifest.txt, each file and its
# licence at the path the manifest gives), checked against the manifest's checksums. The binaries
# read them from here (lcc_engine::fonts::craft_fonts) and must not embed them.
trim() {
  local s="$1"
  s="${s#"${s%%[![:space:]]*}"}"
  printf '%s' "${s%"${s##*[![:space:]]}"}"
}
copy_fonts() {
  local src="$1" dest="$2" line file lfile sum n=0
  mkdir -p "$dest/fonts"
  cp_clone "$src/fonts/manifest.txt" "$dest/fonts/manifest.txt"
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ "$line" =~ ^[[:space:]]*(#|$) ]] && continue
    # family | style | file | scripts | licence | licence file | sha256 | source
    IFS='|' read -r _ _ file _ _ lfile sum _ <<<"$line"
    file="$(trim "$file")" lfile="$(trim "$lfile")" sum="$(trim "$sum")"
    for f in "$file" "$lfile"; do
      case "$f" in "" | /* | *..*) echo "error: fonts/manifest.txt: unexpected path '$f'" >&2; return 1 ;; esac
      mkdir -p "$dest/$(dirname "$f")"
      cp_clone "$src/$f" "$dest/$f"
    done
    if [[ "$(shasum -a 256 "$dest/$file" | cut -d' ' -f1)" != "$sum" ]]; then
      echo "error: $file does not match its checksum in fonts/manifest.txt" >&2
      return 1
    fi
    n=$((n + 1))
  done <"$src/fonts/manifest.txt"
  [[ "$n" -gt 0 ]] || { echo "error: no fonts listed in $src/fonts/manifest.txt" >&2; return 1; }
  echo "==> $n craft-fonts faces in $dest/fonts"
}
# A binary that embeds a face (a build without CRAFT_FONTS_EMBED=0, e.g. --skip-build over an older
# build) would carry a second copy: refuse it. Looks for 4 KiB from the middle of each face.
check_no_embedded_fonts() {
  local fonts="$1"; shift
  perl -e '
    my ($fonts, @bins) = @ARGV;
    open(my $m, "<", "$fonts/fonts/manifest.txt") or die "manifest: $!";
    my @chunks;
    while (<$m>) {
      next if /^\s*(#|$)/;
      my @f = map { s/^\s+|\s+$//gr } split /\|/;
      open(my $fh, "<:raw", "$fonts/$f[2]") or die "$f[2]: $!";
      local $/; my $b = <$fh>;
      push @chunks, [$f[2], substr($b, int(length($b) / 2), 4096)];
    }
    my $bad = 0;
    for my $bin (@bins) {
      open(my $fh, "<:raw", $bin) or die "$bin: $!";
      local $/; my $b = <$fh>;
      for my $c (@chunks) {
        if (index($b, $c->[1]) >= 0) { print STDERR "error: $bin embeds $c->[0]\n"; $bad = 1; }
      }
    }
    exit $bad;
  ' "$fonts" "$@"
}
copy_fonts "$CRAFT_FONTS_DIR" "$APP/Contents/Resources"
check_no_embedded_fonts "$APP/Contents/Resources" "$APP/Contents/MacOS/$NAME"
# Licences (and the craft-fonts font licences when built with CRAFT_FONTS_DIR) inside the bundle.
mkdir -p "$APP/Contents/Resources/Licenses"
copy_docs "$APP/Contents/Resources/Licenses"
# ONNX Runtime and its WebGPU plug-in (pinned Microsoft builds; Apple silicon only) for the AI features on the
# graphics card: dylibs in Contents/Frameworks, signed below with the app's identity, licences beside the others. An
# Intel Mac, or a missing library, runs the app's own runners (docs/onnxruntime.md).
if [[ "$ARCH" != x64 ]]; then
  (cd "$ROOT" && cargo xtask onnxruntime fetch --dest "$WORK/onnxruntime" --platform macos-aarch64)
  mkdir -p "$APP/Contents/Frameworks"
  mv "$WORK/onnxruntime/"*.dylib "$APP/Contents/Frameworks/"
  mv "$WORK/onnxruntime/"*.txt "$APP/Contents/Resources/Licenses/"
fi

# Remove inherited build-time extended attributes BEFORE code signing.
# Never repair, re-sign or strip metadata from the published release after signing.
xattr -cr "$APP"

# Sign inside-out: nested code first, then the bundle itself (no --deep on the final signature).
# The nested code is ONNX Runtime's dylibs (when shipped) and the main executable, which is the CLI too. The CLI needs the app's entitlements: `--opt addToPhotos=true` / `app.export {addToPhotos}`
# send Apple Events to Photos through osascript too (macOS asks about the app that started the CLI,
# usually the terminal).
for lib in "$APP/Contents/Frameworks/"*.dylib; do
  [[ -e "$lib" ]] && sign --options runtime "$lib"
done
sign --options runtime --entitlements "$HERE/entitlements.plist" "$APP/Contents/MacOS/$NAME"
sign --options runtime --entitlements "$HERE/entitlements.plist" "$APP"
codesign --verify --strict --deep --verbose=2 "$APP"

if [[ "$NOTARIZE" = 1 ]]; then
  ditto -c -k --keepParent "$APP" "$WORK/app-notarize.zip"
  notarize "$WORK/app-notarize.zip"
  xcrun stapler staple "$APP"
  xcrun stapler validate "$APP"
  spctl --assess --type execute -vvv "$APP"
fi

# ---- DMG ---------------------------------------------------------------------------------------
echo "==> building $DMG"
STAGE="$WORK/dmg"
mkdir -p "$STAGE"
mv "$APP" "$STAGE/$NAME.app"
# While [legacy] display_names is non-empty in the brand file, add a hidden `<name>.app` copy under each
# earlier name: the updater of a build released under that name looks for its own name in the image
# (fork #411). Restore the block from 0a528340e when the next rename needs it.
ln -s /Applications "$STAGE/Applications"
# Finder window layout: background, icon size and positions (packaging/macos/dmg/README.md).
mkdir -p "$STAGE/.background"
cp_clone "$HERE/dmg/background.tiff" "$STAGE/.background/background.tiff"
cp_clone "$HERE/dmg/dmg-layout.DS_Store" "$STAGE/.DS_Store"
rm -f "$DMG"
# hdiutil makehybrid -hfs injects FinderInfo metadata into the signed app.
# create -srcfolder preserves the signed app and the existing .DS_Store layout.
# hdiutil may transiently return "Resource busy" on CI; retry boundedly.
hdiutil_retry() {
  local verb="$1" attempt
  for attempt in 1 2 3 4 5; do
    if hdiutil "$@"; then
      return 0
    fi
    if [[ "$attempt" = 5 ]]; then
      echo "error: hdiutil $verb failed after five attempts" >&2
      return 1
    fi
    warn "hdiutil $verb attempt $attempt failed; retrying"
    sleep $((attempt * 10))
  done
}
hdiutil_retry create -srcfolder "$STAGE" -volname "$NAME" -fs HFS+ -format UDZO \
  -imagekey zlib-level=9 -ov "$DMG"
sign "$DMG"
codesign --verify --strict --verbose=2 "$DMG"

# Verification must use the FINISHED image (and a normal ditto-installed copy).
# Signatures of the DMG container alone do not validate the bundle in the image.
verify_dmg_app() {
  local mount="$WORK/dmg-verify-mount" copy="$WORK/dmg-verify-copy" rc=0
  mkdir -p "$mount" "$copy"
  if ! hdiutil_retry attach -readonly -nobrowse -noautoopen -mountpoint "$mount" "$DMG" >/dev/null; then
    echo "error: unable to mount finished $DMG" >&2
    hdiutil detach "$mount" >/dev/null 2>&1 || true
    return 1
  fi
  echo "==> strict codesign of $NAME.app in finished DMG"
  codesign --verify --deep --strict --verbose=2 "$mount/$NAME.app" || rc=1
  if [[ "$rc" = 0 ]]; then
    ditto "$mount/$NAME.app" "$copy/$NAME.app" || rc=1
  fi
  if [[ "$rc" = 0 ]]; then
    echo "==> strict codesign of $NAME.app after ditto install-copy"
    codesign --verify --deep --strict --verbose=2 "$copy/$NAME.app" || rc=1
  fi
  if [[ "$rc" = 0 ]] && [[ "$NOTARIZE" = 1 ]]; then
    spctl --assess --type execute -vvv "$copy/$NAME.app" || rc=1
  fi
  # The CLI of the finished image, from the install copy (not the read-only mount, where a CLI may try to
  # write beside itself). Only where this Mac runs the architecture natively: an Intel build on Apple silicon
  # needs Rosetta, which a build machine needn't have. A fresh settings folder: no settings written, no update check.
  if [[ "$rc" = 0 ]]; then
    if [[ " $LIPO_ARCHS " == *" $(uname -m) "* ]]; then
      local cfg
      cfg="$(mktemp -d "$WORK/verify-cfg.XXXXXX")" || cfg=""
      if [[ -n "$cfg" ]]; then
        env "${BRAND_ENV_PREFIX}_CONFIG_DIR=$cfg" "$copy/$NAME.app/Contents/MacOS/$CLI" --version || rc=1
        rm -rf "$cfg"
      else
        echo "error: could not make a scratch settings folder for the CLI check" >&2
        rc=1
      fi
    else
      echo "==> not running the $ARCH CLI on this $(uname -m) Mac"
    fi
  fi
  if [[ "$rc" != 0 ]]; then
    echo "error: published-image app verification failed; reject $DMG" >&2
    xattr -lr "$mount/$NAME.app" >&2 || true
  fi
  if ! hdiutil_retry detach "$mount" >/dev/null; then
    echo "error: could not detach verification mount" >&2
    rc=1
  fi
  rm -rf "$copy"
  return "$rc"
}
verify_dmg_app
if [[ "$NOTARIZE" = 1 ]]; then
  notarize "$DMG"
  xcrun stapler staple "$DMG"
  xcrun stapler validate "$DMG"
  spctl --assess --type open --context context:primary-signature -vvv "$DMG"
fi
echo "==> done"
ls -lh "$DMG"
