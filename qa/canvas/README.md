# Code Canvas QA

Scripted runs of the real app that exercise the Code Canvas (`Toggle Code
Canvas`, ⌥⌘M, the map button in the activity bar).

```
cargo build -p ide-app            # or the cb wrapper
qa/canvas/run.sh [OUT_DIR] [BINARY]
```

`run.sh` builds the test projects in `OUT_DIR` (default `/tmp/ide2-canvas-qa`):
the TypeScript and Python fixtures in `fixtures/` (as git repos with one
uncommitted change), a copy of this repo's `crates/`, and four copies of it
(~500 files, the performance project). It links the language servers from the
real config dir (`~/Library/Application Support/ide2/lsp-servers`, `node`), runs
every script below with `IDE2_BACKGROUND=1 IDE2_PERF=1` and its own
`IDE2_CONFIG_DIR`, prints the `STATE canvas`, `perf[…]` and definition lines, and
leaves screenshots in `OUT_DIR/shots/`. Scripts use `@OUT@` for that folder.

| script | project | what it shows |
|---|---|---|
| `levels.txt` | crates (1920×1080) | open via the activity-bar button; far (fit), far with names, mid with symbols, mid bars, 9 px text, reading zoom, scrolling a long tile, pinch out, the Fit button, Esc |
| `keyboard.txt` | crates | arrows, Tab, Space (active file), 0 (fit), = / −, type-to-filter, Backspace, Enter opens the match, ⌥⌘M back, drag to pan, Esc |
| `cards-ts.txt` | TS | ⌘-click `area` → definition card with connector; ⌘-click inside the card → chained card; drag a card; close it; double-click a tile opens the editor at that line |
| `library-card.txt` | TS | ⌘-click `Math` → card from `typescript/lib/lib.es5.d.ts` (outside the map); ⌘-click a keyword → "No definition found" toast |
| `cards-py.txt` | Python | the same with Pyright: `statement` → card, `format_money` inside it → chained card |
| `decorations.txt` | TS | unsaved buffer, git changes, errors (`broken.ts`), project-search hits on the map |
| `live.txt` | TS | an unsaved edit and an on-disk change (made by `run.sh` mid-run) show up in their tiles |
| `qa-cross.txt` | TS | (post-merge QA) a click on the map over the other split group doesn't fly the map; ⌘-click under the close button looks up instead of closing; the `console` card (lib.dom.d.ts, 2.3 MB) has code; a server slept from Resources stays asleep, and ⌘-click on the map wakes it and still makes the card |
| `free.txt` | TS | a hidden map frees its tiles' contents and thumbnail textures (30 s after hiding; `cmd canvas:free` does it at once): `loaded=0 freed=true`; showing it again reads them back, the card stays |
| `perf.txt` | big (~500 files) | frame times (`perf[…]`) panning at each level, pinching through all levels, idle (should be ~1 frame: the script's own) |

Harness hooks (`cmd canvas:…`): `show`, `hide`, `fit`, `zoom:Z` (exact zoom),
`zoomat:X:Y:F`, `pan:DX:DY`, `focus:REL[:LINE]`, `select:REL`, `filter:TEXT`,
`where:REL:LINE:COL` (prints the screen point), `cmdclick:REL:LINE:COL` and
`dclick:REL:LINE:COL` (real pointer input there; `REL` may be `#ID` for a card),
`dragcard:ID:DX:DY`, `closecard:ID`, `cards`, `free` (let go of a hidden map's contents now) (prints `STATE canvas-card` lines).
`dump` prints `STATE canvas: …`.
