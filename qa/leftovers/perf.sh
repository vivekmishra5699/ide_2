#!/bin/sh
# Frame times (IDE2_PERF=1) while typing and while scrolling in one pane,
# with 1, 2 and 4 panes showing (the others show other 6,000-line Rust
# files). Prints perf[typing] (for 1, 2, 4 panes in turn) and perf[scroll-N].
#   qa/leftovers/perf.sh [OUT_DIR]
#   IDE2_NO_PANE_CACHE=1 qa/leftovers/perf.sh   # every pane redrawn (before)
# Debug build: compare the numbers of one build with each other.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-/tmp/ide2-leftovers-perf}
REAL="$HOME/Library/Application Support/ide2"
rm -rf "$OUT"
mkdir -p "$OUT/cfg" "$OUT/proj" "$OUT/zdot"
[ -e "$REAL/lsp-servers" ] && ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$REAL/node" ] && ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
python3 - "$OUT/proj" <<'PY'
import random, sys, os
d = sys.argv[1]
for name in ["a", "b", "c", "d"]:
    r = random.Random(name)
    with open(os.path.join(d, name + ".rs"), "w") as f:
        for i in range(600):
            f.write(f"/// Item {i} of {name}.\n#[derive(Debug, Clone)]\npub struct S{i} {{ pub id: u64, pub name: String }}\n\n")
            f.write(f"pub fn f{i}(xs: &[u64]) -> Result<u64, String> {{\n    let mut t = {r.randint(0, 99)};\n")
            f.write(f"    for x in xs.iter().filter(|v| **v % {r.randint(2, 9)} == 0) {{ t += x; }}\n    Ok(t)\n}}\n")
PY
scrolls() {
  i=0
  while [ $i -lt 60 ]; do printf 'scroll 500 250 -40\nwait 16\n'; i=$((i + 1)); done
}
measure() {
  n=$1
  printf 'cmd panes:focus:0\ncmd goto:3000:1\nwait 1500\ncmd bench:type60\nwait 9000\n'
  printf 'cmd perf:reset\n'; scrolls; printf 'cmd perf:report:scroll-%s\nwait 300\n' "$n"
}
{
  printf 'wait 1200\ncmd open:a.rs\n'
  measure 1
  printf 'cmd SplitEditor\ncmd open:b.rs\ncmd goto:3000:1\n'
  measure 2
  printf 'cmd panes:focus:1\ncmd SplitEditorDown\ncmd open:c.rs\ncmd goto:3000:1\ncmd panes:focus:0\ncmd SplitEditorDown\ncmd open:d.rs\ncmd goto:3000:1\n'
  measure 4
  printf 'shot %s/four.png\nwait 300\ndump\nquit\n' "$OUT"
} > "$OUT/script.txt"
(cd "$OUT/proj" && git init -q && ZDOTDIR="$OUT/zdot" IDE2_PERF=1 IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  ${RUNSLOT:-} timeout 115 "${IDE2_BIN:-$ROOT/target/debug/ide2}" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt"
grep -E "^perf\[(typing|scroll-)|STATE panes:|panicked" "$OUT/log.txt"
