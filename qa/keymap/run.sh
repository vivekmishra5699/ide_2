#!/bin/sh
# Run one keymap QA script against a fresh copy of project/ (a git repo) and
# an empty config dir. Usage:
#   qa/keymap/run.sh SCRIPT.txt OUT_DIR
# Optional companions of SCRIPT.txt (same name, other extension):
#   .keybindings.json  copied to <config>/keybindings.json before launch
#   .vscode.json       passed as IDE2_VSCODE_KEYBINDINGS (Import from VS Code)
#   .hook.sh           run in the background while the app runs, with $OUT
#                      and $CFG set (edits keybindings.json from outside)
# OUT_DIR gets proj/, cfg/, shots/, log.txt. `$OUT` in the script is OUT_DIR.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1; OUT=$2
BASE=${SCRIPT%.txt}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
rm -rf "$OUT/proj" "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
echo '{"lsp_auto_install": false}' > "$OUT/cfg/settings.json"
[ -f "$BASE.keybindings.json" ] && cp "$BASE.keybindings.json" "$OUT/cfg/keybindings.json"
VSC=""
[ -f "$BASE.vscode.json" ] && VSC="$(cd "$(dirname "$BASE")" && pwd)/$(basename "$BASE").vscode.json"
cp -R "$HERE/project" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
if [ -f "$BASE.hook.sh" ]; then
  (OUT="$OUT" CFG="$OUT/cfg" sh "$BASE.hook.sh" > "$OUT/hook.log" 2>&1 &)
fi
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" ZDOTDIR="$OUT/zdot" \
  IDE2_CLAUDE_BIN="$ROOT/qa/claude/stub_claude.py" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_DEBUG_DRYRUN=1 IDE2_SCRIPT="$OUT/script.txt" \
  IDE2_VSCODE_KEYBINDINGS="$VSC" timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" "$OUT/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
[ -f "$OUT/cfg/keybindings.json" ] && cp "$OUT/cfg/keybindings.json" "$OUT/keybindings.after.json"
grep -E "^(SCRIPT (cmd|key|text|click)|BUF|TERM |KEYFILE|KEYMAP |STATE (keymap|toast|palette|find|explorer:|tabs:|menu |tabs-popup|switcher)|TOAST)|panicked" "$OUT/log.txt" || true
