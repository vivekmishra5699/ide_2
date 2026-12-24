# What 07 saved.
P="$OUT/proj"
xxd "$P/ind/x.ts" | sed 's/^/CHECK x.ts (tab = 09, LF kept): /'
xxd "$P/ind/new.ts" | sed 's/^/CHECK new.ts (CRLF from .editorconfig): /'
xxd "$P/ind/Makefile" | sed 's/^/CHECK Makefile (2 spaces from .editorconfig): /'
