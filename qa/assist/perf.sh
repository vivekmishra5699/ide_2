#!/bin/sh
# Typing speed in a large file under per-hunk review (12_review_typing_perf.txt):
# a 14,000-line big.py in the project copy (BIG=14000), the script run with
# IDE2_PERF=1, the two frame-time reports printed. Usage: qa/assist/perf.sh [OUT]
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-$ROOT/../../tmp/assist/qa-12_perf}
BIG=14000 IDE2_PERF=1 QA_TIMEOUT=110 "$HERE/run.sh" "$HERE/12_review_typing_perf.txt" "$OUT" > /dev/null
grep -E "^(STATE review|perf\\[)" "$OUT/log.txt" | cut -c1-240
rm -f "$OUT/proj/big.py"
