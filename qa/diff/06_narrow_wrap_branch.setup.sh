# A long line changed (soft wrap), the work-tree change of 01, and a
# branch `feature` with one more commit (Compare with Branch… from main).
sh "$(dirname "$0")/01_side_by_side.setup.sh" 2>/dev/null || true
python3 - <<'PY'
p = "app.py"
s = open(p).read()
s = s.replace('        lines.append(f"{it.name:<12} {it.qty:>4} x {it.price:>8.2f} = {it.total():>9.2f}")\n',
              '        lines.append(f"{it.name:<12} {it.qty:>4} x {it.price:>8.2f} = {it.total():>9.2f}  (a very long trailing comment that makes this line wrap on both sides of the diff)")\n')
open(p, "w").write(s)
PY
git stash -q
git checkout -qb feature
printf -- '- Feature branch note.\n' >> notes.md
git commit -qam "Feature note"
git checkout -q main
git stash pop -q
