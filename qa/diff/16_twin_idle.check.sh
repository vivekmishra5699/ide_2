L="$OUT/log.txt"
for k in idle-two-views idle-after-typing; do
  echo "CHECK $k: $(grep "perf\[$k\]" "$L" | sed 's/  p50.*//; s/.*: //')  (want at most 2 frames; it was ~190)"
done
