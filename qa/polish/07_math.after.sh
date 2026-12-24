#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
W=$(grep "^WEBEVAL" "$L" | tr -d '\\')
chk "three MathML formulas, two blocks" 'echo "$W" | grep -q "math.:3,.*blocks.:2"'
chk "broken formula: source + error tooltip" 'echo "$W" | grep -q "err.:.*is expected" && echo "$W" | grep -q "errText.:.*left( x"'
chk "prices, code span, escaped dollars stay text" 'echo "$W" | grep -q "prices.:true,.*code.:.*HOME.*escaped.:true"'
chk "task list, table, footnote" 'echo "$W" | grep -q "checks.:2,.*tables.:1,.*footnotes.:1"'
chk "display math is laid out (has width)" 'echo "$W" | grep -q "mathWidth.:[1-9]"'
