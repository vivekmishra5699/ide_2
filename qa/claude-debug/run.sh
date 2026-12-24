#!/bin/sh
# Run one QA script against a copy of qa/claude-debug/proj.
#   qa/claude-debug/run.sh SCRIPT.txt OUTDIR [timeout-seconds]
# @OUT@ in the script is replaced by OUTDIR (screenshots go there).
# Needs: python3, node on PATH. debugpy / js-debug are installed on demand
# into OUTDIR/cfg/tools (one-time network download).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1; OUT=$2; T=${3:-150}
mkdir -p "$OUT/cfg" "$OUT/proj"
cp "$HERE"/proj/* "$OUT/proj/"
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
# DEBUG_TOOLS (py/ with debugpy, js-debug/): the adapters, linked instead
# of downloaded into OUT/cfg/tools.
[ -n "$DEBUG_TOOLS" ] && { rm -rf "$OUT/cfg/tools"; ln -sfn "$DEBUG_TOOLS" "$OUT/cfg/tools"; }
mkdir -p "$OUT/zdot"
# Conversations kept from a previous run would come back (threads).
rm -f "$OUT/cfg/chat-threads.json"
sed "s#@OUT@#$OUT#g" "$HERE/$SCRIPT" > "$OUT/script.txt"
# The Claude CLI: the stub (qa/claude/stub_claude.py: no prompt reaches
# Claude, not even the panel's start-up handshake) for every script but the
# live_* ones, which need the real one (CLAUDE_BIN=$(which claude) picks it
# for any script).
case "$SCRIPT" in live_*) DEF_BIN=claude ;; *) DEF_BIN="$ROOT/qa/claude/stub_claude.py" ;; esac
BIN=${CLAUDE_BIN:-$DEF_BIN}
[ "$BIN" = claude ] && BIN=$(command -v claude)
cd "$OUT/proj" && IDE2_CLAUDE_BIN="$BIN" ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout "$T" "$ROOT/target/debug/ide2" . 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | tee "$OUT/log.txt" | grep -E "^(IDETOOL|STATE (debug|claudedebug|console|tabs|chat|panels|threads|thread\[)|SCRIPT)" || true
