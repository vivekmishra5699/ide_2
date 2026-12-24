#!/bin/sh
# Run one language-intelligence QA script against a fresh copy of a test
# project. Usage: qa/lsp/run.sh SCRIPT.txt [OUT_DIR]
#   LSP_PROJECT=qa/lsp/project-py for the Python scripts (default:
#   project-ts, a small TypeScript project).
#   OUT_DIR (default: a new directory under $TMPDIR) gets the project copy
#   (proj/), the config dir (cfg/), screenshots (shots/) and the log
#   (log.txt). It must not exist yet or be empty: nothing is deleted.
#   LSP_SETTINGS='{"format_on_save": true}' writes cfg/settings.json.
# Scripts refer to $OUT for paths; it is substituted before the run.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-$(mktemp -d "${TMPDIR:-/tmp}/ide2-lsp-qa.XXXXXX")}
mkdir -p "$OUT/cfg" "$OUT/shots"
OUT=$(cd "$OUT" && pwd)
if [ -e "$OUT/proj" ]; then
  echo "run.sh: $OUT/proj exists; give a new OUT_DIR" >&2
  exit 2
fi
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
[ -n "$LSP_SETTINGS" ] && printf '%s\n' "$LSP_SETTINGS" > "$OUT/cfg/settings.json"
# DEBUG_TOOLS (py/ with debugpy, js-debug/): for the scripts that debug.
[ -n "$DEBUG_TOOLS" ] && ln -sfn "$DEBUG_TOOLS" "$OUT/cfg/tools"
cp -R "${LSP_PROJECT:-$HERE/project-ts}" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && IDE2_DEBUG_DRYRUN=1 ZDOTDIR="$OUT/cfg" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-100} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
echo "OUT $OUT"
grep -E "^(SCRIPT|STATE (lsp|lsp_ui|diag|hover|editor|tabs|toast|external|completion)|BUF|DISK)|willRename|completion: not|panicked|ERROR" "$OUT/log.txt" || true
# What the run wrote to disk.
(cd "$OUT/proj" && git status --short && git diff) | sed 's/^/DISK /'
# Files with CRLF line endings after the run (a CRLF file must stay CRLF).
(cd "$OUT/proj" && grep -rlI "$(printf '\r')" --exclude-dir=.git --exclude-dir=node_modules . 2>/dev/null | sed 's/^/CRLF /') || true
