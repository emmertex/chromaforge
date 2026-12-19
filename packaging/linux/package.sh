#!/usr/bin/env bash
# Build/package Linux (AppImage, deb, rpm, tar.gz). Usage: packaging/linux/package.sh [--skip-build] [--formats "appimage deb rpm tar"]
# Cross-compile: CROSS_ARCH, CROSS_TARGET, CROSS_COMPILE, [EMULATOR]. Build on old glibc (e.g. Ubuntu 22.04).
set -euo pipefail
# shellcheck source=../env.sh
. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"
HERE="$ROOT/packaging/linux"
APP_ID=$BRAND_APP_ID
APP=$BRAND_BINARY
CLI=$BRAND_CLI_BINARY

SKIP_BUILD=0
FORMATS="appimage deb rpm tar"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1; shift ;;
    --formats) FORMATS="$2"; shift 2 ;;
    -h | --help) sed -n '2,17p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

ARCH="${CROSS_ARCH:-$(uname -m)}"
case "$ARCH" in
  riscv64) DEB_ARCH=riscv64 ;;
  x86_64) DEB_ARCH=amd64 ;;
  aarch64 | arm64) ARCH=aarch64; DEB_ARCH=arm64 ;;
  *) echo "unsupported architecture $ARCH" >&2; exit 2 ;;
esac
export PACKAGE_MAINTAINER="${PACKAGE_MAINTAINER:-$BRAND_VENDOR <noreply@example.invalid>}"
BASENAME="$APP-$VERSION-linux-$ARCH"

echo "==> $BRAND_DISPLAY_NAME $VERSION for Linux $ARCH ($FORMATS)"

if [[ "$SKIP_BUILD" = 0 ]]; then
  # shellcheck source=../fonts.sh
  . "$ROOT/packaging/fonts.sh"
  prepare_fonts
  (cd "$ROOT" && cargo build --profile "$PACKAGE_PROFILE" --locked -p lcc-app --features lcc-app/heif \
    ${CROSS_TARGET:+--target "$CROSS_TARGET"})
fi
BIN="$CARGO_TARGET_DIR/${CROSS_TARGET:+$CROSS_TARGET/}$PACKAGE_PROFILE"
WORK="$CARGO_TARGET_DIR/linux-package"
STAGE="$WORK/root"
rm -rf "$WORK"

stage_binaries "$BIN" "$STAGE/usr/bin"
"${CROSS_COMPILE:-}strip" "$STAGE/usr/bin/$APP" 2>/dev/null || true
# ONNX Runtime + WebGPU plugin in ../lib/<binary>/ (none pinned for riscv64)
mkdir -p "$STAGE/usr/lib/$APP"
(cd "$ROOT" && cargo xtask onnxruntime fetch --dest "$STAGE/usr/lib/$APP" --platform "linux-$ARCH")
brand_render "$HERE/{app_id}.desktop.in" "$STAGE/usr/share/applications/$APP_ID.desktop"
brand_render "$HERE/{app_id}.mime.xml.in" "$STAGE/usr/share/mime/packages/$APP_ID.xml"
brand_render "$HERE/{app_id}.metainfo.xml.in" "$STAGE/usr/share/metainfo/$APP_ID.metainfo.xml"
brand_render "$HERE/70-{app_id}-ptp.rules.in" "$STAGE/usr/lib/udev/rules.d/70-$APP_ID-ptp.rules" # tethering: docs/tethering.md
install_icons "$STAGE/usr/share/icons"
mkdir -p "$STAGE/usr/share/doc/$APP"
reflink_probe "$STAGE"
copy_docs "$STAGE/usr/share/doc/$APP"

if command -v desktop-file-validate >/dev/null; then
  desktop-file-validate "$STAGE/usr/share/applications/$APP_ID.desktop"
fi
if command -v appstreamcli >/dev/null; then
  appstreamcli validate --no-net --explain "$STAGE/usr/share/metainfo/$APP_ID.metainfo.xml"
fi

has() {
  local format="$1"
  case " $FORMATS " in *" $format "*) return 0 ;; *) return 1 ;; esac
}

if has tar; then
  mkdir -p "$WORK/tar"
  cp -R "$STAGE/usr" "$WORK/tar/$BASENAME"
  tar -C "$WORK/tar" -czf "$DIST/$BASENAME.tar.gz" "$BASENAME"
  echo "wrote $DIST/$BASENAME.tar.gz"
fi

# ---- .deb / .rpm --------------------------------------------------------------------------------
if has deb || has rpm; then
  command -v nfpm >/dev/null || { echo "error: nfpm not found (https://nfpm.goreleaser.com/install/)" >&2; exit 1; }
  export VERSION
  export NFPM_ARCH="$DEB_ARCH"
  # nfpm expands env vars in fields, not contents[].src
  brand_render "$HERE/nfpm.yaml.in" "$WORK/nfpm.brand.yaml"
  sed "s|\${STAGE}|$STAGE|g" "$WORK/nfpm.brand.yaml" >"$WORK/nfpm.yaml"
  for fmt in deb rpm; do
    if has "$fmt"; then (cd "$ROOT" && nfpm package -f "$WORK/nfpm.yaml" -p "$fmt" -t "$DIST/$BASENAME.$fmt"); fi
  done
fi

if has appimage; then
  APPIMAGETOOL_VERSION=1.9.1
  case "$ARCH" in
    x86_64) APPIMAGETOOL_SHA256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 ;;
    aarch64) APPIMAGETOOL_SHA256=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158 ;;
    *) APPIMAGETOOL_SHA256='' ;;
  esac
  # Pinned runtime; unpinned fetches moving `continuous` build
  RUNTIME_VERSION=20251108
  case "$ARCH" in
    x86_64) RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64) RUNTIME_SHA256=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
    *) RUNTIME_SHA256='' ;;
  esac
  APPDIR="$WORK/$APP.AppDir"
  cp -R "$STAGE" "$APPDIR"
  mv "$APPDIR/usr/share/doc" "$WORK/doc-unused"
  ln -s "usr/bin/$APP" "$APPDIR/AppRun"
  cp "$STAGE/usr/share/applications/$APP_ID.desktop" "$APPDIR/$APP_ID.desktop"
  cp "$STAGE/usr/share/icons/hicolor/256x256/apps/$APP_ID.png" "$APPDIR/$APP_ID.png"
  ln -s "$APP_ID.png" "$APPDIR/.DirIcon"
  # Libraries winit opens at run time that a desktop may lack (the AppImage catalog's test system has no
  # libxkbcommon-x11, and the window then fails to open). They go beside ONNX Runtime in usr/lib/<binary>/,
  # which the executable's DT_RPATH names (apps/app/build.rs). libxcb, libX11 and the GL/Vulkan drivers are
  # the host's, as in every AppImage (AppImage's excludelist). Ubuntu: libxkbcommon0 libxkbcommon-x11-0 libxcb-xkb1.
  for soname in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1; do
    lib=""
    for dir in "/usr/lib/$ARCH-linux-gnu" "/lib/$ARCH-linux-gnu" /usr/lib64 /usr/lib; do
      if [[ -e "$dir/$soname" ]]; then lib="$dir/$soname"; break; fi
    done
    if [[ -z "$lib" ]]; then
      echo "error: $soname not found; the AppImage bundles it (Ubuntu: apt-get install libxkbcommon0 libxkbcommon-x11-0 libxcb-xkb1)" >&2
      exit 1
    fi
    cp -L "$lib" "$APPDIR/usr/lib/$APP/$soname"
  done
  # Their licences (MIT/X11) ship beside them (NOTICE); Debian and Ubuntu keep them as copyright files.
  for pkg in libxkbcommon0:libxkbcommon libxcb-xkb1:libxcb; do
    copyright="/usr/share/doc/${pkg%%:*}/copyright"
    if [[ -f "$copyright" ]]; then
      cp "$copyright" "$APPDIR/usr/lib/$APP/LICENSE-${pkg#*:}.txt"
    else
      warn "$copyright not found; add the ${pkg#*:} licence beside the bundled library by hand"
    fi
  done

  TOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
  if [[ -z "$TOOL" ]]; then
    if [[ -z "$APPIMAGETOOL_SHA256" ]]; then
      echo "no pinned appimagetool for $ARCH; set APPIMAGETOOL or put appimagetool on PATH" >&2
      exit 2
    fi
    TOOL="$CARGO_TARGET_DIR/appimagetool-$APPIMAGETOOL_VERSION-$ARCH.AppImage"
    if [[ ! -x "$TOOL" ]]; then
      download="$TOOL.download"
      curl --proto '=https' -fsSL -o "$download" \
        "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-$ARCH.AppImage"
      printf '%s  %s\n' "$APPIMAGETOOL_SHA256" "$download" | sha256sum -c -
      chmod 755 "$download"
      mv "$download" "$TOOL"
    fi
    printf '%s  %s\n' "$APPIMAGETOOL_SHA256" "$TOOL" | sha256sum -c -
  fi
  if [[ -z "$RUNTIME_SHA256" ]]; then
    echo "no pinned AppImage runtime for $ARCH" >&2
    exit 2
  fi
  RUNTIME="$CARGO_TARGET_DIR/appimage-runtime-$RUNTIME_VERSION-$ARCH"
  if [[ ! -f "$RUNTIME" ]]; then
    download="$RUNTIME.download"
    curl --proto '=https' -fsSL -o "$download" \
      "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME_VERSION/runtime-$ARCH"
    printf '%s  %s\n' "$RUNTIME_SHA256" "$download" | sha256sum -c -
    mv "$download" "$RUNTIME"
  fi
  printf '%s  %s\n' "$RUNTIME_SHA256" "$RUNTIME" | sha256sum -c -
  # Absolute paths: appimagetool runs in $DIST
  OUT="$(cd "$DIST" && pwd)/$BASENAME.AppImage"
  APPDIR="$(cd "$APPDIR" && pwd)"
  TOOL="$(cd "$(dirname "$TOOL")" && pwd)/$(basename "$TOOL")"
  RUNTIME="$(cd "$(dirname "$RUNTIME")" && pwd)/$(basename "$RUNTIME")"
  rm -f "$OUT.zsync"
  REPO="${GITHUB_REPOSITORY:-}"
  case "$BRAND_REPOSITORY" in https://github.com/*/*) REPO="${REPO:-${BRAND_REPOSITORY#https://github.com/}}" ;; esac
  UPDATE_ARGS=()
  if [[ -n "$REPO" ]]; then
    UPDATE_ARGS=(-u "gh-releases-zsync|${REPO%%/*}|${REPO#*/}|latest|$APP-*-linux-$ARCH.AppImage.zsync")
  fi
  # APPIMAGE_EXTRACT_AND_RUN=1: no FUSE in containers/CI; cd $DIST so .zsync lands there
  (cd "$DIST" && ARCH="$ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$TOOL" --no-appstream --runtime-file "$RUNTIME" ${UPDATE_ARGS[@]+"${UPDATE_ARGS[@]}"} "$APPDIR" "$OUT")
  echo "wrote $OUT"
  if [[ -s "$OUT.zsync" ]]; then
    echo "wrote $OUT.zsync"
  else
    warn "zsyncmake not found, so $OUT.zsync was not written; AppImage delta updates need it"
  fi
fi

if [[ -z "${CROSS_TARGET:-}" ]]; then
  "$STAGE/usr/bin/$CLI" --version
elif [[ -n "${EMULATOR:-}" ]]; then
  "$EMULATOR" "$STAGE/usr/bin/$CLI" --version
fi
echo "==> done"
ls -lh "$DIST"
