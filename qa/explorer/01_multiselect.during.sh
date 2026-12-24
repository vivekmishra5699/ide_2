# Wait for the app's select-all screenshot, then change the project outside it.
for i in $(seq 1 200); do
  [ -f "$OUT/shots/01-select-all.png" ] && break
  sleep 0.2
done
sleep 0.3
printf 'made outside\n' > "$OUT/proj/zz.txt"
