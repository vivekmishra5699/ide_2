#!/bin/bash
# (post-merge QA) The `ide2` command line against session restore: a first
# launch opens src/a.ts and sub/y.py and quits (the session is saved); a
# second launch `ide2 . x.py:3` must bring the session's tabs back AND open
# x.py at line 3 in front. Usage: qa/terminal/12_cli_session.sh [OUT_DIR]
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-${TMPDIR:-/tmp}/ide2-terminal-cli-session}
BIN="$ROOT/target/debug/ide2"
rm -rf "$OUT" && mkdir -p "$OUT/cfg" "$OUT/zdot"
cp -R "$HERE/project" "$OUT/proj"
PROJ=$(cd "$OUT/proj" && pwd -P)
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"; ln -sfn "$REAL/node" "$OUT/cfg/node"; cp "$REAL/shell-path.txt" "$OUT/cfg/" 2>/dev/null
printf 'wait 1500\ncmd open:src/a.ts\ncmd open:sub/y.py\nwait 1500\ndump\nquit\n' > "$OUT/one.txt"
printf 'wait 2500\ndump\nquit\n' > "$OUT/two.txt"
run() { # NAME SCRIPT ARGS…
  local name=$1 script=$2; shift 2
  (cd "$PROJ" && env ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1200x800 IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$script" \
     timeout 60 "$BIN" "$@" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/$name.log")
}
run one "$OUT/one.txt" .
run two "$OUT/two.txt" . x.py:3
for n in one two; do
  echo "--- $n:"
  grep -E "STATE (tabstrip|editor)" "$OUT/$n.log" | sed "s#$PROJ/##g" | cut -c1-160
done
