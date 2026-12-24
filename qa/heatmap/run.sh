#!/bin/bash
# Run one QA script of the profiler heat map against a fresh copy of
# qa/heatmap/proj.  usage: qa/heatmap/run.sh SCRIPT.txt OUT_DIR [timeout]
# Screenshots land in OUT_DIR; `@OUT@` in the script stands for it.
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${IDE2_BIN:-$HERE/../../target/debug/ide2}"
OUT="$(mkdir -p "$2" && cd "$2" && pwd)"
WORK="$OUT/work"
rm -rf "$WORK/proj"
mkdir -p "$WORK/cfg"
cp -R "$HERE/proj" "$WORK/proj"
python3 "$WORK/proj/make_big.py"
REAL="$HOME/Library/Application Support/ide2"
[ -e "$WORK/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$WORK/cfg/lsp-servers"
[ -e "$WORK/cfg/node" ] || ln -sfn "$REAL/node" "$WORK/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$WORK/cfg/"
rm -f "$WORK/cfg/session.json" "$WORK/cfg/"session*.json 2>/dev/null || true
sed "s|@OUT@|$OUT|g" "$1" > "$WORK/script.txt"
cd "$WORK/proj"
mkdir -p "$WORK/zdot"
ZDOTDIR="$WORK/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE="${IDE2_WINDOW_SIZE:-1400x900}" IDE2_CONFIG_DIR="$WORK/cfg" IDE2_SCRIPT="$WORK/script.txt" \
  timeout "${3:-120}" "$BIN" . 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -E "^(STATE (profile|linenote|editor|tabs|panels|workspace|menu)|SCRIPT|ZONE|TERM|perf\[)|panic|ERROR" || true
