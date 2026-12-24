#!/bin/sh
# Queue, question form and approval card interleaved; the queue on New
# conversation; quitting with a queued message, a draft and an unsaved file
# (hot exit), then starting again. Usage: qa/claude/13.sh [OUT_DIR]
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:-$HERE/../../../../tmp/claude/qa-13_interleave}
"$HERE/run.sh" "$HERE/13_interleave_a.txt" "$OUT" | grep -E "STATE (chat:|chatx (queue|form|edits)|chat\[)|SCRIPT (cmd|click|key)" | cut -c1-220
echo "-- chat-drafts.json:"; cat "$OUT/cfg/chat-drafts.json"; echo
KEEP_CFG=1 "$HERE/run.sh" "$HERE/13_interleave_b.txt" "$OUT" | grep -E "STATE (chat:|chatx queue|chat\[)|BUF|hotexit|toast" | cut -c1-220
grep -E "^(BUF|STATE (hotexit|toast|tabs))" "$OUT/log.txt"
