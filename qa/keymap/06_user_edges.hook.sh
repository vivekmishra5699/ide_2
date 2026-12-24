# While 06 runs: at 10 s another editor replaces keybindings.json atomically
# (writes a temporary file, renames it over the original), as VS Code and
# vim do; the app must pick the new file up.
sleep 10
cat > "$CFG/.keybindings.json.tmp" <<'X'
[
  { "key": "ctrl+alt+s", "command": "workbench.action.files.save" }
]
X
mv "$CFG/.keybindings.json.tmp" "$CFG/keybindings.json"
echo "replaced atomically at $(date +%T)"
