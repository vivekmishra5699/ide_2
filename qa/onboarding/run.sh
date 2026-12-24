#!/bin/bash
# Tests of the Welcome page, clone, import, setup check and Help menu: they
# drive the real app (IDE2_SCRIPT) and check its log.
#
#   qa/onboarding/run.sh [NN ...]        (default: every test, 4 at a time)
#
# A test is tests/NN_name.1.txt, .2.txt ...: phases, each a new launch with
# the same config folder. NN_name.N.sh, if there is one, is sourced before
# phase N ($OUT = the test's folder, $CFG = its config folder; it may set
# variables and ARGS, what the app is started with). NN_name.expect lists
# `N regex` (phase N's log must match) or `N !regex` (must not).
#
# Every test gets a home folder of its own, so that nothing lands in the real
# one. Tests whose name ends in `_net` use the internet; those ending in
# `_big` download a lot and only run when they are named.
# Output: $OUTBASE/NN/ (log.N.txt, shots/). IDE2_BIN: the app to test.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
export IDE2_BIN=${IDE2_BIN:-$ROOT/target/debug/ide2}
export OUTBASE=${OUTBASE:-${TMPDIR:-/tmp}/ide2-onboarding-qa}

run_test() {
  nn=$1
  first=$(ls "$HERE"/tests/${nn}_*.1.txt 2>/dev/null | head -1)
  [ -n "$first" ] || { echo "no test $nn"; return 1; }
  base=${first%.1.txt}; name=$(basename "$base")
  OUT="$OUTBASE/$nn"; CFG="$OUT/cfg"
  rm -rf "$OUT"
  mkdir -p "$CFG" "$OUT/shots" "$OUT/zdot" "$OUT/work" "$OUT/me"
  echo '{"lsp_auto_install": false}' > "$CFG/settings.json"
  printf '[user]\n\tname = Test Person\n\temail = test@example.invalid\n' > "$OUT/gitconfig"
  python3 "$HERE/make_home.py" "$OUT/home"
  export OUT CFG HERE HOME="$OUT/me" ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_CONFIG_DIR="$CFG"
  export IDE2_VSCODE_HOME="$OUT/home" GIT_CONFIG_GLOBAL="$OUT/gitconfig" IDE2_CLI_INSTALL_DIR="$OUT/bin"
  export IDE2_CLAUDE_BIN="$ROOT/qa/claude/stub_claude.py" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_WINDOW_SIZE=1400x900
  PORT=0; ph=1
  while [ -f "$base.$ph.txt" ]; do
    ARGS=""
    [ -f "$base.$ph.sh" ] && . "$base.$ph.sh"
    sed "s#\$OUT#$OUT#g; s#\$PORT#$PORT#g" "$base.$ph.txt" > "$OUT/script.$ph.txt"
    (cd "$OUT/work" && IDE2_SCRIPT="$OUT/script.$ph.txt" timeout ${QA_TIMEOUT:-60} "$IDE2_BIN" $ARGS 2>&1) \
      | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.$ph.txt"
    ph=$((ph + 1))
  done
  ok=0; bad=0; said=""
  while IFS= read -r line; do
    case "$line" in ''|'#'*) continue ;; esac
    ph=${line%% *}; re=${line#* }; want=0
    case "$re" in '!'*) want=1; re=${re#!} ;; esac
    re=${re//\$OUT/$OUT}
    grep -Eq -- "$re" "$OUT/log.$ph.txt"; if [ $? -eq $want ]; then ok=$((ok + 1)); else bad=$((bad + 1)); said="$said
  FAIL [phase $ph] $line"; fi
  done < "$base.expect"
  if grep -Eq "panicked|SCRIPT !|no zone" "$OUT"/log.*.txt; then bad=$((bad + 1)); said="$said
  FAIL $(grep -hE "panicked|SCRIPT !|no zone" "$OUT"/log.*.txt | head -3)"; fi
  echo "$name: $ok passed, $bad failed  ($OUT)$said"
  [ $bad -eq 0 ]
}

if [ "${1:-}" = "--one" ]; then run_test "$2"; exit; fi
[ $# -eq 0 ] && set -- $(ls "$HERE/tests" | grep -v '_big\.' | sed -n 's/^\([0-9][0-9]\)_.*\.1\.txt$/\1/p' | sort -u)
printf '%s\n' "$@" | xargs -P ${JOBS:-4} -n 1 "$0" --one && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
