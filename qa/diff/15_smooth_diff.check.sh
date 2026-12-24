L="$OUT/log.txt"
n=$(grep -c "^SCROLLANIM frame=.* diff=" "$L"); e=$(grep -c "^SCROLLANIM end diff=" "$L")
echo "CHECK glided frames: $n, glides ended: $e  (want frames > 10, ends >= 4: ⌥F5 ×3 may make one, the wheel, the split, the Project Diff)"
echo "CHECK idle after the glide: $(grep "perf\[idle-after-glide\]" "$L" | sed 's/  p50.*//')  (want 1 frames, or none)"
grep "^SCROLLANIM end diff=" "$L" | while read -r l; do
  top=${l##*top=}; id=$(echo "$l" | sed 's/.*diff=\([0-9]*\).*/\1/')
  echo "CHECK end on target: diff $id top=$top"
done
echo "CHECK the trackpad scroll started no glide: $(awk '/^SCRIPT scroll /{f=1;next} /^SCRIPT /{f=0} f && /^SCROLLANIM frame=/{c++} END{print c+0}' "$L")  (want 0)"
