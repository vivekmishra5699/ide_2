#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
z() { grep "^STATE zen:" "$L" | sed -n "${1}p"; }
p() { grep "^STATE panes:" "$L" | sed -n "${1}p"; }
o() { grep "^STATE outline_panel:" "$L" | sed -n "${1}p" | sed 's/ build_us=.*//'; }
t() { grep "^STATE threads:" "$L" | sed -n "${1}p"; }
chk "before: two panes, terminal, chat, two conversations" 'p 1 | grep -q "n=2 .*row(" && z 1 | grep -q "sidebar=true .*terminal=true chat=true" && t 1 | grep -q "n=2"'
chk "zen: chrome hidden, the two panes get the full width" 'z 2 | grep -q "on=true .*sidebar=false .*terminal=false chat=false .*span=0..1600"'
chk "after: identical pane tree, side bar, terminal, chat" '[ "$(p 1)" = "$(p 3)" ] && [ "$(z 1)" = "$(z 3)" ]'
chk "after: the Outline view and both conversations" '[ "$(o 1 | cut -d" " -f1-4)" = "$(o 3 | cut -d" " -f1-4)" ] && t 3 | grep -q "n=2"'
chk "stacked panes: the centred column applies" 'z 4 | grep -q "centered=true" && ! z 4 | grep -q "span=284..1600"'
