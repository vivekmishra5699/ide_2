#!/bin/bash
# Language-server memory and lifecycle QA (perf-ls track).
#
#   qa/perf-ls/run.sh SCRATCH_DIR [WEB_PROJECT] [NN_script.txt…]
#
# WEB_PROJECT: a Vite + React project on TypeScript 7 with node_modules
# installed and a scripts/work.py (default: the perf pass's proj-web).
# It is copied into SCRATCH_DIR. Each script gets a fresh config folder
# (language servers linked from the real one, never installed); `#cfg NAME`
# names it (scripts sharing one see each other's session) and `#keep`
# keeps what an earlier script left there. Lines starting with `#settings ` give its
# settings.json, `#env ` extra environment. Prints the meter's STATE
# lines, the language-server lines of the log (`resources: starting …`,
# `waking …`, `… asleep`) and the processes under the editor.
set -e
QA="$(cd "$(dirname "$0")" && pwd)"
WT="$(cd "$QA/../.." && pwd)"
BIN="${BIN:-$WT/target/debug/ide2}"
S="${1:?usage: run.sh SCRATCH_DIR [WEB_PROJECT] [script…]}"; shift
WEB="${1:-/private/tmp/claude-501/-Users-vivek-projects-ide-2/f2fb741f-ac14-4985-8fe4-a8f6e04edd79/scratchpad/perf2/proj-web}"
[ $# -gt 0 ] && shift
REAL="$HOME/Library/Application Support/ide2"
mkdir -p "$S/shots" "$S/logs" "$S/zdot"
if [ ! -d "$S/proj-web/node_modules" ]; then rm -rf "$S/proj-web"; cp -R "$WEB" "$S/proj-web"; fi
SCRIPTS=("$@"); [ ${#SCRIPTS[@]} -eq 0 ] && SCRIPTS=($(cd "$QA" && ls [0-9][0-9]_*.txt))
for sc in "${SCRIPTS[@]}"; do
  name="${sc%.txt}"
  CN=$(grep '^#cfg ' "$QA/$sc" | sed 's/^#cfg //'); C="$S/cfg-${CN:-$name}"
  grep -q '^#keep' "$QA/$sc" || rm -rf "$C"
  mkdir -p "$C"
  ln -sfn "$REAL/lsp-servers" "$C/lsp-servers"; ln -sfn "$REAL/node" "$C/node"; cp "$REAL/shell-path.txt" "$C/" 2>/dev/null || true
  echo '{"introSeen":true}' > "$C/resource-meter.json"
  grep '^#settings ' "$QA/$sc" | sed 's/^#settings //' > "$C/settings.json" || true
  [ -s "$C/settings.json" ] || rm -f "$C/settings.json"
  EXTRA=$(grep '^#env ' "$QA/$sc" | sed 's/^#env //' | tr '\n' ' ')
  grep -v '^#' "$QA/$sc" | sed "s#SHOTS#$S/shots#g" > "$S/logs/$name.script"
  echo "=== $name"
  (cd "$S/proj-web" && ZDOTDIR="$S/zdot" IDE2_LOG=info IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$C" IDE2_SCRIPT="$S/logs/$name.script" \
     timeout 180 env $EXTRA "$BIN" . > "$S/logs/$name.log" 2>&1 &
   PID=$!; wait $PID) || true
  sed 's/\x1b\[[0-9;]*m//g' "$S/logs/$name.log" | grep -E "STATE (resources|res-row|lsp|diag|completion|hover|actions|editor:)|resources: (starting|waking|.* asleep|memory|held)|SCRIPT (cmd|key|text|shot)|language server ready|panicked" | sed -E 's/^[0-9T:.Z-]+ +INFO [a-z0-9_:]+: //' | cut -c1-330
done
