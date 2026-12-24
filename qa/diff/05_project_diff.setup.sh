# 40 modules committed, then changed: 6 staged (one also changed again
# after staging), the rest unstaged; plus a deleted file and an untracked one.
mkdir -p gen
python3 - <<'PY'
for i in range(1, 41):
    lines = [f'"""Generated module {i}."""', "", "import math", ""]
    for f in range(12):
        lines += [f"def func_{i}_{f}(x, y):", f"    total = x * {f + 1} + y", f"    return math.sqrt(abs(total)) + {i}", ""]
    open(f"gen/mod{i:02}.py", "w").write("\n".join(lines) + "\n")
PY
git add -A && git commit -qm "40 modules"
python3 - <<'PY'
for i in range(1, 41):
    p = f"gen/mod{i:02}.py"
    s = open(p).read()
    s = s.replace("    total = x * 3 + y\n", "    total = x * 3 + y * 2\n")
    s = s.replace(f"def func_{i}_7(x, y):\n", f"def func_{i}_7(x, y, z=0):\n    # z shifts the result\n")
    s = s.replace(f"    return math.sqrt(abs(total)) + {i}\n\ndef func_{i}_11", f"    return math.sqrt(abs(total)) + {i} + z\n\ndef func_{i}_11")
    open(p, "w").write(s)
PY
git add gen/mod01.py gen/mod02.py gen/mod03.py gen/mod04.py gen/mod05.py gen/mod06.py
printf '# changed after staging\n' >> gen/mod01.py
git rm -q notes.md
printf 'brand new\n' > fresh.txt
