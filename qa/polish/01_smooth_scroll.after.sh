#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
chk "page down glides from 0 to 39" 'grep -q "SCROLLANIM frame=.* pos=0.000 target=39.000" "$L" && [ $(grep -c "target=39.000" "$L") -ge 5 ]'
chk "every glide ends (two quick Page Ups may make one)" '[ $(grep -c "^SCROLLANIM end" "$L") -ge 4 ] && grep -q "animating=false started=4 " "$L"'
chk "nothing drawn after the glide" 'grep -q "perf\[idle_after\]: 1 frames" "$L"'
chk "long jump glides only the last half screen" 'grep -q "pos=2460.500 target=2480.000" "$L"'
chk "scrollto glides to 100" 'grep -q "top_row=100 shown=100.00" "$L"'
chk "trackpad does not glide" 'grep -q "started=5 frames=73 top_row=106" "$L" || [ $(grep "top_row=106" "$L" | sed "s/.*started=\([0-9]*\).*/\1/") = 5 ]'
chk "off: no new glide" '[ "$(grep "enabled=false" "$L" | sed "s/.*started=\([0-9]*\).*/\1/")" = 5 ]'
