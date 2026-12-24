#!/bin/sh
# Run every git QA script except 07 (it makes one real call to the claude
# CLI on the owner's subscription; run it by hand). Usage: qa/git/run_all.sh [OUT_BASE]
HERE=$(cd "$(dirname "$0")" && pwd)
BASE=${1:-${TMPDIR:-/tmp}/ide2-git-qa}
for s in "$HERE"/[0-9][0-9]_*.txt; do
  n=$(basename "$s" .txt)
  case "$n" in 07_*) continue ;; esac
  echo "=== $n"
  "$HERE/run.sh" "$s" "$BASE/$n" | grep -E "^CHECK|panicked|SCRIPT !"
done
