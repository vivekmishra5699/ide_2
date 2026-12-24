#!/bin/sh
# Start-up and restore with everything at once (qa2-app): 03_restore_all_a
# sets the session up and quits; 03_restore_all_b launches three times in a
# row on the same config and project. Prints what differs between the three
# restored states (it should be nothing) and against the state before quit.
# Usage: qa/app/restore_all.sh OUT_DIR   (prefix with …/bin/runslot)
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$1
mkdir -p "$OUT/cfg"
rm -rf "$OUT/proj" "$OUT/cfg/settings.json" "$OUT/cfg/sessions.json" "$OUT/cfg/chat-threads.json" "$OUT/cfg/workspaces.json" "$OUT/cfg/backups"
cat > "$OUT/cfg/keybindings.json" <<'X'
[
  { "key": "ctrl+alt+s", "command": "workbench.action.files.save" },
  { "key": "shift+cmd+k", "command": "editor.action.commentLine", "when": "editorLangId == python" }
]
X
# Project settings, an .editorconfig and a package with a second file.
cp -R "$HERE/project" "$OUT/proj.tmp"
mkdir -p "$OUT/proj.tmp/.ide2" "$OUT/proj.tmp/pkg"
echo '{ "tab_width": 2, "rulers": [72] }' > "$OUT/proj.tmp/.ide2/settings.json"
printf 'root = true\n\n[*.txt]\nindent_style = tab\nindent_size = 8\n' > "$OUT/proj.tmp/.editorconfig"
printf 'def greet(n):\n    return "hi " + n\n' > "$OUT/proj.tmp/pkg/util.py"
KEEP=1
mv "$OUT/proj.tmp" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
KEEP_CFG=1 "$HERE/run.sh" "$HERE/03_restore_all_a.txt" "$OUT" > /dev/null
cp "$OUT/log.txt" "$OUT/log_a.txt"
for i in 1 2 3; do
  KEEP_CFG=1 "$HERE/run.sh" "$HERE/03_restore_all_b.txt" "$OUT" > /dev/null
  cp "$OUT/log.txt" "$OUT/log_b$i.txt"
  cp "$OUT/shots/03_after_restart.png" "$OUT/shots/03_after_restart_$i.png" 2>/dev/null || true
done
# The state lines that describe the session (not timings, memory, pids).
keep() { grep -E "^STATE (tabstrip|groups|panes|pane [0-9]|tabs:|dbg bps|keymap-resolve|threads|thread\[|chatx queue|chat:|settings file|text:|qa-file|explorer:|zen|folds|keymap:)" "$1" | grep -v "wakes\|ms\b" | sed 's/generation=[0-9]*//; s/pid=[0-9]*//g'; }
for i in 1 2 3; do keep "$OUT/log_b$i.txt" > "$OUT/state_b$i.txt"; done
echo "--- restored state (run 1):"; cat "$OUT/state_b1.txt" | cut -c1-220
echo "--- run 1 vs run 2:"; diff "$OUT/state_b1.txt" "$OUT/state_b2.txt" && echo same
echo "--- run 2 vs run 3:"; diff "$OUT/state_b2.txt" "$OUT/state_b3.txt" && echo same
echo "--- before quit vs run 1 (expected: the streaming reply is gone, the queue held):"
keep "$OUT/log_a.txt" > "$OUT/state_a.txt"; diff "$OUT/state_a.txt" "$OUT/state_b1.txt" | cut -c1-220 || true
grep -h panicked "$OUT"/log_*.txt || true
