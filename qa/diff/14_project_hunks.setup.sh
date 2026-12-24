# Three modules: a.py two unstaged changes; b.py one staged change and one
# unstaged; c.py one unstaged change (and open with an unsaved edit later).
mkdir -p pkg
python3 - <<'PY'
for name in ("a", "b", "c"):
    lines = [f"def {name}{i}(x):\n    return x + {i}\n\n" for i in range(12)]
    open(f"pkg/{name}.py", "w").write("".join(lines))
PY
git add pkg && git commit -qm "pkg"
sed -i '' 's/return x + 1$/return x + 100/; s/return x + 9$/return x + 900/' pkg/a.py
sed -i '' 's/return x + 2$/return x + 200/' pkg/b.py
git add pkg/b.py
sed -i '' 's/return x + 8$/return x + 800/' pkg/b.py
sed -i '' 's/return x + 5$/return x + 500/' pkg/c.py
