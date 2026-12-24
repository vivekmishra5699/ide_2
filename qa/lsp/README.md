# Language intelligence — QA scripts

Each script drives the real app (scripted input, `IDE2_SCRIPT`, background
window) against a fresh copy of a small project with the real language
servers (typescript-language-server, Pyright from the user's
`lsp-servers`, symlinked into the run's own config dir) and prints the
`STATE lsp_ui …`, `STATE diag`, `BUF` lines and what was written to disk
(`DISK`, from `git diff`). Build first (`cargo build -p ide-app`), then from
the repo root:

    qa/lsp/run.sh qa/lsp/01_diagnostics.txt [OUT_DIR]
    LSP_PROJECT=qa/lsp/project-py qa/lsp/run.sh qa/lsp/03_goto_python.txt
    LSP_SETTINGS='{"format_on_save": true}' qa/lsp/run.sh qa/lsp/05_save_all_rename.txt
    DEBUG_TOOLS=…/tools LSP_PROJECT=qa/lsp/project-py LSP_SETTINGS='{"inline_blame": true}' qa/lsp/run.sh qa/lsp/14_line_ends_hunk_debug.txt

`DEBUG_TOOLS` (a folder with `py/`, a virtualenv with debugpy) is linked as
the run's `cfg/tools` for the scripts that debug; lldb / Delve are never
started (`IDE2_DEBUG_DRYRUN=1`); `ZDOTDIR` is the run's config dir.

`OUT_DIR` (default: a new directory under `$TMPDIR`) gets the project copy
(`proj/`), the config dir (`cfg/`), screenshots (`shots/`) and the full log
(`log.txt`). The last lines (`CRLF …`) list the project's files with CRLF line endings after the run. Nothing is deleted; give a new directory each run.

| Script | Project | What it shows |
| --- | --- | --- |
| `01_diagnostics.txt` | ts | Inline problems at the end of lines 12–13 (errors only by default, `+1` badge with `all`, none with `off`); the status bar's problem at the caret; the hover over `count` with both problems (severity, `typescript(2322)`, copy button — the copy is recorded as `STATE external: clipboard: …` in a background run), the server's hover under them; the pointer resting on the squiggle (`move`) opens it, moving into the hover keeps it, moving away closes it; clicking the status-bar problem opens it. |
| `02_goto.txt` | ts | ⌘F12 on `s.area()` → picker "2 implementations" (`shapes.ts:9`, `:17` with the code), ↓ Enter opens the second; ⇧⌘F12 on `shapes` → the type definition places (Shape plus TypeScript's own `Array` declarations); F12 on `formatPrice` jumps to `util.ts:2`, F12 again on the definition itself lists its 6 references; the editor's right-click menu with Go to Type Definition / Implementations. |
| `03_goto_python.txt` | py | ⌃F12 (declaration) on `Dog` → `models.py:6`; ⇧⌘F12 on `animal` → `Animal`; ⌘F12 → "The language server can't go to the implementation" (Pyright has none). |
| `04_workspace_symbols.txt` | ts | ⌘T, typing `Squ` → `Square` (class icon, its line and `src/shapes.ts:14`); `area` → three rows; ↓ Enter opens `shapes.ts:9`; `formatPr` + Enter at once (before the answer) opens `util.ts` when it comes. |
| `05_save_all_rename.txt` | ts (`format_on_save`) | Three files edited badly, ⌥⌘S: all three are formatted and written (one after the other; the Timeline records "Saved 3 files"). Then F2 `formatPrice` → `formatCost`: `labels.ts`, not open, is edited on disk at the right columns although emoji and CJK precede the calls on its lines. |
| `06_rename_file.txt` | ts | Explorer rename `util.ts` → `money.ts`: `willRenameFiles` → the import in open `main.ts` (buffer) and in `labels.ts` (disk) become `./money`; then `labels.ts` → `ui/labels.ts`: its own import becomes `../money`. |
| `07_highlights.txt` | ts | Caret on `total`: its 6 places highlighted (server); on `Circle`: 2; a selection hands over to the selection highlight; in `notes.txt` (no server) the word itself (`price`, whole word only). |
| `08_python_shebang.txt` | py | Pyright's highlights with the written place amber (`9:0-6w`); `tool` (no extension, `#!/usr/bin/env python3`) opens as Python with Pyright attached; ⌘T `Dog` in Python. |
| `09_language_picker.txt` | ts | The status-bar language button opens the picker; `notes.txt` set to TypeScript is highlighted as TypeScript and tsserver reports on it; "Auto Detect" puts it back (problems cleared). |
| `10_extras.txt` | ts | Unused code faded, deprecated `oldPrice` struck through; completion opens in code, closes on scroll; no list opened by typing a word inside a string or a comment (`completion: not opened in a …` log lines); F2 on `String` (a library name) → "This can't be renamed" (`prepareRename`), on `oldPrice` → the box. |
| `11_goto_vim_splits_history.txt` | ts | (post-merge QA) vim keys through the lsp's go-to: `gd` on `formatPrice` → `util.ts:2` in the preview tab, `ctrl-o` back, `gy` → the type definition picker, `gI` → "2 implementations"; `ctrl-w ]` → a split on the right with `util.ts:2` in it (`g1[main.ts >util.ts]`; before the fix the jump went to the left group's util.ts preview and the split kept main.ts); back in the left group `gd` on `TAX_RATE` → `util.ts:6` in the left group; F12 → `shapes.ts` replaces the left preview; ⌃- twice, ⌃⇧- once walk the jump history. |
| `12_rename_move_undo.txt` | move (`LSP_PROJECT=qa/lsp/project-move`) | (post-merge QA) F2 `formatPrice` → `formatCost` edits the unopened `src/crlf.ts` (CRLF) and `src/名前.ts` (emoji before the call) on disk; explorer rename `util.ts` → `money.ts` updates the imports (`3 edits in 3 files`), ⌘Z in the explorer moves it back and the imports return to `./util`; F2 on the folder `src/lib` → `src/core` makes `./lib/math` `./core/math`. `CRLF ./src/crlf.ts` at the end: the file kept its line endings (before the fix the workspace edit wrote it back with `\n`). |
| `13_status_bar_widths.txt` | ts | (post-merge QA; run with `IDE2_WINDOW_SIZE=1400x900`, `1280x800`, `900x700`) the side bar and the browser panel open, the caret on a problem: `zones` lists the status bar's click zones; none overlap at any width. At 900 px the problem message and Spaces drop out first; the inline problems end in `…` at the editor's edge (1400, 1280: `drawn=[(12, "Type '…"), …]`; at 900 with the browser open the code itself reaches the edge and none is drawn, `drawn=[]` — an inline problem needs about 64 px after the line). |
| `14_line_ends_hunk_debug.txt` | py (`DEBUG_TOOLS=…`, `LSP_SETTINGS='{"inline_blame": true}'`) | (post-merge QA) line 4 changed and its hunk expanded (2 rows above line 4), paused at a breakpoint on line 10: the debugger's inline values (lines 9, 10), the inline problem and the inline blame (line 11) sit side by side; the pointer resting on `undefined_name` under the hunk (`move 470 342`) gets line 11's problem hover; a click in the breakpoint lane at line 6's row adds `app.py:6`; a right-click at line 7's row opens the breakpoint menu, whose Add Conditional Breakpoint… field opens under line 7's row (`14_condition_under_hunk.png`) and takes `pet is None` (`app.py:7 if(pet is None)`). |
| `15_save_renamed_file.txt` | ts | (post-merge QA) `util.ts` renamed to `money.ts` while open, then edited and saved: `Saved money.ts` and the text on disk. Before the fix the tab's path was `src/money.ts/` (`Path::join("")`), ⌘S failed with "Not a directory (os error 20)" and the server was told about `money.ts/`. |
| `16_run_debug_after_save_all.txt` | js (`LSP_PROJECT=qa/lsp/project-js`, `format_on_save`, `DEBUG_TOOLS`) | (post-merge QA) two dirty files: ⌘R logs `run: waiting for Save All before Task(…)`, both files are formatted and written, then the program prints `A 2`, `C 3`, `B 2`; F5 waits the same way and stops in a.js with the watch `b.v=3`. Before the fix ⌘R / F5 / ⌃⌘R / cargo / build-then-debug started while the first file still waited for its formatter. |
| `17_language_settings_blocks.txt` | py (`LSP_SETTINGS='{"[python]": {"tab_width": 8}, "tab_width": 2}'`) | (post-merge QA) the `[language]` block follows the file's language, not only its extension: `tool` (Python by its `#!` line) reads `[python]` (`langs=["python"] tab_width=8`; before the fix `langs=[] tab_width=2`); `models.py` set to TypeScript with the picker gets `langs=["typescript"] tab_width=2`, Auto Detect gives `[python]` back (the per-file cache is keyed by the picked language too). |
| `18_workspace_symbols_mixed.txt` | mixed (`LSP_PROJECT=qa/lsp/project-mixed`) | (post-merge QA) ⌘T `Square` with tsserver and Pyright both up: 4 rows from both (`Square`, `squareOf` in `web/shapes.ts`, `SquareGrid`, `square_cells` in `py/grid.py`); `SquareGr` + Enter opens `py/grid.py:1`. |
| `19_hover_wide_tabs.txt` | js (`LSP_PROJECT=qa/lsp/project-js`) | (post-merge QA) `tabbed.js` line 3 is tab-indented with `日本` (two columns each) before the words: the pointer resting at x 850 (on `width` in `console.log(width)`, read off `19_layout.png`) gets `const width: 4`; at x 487 (on `日本`) its problem and `const 日本: "語"` (`19_hover_cjk.png`). |
| `20_rename_breakpoints_undo.txt` | move (`LSP_PROJECT=qa/lsp/project-move`) | (acceptance pass) the explorer rename where the language server and the debugger meet (one `after_path_moved`): breakpoints on `util.ts:3` and `lib/math.ts:2`; `util.ts` → `money.ts` gives `src/money.ts:3` and the import `./money`; ⌘Z in the explorer gives `src/util.ts:3` and `./util` back; the folder `src/lib` → `src/core` gives `src/core/math.ts:2` and `./core/math` (the unopened CRLF `crlf.ts` stays CRLF). `grep "STATE dbg bps" OUT/log.txt` for the breakpoints. |

Harness hooks (`cmd lsp:…`): `lsp:hover:L:C` (the pointer resting on line
L, 1-based, character column C), `lsp:lang:EXT` (set the language; any
other word = detect), `lsp:inline:off|errors|all`. Click zones are
`Lsp(…)`: `CopyDiagnostic(n)`, `Related(n, m)`, `Language`,
`DiagnosticMessage`.

Unit tests: `cargo test -p ide-app --bins lsp_ui` (UTF-16 edits on
unopened files, `#!` detection, diagnostic ranges, workspace symbol and
highlight parsing).
