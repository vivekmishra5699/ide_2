L="$OUT/log.txt"
n() { grep -c -- "$1" "$L"; }
echo "CHECK breakpoint from the gutter click, kept through the marker click: $(grep 'STATE dbg bps' "$L" | sort -u | tr '\n' ' ') (want only app.py:15)"
echo "CHECK marker click opened the block: $(n 'blocks=\[git@15:') (want 1)"
echo "CHECK gutter click opened no block before it: $(grep -m1 'STATE hunks' "$L" | grep -c 'blocks=\[\]') (want 1)"
echo "CHECK right-click menu: $(n 'menu=Some(\["Add Breakpoint"') (want 1)"
