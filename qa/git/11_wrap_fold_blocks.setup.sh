# A long modified line (wraps) and a change inside a foldable function.
python3 - <<'P'
lines = open("app.py").read().split("\n")
lines[13] = "        return self.price * self.qty  # " + "a long trailing comment that keeps going " * 4
lines[19] = "        rows = json.load(f)  # parsed"
open("app.py", "w").write("\n".join(lines))
P
