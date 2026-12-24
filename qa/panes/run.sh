#!/bin/sh
# Editor panes QA: drives the real app (IDE2_SCRIPT) against a fresh copy of
# qa/panes/project and checks the log against NN_*.expect.
#
#   qa/panes/run.sh [NN ...]        (default: every test)
#
# A test is NN_name.1.txt, NN_name.2.txt…: phases run one after the other
# against the SAME project copy and config dir (each phase is a new launch,
# so what a phase finds is what the app saved and restored). NN_name.N.sh,
# if present, runs before phase N (it gets $T = the test's folder).
# NN_name.expect lists `N regex` (phase N's log must match) or `N !regex`
# (must not); NN_name.project names another fixture (default project/).
# Output per test in $OUT/NN/: proj/, cfg/, shots/, log.N.txt.
# Set RUNSLOT to a launcher wrapper (the shared semaphore) if you have one.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
BIN="$ROOT/target/debug/ide2"
OUTBASE=${OUT:-/tmp/ide2-panes-qa}
REAL="$HOME/Library/Application Support/ide2"
FAILS=0

run_test() {
  nn=$1
  first=$(ls "$HERE"/${nn}_*.1.txt 2>/dev/null | head -1)
  [ -n "$first" ] || { echo "no test $nn"; return; }
  base=${first%.1.txt}
  name=$(basename "$base")
  T="$OUTBASE/$nn"
  rm -rf "$T"
  mkdir -p "$T/cfg" "$T/shots" "$T/empty-zdotdir"
  [ -e "$REAL/lsp-servers" ] && ln -sfn "$REAL/lsp-servers" "$T/cfg/lsp-servers"
  [ -e "$REAL/node" ] && ln -sfn "$REAL/node" "$T/cfg/node"
  [ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$T/cfg/"
  # NN_name.project names another fixture (a path from the repo root).
  proj="$HERE/project"
  [ -f "$base.project" ] && proj="$ROOT/$(cat "$base.project")"
  cp -R "$proj" "$T/proj"
  (cd "$T/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
  export T
  n=1
  while [ -f "$base.$n.txt" ]; do
    [ -f "$base.$n.sh" ] && sh "$base.$n.sh"
    sed "s#\$OUT#$T#g; s#\$PROJ#$T/proj#g" "$base.$n.txt" > "$T/script.$n.txt"
    (cd "$T/proj" && ZDOTDIR="$T/empty-zdotdir" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} \
      IDE2_CONFIG_DIR="$T/cfg" IDE2_SCRIPT="$T/script.$n.txt" ${QA_ENV:-} \
      ${RUNSLOT:-} timeout ${QA_TIMEOUT:-100} "$BIN" "$T/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$T/log.$n.txt"
    n=$((n + 1))
  done
  ok=0; bad=0
  while IFS= read -r line; do
    case "$line" in ''|'#'*) continue ;; esac
    ph=${line%% *}; re=${line#* }
    neg=0
    case "$re" in '!'*) neg=1; re=${re#!} ;; esac
    if grep -Eq -- "$re" "$T/log.$ph.txt"; then hit=1; else hit=0; fi
    if [ $hit -ne $neg ]; then ok=$((ok + 1)); else bad=$((bad + 1)); echo "  FAIL [$name phase $ph] $line"; fi
  done < "$base.expect"
  if grep -q "panicked" "$T"/log.*.txt; then bad=$((bad + 1)); echo "  FAIL [$name] panic:"; grep -h "panicked" "$T"/log.*.txt | head -3; fi
  echo "$name: $ok passed, $bad failed  (logs: $T)"
  FAILS=$((FAILS + bad))
}

if [ $# -eq 0 ]; then
  set -- $(ls "$HERE" | sed -n 's/^\([0-9][0-9]\)_.*\.1\.txt$/\1/p' | sort -u)
fi
for t in "$@"; do run_test "$t"; done
[ $FAILS -eq 0 ] && echo "ALL PASSED" || { echo "$FAILS check(s) failed"; exit 1; }
