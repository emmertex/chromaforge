# shellcheck shell=bash
prepare_fonts() {
  local font_dir="${CRAFT_FONTS_DIR:-$ROOT/../craft-fonts}"
  case "$font_dir" in
    /*) ;;
    *) font_dir="$ROOT/$font_dir" ;;
  esac

  if [[ -z "${CRAFT_FONTS_DIR:-}" ]] && [[ ! -e "$font_dir" ]]; then
    # Pinned to release.yml rev; never update existing checkout
    local revision=b4ce3ee090ea4b06791e9501ea2f8e6f746d5cd3
    echo "==> downloading craft-fonts ($revision) to $font_dir"
    if ! git clone --no-checkout https://github.com/storytold/craft-fonts "$font_dir" ||
       ! git -C "$font_dir" checkout --detach "$revision"; then
      echo "error: could not prepare craft-fonts; provide a complete checkout with CRAFT_FONTS_DIR" >&2
      return 1
    fi
  fi

  if [[ ! -f "$font_dir/fonts/manifest.txt" ]]; then
    echo "error: missing $font_dir/fonts/manifest.txt; set CRAFT_FONTS_DIR to a complete craft-fonts checkout" >&2
    return 1
  fi
  CRAFT_FONTS_DIR="$(cd "$font_dir" && pwd)" || return 1
  export CRAFT_FONTS_DIR
  # Fail if required faces missing
  export CRAFT_FONTS_REQUIRED=1
  echo "==> craft-fonts from $CRAFT_FONTS_DIR"
}
