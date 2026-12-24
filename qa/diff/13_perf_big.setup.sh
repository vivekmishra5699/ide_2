# A 14,000-line file; a 6,000- and a 30,000-line file changed in a few
# places; 200 modules changed (the Project Diff).
python3 - <<'PY'
import os
def mod(n, k):
    out = []
    for i in range(n // 4):
        out += [f"def f{i}(x):", f"    y = x * {i} + {k}", f"    return y - {i % 7}", ""]
    return "\n".join(out) + "\n"
open("big14k.py", "w").write(mod(14000, 1))
open("d6k.py", "w").write(mod(6000, 1))
open("d30k.py", "w").write(mod(30000, 1))
os.makedirs("many", exist_ok=True)
for m in range(200):
    open(f"many/m{m:03}.py", "w").write(mod(120, m))
PY
git add -A && git commit -qm "big files"
sed -i '' 's/y = x \* 700 + 1/y = x * 700 + 2/; s/y = x \* 1400 + 1/y = x * 1400 + 9/' d6k.py
sed -i '' 's/y = x \* 700 + 1/y = x * 700 + 2/; s/y = x \* 3700 + 1/y = x * 3700 + 9/; s/y = x \* 7000 + 1/y = x * 7000 + 5/' d30k.py
for f in many/m*.py; do sed -i '' 's/y = x \* 10 + /y = x * 11 + /' "$f"; done
