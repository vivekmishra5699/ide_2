# What 12 wrote: every line still ends in 0d0a (mixed.txt: as it was).
P="$OUT/proj/crlf"
for f in rep.txt mixed.txt use.ts fmt.ts tl.txt; do
  printf 'CHECK %s: ' "$f"; od -c "$P/$f" | sed 's/^[0-7]* *//' | tr -s ' ' | tr '\n' ' '; echo
done
printf 'CHECK staged (expect 1 1: only the first change): '; git -C "$OUT/proj" diff --cached --numstat | tr '\t' ' '
printf 'CHECK index stage.txt: '; git -C "$OUT/proj" show :crlf/stage.txt | od -c | sed 's/^[0-7]* *//' | tr -s ' ' | tr '\n' ' '; echo
