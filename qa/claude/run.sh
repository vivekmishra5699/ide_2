#!/bin/sh
# Run one Claude panel QA script against a fresh copy of the test project,
# with the stub CLI (stub_claude.py) standing in for `claude`: no prompt goes
# to Claude. Usage: qa/claude/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR gets the project copy (proj/), the config dir (cfg/), the
#   screenshots (shots/), the app log (log.txt) and everything the stub was
#   sent (stub.jsonl). Scripts refer to $OUT for paths.
#   KEEP_CFG=1 keeps cfg/ from the previous run (the draft test).
#   CLAUDE_BIN=… runs another CLI (the real one: see README).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-$ROOT/../../tmp/claude/qa-$(basename "$SCRIPT" .txt)}
mkdir -p "$OUT/cfg" "$OUT/shots"
OUT=$(cd "$OUT" && pwd)
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
if [ -z "$KEEP_CFG" ]; then
  rm -f "$OUT/cfg/settings.json" "$OUT/cfg/sessions.json" "$OUT/cfg/chat-drafts.json" "$OUT/cfg/chat-threads.json" "$OUT/cfg/workspaces.json"
  # (workspaces.json keeps the split layout, backups/ the hot-exit copies:
  # both would come back in the next run on the same folder.)
  rm -rf "$OUT/cfg/timeline" "$OUT/cfg/backups" "$OUT/cfg/test-trash"
  rm -rf "$OUT/proj"
  cp -R "$HERE/project" "$OUT/proj"
  (cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
fi
rm -f "$OUT/stub.jsonl"
mkdir -p "$OUT/zdot"
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1600x1000} IDE2_CONFIG_DIR="$OUT/cfg" ZDOTDIR="$OUT/zdot" \
  IDE2_CLAUDE_BIN="${CLAUDE_BIN:-$HERE/stub_claude.py}" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" "$OUT/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (chatx|chat\[|chat:|chat menu|tabs|external))|panicked" "$OUT/log.txt" || true
