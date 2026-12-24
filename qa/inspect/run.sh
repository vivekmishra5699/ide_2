#!/bin/bash
# Inspect to Source QA: drives the real app (IDE2_BACKGROUND) and checks its STATE / IDETOOL output.
#   qa/inspect/run.sh static        Live Preview of a plain HTML + CSS + JS page (no network)
#   qa/inspect/run.sh vite          Vite + React 19 dev server (creates the project; network)
#   qa/inspect/run.sh bun           Bun + React 19 + Tailwind v4 dev server (creates the project; network)
#   qa/inspect/run.sh all
# OUT=/some/dir keeps logs, screenshots and the projects there (default: a temp dir).
# VITE_PROJECT=/dir or BUN_PROJECT=/dir reuse an already created project (its src/App.tsx is replaced
# for the run and put back afterwards). Dev servers are started in the background and stopped by PID.
set -u
Q="$(cd "$(dirname "$0")" && pwd)"
WT="$(cd "$Q/../.." && pwd)"
BIN="$WT/target/debug/ide2"
OUT="${OUT:-$(mktemp -d /tmp/ide2-inspect.XXXXXX)}"
mkdir -p "$OUT/shots" "$OUT/cfg"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"; ln -sfn "$REAL/node" "$OUT/cfg/node"; cp "$REAL/shell-path.txt" "$OUT/cfg/" 2>/dev/null
FAIL=0
run_ide() { # project script-template url [foreign-url]
  rm -f "$OUT/cfg/sessions.json" "$OUT/cfg/chat-threads.json"
  sed -e "s|@SHOTS@|$OUT/shots|g" -e "s|@URL@|$3|g" -e "s|@FOREIGN@|${4:-}|g" "$2" > "$OUT/script.txt"
  (cd "$1" && IDE2_LOG=debug IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
    timeout ${QA_TIMEOUT:-120} "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/$(basename "$2" .txt).log"
}
# The STATE lines printed by the N-th `dump` step of a log.
dump() { awk -v n="$2" '/^SCRIPT dump/{k++; on=(k==n); next} /^SCRIPT /{on=0} on && /^STATE/' "$1"; }
has() { if dump "$1" "$2" | grep -qF -- "$3"; then echo "  ok   dump $2: $3"; else echo "  FAIL dump $2: missing $3"; FAIL=1; fi; }
hasnt() { if dump "$1" "$2" | grep -qF -- "$3"; then echo "  FAIL dump $2: unexpected $3"; FAIL=1; else echo "  ok   dump $2: no $3"; fi; }
# Anywhere in the log (IDETOOL answers, page-script results, what is sent to Claude).
logs() { if grep -qF -- "$2" "$1"; then echo "  ok   log: $2"; else echo "  FAIL log: missing $2"; FAIL=1; fi; }
nologs() { if grep -qF -- "$2" "$1"; then echo "  FAIL log: unexpected $2"; FAIL=1; else echo "  ok   log: no $2"; fi; }
port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
wait_url() { for _ in $(seq 1 60); do curl -s -o /dev/null "$1" && return 0; sleep 0.5; done; return 1; }

do_static() {
  P="$OUT/static"; rm -rf "$P"; cp -R "$Q/static" "$P"
  # A page that is not in the workspace (a "third-party" site).
  F="$OUT/foreign"; mkdir -p "$F"; echo '<p id="x">not from this workspace</p>' > "$F/index.html"
  FP=$(port); (cd "$F" && python3 -m http.server "$FP" --bind 127.0.0.1 > "$OUT/foreign.log" 2>&1 &)
  wait_url "http://127.0.0.1:$FP/" || { echo "foreign server did not start"; return; }
  FSRV=$(lsof -ti tcp:$FP -sTCP:LISTEN | head -1)
  run_ide "$P" "$Q/static.txt" "" "http://127.0.0.1:$FP/"; L="$OUT/static.log"
  kill $FSRV 2>/dev/null
  echo "static page via Live Preview ($L)"
  has $L 1 'STATE inspect: on=true tab=Element'
  logs $L '"on\":true,\"overlay\":true'
  logs $L 'label\":\"td.price.sale  '
  has $L 2 'source=index.html:22-22 how="HTML"'
  has $L 2 'STATE inspect-editor: index.html 22:26-22:49 "<td class=\"price sale\">"'
  has $L 2 'STATE inspect-crumb: 5 tbody → index.html:20'
  has $L 2 'STATE inspect-rule: 0 .price.sale [style.css] → style.css:32'
  has $L 2 'STATE inspect-rule: 2 .prices td, .prices th [style.css] → style.css:21'
  has $L 3 'STATE inspect-rule: 0 .note [<style>] → index.html:8'
  has $L 3 'source=index.html:14-14'
  has $L 4 'source=index.html:29-29'
  has $L 5 'how="HTML (nearest ancestor)"'
  has $L 5 'a script made it'
  has $L 6 'pick=<button#go.btn>'
  logs $L 'clicked button (default prevented)'
  logs $L 'IDETOOL 1 | counter=0'
  has $L 7 'STATE inspect-editor: index.html 25:5-25:27 "<section class=\"card\">"'
  has $L 8 'STATE inspect-editor: style.css 40:1-40:5 ".btn"'
  has $L 9 'pick=<fancy-card#fancy>'
  has $L 9 'source=index.html:34-34'
  has $L 9 'its host'
  has $L 10 'pick=<iframe#frame>'
  has $L 10 "a frame's page can't be looked into"
  logs $L 'IDETOOL 2 | Price list'
  nologs $L 'IDETOOL 2 | Inspecting'
  # Scrolled page: the box is where the element is in the viewport.
  if python3 - "$L" <<'PY'
import json, re, sys
log = open(sys.argv[1]).read()
m = re.search(r"IDETOOL 3 \| scrolled (\d+) rect top ([\d.]+)", log)
after = log[m.end():] if m else ""
o = re.search(r'STATE inspect-overlay: (".*")', after)
box = json.loads(json.loads(o.group(1)))["box"] if o else None
sys.exit(0 if m and int(m.group(1)) > 0 and box and abs(box[1] - float(m.group(2))) < 1 else 1)
PY
  then echo "  ok   scrolled page: the highlight is on the element"; else echo "  FAIL scrolled page highlight"; FAIL=1; fi
  has $L 11 'chips=1'
  has $L 11 'STATE inspect-chip: "td.price.sale · index.html:22" png='
  has $L 12 'STATE inspect: on=false'
  logs $L '"on\":false,\"overlay\":false'
  logs $L 'IDETOOL 4 | counter=1'
  has $L 13 'reveal="html <li> path 6"'
  has $L 14 'source=index.html:30-30'
  has $L 15 "the page isn't a file of this workspace"
  has $L 16 'pick=-'
  # Real AppKit mouse events handed to the page view (the pointer stays put).
  logs $L 'STATE inspect-native: click at'
  has $L 17 'pick=<button#go.btn>'
  logs $L 'IDETOOL 5 | native counter=0'
  has $L 18 'pick=<td.price>'
  has $L 18 'chips=1'
  logs $L 'IDETOOL 6 | native counter=1'
  # Built CSS in the workspace, through its source map to the Sass source.
  has $L 19 'source=index.html:38-38'   # (a line was added above it earlier in the run)
  has $L 19 'STATE inspect-rule: 0 .badge.big [theme.css] → src/theme.scss:8'
  has $L 19 'STATE inspect-rule: 1 .badge [theme.css] → src/theme.scss:2'
  has $L 20 'STATE inspect-editor: src/theme.scss 8:3-8:10 "&.big {"'
}

do_vite() {
  P="${VITE_PROJECT:-$OUT/viteapp}"
  if [ ! -d "$P/node_modules" ]; then
    (cd "$(dirname "$P")" && npm create vite@latest "$(basename "$P")" -- --template react-ts --no-interactive >/dev/null 2>&1 && cd "$P" && npm install >/dev/null 2>&1) || { echo "vite project setup failed"; FAIL=1; return; }
  fi
  cp "$P/src/App.tsx" "$OUT/App.tsx.orig"; cp "$P/src/App.css" "$OUT/App.css.orig" 2>/dev/null
  cp "$Q/vite/App.tsx" "$P/src/App.tsx"; cp "$Q/vite/App.css" "$P/src/App.css"
  PORT=${VITE_PORT:-$(port)}; (cd "$P" && npx vite --port $PORT --strictPort > "$OUT/vite-server.log" 2>&1 &)
  wait_url "http://localhost:$PORT/" || { echo "dev server did not start"; FAIL=1; return; }
  SRV=$(lsof -ti tcp:$PORT -sTCP:LISTEN | head -1)
  run_ide "$P" "$Q/vite.txt" "http://localhost:$PORT/"; L="$OUT/vite.log"
  kill $SRV 2>/dev/null; cp "$OUT/App.tsx.orig" "$P/src/App.tsx"; [ -f "$OUT/App.css.orig" ] && cp "$OUT/App.css.orig" "$P/src/App.css"
  echo "Vite + React dev server ($L)"
  has $L 1 'source=src/App.tsx:12-12'
  has $L 1 'crumbs=[App › TodoList › TodoItem › li.todo.done]'
  has $L 1 'STATE inspect-editor: src/App.tsx 12:5-12:72 "<li className={todo.done ? '"'"'todo done'"'"' : '"'"'todo'"'"'} data-id={todo.id}>"'
  has $L 2 'source=src/App.tsx:13-13 how="JSX"'
  has $L 3 'source=src/App.tsx:7-7'
  has $L 3 'the only <b> in Badge'
  has $L 4 'source=src/App.tsx:30-30'
  has $L 5 'source=src/App.tsx:20-20'
  has $L 6 'source=src/App.tsx:49-49 how="JSX"'
  has $L 6 '.counter [src/App.css] → src/App.css:40'
  has $L 7 'STATE inspect-editor: src/App.tsx 18:10-18:18 "TodoList"'
  has $L 8 'STATE inspect-editor: src/App.css 30:1-30:11 ".todo.done"'
  logs $L 'IDETOOL 1 | button says clicked 0'
  has $L 9 'chips=1'
  has $L 9 'STATE inspect-chip: "li.todo.done · App.tsx:12" png='
  logs $L 'Written at: src/App.tsx:12:5'
  logs $L 'Component chain (outermost first): App › TodoList › TodoItem › li.todo.done'
  logs $L '<li class="todo done" data-id="1"><span class="mark">'
  logs $L 'A screenshot of the page cropped to this element is attached.'
  has $L 10 'chips=0'
  has $L 11 'chips=1'
  logs $L 'IDETOOL 2 | Written at: src/App.tsx:7:10'
  logs $L 'IDETOOL 3 | <li.todo> “· Test it on Bun” (one of 3 matches)'
  logs $L 'IDETOOL 4 | No element matches #nope'
  has $L 12 'STATE inspect: on=false'
  logs $L 'IDETOOL 5 | button says clicked 1'
  has $L 13 'reveal="flashed 3 <span> of 3"'
  logs $L 'IDETOOL 6 | h1 says MyTodos'
  # The highlight follows the hot-updated text (the h1 got wider).
  if python3 - "$L" <<'PY'
import json, re, sys
log = open(sys.argv[1]).read()
i = log.find("IDETOOL 6 | h1 says MyTodos")
o = re.search(r'STATE inspect-overlay: (".*")', log[i:]) if i >= 0 else None
v = json.loads(json.loads(o.group(1))) if o else {}
b = v.get("box")
sys.exit(0 if v.get("on") and v.get("hover") == "h1" and b and b[2] > 100 else 1)
PY
  then echo "  ok   hot update: still inspecting, the box follows the new text"; else echo "  FAIL hot update box"; FAIL=1; fi
  has $L 14 'source=src/App.tsx:31-31'
  if grep -F 'STATE inspect-overlay' "$L" | tail -1 | python3 -c 'import sys,json; v=json.loads(json.loads(sys.stdin.read().split(": ",1)[1])); b=v["box"]; sys.exit(0 if b and b[0]+b[2] <= 390 and v["on"] else 1)'; then echo "  ok   phone width: the box is inside the phone-width page"; else echo "  FAIL phone width box"; FAIL=1; fi
}

do_bun() {
  command -v bun >/dev/null || { echo "bun is not installed"; FAIL=1; return; }
  P="${BUN_PROJECT:-$OUT/bunreact}"
  if [ ! -d "$P/node_modules" ]; then (cd "$(dirname "$P")" && bun init --react=tailwind "$(basename "$P")" >/dev/null 2>&1) || { echo "bun init failed"; FAIL=1; return; }; fi
  cp "$P/src/App.tsx" "$OUT/BunApp.tsx.orig"
  cp "$Q/bun/App.tsx" "$P/src/App.tsx"; cp "$Q/bun/card.css" "$P/src/card.css"
  PORT=${BUN_PORT:-$(port)}; (cd "$P" && PORT=$PORT bun --hot src/index.ts > "$OUT/bun-server.log" 2>&1 &)
  wait_url "http://localhost:$PORT/" || { echo "dev server did not start"; FAIL=1; return; }
  SRV=$(lsof -ti tcp:$PORT -sTCP:LISTEN | head -1)
  run_ide "$P" "$Q/bun.txt" "http://localhost:$PORT/"; L="$OUT/bun.log"
  kill $SRV 2>/dev/null; cp "$OUT/BunApp.tsx.orig" "$P/src/App.tsx"
  echo "Bun + React + Tailwind dev server ($L)"
  has $L 1 'source=src/App.tsx:19-19'
  has $L 1 'crumbs=[App › Card › Row › li'
  has $L 1 'utilities=["flex", "items-center", "justify-between", "gap-4", "px-4", "py-2", "border-b", "border-white/10"]'
  has $L 2 'source=src/App.tsx:14-14'
  has $L 2 '→ src/card.css:9'
  has $L 3 'source=src/App.tsx:28-28'
  has $L 3 '→ src/card.css:1'
  has $L 4 'source=src/App.tsx:45-45 how="JSX"'
  has $L 4 '"hover:bg-blue-500"'
  has $L 5 'STATE inspect-editor: src/App.tsx 45:26-45:90 "className=\"mt-4 px-4 py-2 rounded bg-blue-600 hover:bg-blue-500\""'
  has $L 6 'STATE inspect-editor: src/card.css 5:1-5:9 ".card h2"'
  has $L 7 'STATE inspect-editor: src/App.tsx 35:17-35:20 "App"'
  logs $L 'IDETOOL 1 | Written at: src/App.tsx:14:10'
  logs $L 'Utility classes (Tailwind): mt-4 px-4 py-2 rounded bg-blue-600 hover:bg-blue-500'
  logs $L 'IDETOOL 2 | button says Bought 0'
  has $L 8 'reveal="flashed 3 <span> of'
}

# The smallest browser panel (a 1000 px window with the Claude panel open):
# the strip's three tabs stay clear of its fold / clear buttons.
do_narrow() {
  P="$OUT/narrow"; rm -rf "$P"; cp -R "$Q/static" "$P"
  SIZE=1000x700 run_ide "$P" "$Q/narrow.txt" ""; L="$OUT/narrow.log"
  echo "narrow browser panel ($L)"
  if python3 - "$L" <<'PY'
import re, sys
z = {m.group(5): (int(m.group(1)), int(m.group(3))) for m in re.finditer(r"^ZONE +(\d+) +(\d+) +(\d+) +(\d+) +(\S+)$", open(sys.argv[1]).read(), re.M)}
tabs = [z.get(k) for k in ("BrowserTab(Console)", "BrowserTab(Network)", "BrowserTab(Element)")]
clear = z.get("BrowserClear")
sys.exit(0 if all(tabs) and clear and max(x + w for x, w in tabs) <= clear[0] else 1)
PY
  then echo "  ok   the three strip tabs end before the clear button"; else echo "  FAIL strip tabs overlap the clear / fold buttons"; FAIL=1; fi
  # ⌘⇧C typed while the Claude prompt has the keyboard still toggles inspecting.
  if grep -F 'STATE inspect-overlay' "$L" | tail -1 | grep -qF '\"on\":true'; then echo "  ok   ⌘⇧C from the chat input turns inspecting on"; else echo "  FAIL ⌘⇧C from the chat input"; FAIL=1; fi
}

case "${1:-static}" in
static) do_static ;;
narrow) do_narrow ;;
vite) do_vite ;;
bun) do_bun ;;
all) do_static; do_narrow; do_vite; do_bun ;;
*) echo "usage: $0 static|narrow|vite|bun|all"; exit 2 ;;
esac
echo "screenshots: $OUT/shots"
exit $FAIL
