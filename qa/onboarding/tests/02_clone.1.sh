# Two local repositories to clone.
for n in storefront second; do
  mkdir -p "$OUT/src/$n"; (cd "$OUT/src/$n" && git init -q && printf '# %s\n\nHello.\n' "$n" > README.md && printf 'print("hi")\n' > main.py && git add -A && git commit -qm "First")
  rm -rf "$OUT/$n.git"; git clone -q --bare "$OUT/src/$n" "$OUT/$n.git"
done
rm -rf "$OUT/code"
