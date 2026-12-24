# Editor panes — QA scripts

Each test drives the real app (scripted input, `IDE2_SCRIPT`) against a fresh
copy of `project/` (plain `.conf` files, a JSON file, a long file; `08` uses
`qa/lsp/project-ts` through `08_definition_side.project`). A test can have
several **phases**: each phase is a new launch against the *same* project copy
and config dir, so what a phase finds is what the app saved and restored. Build
first (`cargo build -p ide-app`), then from the repo root:

    qa/panes/run.sh            # every test
    qa/panes/run.sh 05 06      # some
    qa/panes/perf.sh [OUT]     # typing latency with 1, 2 and 4 panes

`run.sh` works like `qa/tabs/run.sh`: output in `$OUT/NN/` (`OUT` defaults to
`/tmp/ide2-panes-qa`), the config dir is fresh per test, the window is
1400×900 and invisible (`IDE2_BACKGROUND=1`), `NN_name.N.sh` runs before phase
N, and every line of `NN_name.expect` (`N regex` must match phase N's log,
`N !regex` must not) is checked. Set `RUNSLOT` to a launcher wrapper if
launches must be rationed.

| Test | What it shows |
| --- | --- |
| `01_grid` | A 2×2 grid (Split Right, Split Down twice): the rects of the four panes, two dividers; a click in each pane's text and typing lands in that pane's file only (`BUF`). Screenshots `01_grid.png`, `01_typed.png`. |
| `02_nested` | Right, down inside it, left of the new one, up above the first: five panes; Focus Left / Right / Up / Down Editor Group pick the nearest pane on that side (the one overlapping most), Next / Previous in reading order; Reset Editor Group Sizes; Toggle Maximize (the pane fills the area, no dividers) and ⇧Esc back. |
| `03_dividers` | Dragging the vertical and a horizontal divider with real mouse events, and past the window's edge: a pane keeps 180 × 120; Reset sizes. |
| `04_close_order` | Close Editor Group from different places in a 2×2 and a nested layout: the pane that takes the room gets the focus, ids stay dense; closing a pane's last tab closes the pane. (Every order of closing five panes is a unit test: `panes::tests`.) |
| `05_drag` | A tab dragged onto another pane's middle (moves there), onto an edge (a new pane on that side), onto a strip with ⌥ (a second view, the tab stays), onto its own pane's middle (nothing); a file dragged from the explorer onto a pane's left edge (new pane). `05_drop_zone.png` shows the drop indicator. |
| `06_session` | Phase 1: a pane on top (divider dragged), two below, a pin, a preview, second views, unsaved text. Phase 2: all of it back, through hot exit too. Phase 3: an old two-group session (no tree, `ratio` 0.3) comes back side by side at 0.3. |
| `07_vim` | `:sp` splits down, `:vs FILE` right, `ctrl-w h j k l`, `ctrl-w H` / `J` (the pane to an edge), `=`, `_` / `|` (maximise), `:q` (the pane goes, its tabs join a neighbour), `:only`. |
| `08_definition_side` | (TypeScript server) Open Definition to the Side: `formatPrice` → `util.ts:2` in a new pane on the right; from the left pane again → the same right pane; ⌘⌥-click on `Circle` → the picker, then `shapes.ts` on the right. `08_definition_side.png`: the left pane, unfocused, keeps its squiggles, inline problems and inlay hints. |
| `09_every_pane` | Whitespace marks and a ruler on; three panes; the two without focus still draw the expanded git change (Stage / Revert), the change bar, a fold, a breakpoint, a selection, find matches (a second view of the searched file), sticky scroll (`data.json`), the minimap. `09_every_pane.png`. |
| `10_session_all` | (post-merge QA) Phase 1: six panes — a pin, a preview, a PDF tab (`guide.pdf`, copied from `qa/polish`), a second view of unsaved `delta.conf`, an unsaved edit typed into gamma.conf's work-tree diff (the diff opens the file's own tab to hold it), a pane holding only the Project Diff — and zen mode on at quit. Phase 2: zen mode is kept (on again after the restart, as VS Code's `zenMode.restore`; it was not before accept2) and leaving it brings back the side bar it hid; pin, preview, both unsaved delta views and gamma's edit come back; the PDF tab comes back (it was dropped from the session, and its view could not be made before the window existed); the Project Diff's pane does not come back empty. |
| `11_gutter_all` | (post-merge QA; pyright) Line 4 of `tests/test_calc.py` carries a run mark, a breakpoint, a problem dot, a git bar and a fold chevron: the Tests zone is x 289–303, x 311 sets the breakpoint and nothing else, x 345 folds, x 352 (the bar) opens the change; with the blame column on every zone moves right by 230; a 400 px pane has the same zones at its own x. Shots `11a`–`11d` (`11d`: a five-digit line number runs over the breakpoint dot — reported, not fixed). |

Script hooks (`cmd panes:…`, `panes_app::panes_test_hook`): `dragdiv:K:POS`
(divider K, in `dump` order, to window x / y), `dragtab:NAME:X:Y` (press on tab
NAME, move to (X, Y), let go; `NAME+alt` holds ⌥ while dropping), `dropfile:REL:X:Y`
(the explorer drop path for REL at (X, Y)), `focus:G`, `click:G` (column 0 of
the second row of pane G). `dump` adds `STATE panes` (count, focused, zoom, the
tree as `row(ratio: a, b)` / `col(…)`), `STATE pane G` (rect, tabs, file shown,
top line, rows, columns, horizontal scroll) and `STATE panedividers`.

Not covered by a script: a real ⌥ key held while dragging from the explorer
(the explorer drop opens files; ⌥ there copies files in the tree, not views);
⌘1…⌘9 still go to the n-th tab (not the n-th group).
