#!/bin/sh
# Every diff-view script in turn (see README.md); prints the CHECK lines and
# panics / failed steps. OUT dirs: $W/tmp/diff/qa-NAME (run.sh's default).
HERE=$(cd "$(dirname "$0")" && pwd)
for s in "$HERE"/[0-9][0-9]_*.txt; do
  n=$(basename "$s" .txt)
  echo "=== $n"
  "$HERE/run.sh" "$s" | grep -E "^CHECK|perf\[|SCRIPT !|panicked" || true
done
