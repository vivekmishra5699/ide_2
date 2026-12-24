C="$OUT/copilot-requests.jsonl"
echo "CHECK requests captured: $(wc -l < "$C" 2>/dev/null || echo 0)"
echo "CHECK files sent: $(grep -o '"path":"[^"]*"' "$C" 2>/dev/null | sed 's#.*/##' | sort | uniq -c | tr '\n' ' ')"
if grep -q 'DO-NOT-SEND\|hunter2\|EXTRA=1' "$C" 2>/dev/null; then echo "CHECK secret text in a request: YES (bad)"; else echo "CHECK secret text in a request: none"; fi
grep -n '"inline_completions"' "$OUT/cfg/settings.json" | sed 's/^/CHECK settings.json: /'
