#!/bin/sh
# Fixture output for qa/terminal/01_links.txt: one kind of link per line.
printf '\033[H\033[2J'
echo "  Local:   http://localhost:59173/   Docs: https://example.com/docs."
echo "src/a.ts:12:5 - error TS2322: Type 'string' is not assignable"
echo "  File \"x.py\", line 3, in <module>"
echo "   --> src/main.rs:5:13"
echo "./sub/y.py:2: warning: unused     missing.ts:4:1 is not a file"
printf 'see \033]8;;http://127.0.0.1:59800/admin\033\\the admin page\033]8;;\033\\ for more\n'
echo "$PWD/README.md"
