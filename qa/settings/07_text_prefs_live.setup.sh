# Files for 07: none indented (so the settings decide, not detection).
P="$OUT/proj"
mkdir -p "$P/ind"
printf 'let a = 1;\nlet b = 2;\n' > "$P/ind/x.ts"
printf 'let c = 3;\n' > "$P/ind/later.ts"
: > "$P/ind/new.ts"
printf 'x = 1\n' > "$P/ind/y.py"
printf 'all:\n' > "$P/ind/Makefile"
printf 'package main\n' > "$P/ind/m.go"
printf 'if (a) {\n  b();\n}\n' > "$P/ind/indented.ts"
printf 'all:\n\techo hi\n' > "$P/ind/tabbed.mk"
printf 'One two three four five six seven eight nine ten eleven twelve thirteen fourteen.\n' > "$P/ind/prose.txt"
(cd "$P" && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm ind)
