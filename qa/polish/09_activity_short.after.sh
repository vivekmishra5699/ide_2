#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
gear=$(grep "ActivitySettings" "$L" | awk '{print $3}')
last=$(grep -E "ZONE .*(Activity\(|ActivityChat|ActivityBrowser|Canvas\(Toggle)" "$L" | awk '{print $3 + $5}' | sort -n | tail -1)
chk "ten activity buttons" '[ "$(grep -cE "ZONE .*(Activity\(|ActivityChat|ActivityBrowser|Canvas\(Toggle)" "$L")" = 10 ]'
chk "the last ends above the gear ($last <= $gear)" '[ "$last" -le "$gear" ]'
