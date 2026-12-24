#!/bin/sh
# Leftovers QA: drives the real app (IDE2_SCRIPT) against a fresh copy of
# qa/leftovers/project and checks the log against NN_*.expect.
#
#   qa/leftovers/run.sh [NN ...]        (default: every test)
#
# A test is NN_name.txt (+ NN_name.expect: `regex` must match the log,
# `!regex` must not; NN_name.settings.json: the user settings it starts
# with; NN_name.sh: runs first, with $T = the test's folder; NN_name.2.txt:
# a second launch on the same project and config dir, checked against
# NN_name.2.expect; NN_name.size: the window size, e.g. 1280x800). A test whose
# name has `cache` runs three times — the pane cache on (the checks above),
# IDE2_NO_PANE_CACHE=1 (every screenshot must be the same as with the
# cache, pixel for pixel: `pngdiff.py`), and IDE2_PANE_CACHE_VERIFY=1
# (every pane drawn anyway and compared with what the cache would have
# queued: no `STATE panecache mismatch`). Output per test in $OUT/NN/. Set RUNSLOT to a launcher
# wrapper (the shared semaphore) if you have one.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
BIN=${IDE2_BIN:-"$ROOT/target/debug/ide2"}
OUTBASE=${OUT:-/tmp/ide2-leftovers-qa}
REAL="$HOME/Library/Application Support/ide2"
FAILS=0

launch() { # $1 = run dir, $2 = extra env (or empty)
  R=$1
  rm -rf "$R"
  mkdir -p "$R/cfg" "$R/shots" "$R/zdot"
  [ -e "$REAL/lsp-servers" ] && ln -sfn "$REAL/lsp-servers" "$R/cfg/lsp-servers"
  [ -e "$REAL/node" ] && ln -sfn "$REAL/node" "$R/cfg/node"
  [ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$R/cfg/"
  [ -f "$base.settings.json" ] && cp "$base.settings.json" "$R/cfg/settings.json"
  cp -R "$HERE/project" "$R/proj"
  (cd "$R/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
  T=$R; export T
  [ -f "$base.sh" ] && sh "$base.sh"
  sed "s#\$OUT#$R#g; s#\$PROJ#$R/proj#g" "$base.txt" > "$R/script.txt"
  size=${IDE2_WINDOW_SIZE:-1400x900}
  [ -f "$base.size" ] && size=$(cat "$base.size")
  (cd "$R/proj" && env $2 ZDOTDIR="$R/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=$size \
    IDE2_CONFIG_DIR="$R/cfg" IDE2_SCRIPT="$R/script.txt" \
    ${RUNSLOT:-} timeout ${QA_TIMEOUT:-110} "$BIN" "$R/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$R/log.txt"
}

run_test() {
  nn=$1
  first=$(ls "$HERE"/${nn}_*.txt 2>/dev/null | grep -v '\.2\.txt$' | head -1)
  [ -n "$first" ] || { echo "no test $nn"; return; }
  base=${first%.txt}
  name=$(basename "$base")
  T0="$OUTBASE/$nn"
  launch "$T0" "IDE2_LEFTOVERS_QA=1"
  ok=0; bad=0
  if [ -f "$base.expect" ]; then
    while IFS= read -r line; do
      case "$line" in ''|'#'*) continue ;; esac
      neg=0; re=$line
      case "$re" in '!'*) neg=1; re=${re#!} ;; esac
      if grep -Eq -- "$re" "$T0/log.txt"; then hit=1; else hit=0; fi
      if [ $hit -ne $neg ]; then ok=$((ok + 1)); else bad=$((bad + 1)); echo "  FAIL [$name] $line"; fi
    done < "$base.expect"
  fi
  case "$name" in *cache*)
    launch "$T0-nocache" "IDE2_NO_PANE_CACHE=1"
    for s in "$T0"/shots/*.png; do
      b=$(basename "$s")
      if python3 "$HERE/pngdiff.py" "$s" "$T0-nocache/shots/$b" 24; then ok=$((ok + 1)); else bad=$((bad + 1)); echo "  FAIL [$name] $b differs with the cache off"; fi
    done
    launch "$T0-verify" "IDE2_PANE_CACHE_VERIFY=1"
    if grep -q "panecache mismatch" "$T0-verify/log.txt" || ! grep -Eq "panecache: hits=[1-9].* verify=true mismatches=0" "$T0-verify/log.txt"; then
      bad=$((bad + 1)); echo "  FAIL [$name] verify run:"; grep -h "panecache" "$T0-verify/log.txt" | head -5
    else ok=$((ok + 1)); fi ;;
  esac
  # A second phase: the same project and config dir, launched again (what
  # the first left behind must come back); NN_name.2.expect checks it.
  if [ -f "$base.2.txt" ]; then
    sed "s#\$OUT#$T0#g; s#\$PROJ#$T0/proj#g" "$base.2.txt" > "$T0/script.2.txt"
    (cd "$T0/proj" && env IDE2_LEFTOVERS_QA=1 ZDOTDIR="$T0/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} \
      IDE2_CONFIG_DIR="$T0/cfg" IDE2_SCRIPT="$T0/script.2.txt" \
      ${RUNSLOT:-} timeout ${QA_TIMEOUT:-110} "$BIN" "$T0/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$T0/log.2.txt"
    while IFS= read -r line; do
      case "$line" in ''|'#'*) continue ;; esac
      neg=0; re=$line
      case "$re" in '!'*) neg=1; re=${re#!} ;; esac
      if grep -Eq -- "$re" "$T0/log.2.txt"; then hit=1; else hit=0; fi
      if [ $hit -ne $neg ]; then ok=$((ok + 1)); else bad=$((bad + 1)); echo "  FAIL [$name phase 2] $line"; fi
    done < "$base.2.expect"
  fi
  if grep -q "panicked" "$T0"/log.txt; then bad=$((bad + 1)); echo "  FAIL [$name] panic:"; grep -h "panicked" "$T0"/log.txt | head -3; fi
  echo "$name: $ok passed, $bad failed  (logs: $T0)"
  FAILS=$((FAILS + bad))
}

if [ $# -eq 0 ]; then
  set -- $(ls "$HERE" | sed -n 's/^\([0-9][0-9]\)_[^.]*\.txt$/\1/p' | sort -u)
fi
for t in "$@"; do run_test "$t"; done
[ $FAILS -eq 0 ] && echo "ALL PASSED" || { echo "$FAILS check(s) failed"; exit 1; }
