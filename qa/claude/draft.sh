#!/bin/sh
# The unsent prompt survives a restart: type it, quit, start again with the
# same config dir. Usage: qa/claude/draft.sh [OUT_DIR]
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:-$HERE/../../../../tmp/claude/qa-09_draft}
"$HERE/run.sh" "$HERE/09_draft_a.txt" "$OUT" | grep "STATE chat:"
echo "-- chat-drafts.json:"; cat "$OUT/cfg/chat-drafts.json"; echo
KEEP_CFG=1 "$HERE/run.sh" "$HERE/09_draft_b.txt" "$OUT" | grep "STATE chat:"
