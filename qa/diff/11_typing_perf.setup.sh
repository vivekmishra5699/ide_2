# A 6,000-line module, committed, then changed in a few places.
python3 - <<'PY'
lines = []
for i in range(1500):
    lines += [f"def f{i}(x):", f"    y = x * {i} + 1", f"    return y - {i % 7}", ""]
open("big.py", "w").write("\n".join(lines) + "\n")
PY
git add big.py && git commit -qm "big"
sed -i '' 's/y = x \* 700 + 1/y = x * 700 + 2/; s/y = x \* 3000 + 1/y = x * 3000 + 9/' big.py
