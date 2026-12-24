#!/bin/sh
# Run one QA script for running tests from the editor against a fresh copy
# of a test project. Usage: qa/tests/run.sh SCRIPT.txt OUT_DIR
#   OUT_DIR gets the project copy (proj/), the config dir (cfg/), an empty
#   ZDOTDIR (zdot/), screenshots (shots/) and the log (log.txt).
#   TESTS_PROJECT=dir   another project (default qa/tests/project)
#   QA_SETUP='cmd'      run in the project copy before the launch
#   QA_SETTINGS='{…}'   cfg/settings.json
#   QA_ENV='A=1 B=2'    extra environment for the app
#   DEBUG_TOOLS=dir     linked as cfg/tools (py/ with debugpy, js-debug/)
#   RUNSLOT=path        the shared launch semaphore (recommended)
# Scripts say $OUT for the output folder; it is substituted first.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:?usage: run.sh SCRIPT OUT_DIR}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
# A fresh config dir each run (hot exit would bring the last run's edits back).
rm -rf "$OUT/cfg" "$OUT/shots" "$OUT/zdot" "$OUT/proj"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
[ -n "$DEBUG_TOOLS" ] && ln -sfn "$DEBUG_TOOLS" "$OUT/cfg/tools"
[ -n "$QA_SETTINGS" ] && printf '%s\n' "$QA_SETTINGS" > "$OUT/cfg/settings.json"
cp -R "${TESTS_PROJECT:-$HERE/project}" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
[ -n "$QA_SETUP" ] && (cd "$OUT/proj" && OUT="$OUT" sh -c "$QA_SETUP")
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && env $QA_ENV ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  $RUNSLOT timeout ${QA_TIMEOUT:-110} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (tests|tabs|debug|external|editor|dbg bps)|TERM|BUF|ZONE)|panicked|ERROR" "$OUT/log.txt" | grep -v "^SCRIPT   ->" || true
