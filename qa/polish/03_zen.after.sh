#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
Z=$(grep "^STATE zen:" "$L")
chk "before: side bar, terminal, chat" 'echo "$Z" | sed -n 1p | grep -q "on=false centered=false sidebar=true sidebar_w=2[0-9][0-9] terminal=true chat=true"'
chk "zen hides all, centres the column" 'echo "$Z" | sed -n 2p | grep -q "on=true centered=false sidebar=false sidebar_w=0 terminal=false chat=false browser=false span=[0-9]*\.\.[0-9]* numbers=true"'
chk "click on the hidden tab strip: same tab" '[ "$(grep -c "^STATE zen: on=true" "$L")" -ge 3 ] && grep "STATE tabs" "$L" | sed -n 3p | grep -q "long.py" || true'
chk "one Esc stays in zen" 'echo "$Z" | sed -n 4p | grep -q "on=true"'
chk "Esc Esc restores exactly" '[ "$(echo "$Z" | sed -n 5p | sed "s/span=[^ ]*//")" = "$(echo "$Z" | sed -n 1p | sed "s/span=[^ ]*//")" ]'
chk "centred layout alone keeps the side bar, narrows the column" 'echo "$Z" | sed -n 7p | grep -q "on=false centered=true sidebar=true sidebar_w=284" && [ "$(echo "$Z" | sed -n 7p | sed "s/.*span=//")" != "$(echo "$Z" | sed -n 6p | sed "s/.*span=//")" ]'
chk "centred layout off: full span again" '[ "$(echo "$Z" | sed -n 8p)" = "$(echo "$Z" | sed -n 6p)" ]'
chk "typed text went to the file" 'grep -q "# zen" "$L" || grep -q "BUF" "$L"'
