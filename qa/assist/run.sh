#!/bin/sh
# Run one inline-assistant / per-hunk-review QA script against a fresh copy
# of the test project, with the stub CLI (qa/claude/stub_claude.py) standing
# in for `claude`: no prompt goes to Claude. Usage:
#   qa/assist/run.sh SCRIPT.txt [OUT_DIR]
# OUT_DIR gets the project copy (proj/), the config dir (cfg/), screenshots
# (shots/), the app log (log.txt) and everything the stub was sent
# (stub.jsonl: the panel's messages and each one-shot run's stdin).
# Scripts refer to $OUT for paths. CLAUDE_BIN=… runs another CLI.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-$ROOT/../../tmp/assist/qa-$(basename "$SCRIPT" .txt)}
mkdir -p "$OUT/cfg" "$OUT/shots"
OUT=$(cd "$OUT" && pwd)
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
# Every run from a clean config: no settings, sessions, Timeline or
# hot-exit copies from the previous one.
rm -f "$OUT/cfg/settings.json" "$OUT/cfg/sessions.json" "$OUT/cfg/chat-drafts.json" "$OUT/cfg/workspaces.json"
[ -d "$OUT/proj" ] && chmod -R u+w "$OUT/proj"
rm -rf "$OUT/cfg/timeline" "$OUT/cfg/backups" "$OUT/cfg/test-trash" "$OUT/proj" "$OUT/shots"/*.png
# SETTINGS='{"inline_assist_model": "haiku"}' starts with these settings.
[ -n "$SETTINGS" ] && printf '%s' "$SETTINGS" > "$OUT/cfg/settings.json"
cp -R "$HERE/project" "$OUT/proj"
# A file the editor cannot write (git keeps no read-only bit).
chmod 444 "$OUT/proj/readonly.py"
# BIG=N: a generated N-line big.py as well (perf.sh, typing under review).
[ -n "$BIG" ] && python3 -c '
import sys
n = int(sys.argv[2]) // 7
body = "".join("def f%d(items):\n    s = 0\n    for x in items:\n        s += x * %d\n    return s\n\n\n" % (i, i) for i in range(n))
open(sys.argv[1], "w").write(body)' "$OUT/proj/big.py" "$BIG"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
rm -f "$OUT/stub.jsonl"
mkdir -p "$OUT/zdot"
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
# The app takes one of the shared test slots here: never run this script
# itself under runslot (nested slots deadlock).
SLOT=${RUNSLOT:-$ROOT/../../bin/runslot}
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1600x1000} IDE2_CONFIG_DIR="$OUT/cfg" ZDOTDIR="$OUT/zdot" \
  IDE2_CLAUDE_BIN="${CLAUDE_BIN:-$ROOT/qa/claude/stub_claude.py}" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_SCRIPT="$OUT/script.txt" \
  "$SLOT" timeout ${QA_TIMEOUT:-100} "$ROOT/target/debug/ide2" "$OUT/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|BUF|STATE (review|assist|chatx edits|hunks|toast|external|tabs))|panicked" "$OUT/log.txt" || true
