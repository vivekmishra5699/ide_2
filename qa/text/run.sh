#!/bin/sh
# Run one text-correctness QA script against a fresh copy of the fixture
# project. Usage: qa/text/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default /tmp/ide2-text-qa) gets the project copy (proj/), the
#   config dir (cfg/), screenshots (shots/) and the log (log.txt).
# Scripts refer to $OUT for paths; it is substituted before the run.
# TEXT_SETTINGS='{"insert_spaces": false}' seeds cfg/settings.json.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-/tmp/ide2-text-qa}
rm -rf "$OUT/cfg" "$OUT/shots" "$OUT/proj" "$OUT/zdot"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
[ -n "$TEXT_SETTINGS" ] && printf '%s\n' "$TEXT_SETTINGS" > "$OUT/cfg/settings.json"
cp -R "$HERE/project" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
# TEXT_BG='sleep 4; printf ... > proj/x' runs alongside the app (in $OUT), to
# change files on disk while it is open.
[ -n "$TEXT_BG" ] && (cd "$OUT" && sh -c "$TEXT_BG") &
(cd "$OUT/proj" && ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-120} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
# NN.2.txt next to the script: a second session (same project and config
# dir: hot exit, restore after a restart), logged after the first.
BASE=${SCRIPT%.txt}
if [ -f "$BASE.2.txt" ]; then
  sed "s#\$OUT#$OUT#g" "$BASE.2.txt" > "$OUT/script2.txt"
  echo "SCRIPT ---- second session" >> "$OUT/log.txt"
  (cd "$OUT/proj" && ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script2.txt" \
    timeout ${QA_TIMEOUT:-120} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' >> "$OUT/log.txt" || true
fi
grep -E "^(SCRIPT|STATE (text|editor|tabs|timeline|git)|BUF|TOAST)|panicked|ERROR" "$OUT/log.txt" || true
# NN.after.sh next to the script: checks of what was written (CHECK lines).
[ -f "$BASE.after.sh" ] && OUT="$OUT" sh "$BASE.after.sh"
exit 0
