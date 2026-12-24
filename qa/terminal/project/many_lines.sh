#!/bin/sh
# Fixture output for qa/terminal/02_find.txt: 300 numbered lines, every
# tenth one says NEEDLE (30 in all, most of them in the scrollback), plus
# one "needle" in lower case.
i=1
while [ $i -le 300 ]; do
  if [ $((i % 10)) -eq 0 ]; then echo "line $i NEEDLE here"; else echo "line $i hay"; fi
  i=$((i + 1))
done
echo "a lower-case needle at the end"
