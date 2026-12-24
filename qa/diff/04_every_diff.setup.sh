# Two more commits (app.py + lib/shapes.ts, then notes.md) and a stash.
python3 - <<'PY'
s = open("app.py").read().replace("def cheapest(items):", "def cheapest_item(items):").replace("cheapest(items).name", "cheapest_item(items).name")
open("app.py", "w").write(s)
t = open("lib/shapes.ts").read().replace("return width * height;", "return Math.abs(width * height);")
open("lib/shapes.ts", "w").write(t)
PY
git commit -qam "Rename cheapest, absolute area"
printf -- '- Shipping is free over 50 euros.\n' >> notes.md
git commit -qam "Shipping note"
sed -i '' 's/"qty": 10/"qty": 12/' items.json
git stash push -q -m "wip items"
