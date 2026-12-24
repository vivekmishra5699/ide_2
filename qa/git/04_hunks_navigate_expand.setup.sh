# Three uncommitted changes in app.py: a line added after line 1, line 14
# modified, and restock() (lines 37-40) deleted.
python3 - <<'P'
lines = open("app.py").read().split("\n")
lines[13] = "        return round(self.price * self.qty, 2)"
del lines[36:40]
lines.insert(1, "# Inventory helpers.")
open("app.py", "w").write("\n".join(lines))
P
