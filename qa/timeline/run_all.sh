#!/bin/bash
# Sessions A (record), B (restart, scrub, preview, restore, undo), then a
# change while the app is closed, then C (git, debug). See README.md.
source "$(dirname "$0")/common.sh"
qa_setup
# A genuine outside write to a file the editor never opened, mid-session.
( sleep 26; printf -- '- bread\n' >> "$S/proj/notes.txt" ) &
qa_run "$HERE/sA.txt" > "$S/A.log"
qa_run "$HERE/sB.txt" > "$S/B.log"
printf -- '- jam\n' >> "$S/proj/notes.txt"
printf 'let total = 0;\nfor (let i = 1; i <= 3; i++) total += i;\nconsole.log("total", total);\n' > "$S/proj/hello.js"
qa_run "$HERE/sC.txt" > "$S/C.log"
for f in A B C; do
  echo "=== $f"; grep -E "STATE timeline|SCRIPT !|panic" "$S/$f.log" | grep -v "ev\[" | tail -12
done
grep -E "STATE timeline ev" "$S/C.log" | tail -20
