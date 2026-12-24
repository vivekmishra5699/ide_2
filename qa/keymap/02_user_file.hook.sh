# Edits keybindings.json from outside the app while 02 runs: a new version
# at 9 s (live reload), a broken one at 17 s (error with line and column,
# the shortcuts in use kept, the file left as the user wrote it).
sleep 9
cat > "$CFG/keybindings.json" <<'X'
[
  { "key": "shift+cmd+k", "command": "editor.action.deleteLines", "when": "editorLangId == markdown" },
  { "key": "cmd+k cmd+d", "command": "editor.action.deleteLines" },
  { "key": "cmd+alt+s", "command": "workbench.action.files.save" }
]
X
echo "wrote v2 at $(date +%T)"
sleep 8
cat > "$CFG/keybindings.json" <<'X'
[
  { "key": "shift+cmd+k" "command": "oops" }
]
X
echo "wrote broken at $(date +%T)"
