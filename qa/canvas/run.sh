#!/bin/sh
# Code Canvas QA: builds the test projects, runs every script, prints the
# STATE / perf lines and leaves screenshots in $OUT.
#   qa/canvas/run.sh [OUT_DIR] [BINARY]   (ONLY="cards-ts.txt live.txt" runs a subset)
# Needs: a built ide2 (default target/debug/ide2), the real config dir's
# language servers (TypeScript, Pyright) to link to.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-/tmp/ide2-canvas-qa}
BIN=${2:-$ROOT/target/debug/ide2}
REAL="$HOME/Library/Application Support/ide2"
mkdir -p "$OUT/cfg" "$OUT/shots"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
cp "$REAL/shell-path.txt" "$OUT/cfg/" 2>/dev/null || true

# Projects: TypeScript and Python fixtures (git repos, one change each), a
# copy of this repo's crates/, and four copies of it (~500 files).
for p in ts py; do
  rm -rf "$OUT/proj-$p"; cp -R "$HERE/fixtures/$p" "$OUT/proj-$p"
  (cd "$OUT/proj-$p" && git init -q . && git add -A && git -c user.name=qa -c user.email=qa@qa commit -qm init)
done
echo "// changed" >> "$OUT/proj-ts/src/util/format.ts"
rm -rf "$OUT/proj-crates" "$OUT/proj-big"; mkdir -p "$OUT/proj-crates" "$OUT/proj-big"
cp -R "$ROOT/crates" "$OUT/proj-crates/"
for n in alpha beta gamma delta; do cp -R "$ROOT/crates" "$OUT/proj-big/$n"; done

run() { # run PROJECT SCRIPT [WxH]; ONLY="a.txt b.txt" runs just those
  case " ${ONLY:-$2} " in *" $2 "*) ;; *) return 0 ;; esac
  # Hot exit would bring the previous script's unsaved edits back (e.g.
  # decorations.txt's "// unsaved edit" typed in front of index.ts's import
  # line, after which `area` / `perimeter` have no definition): each script
  # starts without restored tabs or unsaved buffers.
  rm -rf "$OUT/cfg/sessions.json" "$OUT/cfg/chat-threads.json" "$OUT/cfg/workspaces.json" "$OUT/cfg/backups"
  sed "s#@OUT@#$OUT#g" "$HERE/$2" > "$OUT/$2"
  echo "=== $2 ($1)"
  (cd "$OUT/$1" && IDE2_PERF=1 IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${3:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" \
    IDE2_SCRIPT="$OUT/$2" timeout ${QA_TIMEOUT:-120} "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' \
    | grep -E "STATE canvas|STATE groups|STATE workspace|STATE resources:|perf\[|SCRIPT !|panic|canvas: (definition|code canvas)|mapped" || true
}
run proj-crates levels.txt 1920x1080
run proj-crates keyboard.txt
run proj-ts cards-ts.txt
run proj-ts library-card.txt
run proj-py cards-py.txt
run proj-ts decorations.txt
(sleep 10; printf 'export const ADDED_ON_DISK = 42;\n' >> "$OUT/proj-ts/src/geometry/vector.ts") &
run proj-ts live.txt
run proj-big perf.txt
run proj-ts qa-cross.txt
run proj-ts free.txt
echo "screenshots: $OUT/shots"
