# lib/shapes.ts: `area` reformatted (one parameter per line, no spaces
# around `*`), `distance` and `area` swapped, `total` renamed to `sum`.
# app.py: `report`'s append call rewrapped, `cheapest` and `most_valuable`
# swapped, `grand` renamed to `grand_total`.
python3 - <<'PY'
t = open("lib/shapes.ts").read()
dist = t[t.index("export function distance"):t.index("export function area")]
area = t[t.index("export function area"):t.index("export class Circle")]
area2 = "export function area(\n  width: number,\n  height: number,\n): number {\n  return width*height;\n}\n\n"
t = t.replace(dist + area, area2 + dist)
t = t.replace("let total = 0;", "let sum = 0;").replace("total += distance", "sum += distance").replace("return total;", "return sum;")
open("lib/shapes.ts", "w").write(t)
s = open("app.py").read()
ch = s[s.index("def cheapest"):s.index("def most_valuable")]
mv = s[s.index("def most_valuable"):s.index("def report")]
s = s.replace(ch + mv, mv + ch)
s = s.replace('        lines.append(f"{it.name:<12} {it.qty:>4} x {it.price:>8.2f} = {it.total():>9.2f}")\n',
              '        lines.append(\n            f"{it.name:<12} {it.qty:>4} x {it.price:>8.2f} = {it.total():>9.2f}"\n        )\n')
s = s.replace("grand = sum(", "grand_total = sum(").replace("{grand:>9.2f}", "{grand_total:>9.2f}")
open("app.py", "w").write(s)
PY
