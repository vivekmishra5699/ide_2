#!/bin/bash
# Which event a file change is filed under, around terminal commands.
# Commands that write right before they end (`echo > f`, `sleep 0.4; echo >
# f`) must keep their files; a write by another program 1 s after a command
# ended must be "changed outside the editor". With IDE2_LOG=debug the log
# shows how long after the command's end mark each change arrived.
source "$(dirname "$0")/common.sh"
A="$S/attr"; rm -rf "$A"; mkdir -p "$A/proj" "$A/cfg"; echo hi > "$A/proj/a.txt"
(cd "$A/proj" && git init -q && git add -A && git -c user.name=q -c user.email=q@q commit -qm i)
cp "$HOME/Library/Application Support/ide2/shell-path.txt" "$A/cfg/" 2>/dev/null
{ printf 'wait 2500\ncmd ToggleTerminal\nwait 2500\n'
  for i in $(seq 1 6); do printf 'text echo %s > w%s.txt\nkey enter\nwait 1500\n' $i $i; done
  for i in 1 2; do printf 'text sleep 0.4; echo x > s%s.txt\nkey enter\nwait 2000\n' $i; done
  printf 'text (sleep 1; echo z > late.txt) &\nkey enter\nwait 3000\ncmd ToggleTimeline\nwait 300\ndump\nquit\n'; } > "$A/script.txt"
(cd "$A/proj" && env ZDOTDIR="$S/zdot" IDE2_LOG=debug IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$A/cfg" IDE2_SCRIPT="$A/script.txt" timeout 120 "$IDE2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$A/log.txt"
echo "arrival after the end mark:"; grep "timeline: .* changed path" "$A/log.txt" | sed -E 's/^.*Some\(([0-9.]+m?s)\).*attributed Some\(([A-Za-z]+).*/\1 \2/' | tr '\n' ' '; echo
grep -E "STATE timeline ev" "$A/log.txt" | cut -c1-140
