#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
J=$(grep "^STATE jump:" "$L"); E=$(grep "^STATE editor:" "$L" | sed 's/path=[^ ]* //')
chk "r: 20 places in both panes, nearest gets a" 'echo "$J" | sed -n 2p | grep -q "targets=20 \[a@1:11:11 .*w@2:11:11"'
chk "label in the other pane focuses it" 'echo "$J" | sed -n 4p | grep -q "targets=6 \[a@2:"'
chk "second character narrows to re" 'echo "$J" | sed -n 4p | grep -q "query=\"re\""'
chk "label jumps" 'echo "$E" | sed -n 5p | grep -q "cursor=10:5 selection=353..353"'
chk "shift+label extends" 'echo "$E" | sed -n 6p | grep -q "selection=353..360"'
chk "Esc cancels" 'echo "$J" | sed -n 7p | grep -q "jump: off"'
chk "click cancels" 'echo "$J" | sed -n 8p | grep -q "jump: off"'
chk "vim gz + label moves" 'echo "$E" | sed -n 10p | grep -q "cursor=2:4"'
chk "vim dgz + label deletes up to it" 'grep -q "^BUF     1 | quick brown fox" "$L"'
chk "u restores" '[ "$(grep -c "^BUF     1 | Plain notes" "$L")" = 1 ]'
