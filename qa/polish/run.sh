#!/bin/sh
# Run one polish QA script against a fresh copy of project/ (a git repo) and
# an empty config dir. Usage: qa/polish/run.sh SCRIPT.txt OUT_DIR
#   OUT_DIR gets proj/, cfg/, shots/, log.txt; `$OUT` in the script is OUT_DIR.
#   POLISH_SETTINGS='{"…": …}' seeds cfg/settings.json (lsp_auto_install is
#   always off); POLISH_ENV='IDE2_SCROLL_TRACE=1 …' adds environment.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1; OUT=$2
rm -rf "$OUT/cfg" "$OUT/shots" "$OUT/proj" "$OUT/zdot"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
OUT=$(cd "$OUT" && pwd)
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
python3 - "$OUT/cfg/settings.json" "$POLISH_SETTINGS" <<'PY'
import json, sys
s = json.loads(sys.argv[2] or "{}"); s.setdefault("lsp_auto_install", False)
json.dump(s, open(sys.argv[1], "w"))
PY
cp -R "$HERE/project" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && env $POLISH_ENV ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} \
  IDE2_CONFIG_DIR="$OUT/cfg" IDE2_CLAUDE_BIN="$ROOT/qa/claude/stub_claude.py" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_DEBUG_DRYRUN=1 \
  IDE2_SCRIPT="$OUT/script.txt" timeout ${QA_TIMEOUT:-100} "$ROOT/target/debug/ide2" "$OUT/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT (cmd|key|text|click)|STATE (smooth|zen|jump|pdf|lightbulb|words|problems|settings_page)|SCROLLANIM|perf\[|BUF|TOAST|CHECK)|panicked" "$OUT/log.txt" || true
BASE=${SCRIPT%.txt}
[ -f "$BASE.after.sh" ] && OUT="$OUT" sh "$BASE.after.sh"
exit 0
