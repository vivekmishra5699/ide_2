#!/bin/bash
# Live Values QA: drives the real app (IDE2_BACKGROUND) and checks its STATE output.
#   qa/livevalues/run.sh static        Live Preview of a plain HTML + JS page
#   qa/livevalues/run.sh bun           Bun + React 19 dev server (creates the project; network)
#   qa/livevalues/run.sh vite          Vite + React 19 dev server (creates the project; network)
# OUT=/some/dir keeps logs, screenshots and the projects there (default: a temp dir).
# BUN_PROJECT=/dir or VITE_PROJECT=/dir reuse an already created project.
set -u
Q="$(cd "$(dirname "$0")" && pwd)"
WT="$(cd "$Q/../.." && pwd)"
BIN="$WT/target/debug/ide2"
OUT="${OUT:-$(mktemp -d /tmp/ide2-livevalues.XXXXXX)}"
mkdir -p "$OUT/shots" "$OUT/cfg"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"; ln -sfn "$REAL/node" "$OUT/cfg/node"; cp "$REAL/shell-path.txt" "$OUT/cfg/" 2>/dev/null
FAIL=0
run_ide() { # project script-template url
  rm -f "$OUT/cfg/sessions.json" "$OUT/cfg/chat-threads.json"   # no restored tabs or unsaved edits from a previous run
  sed -e "s|@SHOTS@|$OUT/shots|g" -e "s|@URL@|$3|g" "$2" > "$OUT/script.txt"
  (cd "$1" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
    timeout 120 "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/$(basename "$2" .txt).log"
}
# The STATE lines printed by the N-th `dump` step of a log.
dump() { awk -v n="$2" '/^SCRIPT dump/{k++; on=(k==n); next} /^SCRIPT /{on=0} on && /^STATE/' "$1"; }
has() { if dump "$1" "$2" | grep -qF -- "$3"; then echo "  ok   dump $2: $3"; else echo "  FAIL dump $2: missing $3"; FAIL=1; fi; }
# A check that depends on the dev server pushing a hot update to the page,
# which Bun's does not always do for a test window in the background.
soft() { if dump "$1" "$2" | grep -qF -- "$3"; then echo "  ok   dump $2: $3"; else echo "  WARN dump $2: missing $3 (did the dev server push the hot update? see $OUT/bun-server.log)"; fi; }
hasnt() { if dump "$1" "$2" | grep -qF -- "$3"; then echo "  FAIL dump $2: unexpected $3"; FAIL=1; else echo "  ok   dump $2: no $3"; fi; }
port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
wait_url() { for _ in $(seq 1 60); do curl -s -o /dev/null "$1" && return 0; sleep 0.5; done; return 1; }

case "${1:-static}" in
static)
  P="$OUT/static"; rm -rf "$P"; cp -R "$Q/static" "$P"
  run_ide "$P" "$Q/static.txt" ""; L="$OUT/static.log"
  echo "static page via Live Preview ($L)"
  has $L 1 'app.js:2 [LiveValues/info] ▸ {id: 7, name: "Ada", tags: ["admin", "dev"]}'
  has $L 1 'app.js:4 [LiveValues/info] ▸ tick 11  ×12'
  has $L 1 'app.js:6 [LiveValues/warn] ▸ low disk {free: 12}'
  has $L 1 'app.js:8 [LiveValues/info] → 200'
  has $L 1 'app.js:9 [LiveValues/error] → 404'
  has $L 1 'app.js:11 [LiveValues/error] ✕ Uncaught TypeError: explode() failed'
  has $L 1 'app.js:14 [LiveValues/error] ✕ Unhandled rejection: Error: nobody caught me'
  has $L 1 'app.js:18 [LiveValues/error] → failed'
  has $L 1 'index.html:8 [LiveValues/info] ▸ inline script 42'
  has $L 2 'browser_tab=Network'
  has $L 2 'missing.json"'
  has $L 3 'app.js:3 [LiveValues/info] ▸ {id: 7'
  has $L 3 'app.js:5 [LiveValues/info] ▸ tick 11  ×12'
  hasnt $L 4 'app.js:3 [LiveValues'
  has $L 5 'on=false'
  has $L 5 'notes=0'
  has $L 6 'app.js:5 [LiveValues/info] ▸ tick 11  ×12'
  hasnt $L 6 'app.js:3 [LiveValues'
  hasnt $L 7 'index.html:1 [LiveValues'
  has $L 7 '"from the console input 1"'
  # Code an editor tool runs in the page (Claude's browser_eval) reports
  # the page's URL at line 1: no note on <!doctype html>.
  hasnt $L 8 'index.html:1 [LiveValues'
  hasnt $L 8 '▸ from an editor tool'
  has $L 9 'notes=0'
  has $L 10 'app.js:17 [LiveValues/info] ▸ clicked at'   # line 16 on disk; a line was added above it
  if grep -q 'STATE menu.*Toggle Live Values' "$L"; then echo "  ok   Run menu has Toggle Live Values"; else echo "  FAIL Run menu lacks Toggle Live Values"; FAIL=1; fi
  ;;
bun)
  command -v bun >/dev/null || { echo "bun is not installed"; exit 2; }
  P="${BUN_PROJECT:-$OUT/bunreact}"
  if [ ! -d "$P/node_modules" ]; then (cd "$(dirname "$P")" && bun init --react=tailwind "$(basename "$P")" >/dev/null 2>&1) || { echo "bun init failed"; exit 2; }; fi
  cp "$Q/bun/App.tsx" "$P/src/App.tsx"
  # Started detached: as a plain background child of this shell, Bun's
  # dev server rebuilds on save but its hot updates never reach the page.
  PORT=${BUN_PORT:-$(port)}; (cd "$P" && PORT=$PORT bun --hot src/index.ts > "$OUT/bun-server.log" 2>&1 &)
  wait_url "http://localhost:$PORT/" || { echo "dev server did not start"; exit 2; }
  SRV=$(lsof -ti tcp:$PORT -sTCP:LISTEN | head -1)   # stopped by its PID only
  run_ide "$P" "$Q/bun.txt" "http://localhost:$PORT/"; L="$OUT/bun.log"
  kill $SRV 2>/dev/null; cp "$Q/bun/App.tsx" "$P/src/App.tsx"
  echo "Bun + React dev server ($L)"
  has $L 1 'src/App.tsx:5 [LiveValues/warn] rendered'
  has $L 1 'src/App.tsx:12 [LiveValues/info] ▸ counter {n: '
  has $L 1 'src/App.tsx:16 [LiveValues/accent] rendered '
  has $L 1 'src/App.tsx:20 [LiveValues/accent] rendered '
  has $L 1 'src/App.tsx:23 [LiveValues/info] → 200'
  has $L 1 'src/App.tsx:26 [LiveValues/info] ▸ api says {message: "Hello, world!", method: "GET"}'
  has $L 1 'src/APITester.tsx:3 [LiveValues/accent] rendered'
  soft $L 2 'src/App.tsx:12 [LiveValues/info] ▸ hmr test 80'
  has $L 2 'src/App.tsx:13 [LiveValues/info] ▸ counter {n: '
  has $L 2 'src/App.tsx:24 [LiveValues/info] → 200'
  has $L 2 'src/App.tsx:21 [LiveValues/accent] rendered'
  ;;
vite)
  P="${VITE_PROJECT:-$OUT/viteapp}"
  if [ ! -d "$P/node_modules" ]; then
    (cd "$(dirname "$P")" && npm create vite@latest "$(basename "$P")" -- --template react-ts --no-interactive >/dev/null 2>&1 && cd "$P" && npm install >/dev/null 2>&1) || { echo "vite project setup failed"; exit 2; }
  fi
  cp "$Q/vite/App.tsx" "$P/src/App.tsx"; cp "$Q/vite/todos.json" "$P/public/todos.json"
  PORT=${VITE_PORT:-$(port)}; (cd "$P" && npx vite --port $PORT --strictPort > "$OUT/vite-server.log" 2>&1 &)
  wait_url "http://localhost:$PORT/" || { echo "dev server did not start"; exit 2; }
  SRV=$(lsof -ti tcp:$PORT -sTCP:LISTEN | head -1)
  run_ide "$P" "$Q/vite.txt" "http://localhost:$PORT/"; L="$OUT/vite.log"
  kill $SRV 2>/dev/null; cp "$Q/vite/App.tsx" "$P/src/App.tsx"
  echo "Vite + React dev server ($L)"
  has $L 1 'src/App.tsx:6 [LiveValues/accent] rendered'
  has $L 1 'src/App.tsx:7 [LiveValues/muted] ▸ item 2'
  has $L 1 'src/App.tsx:11 [LiveValues/warn] rendered'
  has $L 1 'src/App.tsx:18 [LiveValues/warn] ▸ ticker reached 20'
  has $L 1 'src/App.tsx:22 [LiveValues/accent] rendered'
  has $L 1 'src/App.tsx:25 [LiveValues/info] → 200'
  has $L 1 'src/App.tsx:28 [LiveValues/info] ▸ todos [{id: 1'
  # `() => console.log(…)`: WebKit drops the arrow's frame (a tail call);
  # placed by its text. Two identical candidates: no note rather than a guess.
  has $L 1 'src/App.tsx:42 [LiveValues/info] ▸ clicked one'
  has $L 1 'livesite: src/App.tsx:42 ×1 from (matched by text)'
  has $L 1 'src/App.tsx:43 [LiveValues/info] ▸ clicked two'
  hasnt $L 1 '▸ same'
  hasnt $L 1 '▸ [vite]'
  has $L 2 'src/App.tsx:7 [LiveValues/info] ▸ rendering item'
  has $L 2 'src/App.tsx:8 [LiveValues/muted] ▸ item 2'
  has $L 2 'src/App.tsx:12 [LiveValues/warn] rendered'
  ;;
*) echo "usage: $0 static|bun|vite"; exit 2 ;;
esac
echo "screenshots: $OUT/shots"
exit $FAIL
