# 10,000 small files in 100 folders under proj/big (not committed).
for d in $(seq 0 99); do
  mkdir -p "$OUT/proj/big/d$d"
  (cd "$OUT/proj/big/d$d" && for f in $(seq 0 99); do echo "$d $f" > "f$f.txt"; done)
done
