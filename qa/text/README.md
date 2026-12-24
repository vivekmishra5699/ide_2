# Text correctness — QA scripts

Line endings, hard tabs and indentation detection, wide characters and
grapheme clusters, whitespace marks and rulers. Each script drives the real
app (`IDE2_SCRIPT`) against a fresh copy of `project/` and prints the
`STATE text` / `STATE editor` / `BUF` lines that matter. Build first
(`cargo build -p ide-app`), then from the repo root:

    qa/text/run.sh qa/text/01_line_endings.txt /tmp/text-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj` (a git repo), uses
`OUT/cfg` as the config dir (never the real one), runs in the background
(`IDE2_BACKGROUND=1`) and writes screenshots to `OUT/shots/`, the log to
`OUT/log.txt`. `TEXT_SETTINGS='{"tab_width": 8}'` seeds `cfg/settings.json`;
`TEXT_BG='sleep 3; printf … > proj/x'` runs alongside (changes on disk).
Check the bytes written with `xxd OUT/proj/<file>`. Companions next to a
script, both optional: `NN.2.txt`, a second session with the same project
and config dir (hot exit, restore after a restart), logged after the first;
`NN.after.sh`, checks of what was written (`CHECK` lines).

`STATE text: eol=CRLF indent=tabs size=4 source=Detected modified=false
wrap=…` is the active buffer's line ending, indentation (and where it came
from: `Settings`, `Detected`, `Explicit` = picked in the status bar) and
dirty flag.

| Script | Settings / env | What it shows |
| --- | --- | --- |
| `01_line_endings.txt` | — | `crlf.txt` opens as CRLF; a line typed into it is saved with CRLF (`xxd`: every line `0d0a`), git gutter marks only that line; the status bar's LF / CRLF button opens the picker, CRLF converts `lf.txt` (modified until saved, then `0d0a` on disk), Change End of Line Sequence back to LF marks it modified again. |
| `02_reload_from_disk.txt` | `TEXT_BG='sleep 3; printf "first line\r\nchanged outside\r\nthird line\r\n" > proj/crlf.txt; printf "alpha\r\nbeta\r\n" > proj/lf.txt'` | Files changed on disk reload by themselves and adopt the file's line ending (`lf.txt` becomes CRLF, unmodified). |
| `03_wide_and_graphemes.txt` | — | `wide.txt` (CJK, emoji, ZWJ family, flag, skin tone, combining accents, tabs): ← → skip whole clusters (family = 5 code points = one step), backspace after 👍🏽 deletes both code points, ⌥→ ends a word after its combining accent, clicks land on the nearer edge of 日 / the family and never inside a cluster. Screenshots: two cells per CJK / emoji, nothing overlaps. |
| `04_hard_tabs.txt` | — | Makefile / Go detected as tabs; Enter copies the tab indent, ⌘] / ⌘[ / ⇧Tab / Tab work in tabs, saved bytes are `09`; `two.js` detected as 2 spaces (backspace in the indent removes 2, Tab adds 2); `lf.txt` (nothing to detect) uses the settings. |
| `05_indent_picker_format.txt` | (starts typescript-language-server) | Status-bar "Spaces: 2" opens Select Action; Indent Using Spaces → size 4 (`source=Explicit`); Convert Indentation to Tabs (one undo step); Detect Indentation from Content; Indent Using Tabs size 6; Format Document through the language server re-indents with tabs (insert_spaces = false reached the server). |
| `06_tab_width_wrap.txt` | `TEXT_SETTINGS='{"tab_width": 8, "insert_spaces": false, "word_wrap": "on"}'` | Tab inserts `\t` in a file with no indentation; tabs drawn 8 wide; a selection across tab-indented lines; soft wrap of a long line with tabs and CJK (continuation rows keep the indent), ↓ keeps the visual column. |
| `07_whitespace_rulers.txt` | — (default `render_whitespace: selection`) | Dots for spaces inside a selection only. |
| `08_whitespace_all_rulers.txt` | `TEXT_SETTINGS='{"render_whitespace": "all", "rulers": [20, 40]}'` | Dots and tab arrows everywhere (also around CJK and emoji), rulers at columns 20 and 40. |
| `09_settings_page.txt` | — | The settings page finds Render whitespace; stepping it to Trailing marks only trailing whitespace; switching Insert spaces off makes Tab insert `\t` in an open file. |
| `11_split_view.txt` | — | A CRLF file split into two views: a line typed in one, the line ending changed to LF in the other (both views show LF, modified), saved from the first: LF on disk, both clean. |
| `10_hscroll_wide.txt` | `TEXT_SETTINGS='{"word_wrap": "off"}'` | End on a long CJK line scrolls sideways so the caret (measured in cells) stays in view. |
| `12_crlf_writes.txt` | (starts typescript-language-server) | (post-merge QA) Every path that writes a CRLF file the editor doesn't hold as a buffer keeps `\r\n`, and line breaks it adds are `\r\n` too (files in `crlf/`): project Replace All of `REPL` with `R1\nR2` on unopened `rep.txt` and mixed-ending `mixed.txt` (its one LF line stays LF); a language-server rename in `lib.ts` that rewrites unopened `use.ts` on disk; Format Document + save of `fmt.ts`; staging one of two changes of `stage.txt` (`git diff --cached --numstat` is `1 1`, the index keeps CRLF); a Timeline restore of `tl.txt` to before its save. `CHECK` lines (`od -c`). |
| `13_hot_exit_crlf.txt` (+ `.2.txt`) | — | A CRLF file with unsaved text, and an LF file switched to CRLF but not saved; quit (hot exit), restart: both come back modified and CRLF (the line-ending change was lost before: the backup kept only the text), and saving writes `0d0a`. |
| `14_overlays_wide.txt` | (starts typescript-language-server; run it also with `TEXT_SETTINGS='{"word_wrap": "on"}' IDE2_WINDOW_SIZE=1100x800`) | (post-merge QA) What other tracks draw at a text position, on tab-indented lines with CJK, a ZWJ family emoji and `e` + accent (`overlays.ts`), screenshots only: the squiggle and inline diagnostic, inlay type hints right after their names (`let x: number`, after the emoji — they were 3 cells late: UTF-16 columns), document highlights of `x`, find tints, the bracket pair around `(n + 1)`, three cursors from ⌘D, an inline git hunk whose removed row is on the same grid as the live one (it was drawn with the font's own CJK advance), the IME preedit after CJK text; with soft wrap the same on wrapped rows. |
| `15_hard_tabs_more.txt` | (gopls if installed) | (post-merge QA) Hard tabs in `main.go`: vim `>>` / `<<`, `o` after `{` indents one tab deeper, `==` re-indents with tabs (it wrote spaces, 3 of them, before), `V2j>`; Tab / ⇧Tab over a selection, Tab with three cursors; Convert Indentation to Spaces with a fold closed converts the folded lines too, ⌘Z restores. In vim's insert mode one Esc closes the completion list and leaves insert mode (it took two). |

Unit tests: `cargo test -p ide-buffer line_ending` (detect, normalize,
write back, dirty state, reload), `cargo test -p ide-editor cells` (cluster
widths, cell layout, click mapping, grapheme steps, vim h / l / $) and
`indent` (detection, conversion), `cargo test -p ide-app --bins text_prefs`.

Typing latency (ASCII file, debug build, `IDE2_PERF=1`, `cmd bench:type80`
at line 7000 of perf-check's 14k-line `big.rs`), three interleaved runs each:
before p50 6.13–6.57 ms / p95 7.73–11.39 ms, after p50 6.07–6.28 ms / p95
7.50–8.17 ms — unchanged.
