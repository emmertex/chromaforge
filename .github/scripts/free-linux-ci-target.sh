#!/usr/bin/env bash
# Keep persistent Linux runners from taking Cargo/sccache out of disk during a full workspace test.
# Preserve downloaded crates and compiled caches while the target volume has healthy headroom.
set -euo pipefail

target_dir="${CARGO_TARGET_DIR:-target}"
# CARGO_TARGET_DIR can be configured in the runner's .env and may not share HOME's filesystem.
space_path="$target_dir"
while [ ! -e "$space_path" ]; do space_path=$(dirname "$space_path"); done
home_free_kb=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
target_free_kb=$(df -Pk "$space_path" | awk 'NR==2 {print $4}')
if ! [[ "$home_free_kb" =~ ^[0-9]+$ && "$target_free_kb" =~ ^[0-9]+$ ]]; then
  echo "Could not determine free space on HOME/target filesystems; leaving Cargo target intact"
  exit 0
fi
free_kb=$((home_free_kb < target_free_kb ? home_free_kb : target_free_kb))
target_size=$(du -sh "$target_dir" 2>/dev/null | cut -f1 || true)
echo "free: HOME $((home_free_kb / 1024 / 1024)) GB; target volume $((target_free_kb / 1024 / 1024)) GB; target dir: $target_dir (${target_size:-unavailable})"

# Workspace tests can add tens of GB on top of a warm target. Start with at least 80 GiB free.
cleaned=none
home_after=$home_free_kb
target_after=$target_free_kb
if [ "$free_kb" -lt 83886080 ] && [ "$target_dir" != "/" ]; then
  cleaned=""
  for generated in "$target_dir/debug" "$target_dir/brand-test" "$target_dir/tmp/demo-scenes"; do
    if [ -d "$generated" ]; then
      size=$(du -sh "$generated" 2>/dev/null | cut -f1 || true)
      rm -rf -- "$generated"
      echo "removed $generated (${size:-unknown})"
      cleaned+="${generated} (${size:-unknown}); "
    fi
  done
  if [ -n "$cleaned" ]; then
    home_after=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
    target_after=$(df -Pk "$space_path" | awk 'NR==2 {print $4}')
    echo "free after cleanup: HOME $((home_after / 1024 / 1024)) GB; target volume $((target_after / 1024 / 1024)) GB"
  else
    cleaned=none
  fi
fi

# Preserve a concise disk snapshot on the job summary so a future space failure is diagnosable even
# when the raw Actions log is truncated or unavailable.
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "### Linux runner disk"
    echo "- HOME filesystem: $((home_free_kb / 1024 / 1024)) GiB free before; $((home_after / 1024 / 1024)) GiB after."
    echo "- Target filesystem: $((target_free_kb / 1024 / 1024)) GiB free before; $((target_after / 1024 / 1024)) GiB after."
    echo "- Target directory: \`$target_dir\` (${target_size:-unavailable}); cleaned: ${cleaned}."
  } >> "$GITHUB_STEP_SUMMARY"
fi
