# One staged change for the message writer to describe.
python3 - <<'P'
s = open("app.py").read().replace('lines.append(f"total: {sum(i.total() for i in items):.2f}")', 'lines.append(f"total: {round(sum(i.total() for i in items), 2):.2f}")')
open("app.py", "w").write(s)
P
git add app.py
