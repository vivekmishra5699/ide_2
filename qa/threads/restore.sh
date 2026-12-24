#!/bin/sh
# 04a, quit, 04b with the same config dir, project and conversation store:
# the open conversations, their drafts and queued messages come back, and
# nothing is sent until Send now. Usage: qa/threads/restore.sh [OUT_DIR]
HERE=$(cd "$(dirname "$0")" && pwd)
W=$(cd "$HERE/../../../.." && pwd)
OUT=${1:-$W/tmp/threads/qa-04_restore}
"$HERE/run.sh" "$HERE/04_restore_a.txt" "$OUT"
cp "$OUT/log.txt" "$OUT/log_a.txt"
cp "$OUT/stub.jsonl" "$OUT/stub_a.jsonl" 2>/dev/null
cp "$OUT/cfg/chat-threads.json" "$OUT/chat-threads_a.json" 2>/dev/null
KEEP_CFG=1 "$HERE/run.sh" "$HERE/04_restore_b.txt" "$OUT"
echo "--- user messages the stub received in the second run (expect only the one sent with Send now, then the second queued one):"
grep '"dir": "in"' "$OUT/stub.jsonl" | grep '"type": "user"' | grep -o '"text": "[^"]*' | sed 's/.*\\n\\n/SENT: /' 
