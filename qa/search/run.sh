#!/bin/sh
# Run one project-search QA script against a fresh copy of the test project.
# Usage: qa/search/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default ${TMPDIR:-/tmp}/ide2-search-qa) gets the project copy
#   (proj/), the config dir (cfg/; only its search history is kept between
#   runs), screenshots (shots/) and the log (log.txt).
#   SEARCH_BIG=1 adds proj/many/: 40 files of 400 matching lines (16,000
#   matches) for the result-limit script.
#   SEARCH_PROJECT=DIR searches DIR in place instead (no copy; perf runs).
#   SCRIPT.setup.sh, if present, adds files to the copy first (gets PROJ).
# Scripts refer to $OUT for paths; it is substituted before the run.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-${TMPDIR:-/tmp}/ide2-search-qa}
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
# Only the search history carries over: hot exit's copies of the last run's
# unsaved buffers and its session would come back otherwise.
find "$OUT/cfg" -mindepth 1 -maxdepth 1 ! -name search-history.json ! -name lsp-servers ! -name node ! -name shell-path.txt -exec rm -rf {} +
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
if [ -n "$SEARCH_PROJECT" ]; then
  PROJ=$SEARCH_PROJECT
else
  PROJ="$OUT/proj"
  rm -rf "$PROJ"
  cp -R "$HERE/project" "$PROJ"
  if [ -n "$SEARCH_BIG" ]; then
    mkdir -p "$PROJ/many"
    i=0
    while [ $i -lt 40 ]; do
      awk -v f=$i 'BEGIN { for (l = 1; l <= 400; l++) printf "line %d of file %d: hitword here\n", l, f }' > "$PROJ/many/f$(printf %02d $i).txt"
      i=$((i + 1))
    done
  fi
  # SCRIPT.setup.sh (if present) adds files before the commit; it gets PROJ.
  BASE=${SCRIPT%.txt}
  [ -f "$BASE.setup.sh" ] && PROJ="$PROJ" sh "$BASE.setup.sh"
  (cd "$PROJ" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
fi
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$PROJ" && ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-120} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (search|findbar|quick|editor|tabs|tabstrip|timeline|external|palette|explorer-menu)|BUF|perf\[)|search \"|toasts=|panicked|ERROR" "$OUT/log.txt" || true
# Checks (scripts that have them): `#! log TEXT`, `#! nolog TEXT`,
# `#! contains REL|TEXT`, `#! lacks REL|TEXT`, `#! exists REL`, `#! missing REL`
# (files in the project after the run).
grep '^#! ' "$OUT/script.txt" | while read -r _ kind arg; do
  case $kind in
    exists) if [ -e "$PROJ/$arg" ]; then echo "PASS exists $arg"; else echo "FAIL exists $arg"; fi ;;
    missing) if [ -e "$PROJ/$arg" ]; then echo "FAIL missing $arg"; else echo "PASS missing $arg"; fi ;;
    log) if grep -qF -- "$arg" "$OUT/log.txt"; then echo "PASS log $arg"; else echo "FAIL log $arg"; fi ;;
    nolog) if grep -qF -- "$arg" "$OUT/log.txt"; then echo "FAIL nolog $arg"; else echo "PASS nolog $arg"; fi ;;
    contains|lacks)
      rel=${arg%%|*}; text=${arg#*|}
      if grep -qF -- "$text" "$PROJ/$rel" 2>/dev/null; then has=1; else has=0; fi
      want=1; [ "$kind" = lacks ] && want=0
      if [ $has = $want ]; then echo "PASS $kind $arg"; else echo "FAIL $kind $arg"; fi ;;
  esac
done
