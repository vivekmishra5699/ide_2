#!/bin/bash
# First definition lookup after a language server wakes (or starts): the
# TypeScript server answers from the file alone until its project has
# loaded — the import line. The app asks again (300 ms, 700 ms, 1.5 s, 3 s)
# while the user stays put. Runs the Code Canvas fixture N times (default 5)
# with TypeScript put to sleep first, and N times without (no added delay):
#   F12 on `perimeter` in src/index.ts        → must land in shapes.ts:38
#   canvas ⌘-click on `area` (index.ts:11:29)  → card for shapes.ts:17
# Then (once) the editor's context menu with the server asleep, by real right-
# click + click on its rows (`context_menu_asleep.txt`, 1400×900): Go to
# Definition, Find All References, Rename Symbol, Format Document, Code
# Actions → "Move to a new file" applied (the imports must come out whole).
#   qa/resources/lookup_after_wake.sh SCRATCH_DIR [N]
QA="$(cd "$(dirname "$0")" && pwd)"; WT="$(cd "$QA/../.." && pwd)"; BIN="${IDE2:-$WT/target/debug/ide2}"
S="${1:?usage: lookup_after_wake.sh SCRATCH_DIR [N]}"; N="${2:-5}"
REAL="$HOME/Library/Application Support/ide2"
rm -rf "$S/proj" "$S/cfg"; mkdir -p "$S/cfg" "$S/logs"
cp -R "$WT/qa/canvas/fixtures/ts" "$S/proj"
(cd "$S/proj" && git init -q . && git add -A && git -c user.name=qa -c user.email=qa@qa commit -qm init)
ln -sfn "$REAL/lsp-servers" "$S/cfg/lsp-servers"; ln -sfn "$REAL/node" "$S/cfg/node"; cp "$REAL/shell-path.txt" "$S/cfg/" 2>/dev/null
echo '{"introSeen":true}' > "$S/cfg/resource-meter.json"
script() { # $1 = sleep|awake
  local zz="" wait_f12=9000 wait_card=9000
  if [ "$1" = sleep ]; then zz="cmd res:sleep:typescript"; else wait_f12=1500; wait_card=1500; fi
  printf 'wait 1500\ncmd open:src/index.ts\nwait 7000\n%s\nwait 1500\ncmd goto:12:31\nkey f12\nwait %s\ndump\ncmd open:src/index.ts\n%s\nwait 1500\nkey cmd+alt+m\nwait 1500\ncmd canvas:focus:src/index.ts\nwait 800\ncmd canvas:cmdclick:src/index.ts:11:29\nwait %s\ncmd canvas:cards\nquit\n' "$zz" "$wait_f12" "$zz" "$wait_card"
}
for mode in sleep awake; do
  script $mode > "$S/$mode.txt"
  for i in $(seq 1 "$N"); do
    rm -rf "$S"/cfg/sessions.json "$S"/cfg/chat-threads.json "$S"/cfg/workspaces.json "$S"/cfg/backups
    (cd "$S/proj" && IDE2_LOG=info IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$S/cfg" IDE2_SCRIPT="$S/$mode.txt" timeout 120 "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$S/logs/$mode-$i.log"
    f12=$(grep "STATE editor" "$S/logs/$mode-$i.log" | head -1 | sed -E 's/.*path=[^ ]*\/proj\/([^ ]*) .*cursor=([0-9:]*).*/\1:\2/')
    card=$(grep "STATE canvas-card" "$S/logs/$mode-$i.log" | head -1 | sed -E 's/.*#1 ([^ ]*) .*/\1/')
    retries=$(grep -c "answered weakly" "$S/logs/$mode-$i.log")
    echo "$mode run $i: F12 → $f12   canvas card → $card   weak answers retried: $retries $(grep -c panicked "$S/logs/$mode-$i.log" | sed 's/^0$//;s/^[1-9].*/PANIC/')"
  done
done

rm -rf "$S"/cfg/sessions.json "$S"/cfg/chat-threads.json "$S"/cfg/workspaces.json "$S"/cfg/backups; rm -rf "$S/proj-ctx"; cp -R "$WT/qa/canvas/fixtures/ts" "$S/proj-ctx"
(cd "$S/proj-ctx" && git init -q . && git add -A && git -c user.name=qa -c user.email=qa@qa commit -qm init)
(cd "$S/proj-ctx" && IDE2_LOG=info IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$S/cfg" IDE2_SCRIPT="$QA/context_menu_asleep.txt" timeout 120 "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$S/logs/context-menu.log"
echo "=== context menu, server asleep each time (expect: a wake per action; definition in format.ts; Search sidebar; rename box then perim2; indent re-formatted; Move to a new file with intact imports)"
grep -E "waking|definition lookup|STATE editor|STATE popups|STATE actions|^BUF|SCRIPT !|panicked" "$S/logs/context-menu.log" | sed -E 's/^[0-9T:.-]+Z +INFO [a-z0-9_:]+: //; s/path=[^ ]*\/proj-ctx\//path=/' | cut -c1-150
