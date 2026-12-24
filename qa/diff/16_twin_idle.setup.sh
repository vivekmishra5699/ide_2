# A 14,000-line Python file, committed.
python3 - <<'PY'
out = []
for i in range(3500):
    out += [f"def f{i}(x):", f"    y = x * {i} + 1", f"    return y - {i % 7}", ""]
open("big14k.py", "w").write("\n".join(out) + "\n")
PY
git add -A && git commit -qm big
