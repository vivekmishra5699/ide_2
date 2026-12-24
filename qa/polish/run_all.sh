#!/bin/sh
# Every polish script with the environment it needs; prints the CHECK lines.
# Usage: qa/polish/run_all.sh OUT_ROOT [NN…]   (outputs of passing runs are removed)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$1; shift
mkdir -p "$ROOT"
want="${*:-01 02 03 04 05 06 07 08 09 10}"
for n in $want; do
  s=$(ls "$HERE"/${n}_*.txt | head -1)
  env=""; set_=""
  case "$n" in
    01) env='IDE2_SCROLL_TRACE=1 IDE2_PERF=1' ;;
    02) env='IDE2_SMOOTH_MS=1500 IDE2_SCROLL_TRACE=1' ;;
    03|10) export IDE2_WINDOW_SIZE=1600x900 ;;
    09) export IDE2_WINDOW_SIZE=1000x520 ;;
    04) set_='{"zen_line_numbers": false, "zen_full_screen": true, "zen_centered_width": 80}' ;;
  esac
  case "$n" in 03|09|10) ;; *) unset IDE2_WINDOW_SIZE ;; esac
  echo "== $(basename "$s")"
  POLISH_ENV="$env" POLISH_SETTINGS="$set_" sh "$HERE/run.sh" "$s" "$ROOT/$n" | grep -E "^CHECK|panicked"
  if ! grep -q "CHECK FAIL\|panicked" "$ROOT/$n/log.txt" 2>/dev/null && ! (OUT="$ROOT/$n" sh "${s%.txt}.after.sh" 2>/dev/null | grep -q FAIL); then
    [ -n "$KEEP" ] || rm -rf "$ROOT/$n/proj" "$ROOT/$n/cfg"
  fi
done
