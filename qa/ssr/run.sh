#!/bin/sh
# Run one structural-search QA script against a fresh copy of the test
# project (SSR_PROJECT=qa/ssr/project-edge for 08). Usage: qa/ssr/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default /tmp/ide2-ssr-qa) gets the project copy (proj/), the
#   config dir (cfg/), screenshots (shots/) and the log (log.txt).
# Scripts refer to $OUT for paths; it is substituted before the run.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-/tmp/ide2-ssr-qa}
# A fresh config dir each run: hot exit would otherwise bring back the
# last run's unsaved buffers over the fresh project.
rm -rf "$OUT/cfg" "$OUT/shots"
mkdir -p "$OUT/cfg" "$OUT/shots"
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
rm -rf "$OUT/proj"
cp -R "${SSR_PROJECT:-$HERE/project}" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-120} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (ssr|editor|tabs|timeline)|BUF|TOAST)|structural search|panicked|ERROR" "$OUT/log.txt" || true
