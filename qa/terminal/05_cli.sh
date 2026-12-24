#!/bin/bash
# Command line and single instance. Usage: qa/terminal/05_cli.sh [OUT_DIR]
#   A: `ide2 . src/a.ts:12:5 x.py` — a folder plus files, the first at 12:5.
#   B: `ide2 sub/y.py:2 --wait` (same config dir) — handed to A, which opens
#      it at line 2; B returns only after A closes that tab.
#   C: the same with ANOTHER config dir — must not reach A (own window).
#   D: a file outside A's folder — A declines, D opens its own window.
#   E: `-n` — a new window even though A has the folder.
# Every process runs in the background (IDE2_BACKGROUND=1, invisible) with
# its own IDE2_CONFIG_DIR, and no instance outlives its timeout.
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-${TMPDIR:-/tmp}/ide2-terminal-cli}
BIN="$ROOT/target/debug/ide2"
rm -rf "$OUT" && mkdir -p "$OUT/cfg" "$OUT/cfg2" "$OUT/zdot" "$OUT/elsewhere"
cp -R "$HERE/project" "$OUT/proj"
PROJ=$(cd "$OUT/proj" && pwd -P)
echo "outside" > "$OUT/elsewhere/other.txt"
REAL="$HOME/Library/Application Support/ide2"
for c in cfg cfg2; do ln -sfn "$REAL/lsp-servers" "$OUT/$c/lsp-servers"; ln -sfn "$REAL/node" "$OUT/$c/node"; cp "$REAL/shell-path.txt" "$OUT/$c/" 2>/dev/null; done
run() { # NAME CFG SCRIPT ARGS…
  local name=$1 cfg=$2 script=$3; shift 3
  (cd "$PROJ" && env ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1200x800 IDE2_CONFIG_DIR="$cfg" ${script:+IDE2_SCRIPT="$script"} \
     timeout 60 "$BIN" "$@" > "$OUT/$name.log" 2>&1)
}
printf 'wait 3000\ndump\nwait 9000\ndump\ncmd CloseTab\nwait 2500\ndump\nwait 6000\ndump\nquit\n' > "$OUT/a.txt"
printf 'wait 2500\ndump\nquit\n' > "$OUT/quick.txt"
run A "$OUT/cfg" "$OUT/a.txt" . src/a.ts:12:5 x.py &
A=$!
sleep 5
T0=$(date +%s)
run B "$OUT/cfg" "" sub/y.py:2 --wait
T1=$(date +%s)
echo "B (--wait) returned after $((T1 - T0)) s; its output:"; sed 's/\x1b\[[0-9;]*m//g' "$OUT/B.log" | grep -v "^\s*$" | head -5
run C "$OUT/cfg2" "$OUT/quick.txt" sub/y.py
echo "C (other config dir) started its own window: $(grep -c 'STATE cli: socket=Some' "$OUT/C.log") dump(s); sockets in cfg2: $(ls "$OUT/cfg2/sockets" 2>/dev/null | wc -l | tr -d ' ') (C removed its own at exit)"
run D "$OUT/cfg" "$OUT/quick.txt" "$OUT/elsewhere/other.txt"
echo "D (outside A's folder) started its own window: $(grep -c 'STATE cli: socket=Some' "$OUT/D.log") dump(s)"
run E "$OUT/cfg" "$OUT/quick.txt" -n sub/y.py
echo "E (-n) started its own window: $(grep -c 'STATE cli: socket=Some' "$OUT/E.log") dump(s)"
wait $A
echo "--- A:"
sed 's/\x1b\[[0-9;]*m//g' "$OUT/A.log" | grep -E "^SCRIPT (dump|cmd)|STATE (tabs|cli)|STATE editor" | sed "s#$PROJ#P#g; s#$OUT#OUT#g" | cut -c1-220
echo "--- the owner's real config dir has no socket of these runs:"
ls "$REAL/sockets" 2>/dev/null | wc -l | tr -d " "
