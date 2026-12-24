#!/bin/bash
# The bottom tab strip when the panel is very narrow (1000×700, sidebar +
# browser panel + Claude panel open, Terminal active): the tabs that don't
# fit are listed under a "…" button with their count. Each is reached by a
# real click on "…" and then on its row. (Opening the Claude panel starts the
# CLI; nothing is sent.)   qa/resources/strip_overflow.sh SCRATCH_DIR
QA="$(cd "$(dirname "$0")" && pwd)"; WT="$(cd "$QA/../.." && pwd)"; BIN="${IDE2:-$WT/target/debug/ide2}"
S="${1:?usage: strip_overflow.sh SCRATCH_DIR}"
REAL="$HOME/Library/Application Support/ide2"
rm -rf "$S/proj" "$S/cfg"; mkdir -p "$S/proj/src" "$S/cfg" "$S/shots" "$S/zdot"
ln -sfn "$REAL/lsp-servers" "$S/cfg/lsp-servers"; ln -sfn "$REAL/node" "$S/cfg/node"; cp "$REAL/shell-path.txt" "$S/cfg/" 2>/dev/null
printf 'export const x: number = 1;\n' > "$S/proj/src/app.ts"
{ printf 'wait 1500\ncmd open:src/app.ts\nwait 2000\ncmd ToggleBrowser\nwait 500\ncmd ToggleChat\nwait 1500\ncmd ToggleTerminal\nwait 2000\nshot %s/shots/closed.png\nzones\n' "$S"
  for i in 0 1 2 3 4; do printf 'clickzone BottomTab(Terminal)\nwait 300\nclickzone BottomTabMore\nwait 400\nshot %s/shots/open%s.png\ndump\nclickzone CtxItem(%s)\nwait 1000\ndump\n' "$S" $i $i; done
  echo quit; } > "$S/script.txt"
(cd "$S/proj" && ZDOTDIR="$S/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1000x700 IDE2_CONFIG_DIR="$S/cfg" IDE2_SCRIPT="$S/script.txt" timeout 100 "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$S/log.txt"
echo "strip zones:"; grep -E "ZONE.*(BottomTab|NewTerminal|KillTerminal|CloseTerminal)" "$S/log.txt"
echo "tab after each step: Terminal, then each tab listed under … reached from it (rows past the list's end print \"no zone\"):"
grep -E "STATE panels|ctx_menu=|SCRIPT !|panicked" "$S/log.txt" | grep -v webview | sed -E 's/STATE panels: .*(tab=[A-Za-z]+).*/\1/; s/STATE popups: .*(ctx_menu=[^ ]+).*/\1/' | tr '\n' ' '; echo
