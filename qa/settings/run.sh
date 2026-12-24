#!/bin/sh
# Run one settings QA script against a fresh copy of the fixture project.
# Usage: qa/settings/run.sh qa/settings/NN_name.txt [OUT_DIR]
#   OUT_DIR (default $TMPDIR/ide2-settings-qa) gets the project copy (proj/),
#   the config dir (cfg/), screenshots (shots/), the log (log.txt) and the
#   Copilot capture file (copilot-requests.jsonl: what would have been sent).
# Companion files, all optional, next to the script:
#   NN_name.setup.sh   run before the app starts (OUT exported)
#   NN_name.during.sh  run while the app runs (hand edits of files on disk)
#   NN_name.after.sh   run after it exits (prints CHECK lines)
# Scripts refer to $OUT for paths; it is substituted before the run.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
BASE=${SCRIPT%.txt}
OUT=${2:-${TMPDIR:-/tmp}/ide2-settings-qa}
export OUT
rm -rf "$OUT/proj" "$OUT/cfg" "$OUT/shots" "$OUT/copilot-requests.jsonl"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
cp "$HERE/user-settings.json" "$OUT/cfg/settings.json"
cp -R "$HERE/project" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
[ -f "$BASE.setup.sh" ] && sh "$BASE.setup.sh"
[ -f "$BASE.during.sh" ] && { sh "$BASE.during.sh" > "$OUT/during.txt" 2>&1 & }
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" ZDOTDIR="$OUT/zdot" \
  IDE2_COPILOT_STUB="$OUT/copilot-requests.jsonl" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
wait
grep -E "^(SCRIPT|STATE (settings|inline|secrets|workspace|tabs|text)|BUF)|settings: |panicked|ERROR" "$OUT/log.txt" | grep -v "^SCRIPT wait" || true
[ -f "$OUT/during.txt" ] && sed 's/^/DURING /' "$OUT/during.txt"
[ -f "$BASE.after.sh" ] && sh "$BASE.after.sh"
exit 0
