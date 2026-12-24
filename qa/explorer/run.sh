#!/bin/sh
# Run one explorer QA script against a fresh copy of the fixture project.
# Usage: qa/explorer/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default $TMPDIR/ide2-explorer-qa) gets the project copy (proj/),
#   files "outside" the project for Finder paste / drop (outside/), the
#   config dir (cfg/, whose test-trash/ is where deletes go in a test run),
#   screenshots (shots/) and the log (log.txt).
# Scripts refer to $OUT for paths; it is substituted before the run.
# Optional companions: SCRIPT.setup.sh runs before the launch, and
# SCRIPT.during.sh runs in the background while the app runs (changes made
# outside the app); both get OUT in the environment.
# Checks: lines `#! exists REL`, `#! missing REL`, `#! log TEXT`,
# `#! nolog TEXT` in the script are verified after the run (PASS / FAIL).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-${TMPDIR:-/tmp}/ide2-explorer-qa}
rm -rf "$OUT/proj" "$OUT/outside" "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/outside/extdir" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
cp -R "$HERE/project" "$OUT/proj"
printf 'from finder\n' > "$OUT/outside/ext.txt"
printf 'inner\n' > "$OUT/outside/extdir/inner.txt"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
BASE=${SCRIPT%.txt}
export OUT
[ -f "$BASE.setup.sh" ] && sh "$BASE.setup.sh"
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
if [ -f "$BASE.during.sh" ]; then sh "$BASE.during.sh" & fi
(cd "$OUT/proj" && ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-120} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
wait
set +e
grep -E "^(SCRIPT|STATE (explorer|groups|tabs|external|popups)|STATE workspace)|panicked|ERROR" "$OUT/log.txt" | sed 's/^STATE workspace: .*toasts=/STATE toasts=/' || true
echo "---- files (git status) ----"
(cd "$OUT/proj" && git status --porcelain -uall | grep -v '^?? big')
if [ -d "$OUT/cfg/test-trash" ]; then echo "---- test trash ----"; ls "$OUT/cfg/test-trash"; fi
echo "---- checks ----"
grep '^#! ' "$OUT/script.txt" | while read -r _ kind arg; do
  case $kind in
    exists) if [ -e "$OUT/proj/$arg" ]; then echo "PASS exists $arg"; else echo "FAIL exists $arg"; fi ;;
    missing) if [ -e "$OUT/proj/$arg" ]; then echo "FAIL missing $arg"; else echo "PASS missing $arg"; fi ;;
    log) if grep -qF -- "$arg" "$OUT/log.txt"; then echo "PASS log $arg"; else echo "FAIL log $arg"; fi ;;
    nolog) if grep -qF -- "$arg" "$OUT/log.txt"; then echo "FAIL nolog $arg"; else echo "PASS nolog $arg"; fi ;;
    # `#! contains REL|TEXT` / `#! lacks REL|TEXT`: the file on disk has / hasn't TEXT.
    contains|lacks)
      rel=${arg%%|*}; text=${arg#*|}
      if grep -qF -- "$text" "$OUT/proj/$rel" 2>/dev/null; then has=1; else has=0; fi
      want=1; [ "$kind" = lacks ] && want=0
      if [ $has = $want ]; then echo "PASS $kind $arg"; else echo "FAIL $kind $arg"; fi ;;
  esac
done | tee "$OUT/checks.txt"
