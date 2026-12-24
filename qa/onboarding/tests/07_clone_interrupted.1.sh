# Two local repositories to clone.
for n in storefront second; do
  mkdir -p "$OUT/src/$n"; (cd "$OUT/src/$n" && git init -q && printf '# %s\n\nHello.\n' "$n" > README.md && printf 'print("hi")\n' > main.py && git add -A && git commit -qm "First")
  rm -rf "$OUT/$n.git"; git clone -q --bare "$OUT/src/$n" "$OUT/$n.git"
done
rm -rf "$OUT/code"
mkdir -p "$OUT/served"; mv "$OUT/storefront.git" "$OUT/served/"; (cd "$OUT/served/storefront.git" && git update-server-info)
python3 "$HERE/slow_git.py" "$OUT/served" "$OUT/port" > /dev/null 2>&1 &
for i in 1 2 3 4 5 6 7 8 9 10; do [ -s "$OUT/port" ] && break; sleep 0.3; done
PORT=$(cat "$OUT/port")
