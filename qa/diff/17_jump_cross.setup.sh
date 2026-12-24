# app.py: the four changes of 03 (import added, a line changed, a line
# added, a function removed); wide.txt committed (CJK, a long line).
python3 - <<'PY'
p = "app.py"
s = open(p).read()
s = s.replace("import json\n", "import json\nimport sys\n")
s = s.replace("        it.price = round(it.price * (1 - pct / 100), 2)\n", "        it.price = round(it.price * (1 - pct / 100.0), 2)\n        it.discounted = True\n")
s = s.replace("def cheapest(items):\n    return min(items, key=lambda it: it.price)\n\n\n", "")
s = s.replace("    print(\"cheapest:\", cheapest(items).name)\n", "")
open(p, "w").write(s)
PY
# wide.txt: CJK and a long line, committed, so soft wrap and wide cells
# meet the labels.
python3 - <<'PY'
long = "日本語のテキスト x " * 12
open("wide.txt", "w").write("ascii d line\n" + long + "\n" + "混合 d 文字 d end\n")
PY
git add wide.txt && git commit -qm wide
