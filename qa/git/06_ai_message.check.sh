echo "CHECK commit subject: $(git log -1 --format=%s) (want: Report totals with two decimals)"
echo "CHECK commit body: $(git log -1 --format=%b | tr '\n' ' ')"
echo "CHECK claude got the staged diff: $(grep -c '^+    lines.append(f"total: {round(' "$OUT/claude-stdin.txt") (want 1)"
echo "CHECK claude args: $(tr '\n' ' ' < "$OUT/claude-args.txt")"
