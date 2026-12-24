#!/bin/sh
# Run one extension-host QA script in the real app, with real Open VSX
# extensions installed in a fresh config dir.
#
#   qa/exthost/run.sh SCRIPT.txt OUT_DIR EXT_ID [EXT_ID…]
#
# EXT_ID is `publisher.name` (e.g. dbaeumer.vscode-eslint); its unpacked
# folder `<EXTS>/<EXT_ID>-<version>/` is copied into the config dir
# (EXTS defaults to $OUT_DIR/../exts; fetch.sh fills it). The project is a
# fresh copy of qa/exthost/project; `node_modules` is linked from
# $ESLINT_NODE_MODULES when set (ESLint's server needs the `eslint` package).
# Scripts refer to $OUT and $PROJ; they are substituted before the run.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=$2
shift 2
EXTS=${EXTS:-$OUT/../exts}
rm -rf "$OUT/cfg" "$OUT/shots" "$OUT/proj" "$OUT/host.log"
mkdir -p "$OUT/cfg/extensions/vsx" "$OUT/shots"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
for id in "$@"; do
  src=$(ls -d "$EXTS/$id"-[0-9]* 2>/dev/null | head -1)
  if [ -z "$src" ]; then echo "missing extension $id in $EXTS (run fetch.sh)"; exit 2; fi
  cp -R "$src" "$OUT/cfg/extensions/vsx/"
done
[ -n "$IDE2_TEST_SETTINGS" ] && printf '%s\n' "$IDE2_TEST_SETTINGS" > "$OUT/cfg/settings.json"
[ -n "$EXT_SETTINGS" ] && printf '%s\n' "$EXT_SETTINGS" > "$OUT/cfg/extensions/settings.json"
cp -R "${PROJECT:-$HERE/project}" "$OUT/proj"
[ -n "$ESLINT_NODE_MODULES" ] && ln -sfn "$ESLINT_NODE_MODULES" "$OUT/proj/node_modules"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
PROJ=$(cd "$OUT/proj" && pwd -P)
sed -e "s#\$OUT#$OUT#g" -e "s#\$PROJ#$PROJ#g" "$SCRIPT" > "$OUT/script.txt"
mkdir -p "$OUT/zdot"
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  ZDOTDIR="$OUT/zdot" IDE2_EXTHOST_TRACE=1 IDE2_EXTHOST_LOG="$OUT/host.log" \
  timeout ${QA_TIMEOUT:-110} "$ROOT/target/debug/ide2" "$PROJ" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (host|diag|lsp|editor|hover|exthost)|BUF|TOAST|CHANNEL|MEM)|panicked|ERROR" "$OUT/log.txt" | cut -c1-400 || true
# What was written to disk (format / fix on save).
(cd "$OUT/proj" && git diff --stat -- . ':!node_modules' && git diff -- . ':!node_modules') 2>/dev/null | sed 's/^/DISK /' | cut -c1-300 || true
# Files with CRLF line endings after the run (a CRLF file must stay CRLF).
(cd "$OUT/proj" && grep -rlI "$(printf '\r')" --exclude-dir=.git --exclude-dir=node_modules . 2>/dev/null | sed 's/^/CRLF /') || true
