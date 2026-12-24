#!/bin/sh
# Run one debugger QA script against a fresh copy of a fixture project.
#   qa/debug/run.sh SCRIPT.txt OUTDIR [FIXTURE]      (FIXTURE: proj (default), rust-ok, rust-bad, bare)
# Env: LAUNCH=1 adds proj's .vscode/launch.json + tasks.json (launch-vscode/);
#      KEEP=1 keeps OUTDIR's project and config (a second run sees what the first saved);
#      QA_TIMEOUT (default 110 s).
# @OUT@ in the script is replaced by OUTDIR, @PID@ by the pid of a `node wait.js`
# and @PYPID@ by that of a `python -m debugpy --listen 127.0.0.1:5679 spin.py`, both
# started here for the attach tests and killed afterwards.
# Debug adapters come from $DEBUG_TOOLS (default: the real config's tools/; a folder with
# py/ = a virtualenv with debugpy and js-debug/ = an unpacked vscode-js-debug DAP release),
# symlinked as the config's tools/. Without them the run stops (nothing is downloaded).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1; OUT=$2; FIX=${3:-proj}
mkdir -p "$OUT/cfg" "$OUT/zdot"
if [ -z "$KEEP" ]; then
  rm -rf "$OUT/proj" "$OUT/cfg"/*.json
  cp -R "$HERE/$FIX" "$OUT/proj"
  [ -n "$LAUNCH" ] && cp -R "$HERE/launch-vscode" "$OUT/proj/.vscode"
fi
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
# The adapters are never downloaded by a test run: without them, stop.
DEBUG_TOOLS=${DEBUG_TOOLS:-$REAL/tools}
if [ ! -d "$DEBUG_TOOLS/js-debug" ] || ! ls -d "$DEBUG_TOOLS"/py/lib/python3*/site-packages/debugpy >/dev/null 2>&1; then
  echo "debug adapters missing in $DEBUG_TOOLS (needs py/ with debugpy and js-debug/): set DEBUG_TOOLS"; exit 1
fi
rm -rf "$OUT/cfg/tools"; ln -sfn "$DEBUG_TOOLS" "$OUT/cfg/tools"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
PID=""
if grep -q "@PID@" "$HERE/$SCRIPT"; then
  cd "$OUT/proj"
  node wait.js >/dev/null 2>&1 &
  PID=$!
  cd "$HERE"
  sleep 0.5
fi
PYPID=""
if grep -q "@PYPID@" "$HERE/$SCRIPT"; then
  # A Python program waiting for a debugger on port 5679 (debugpy --listen).
  cd "$OUT/proj"
  "$DEBUG_TOOLS/py/bin/python" -m debugpy --listen 127.0.0.1:5679 spin.py >/dev/null 2>&1 &
  PYPID=$!
  cd "$HERE"
  sleep 1.5
fi
# An attach test without its own process must not run (it could pick someone else's).
if grep -q "@PID@" "$HERE/$SCRIPT" && ! kill -0 "$PID" 2>/dev/null; then echo "wait.js did not start"; exit 1; fi
if grep -q "@PYPID@" "$HERE/$SCRIPT" && ! kill -0 "$PYPID" 2>/dev/null; then echo "debugpy --listen did not start"; exit 1; fi
sed -e "s#@OUT@#$OUT#g" -e "s#@PID@#$PID#g" -e "s#@PYPID@#$PYPID#g" "$HERE/$SCRIPT" > "$OUT/script.txt"
# Never start lldb / Delve from a test (macOS asks for a password): those
# launches are only recorded (`WOULD-LAUNCH …`).
(cd "$OUT/proj" && IDE2_DEBUG_DRYRUN=1 ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout "${QA_TIMEOUT:-110}" "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
[ -n "$PID" ] && kill "$PID" 2>/dev/null || true
[ -n "$PYPID" ] && kill "$PYPID" 2>/dev/null || true
grep -E "^(SCRIPT|STATE (debug|dbg|console|tabs|external)|WOULD-LAUNCH|TERM )|panicked|ERROR" "$OUT/log.txt" || true
