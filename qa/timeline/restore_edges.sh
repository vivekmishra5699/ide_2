#!/bin/bash
# Restore edge cases (see README.md): E — a rename (mv), a delete, a new
# file, a binary file, an untracked file and a write by another process,
# then "Restore workspace" to before all of it and forward again; F — a
# file with unsaved edits in its tab is restored, and ⌘Z gets the edits back.
source "$(dirname "$0")/common.sh"
setup_e() {
  rm -rf "$S/proj" "$S/cfg"; mkdir -p "$S/proj" "$S/cfg"
  local REAL="$HOME/Library/Application Support/ide2"
  ln -sfn "$REAL/lsp-servers" "$S/cfg/lsp-servers"; ln -sfn "$REAL/node" "$S/cfg/node"; cp "$REAL/shell-path.txt" "$S/cfg/" 2>/dev/null
  cd "$S/proj"
  printf 'alpha line 1\nalpha line 2\n' > a.txt; printf 'bravo 1\n' > b.txt; printf 'old file\n' > old.txt
  printf 'delete me\n' > del.txt; printf 'untracked one\n' > untracked.txt
  python3 -c "import sys; sys.stdout.buffer.write(bytes(range(256))*4)" > img.bin
  git init -q; git add a.txt b.txt old.txt del.txt img.bin; git -c user.name=qa -c user.email=qa@local commit -qm init
  cd - >/dev/null
}
setup_e
( sleep 9; printf 'bravo outside\n' >> "$S/proj/b.txt" ) &
qa_run "$HERE/sE.txt" > "$S/E.log"
setup_e
qa_run "$HERE/sF.txt" > "$S/F.log"
for f in E F; do echo "=== $f"; grep -E "STATE timeline cat|STATE toast|^BUF|confirm=Some|SCRIPT !|panic" "$S/$f.log" | sed -E 's/.*(confirm=Some.{0,160}).*/\1/' | cut -c1-200; done
