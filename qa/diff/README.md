# Diff views — QA

Side by side and unified diff tabs, the structural mode, Project Diff,
Compare with Branch, every older diff tab in the new view, blame card and
column, and the small extras (ignore whitespace, compare two files, diff the
clipboard). Code: `crates/app/src/diff_model.rs` (rows, word ranges, folds),
`diff_syntax.rs` (structural), `diff_git.rs` (texts of many files),
`diff_tab.rs` (App side), `diff_tab_view.rs` (drawing, a child of the
renderer), `blame_ui.rs`.

Each script runs the real debug build in the background
(`IDE2_BACKGROUND=1`, through `$W/bin/runslot` when it exists) against a
fresh scratch repository made from `project/` with a bare remote, a fresh
config dir and `GIT_CONFIG_GLOBAL` pointed at a scratch file:

    qa/diff/run.sh qa/diff/01_side_by_side.txt          # OUT defaults to $W/tmp/diff/qa-01_side_by_side
    qa/diff/run_all.sh                                   # all of them, a summary of the CHECK lines

`SCRIPT.setup.sh` makes the changes before the app starts, `SCRIPT.env`
adds environment (`IDE2_WINDOW_SIZE`, `IDE2_PERF`, `DIFF_SETTINGS` = more
`settings.json` entries), `SCRIPT.check.sh` prints `CHECK` lines from git
afterwards. Assert on `STATE diff …`: `mode=` / `algo=` (text or
structural, and why it fell back), `files: rel:STATUS+added-removed cCHANGES`
(`S:` / `U:` = staged / unstaged section), and `rows:` — the display lines
from the top: `L12|R13~` is old line 12 beside new line 13, changed; `L-|R4+`
a new line beside a filler; `L29|R--` an old line beside a filler; `m`
moved; `#file` a file header, `…17` a fold of 17 unchanged lines,
`[staged:7]` a section.

| Script | What it checks |
|---|---|
| `01_side_by_side` | Aligned rows with fillers (`L-|R4+`, `L29|R--`), word ranges (`marks=`), next / previous change (`diff:next`, ⌥F5, ⇧⌥F5 → cursor 26, 31, 26), the mode switch by its zone (Unified: removed rows above added ones; back to side by side). Shots `01a`, `01b`. |
| `02_edit_save` | The work-tree diff opened from Source Control (`GitOpen(0)`); a click 10 cells into new line 26 puts the caret at `26:13` (12 at 8.4 px cells); typing there marks the tab and the file's own tab modified (`link=true`); ⌘S saves (`Saved app.py`); a line typed in the file's own tab shows in the diff (`L2|R2~`); ⌘S from the diff saves that too. CHECK: line 2 and line 26 on disk. |
| `03_hunk_staging` | Stage (change 1 of the work-tree view: it leaves the view), Stage again, Revert (an edit of the file, saved), the staged view (HEAD ↔ Index) and Unstage there. CHECK: `git diff --cached` has the discount change but not the removed function; the work tree still has it; `import sys` gone. |
| `04_every_diff` | A commit (View History → Enter), File History (the file's section first), a stash (Git: Show Stash…), Claude's proposed edit (stub CLI in Ask mode: review tab with Accept / Reject in the tab strip; narrow with the chat open → unified), the Timeline's then ↔ now. Shots `04a`–`04e`. |
| `05_project_diff` | 40 modules (6 staged, one changed again after staging), a deleted and an untracked file: sections, headers, folds; 30 scroll steps with `IDE2_PERF` (`perf[projectdiff-scroll]`); ⌥F5 across files; Enter opens `gen/mod01.py` at line 33; Stage `mod10.py` from its header (CHECK: staged list); collapse a file, open a fold. |
| `06_narrow_wrap_branch` | 1100×800: side by side falls back to unified (rows `L25|R--`, `L-|R26+`), side by side again with the sidebar hidden; soft wrap (⌥Z) keeps both sides on the same rows (shot `06c`); sideways scroll moves both sides (shot `06d`); Compare with Branch… → `source=Branch`. |
| `07_structural` | A reformatted and reordered TypeScript file and Python file: text mode marks the reformatted lines and shows the swap as removed + added; Structural (`algo="Structural · TypeScript"`, `moved=2`) leaves reformatting unmarked, shows the swapped function as moved with where it went, marks only renamed identifiers (`total` → `sum`, `grand` → `grand_total`). Shots `07a`–`07d`. |
| `08_blame` | Inline blame on (`DIFF_SETTINGS`): pointer on the inline blame → the card (`card=Some("L17 624f59e7 Ada Lovelace <ada@example.com> 2026-11-20 10:30 +0100 | Rename load to load_items")`); Copy SHA (toast); Open Commit → the commit's diff tab; Git: Toggle Blame Column (`column=true`) and its card on a column row. Shots `08a`–`08d`. |
| `09_extras` | Ignore whitespace (toolbar): the reindented `main()` stops being a change (`c1`, `ws=true`); explorer right-click → Select for Compare / Compare with Selected (entries clicked by label, `diff:ctx:`) → `source=Files`; Diff Clipboard with Selection. |
| `10_two_panes` | Two work-tree diffs in two panes of the pane tree (top: app.py, bottom: shapes.ts), each with its own toolbar; the wheel over the unfocused pane scrolls it (`top=28`); a click on a row of the other pane focuses it and puts the caret there (`cursor=30:23`). Shot `10a`. |
| `11_typing_perf` | `IDE2_PERF`: typing in the file's tab vs in the editable diff of a 6,000-line file (the diff is redone on each edit): `perf[typing-in-file]` p50 5.8 ms, `perf[typing-in-diff]` p50 6.6 ms (debug build). |
| `12_diff_panes` | (post-merge QA) Split of the work-tree diff: the new pane gets a second view of the same diff (it was a plain view of the new side's text at the file's path); an edit in one view reaches the other and the file's own tab; ⌘S from the second view saves; ⌥F5 moves there; a change staged from one view leaves both; vim `o` edits through it; ⌘I goes to the file's own tab; a diff tab moved to another pane stays a diff. Split of Claude's proposed edit, of a commit and of the Project Diff: diff views too (`source=Single { editable: false…}`, `Commit`, `Project`); ⌘S in the proposal's second view writes nothing; Reject closes both views. CHECK: disk, index, notes.md. |
| `13_perf_big` | (post-merge QA, `IDE2_PERF`) `busy[…]` (the whole UI thread per frame) and `perf[…]` (drawing): typing (one key per frame) and wheel scrolling in a 14,000-line file with 1, 2 and 4 panes showing it; typing in the editable work-tree diff of a 6,000- and a 30,000-line file; scrolling the Project Diff of 200 files. Debug build, 2 Dec, busy p50: typing 1 pane 4.5 ms, 2 panes 25 ms, 4 panes 19 ms; scrolling 7 / 37 / 33 ms (the panes show the file at different places: they share one highlighter and colour cache per file, so each frame colours both windows again — reported; with both views at the same place typing in 2 panes is 6.4 ms); 6k diff 7.3 ms, 30k diff 26 ms (the diff is redone per keystroke: ~3 / ~21 ms of it); opening the 30k diff stalls 860 ms; Project Diff (200 files) scroll 1.7–5.5 ms. |
| `14_project_hunks` | (post-merge QA) Project Diff per-change buttons: Unstage b.py's staged change, Stage one of a.py's two changes, Revert c.py's change on disk — refused with a toast while c.py has unsaved edits in a tab, done after Undo; the view follows each (`files:` lines). CHECK: index and disk. |
| `15_smooth_diff` | (post-merge QA, `IDE2_SCROLL_TRACE`) Smooth scrolling in diff tabs, which scroll their own rows (the editor glide left them alone and drew frames with no motion): ⌥F5 to a far change, a wheel notch and the Project Diff glide (`SCROLLANIM frame=… diff=…`) and end on the target (`SCROLLANIM end diff=… top=N` = `STATE diff: top=N`); 1 frame when idle after; a trackpad scroll starts no glide. |
| `16_twin_idle` | (post-merge QA, `IDE2_PERF`) A second view of an unsaved 14,000-line file in another pane: idle draws nothing (it drew ~130 frames a second: each view synced the shared highlighter with its own buffer version, and the re-parse's redraw had the other view sync). |
| `17_jump_cross` | (post-merge QA) Jump labels (⌥⌘J + d) where other tracks draw, shots `17a`–`17d`: below an expanded change in the unfocused left pane (a row too high before), with the blame column on (they landed in it, 230 px left), in a work-tree diff tab (the editor's rows and the old side's x before; now only the new side's text, from the rows drawn), CJK text in a 400 px pane; `s` jumps into the diff tab (`cursor=5:6`). |

Hooks (`diff:` in `cmd`, `diff_tab::diff_test_hook`): `mode:unified|side_by_side|structural`,
`ws`, `next`, `prev`, `hunk:F:C:stage|unstage|revert`,
`file:F:stage|unstage|revert|open|collapse`, `fold:F:ROW`, `top:N`,
`cursor:N`, `reveal:S|U|-:REL`, `open`, `project`, `branch:NAME`,
`stash:NAME`, `files:A:B`, `blamehover:N` (pointer onto the N-th blame text
drawn), `ctx:LABEL` (click the open context menu's entry by its label).
`dump` prints `STATE diff …` and `STATE blame …`.

02 also drags a selection on the right side; 05 clicks the scrollbar track.
Not covered by scripts: the blame column at narrow widths (it stays off
below 550 px of editor). Diff tabs do not glide with smooth scrolling (they
scroll by whole rows; smooth scrolling leaves them alone).
