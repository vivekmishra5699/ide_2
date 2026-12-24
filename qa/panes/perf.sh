#!/bin/sh
# Typing latency with 1, 2 and 4 panes (the others showing other files).
# Generates four Rust files (6,000 lines each), types 120 keys into the
# first with `bench:type120` (IDE2_PERF=1), prints the `perf[typing]` line
# of each layout. Debug build: compare the three numbers with each other.
#   qa/panes/perf.sh [OUT_DIR]
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-/tmp/ide2-panes-perf}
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
cat > "$OUT/script.txt" <<'S'
wait 1200
cmd open:a.rs
cmd goto:3000:1
wait 1500
cmd bench:type60
wait 9000
cmd SplitEditor
cmd open:b.rs
cmd goto:3000:1
cmd panes:focus:0
wait 1500
cmd bench:type60
wait 9000
cmd panes:focus:1
cmd SplitEditorDown
cmd open:c.rs
cmd goto:3000:1
cmd panes:focus:0
cmd SplitEditorDown
cmd open:d.rs
cmd goto:3000:1
cmd panes:focus:0
wait 1500
cmd bench:type60
wait 9000
dump
quit
S
(cd "$OUT/proj" && git init -q && ZDOTDIR="$OUT/zdot" IDE2_PERF=1 IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  ${RUNSLOT:-} timeout 110 "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt"
grep -E "^perf\[typing\]|STATE panes:" "$OUT/log.txt"
