#!/bin/sh
# Run one terminal QA script against a fresh copy of the test project.
# Usage: qa/terminal/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default $TMPDIR/ide2-terminal-qa) gets the project copy (proj/),
#   the config dir (cfg/), an empty ZDOTDIR (zdot/, so commands typed in the
#   test never reach your shell history), screenshots (shots/) and the log.
# Scripts refer to $OUT and $PROJ; they are substituted before the run.
# Extra environment for the app: QA_ENV="NAME=value …".
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-${TMPDIR:-/tmp}/ide2-terminal-qa}
mkdir -p "$OUT/cfg" "$OUT/shots"
rm -rf "$OUT/zdot" && mkdir -p "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
# QA_SETTINGS: settings.json for the run (else the defaults).
rm -f "$OUT/cfg/settings.json"
[ -n "$QA_SETTINGS" ] && printf '%s' "$QA_SETTINGS" > "$OUT/cfg/settings.json"
rm -rf "$OUT/proj"
cp -R "${TERM_PROJECT:-$HERE/project}" "$OUT/proj"
PROJ=$(cd "$OUT/proj" && pwd -P)
(cd "$PROJ" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
# QA_SETUP: a command run in the project first (`python3 -m venv .venv`).
[ -n "$QA_SETUP" ] && (cd "$PROJ" && sh -c "$QA_SETUP")
sed -e "s#\$OUT#$OUT#g" -e "s#\$PROJ#$PROJ#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$PROJ" && env $QA_ENV ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} \
  IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (termlink|termfind|editor|external|panels|browser|tabs|palette|toast|cli)|TERM|TERMLINK|BUF)|panicked|ERROR" "$OUT/log.txt" || true
