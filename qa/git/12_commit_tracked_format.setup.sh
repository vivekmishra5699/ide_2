# Format on save with the IDE's own TypeScript server (linked, never
# installed), and a second, badly formatted tracked file.
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
ln -sfn "$REAL/node" "$OUT/cfg/node"
printf '{"lsp_auto_install":false,"theme":"midnight","format_on_save":true}\n' > "$OUT/cfg/settings.json"
printf 'export function two(a,b){return a+b}\n' > src/two.js
git add -A && git commit -qm "Add two"
