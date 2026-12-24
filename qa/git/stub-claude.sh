#!/bin/sh
# Stand-in for `claude -p … --output-format stream-json`: records its
# arguments and stdin under $OUT, then streams a commit message as text
# deltas the way the real CLI does. STUB_DELAY (seconds between deltas,
# default 0.3) makes streaming and cancelling observable.
OUT=${OUT:-${TMPDIR:-/tmp}}
printf '%s\n' "$@" > "$OUT/claude-args.txt"
cat > "$OUT/claude-stdin.txt"
D=${STUB_DELAY:-0.3}
delta() {
  printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"%s"}}}\n' "$1"
  sleep "$D"
}
printf '{"type":"system","subtype":"init","model":"stub"}\n'
delta "Report totals"
delta " with two decimals"
delta "\\n\\nThe summary line now rounds"
delta " like the item lines."
printf '{"type":"result","subtype":"success","is_error":false,"result":"Report totals with two decimals\\n\\nThe summary line now rounds like the item lines."}\n'
