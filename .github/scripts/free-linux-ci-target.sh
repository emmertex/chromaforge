#!/usr/bin/env bash
# Keep the persistent Linux CI runner from carrying a nearly full Cargo target directory into its
# next job. Preserve downloaded crates and the target cache when there is healthy free space.
set -euo pipefail

target_dir="${CARGO_TARGET_DIR:-target}"
free_kb=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
if ! [[ "$free_kb" =~ ^[0-9]+$ ]]; then
  echo "Could not determine free space on $HOME; leaving Cargo target intact"
  exit 0
fi

target_size=$(du -sh "$target_dir" 2>/dev/null | cut -f1 || true)
echo "free: $((free_kb / 1024 / 1024)) GB; target dir: $target_dir (${target_size:-unavailable})"

if [ "$free_kb" -lt 41943040 ] && [ -d "$target_dir/debug" ] && [ "$target_dir" != "/" ]; then
  rm -rf -- "$target_dir/debug"
  free_after=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
  echo "removed $target_dir/debug; free now: $((free_after / 1024 / 1024)) GB"
fi
