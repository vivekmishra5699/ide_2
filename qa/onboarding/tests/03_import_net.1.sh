# Settings of one's own, with a comment, that the import must keep.
printf '{\n  // mine\n  "lsp_auto_install": false,\n  "font_size": 14\n}\n' > "$CFG/settings.json"
mkdir -p "$OUT/proj"; printf '\nx = 1\n' > "$OUT/proj/app.py"; printf '# Notes\n\nThis sentense is wrong.\n' > "$OUT/proj/README.md"
printf '{"recent": [{"path": "%s/proj", "opened": 1790000000}]}' "$OUT" > "$CFG/workspaces.json"
