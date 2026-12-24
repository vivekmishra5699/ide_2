# Polish — QA (smooth scrolling, zen mode, jump labels, PDF, math, leftovers)

Each script drives the real app (debug build: `…/bin/cg build -p ide-app`)
in a background window with a fresh copy of `project/` and an empty config
dir. Run one with the run semaphore:

```
…/bin/runslot qa/polish/run.sh qa/polish/NN_name.txt OUT_DIR
```

`POLISH_SETTINGS='{"id": value}'` seeds `settings.json`; `POLISH_ENV='A=1 B=2'`
adds environment (`IDE2_SCROLL_TRACE=1` prints one `SCROLLANIM` line per
animated frame; `IDE2_PERF=1` frame counts). `NN.after.sh` next to a script
checks the log (`CHECK ok|FAIL …`).

| Script | What it shows |
|---|---|
| `01_smooth_scroll.txt` (with `POLISH_ENV='IDE2_SCROLL_TRACE=1 IDE2_PERF=1'`) | Page Down glides from row 0 to 39 over ~15 frames and ends exactly on the target (`SCROLLANIM end`), then no frame is drawn (`perf[idle_after]` = the reset's own frame); go to line 2500 glides only over the last half screen (starts at 2460.5); a second Page Up mid-glide retargets; `polish:scrollto:N` (the function other views use) glides; trackpad pixels do not start a glide; with it off Page Down jumps. |
| `02_smooth_shots.txt` (with `POLISH_ENV='IDE2_SMOOTH_MS=1500'`, a 1.5 s glide) | A split view mid-glide (`shots/mid_glide.png`): the focused pane is between rows with a pixel offset, its caret, gutter, breadcrumb and minimap box drawn with the text; `after_glide.png` at the target. |
| `03_zen.txt` (at `IDE2_WINDOW_SIZE=1600x900`, so a 100-column column fits beside the side bar) | From side bar + terminal + Claude panel, ⌃⌘Z hides them, the activity bar, tab strip, breadcrumbs and status bar, and centres a 100-column editor (`STATE zen: … sidebar_w=0 … span=170..1231`; `shots/zen.png`); a click on the hidden tab strip does nothing; typing still edits; one Esc stays, Esc Esc restores the identical layout (`after.png`); Centered Layout on its own narrows the column beside the side bar (`centered.png`) and toggles back to the full span. |
| `04_zen_options.txt` (with `POLISH_SETTINGS='{"zen_line_numbers": false, "zen_full_screen": true, "zen_centered_width": 80}'`) | No line numbers, an 80-column column (`zen_options.png`), full screen recorded instead of done in a test run (`STATE external: full screen (zen mode)`). |
| `05_jump.txt` | ⌥⌘J + `r` in a split: 20 places labelled in both panes, nearest first (`STATE jump: … [a@1:11:11 … w@2:11:11 …]`, `shots/labels_r.png`: amber labels over dimmed text); a label in the other pane focuses it; `re` narrows to the six `return`s; a label jumps, ⇧ + label extends the selection, Esc and a click cancel; vim `gz` + `h` + label moves, `dgz` + `q` + label deletes up to `quick`, `u` restores. |
| `06_pdf.txt` | `guide.pdf` (two pages, made by hand) from Go to File opens as a PDF tab (`doc=false`), a native web view over the editor area that WebKit loaded as `application/pdf` (`pdf:probe`); `pdf:shot` writes what the view shows (`shots/pdf_view.png`: page one); ⌘= twice sets the page zoom to 1.56; find selects "lighthouse" on page two and reports no match for nonsense; with the find bar open the view starts below it (it hid the bar); the view hides under the palette; a split gets a second PDF view in the right pane. Harness screenshots (`pdf_tab.png`) do not include native views. |
| `07_math.txt` | `math.md` in the Markdown preview (the browser panel's web view, read with `polish:webeval:JS`): inline, `$$` and ```` ```math ```` formulas are MathML (3, two blocks, laid out 458 px wide); "$5 and $10", `` `$HOME` `` and `\$dollars\$` stay text; `$\left( x$` shows its source underlined in red with latex2mathml's error as the tooltip; task list (2 checkboxes), table and footnote render (`shots/math_preview.png` via `webshot`). |
| `08_leftovers.txt` | With `bad.py` (pyright errors) opened and `long.py` / `file.py` in front, the status bar shows the workspace's ⊗ 7 like the Problems tab (`shots/search_ellipsis.png`, bottom left); `x = 1  # pri` typed in one burst opens no completion list; ⌘K in the focused terminal clears it (`TERM` before / after); `echo "'src/my dir/file.py:2'"` prints a link that ⌘-click opens at line 2; project-search rows end in "…"; `hunk_minimap.png`: an expanded hunk's band ends at the minimap. |
| `09_activity_short.txt` (at `IDE2_WINDOW_SIZE=1000x520`, the minimum height) | The activity bar's ten views (Tests and Outline were added by other tracks) close up to 36 px buttons 40 px apart and end above the settings gear (they overlapped it: Outline at 432–472 over the gear at 448); `shots/act520.png`. |
| `10_zen_cross.txt` (at `1600x900`) | (post-merge QA) Zen mode over two panes side by side (the right one a work-tree diff), the Outline view, the terminal, the Claude panel with two conversations: the panes get the full width (each would get ~38 columns of a shared 100-column column), Esc Esc puts back the identical pane tree, side-bar view, terminal, chat and both conversations; with the panes stacked the centred column applies (`shots/zen_cross_*.png`). |
| `run_all.sh OUT [NN…]` | Every script above with its environment; prints the `CHECK` lines. |
