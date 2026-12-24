#!/bin/sh
L="$OUT/log.txt"
chk() { if eval "$2"; then echo "CHECK ok   $1"; else echo "CHECK FAIL $1"; fi; }
chk "no completion list in a comment typed in one burst" 'grep "^STATE popups" "$L" | sed -n 2p | grep -q "completion=none"'
chk "⌘K cleared the terminal screen" 'grep -A1 "^SCRIPT key cmd+k" "$L" >/dev/null && [ "$(grep -c "^TERM   1 | polish-marker" "$L")" = 1 ] && grep -q "^TERM cursor=Some((0, 29)).*history=3" "$L"'
chk "quoted path with a space is a link that opens at line 2" 'grep -q "STATE editor: path=.*my dir/file.py lines=3 cursor=2:1" "$L"'
