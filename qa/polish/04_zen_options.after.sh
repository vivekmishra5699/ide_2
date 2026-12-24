#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
chk "numbers off in zen" 'grep "^STATE zen: on=true" "$L" | grep -q "numbers=false"'
chk "full screen recorded, not done" 'grep -q "STATE external: full screen (zen mode)" "$L"'
chk "left zen" 'grep "^STATE zen:" "$L" | tail -1 | grep -q "on=false"'
