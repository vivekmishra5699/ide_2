# app.py: the same four changes as 03 (an import added, a line changed, a
# line added, a function removed); notes.md gets a commit of its own.
python3 - <<'PY'
p = "app.py"
s = open(p).read()
s = s.replace("import json\n", "import json\nimport sys\n")
s = s.replace("        it.price = round(it.price * (1 - pct / 100), 2)\n", "        it.price = round(it.price * (1 - pct / 100.0), 2)\n        it.discounted = True\n")
s = s.replace("def cheapest(items):\n    return min(items, key=lambda it: it.price)\n\n\n", "")
s = s.replace("    print(\"cheapest:\", cheapest(items).name)\n", "")
open(p, "w").write(s)
PY
git stash -q
printf -- '- Returns are free within 30 days.\n' >> notes.md
git commit -qam "Returns note"
git stash pop -q
