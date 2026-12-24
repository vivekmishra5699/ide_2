#!/bin/sh
# Run one whole-app QA script against a fresh copy of project/ (a git repo),
# with the stub Claude CLI and an empty zsh config. Usage:
#   qa/app/run.sh SCRIPT.txt OUT_DIR
# OUT_DIR gets proj/, cfg/, shots/, log.txt. `$OUT` in the script is OUT_DIR.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1; OUT=$2
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
OUT=$(cd "$OUT" && pwd)
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
if [ -z "$KEEP_CFG" ]; then
  rm -rf "$OUT/proj" "$OUT/cfg/settings.json" "$OUT/cfg/sessions.json" "$OUT/cfg/chat-threads.json" "$OUT/cfg/workspaces.json" "$OUT/cfg/backups" "$OUT/cfg/timeline" "$OUT/cfg/test-trash"
  echo '{"lsp_auto_install": false}' > "$OUT/cfg/settings.json"
  cp -R "$HERE/project" "$OUT/proj"
  (cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
fi
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" ZDOTDIR="$OUT/zdot" \
  IDE2_CLAUDE_BIN="$ROOT/qa/claude/stub_claude.py" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_DEBUG_DRYRUN=1 IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" "$OUT/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT (cmd|key|text|click)|BUF|TERM |STATE (find|chat:|tabs:|explorer:|external)|TOAST)|panicked" "$OUT/log.txt" || true
