# big.py: 600 lines committed, then five changes spread through it.
python3 - <<'PY'
with open("big.py", "w") as f:
    for i in range(0, 600, 10):
        f.write(f"class Handler{i}:\n    def run(self, value, count):\n")
        for k in range(1, 8):
            f.write(f"        value = value * {k} + count  # step {i + k}\n")
        f.write("        return value\n")
PY
git add big.py && git commit -qm big
python3 - <<'PY'
s = open("big.py").read().split("\n")
for n in (4, 150, 300, 450):
    s[n] = s[n] + "  # changed"
s.insert(200, "        extra = 1")
open("big.py", "w").write("\n".join(s))
PY
