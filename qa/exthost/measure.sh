#!/bin/sh
# Each target extension alone in the real host (no editor): does it
# activate, what its language features answer, memory of the host and of
# the server it started (footprint), and CPU while idle for 10 s.
#   qa/exthost/measure.sh OUT_DIR      (EXTS, ESLINT_NODE_MODULES as in run.sh)
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:?out dir}
EXTS=${EXTS:-$OUT/../exts}
mkdir -p "$OUT"
rm -rf "$OUT/proj"
cp -R "$HERE/project" "$OUT/proj"
[ -n "$ESLINT_NODE_MODULES" ] && ln -sfn "$ESLINT_NODE_MODULES" "$OUT/proj/node_modules"
PROJ=$(cd "$OUT/proj" && pwd -P)
export IDE2_NODE="${IDE2_NODE:-$HOME/Library/Application Support/ide2/node/bin/node}"
one() {
  id=$1; file=$2; shift 2
  dir=$(ls -d "$EXTS/$id"-[0-9]* 2>/dev/null | head -1)
  [ -z "$dir" ] && { echo "== $id: not downloaded"; return; }
  echo "== $id ($file)"
  rm -rf "$OUT/storage"
  timeout 90 python3 "$HERE/hostdrive.py" --ext "$dir" --root "$PROJ" --storage "$OUT/storage" --open "$file" --wait 10 --idle 10 --log "$OUT/$id.log" "$@" 2>&1 | grep -E "^(EXT|DIAG|ANSWER|MEM|IDLE|REGISTERED|LEFTOVER|HOST)" | cut -c1-220
}
one dbaeumer.vscode-eslint src/lint.js --ask codeAction:2
one esbenp.prettier-vscode src/ugly.js --ask formatting
one bradlc.vscode-tailwindcss index.html --ask hover:4:20 --ask completion:4:49
one formulahendry.auto-rename-tag index.html --change 5:6:a
one streetsidesoftware.code-spell-checker notes.md
one Vue.volar src/Hello.vue
