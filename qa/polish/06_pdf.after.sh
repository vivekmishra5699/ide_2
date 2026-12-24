#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
P=$(grep "^STATE pdf:" "$L")
chk "opens as a PDF tab, not a text document" 'echo "$P" | sed -n 1p | grep -q "file=guide.pdf visible=true rect=Some((284, 88, 1116, 788)) zoom=1.00 doc=false"'
chk "WebKit loaded it as application/pdf" 'echo "$P" | sed -n 1p | grep -q "application.*pdf"'
chk "snapshot of the view written" 'grep -q "shot [0-9]* bytes written=true" "$L" && [ -s "$OUT/shots/pdf_view.png" ]'
chk "zoom in twice: 1.56" 'echo "$P" | sed -n 2p | grep -q "zoom=1.56"'
chk "find: lighthouse found, nonsense not" 'echo "$P" | sed -n 2p | grep -q "find \"lighthouse\" found=true | find \"nothing-here\" found=false"'
chk "below the find bar while it is open" 'echo "$P" | sed -n 3p | grep -q "visible=true rect=Some((284, 134, 1116, 742))"'
chk "hidden under the palette" 'echo "$P" | sed -n 4p | grep -q "visible=false"'
chk "split: a second PDF view in the right pane" 'grep -q "id=2 file=guide.pdf visible=true rect=Some((842, 88" "$L"'
chk "in Go to File (opened from it)" 'grep -q "guide.pdf@0" "$L"'
