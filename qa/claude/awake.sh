#!/bin/sh
# Keep-awake check from outside the app: runs 07_awake.txt and samples
# `pmset -g assertions` every 0.25 s for the editor's assertion ("ide2: Claude
# is working"), printing when it appears and disappears. Usage:
#   qa/claude/awake.sh [OUT_DIR]
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:-$HERE/../../../../tmp/claude/qa-07_awake}
mkdir -p "$OUT"
"$HERE/run.sh" "$HERE/07_awake.txt" "$OUT" > "$OUT/run.out" 2>&1 &
RUN=$!
START=$(date +%s)
LAST=""
: > "$OUT/pmset.txt"
while kill -0 $RUN 2>/dev/null; do
  if pmset -g assertions | grep -q "ide2: Claude is working"; then NOW=held; else NOW=free; fi
  if [ "$NOW" != "$LAST" ]; then
    T=$(perl -MTime::HiRes=time -e 'printf "%.2f", time')
    echo "$T $NOW" >> "$OUT/pmset.txt"
    LAST=$NOW
  fi
  sleep 0.25
done
wait $RUN
pmset -g assertions | grep -c "ide2: Claude is working" | sed 's/^/assertions left after exit: /' >> "$OUT/pmset.txt"
cat "$OUT/pmset.txt"
grep -E "^SCRIPT (cmd|clickzone|key)|STATE chatx awake" "$OUT/log.txt" | sed 's/ | notify.*//'
