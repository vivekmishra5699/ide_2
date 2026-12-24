# Leftovers — QA (`leftovers` track)

Six small items earlier tracks ran out of time for: per-pane redraw
(`pane_cache.rs`), the code-action lightbulb (`lightbulb.rs`,
`lightbulb_view.rs`), word completions (`word_complete.rs`), the Problems
filter (`problems_filter.rs`, `problems_filter_view.rs`), the settings page
layout (`draw_settings_panel`), and ⇧⌘H = Replace in Files plus three stale
doc strings.

Each test drives the real app (`IDE2_SCRIPT`, background window, fresh copy
of `project/` — the TypeScript fixture of `qa/lsp/project-ts` plus
`notes.txt` and `src/math.test.ts`, committed to git — and an empty config
dir). Build first (`cargo build -p ide-app`), then from the repo root:

    qa/leftovers/run.sh              # every test
    qa/leftovers/run.sh 02 06        # some
    qa/leftovers/perf.sh [OUT]       # typing / scrolling frame times, 1, 2, 4 panes
    IDE2_NO_PANE_CACHE=1 qa/leftovers/perf.sh [OUT]   # the same, every pane redrawn

`run.sh`: output in `$OUT/NN/` (`OUT` defaults to `/tmp/ide2-leftovers-qa`);
`NN_name.expect` lines are regexes the log must match (`!regex`: must not);
`NN_name.settings.json` is the user settings the run starts with;
`NN_name.size` the window size (default 1400×900); `NN_name.2.txt` a second
launch on the same project and config dir, checked by `NN_name.2.expect`; a
test named `*cache*` also runs with `IDE2_NO_PANE_CACHE=1` (every shot must
match pixel for pixel, `pngdiff.py`, the status bar's memory figure left
out) and with `IDE2_PANE_CACHE_VERIFY=1` (every unfocused pane drawn anyway
and compared with what the cache would have queued: `mismatches=0`).
`IDE2_BIN` runs another binary; `RUNSLOT` a launcher wrapper.

| Test | What it shows |
| --- | --- |
| `01_pane_cache` | Three panes (main.ts, util.ts, a second view of main.ts). Typing in the focused view (the second view follows), a problem arriving from the server, the pointer over an unfocused pane's gutter, find matches in the unfocused view, a theme change, a wheel scroll of an unfocused pane: identical shots with the cache on and off; the verify run: 46 hits, 0 mismatches. `STATE panecache: hits=… misses=… kept=…`. |
| `02_lightbulb` | The bulb sits in the run marks' slot (as Zed shares it). main.ts line 13 (`missingFunction`): `STATE lightbulb: line=13 fix` (yellow); line 4, and `(1 + TAX_RATE)` selected on line 9: `refactor` (dim); blank line 3: none (asked with `triggerKind` Automatic, as VS Code asks for its bulb). Clicking the bulb (`clickzone Lightbulb`) opens the code actions. A 16-key burst asks once. math.test.ts line 7 (no run mark): the bulb, a breakpoint, a problem dot, the git change bar, the fold chevron and the number together (`02_all_marks.png`); a click on the bulb opens the actions and leaves the breakpoints alone (`bps` never empty). Line 3 (a test): the run mark stays and no bulb is drawn (`ZONE … Tests(Gutter(2, …))`, no `Lightbulb(2)`); its click runs the test (`chip=Some`). Line 7 again in a 400 px pane (`02_narrow_pane.png`). |
| `10_lightbulb_no_run_marks` | `"test_gutter": false`: no run marks, so the bulb takes the slot on the test's line 3 too. |
| `03_word_completions` | notes.txt (no server): `pri` lists `pricey, price` (nearest first, never `pri`), Enter takes `pricey`; a `//` comment in main.ts offers `total`; typing `Circ` in code lets the TypeScript server answer alone (`shown=0`); Show Word Completions on an empty line. |
| `04_word_completions_always` | `"word_completions": "always"`: server items first, the file's words below them. |
| `05_word_completions_off` | `"off"`: no list in plain text. |
| `06_problems_filter` | Errors off / on, the box (click, type `missing`: 1 row; Esc clears; `2304` matches the code), "Current file" on util.ts (0 rows); the status bar's totals unchanged (`statusbar=`); phase 2: the choice is back (workspaces.json). |
| `07_settings_1280`, `08_settings_1920` | The settings page at 1280×800 / 1920×1080: every category (`catN.png`), End / Home / Page Down (`STATE settings-list`), lsp_start's description cut at four lines and shown whole on hover (`hover_long.png`), a toast above the footer buttons (`toast.png`). |
| `09_replace_in_files` | ⇧⌘H: the Search view with its Replace field focused (`STATE search: … focus=Replace`); ⌥⌘F still opens in-file Replace. |

`perf.sh` on 2 Dec (debug build, one binary, the cache off / on, two runs
each, a busy machine — other agents' instances running; p50 / p95 ms):

| | 1 pane | 2 panes | 4 panes |
| --- | --- | --- | --- |
| typing, cache off | 5.16 / 5.54, 5.16 / 6.63 | 6.50 / 8.02, 6.50 / 7.73 | 5.82 / 7.18, 5.87 / 7.22 |
| typing, cache on | 5.22 / 5.61, 5.24 / 5.59 | 5.20 / 6.50, 5.63 / 5.87 | 3.92 / 5.55, 4.00 / 5.48 |
| scrolling, cache off | 3.89 / 8.52, 3.91 / 8.60 | 7.33 / 12.46, 9.02 / 14.10 | 9.34 / 12.40, 3.67 / 3.96 |
| scrolling, cache on | 2.18 / 7.13, 2.40 / 4.91 | 2.99 / 8.35, 2.65 / 7.97 | 3.58 / 7.31, 3.10 / 6.83 |

(The 1-pane rows run the same code either way: their spread is the noise.
The 4-pane typing pane is a quarter of the window, so less to draw.)

Not covered by a script: a server that answers completion with fewer than
five items (words merged below them: the path is `words_after_answer`);
Markdown with marksman starting; the lightbulb with ESLint and TypeScript
answering together; the settings page below 720 px wide.
