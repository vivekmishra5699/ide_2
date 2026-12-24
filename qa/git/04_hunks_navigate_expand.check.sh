# Cursor lines after each step, from the app's own dumps.
C=$(grep "^STATE editor" "$OUT/log.txt" | sed -E 's/.*cursor=([0-9]+):.*/\1/' | tr '\n' ' ')
echo "CHECK cursor lines: $C"
echo "CHECK            want: 2 15 38 2 38 15 14 16 20 15 15 38 38  (next ×4 wraps, prev wraps, ⌘', ↑, ↓↓, click below block → 20, click in block → 15, marker click, block ↓ → 38, ⌘')"
echo "CHECK blocks at end: $(grep '^STATE hunks' "$OUT/log.txt" | tail -1 | sed -E 's/.*blocks=(\[[^]]*\]).*/\1/') (want git@2 only)"
