# The debugger for the person at the keyboard — QA scripts

Each script drives the real app (an invisible background window, an isolated
config dir, `ZDOTDIR` pointing at an empty folder) on a fresh copy of a fixture
and prints `STATE dbg …` / `STATE debug …` / `STATE console …` lines from
`dump`. Build first (`cg build -p ide-app`), then for example:

```
DEBUG_TOOLS=/path/to/tools qa/debug/run.sh 02_conditional_logpoint_hit.txt /tmp/somewhere/o2
LAUNCH=1 qa/debug/run.sh 07_launch_json.txt /tmp/somewhere/o7
qa/debug/run.sh 09_rust_build_first.txt /tmp/somewhere/o9 rust-bad
qa/debug/run.sh 05a_breakpoint_ui.txt /tmp/o5 && KEEP=1 qa/debug/run.sh 05b_breakpoints_saved.txt /tmp/o5
```

Debug adapters are never downloaded by these runs: `DEBUG_TOOLS` (default: the
real config's `tools/`) must hold `py/` (a virtualenv with debugpy) and
`js-debug/` (an unpacked vscode-js-debug DAP release); it is symlinked as the
run's `cfg/tools`. Only Python (debugpy) and Node (js-debug) are debugged:
lldb / Delve launches are recorded, never started (`IDE2_DEBUG_DRYRUN=1` from
`run.sh`, and `cmd dbg:dryrun`), because macOS asks for a password for them.
The attach tests start their own processes (`node wait.js`, `python -m debugpy
--listen 127.0.0.1:5679 spin.py`), pick them by pid only (`dbg:pickpid`), and
kill them afterwards.

Fixtures: `proj/` (Python and Node programs, `hover.py` with a problem on line 7, `caller.py` calling `helper.py`; `launch-vscode/` becomes its
`.vscode/` with `LAUNCH=1`), `rust-ok/`, `rust-bad/` (a type error), `bare/`
(one Python file, no `launch.json`).

| Script | What it shows (verified on 2 Dec 2026) |
|---|---|
| `01_toolbar_pause.txt` | F5 on `spin.py` (never stops): the floating toolbar over the editor; F6 pauses (`count=83`, frame `<module>`); the toolbar's Step Over steps (line 4 → 5), Continue runs, its Pause pauses again, Stop ends the session. The "thread 1" chip lists the threads. Shots `01_running.png`, `01_paused.png`. |
| `02_conditional_logpoint_hit.txt` | Python: `if n == 7` on line 8 stops once, with `i=2 n=7`, and the program then runs to the end; the logpoint on line 9 prints `i=0 n=3 total=3` … `i=4 n=11 total=35` in the Debug Console without stopping; hit count `4` on line 8 stops with `n=9`. Gutter glyphs: conditional / logpoint. |
| `03_exceptions.txt` | debugpy's filters as checkboxes (Raised / Uncaught / User Uncaught, Uncaught on by default): `crash.py` stops on the uncaught `KeyError` (`key='missing'`) after the caught one; with Raised ticked it stops on the caught one first (`key='caught'`). |
| `04_watch_hover_values.txt` | Watches `total`, `n * 2`, `items` (expanded: `0=3` … `len()=5`), `nope_undefined` (shown as `NameError`) re-evaluated at the next stop (`total` 0 → 3); hover on `total` → `3 (int)`, on `items` → expandable popup; Copy Value records `3` (a background run does not touch the clipboard); Evaluate Selection prints `total` / `3` in the Debug Console; Set Value `total=100` (Variables and the watch show 100); Run to Cursor on line 9 stops there once (`total=105`) and the program then runs to the end. |
| `05a_breakpoint_ui.txt` | Right-click in the gutter: Add Breakpoint / Conditional… / Logpoint… / Hit Count…; the inline editor (Expression / Hit Count / Log Message chips) takes `n > 4`; on an existing breakpoint the menu is Edit… / Disable / Remove; a disabled breakpoint is grey; the Breakpoints list (checkbox, glyph, file, condition, line; click jumps, ✕ removes); inserting a line at the top moves every breakpoint down one, undo moves them back; Disable All greys them all. |
| `05b_breakpoints_saved.txt` | Same config, new app (`KEEP=1`): the breakpoints come back with condition, log message and disabled state (`<config>/debug-state.json`); Remove All empties the list. |
| `06_restart.txt` | Restart from the toolbar (new adapter, new program) stops at the same breakpoint again with `i=0`. |
| `07_launch_json.txt` | `LAUNCH=1`. The picker lists `launch.json`'s five supported entries first (the `chrome` one is left out), then the detected targets; "Py: loop with args" reaches the program with `--name proj 'two words'`, `GREETING` from `env` over the `envFile`'s, `FROM_ENVFILE` from the file (watches at a breakpoint and the program's own print); F5 later reruns it (remembered); a failing `preLaunchTask` prints its output and starts nothing; a passing one runs first. |
| `08a_node.txt` | js-debug: `n === 7` stops once (`n=7`), logpoint `i={i} n={items[i]}` prints without stopping, watches `total` / `items` (expandable), hover `total` → `8 (number)`; with Uncaught Exceptions ticked `crash.js` stops on the `TypeError`. Breakpoints in a script that is not loaded show as not placed (hollow). |
| `08b_node_launch_attach.txt` | `LAUNCH=1`. "Node: count with args" gives the program `a1,b2` and `GREETING=hi node`; "Node: attach to a process" (`${command:pickProcess}`) lists the `node wait.js` started by `run.sh`, picking it attaches (SIGUSR1 + inspector port 9229), F6 pauses it in `beat` (`wait.js:4`), Stop ends it. |
| `09_rust_build_first.txt` | Run with `rust-ok` and `rust-bad`. F5 on a Rust file runs `cargo build --bin NAME` first; `rust-ok` would then launch lldb on the binary just built (`WOULD-LAUNCH lldb program=…/target/debug/hello-dbg`); `rust-bad` shows `error[E0308]` and the exit status in the Debug Console and launches nothing. |
| `10_add_configuration.txt` | Run with `bare` and `rust-ok`. "Debug: Add Configuration…" writes and opens a starter `launch.json` (Python: current file + attach on 5678; Rust: lldb with `preLaunchTask: cargo build`); starting its first entry runs it (Rust: builds, then the lldb launch is recorded). |
| `11_call_stack.txt` | `deep.py` recursion: all 16 frames are listed (not cut at 10); picking frame 12 shows its `n=12`; the frame's other scopes (Globals) are groups to expand. |
| `12_attach_python.txt` | "Debug: Attach to Process…" lists the `python -m debugpy --listen 127.0.0.1:5679 spin.py` started by `run.sh` (macOS shows it as `…/MacOS/Python`); picking it connects to that program's own adapter; F6 pauses it (`count=229`); Stop ends the session. |
| `13_hover_vs_problems.txt` | (post-merge QA) Paused in `hover.py:7`: resting on `size` shows the debugger's value (`size@5:5=12 (int)`); resting on `undefined_thing` (Pyright: not defined; the debugger's evaluation fails with `NameError`) shows the problem hover and Pyright's hover, as when not paused (before the fix: nothing at all). Shots `13_value.png`, `13_problem.png` (inline problem and inline values side by side on line 7). |
| `14_breakpoints_follow_rename.txt` | (post-merge QA) Breakpoints follow their file through explorer renames / moves: `loop.py:8` and the conditional `loop.py:9` become `renamed.py:8` / `renamed.py:9 if(i > 1)`; `crash.py:3` (its tab closed) moved to `sub/crash2.py:3`; F5 on `renamed.py` stops at line 8; `debug-state.json` holds the new paths (before the fix they stayed on the old, gone paths). |
| `15_preview_save_find_paused.txt` | (post-merge QA) Paused in `loop.py:8`, an explorer click puts `count.js` in the preview tab (the tree has the keyboard); F10 steps to `loop.py:9`, brings `loop.py` to the front and gives the editor the keyboard (the typed comment lands in `loop.py`, ⌘S: `Saved loop.py` while paused); the find bar opens under the floating toolbar (`15_find_and_toolbar.png`: they touch, no overlap of controls); ⌘F from the Debug Console opens the editor's find bar. Then F11 from `caller.py:3` into `twice` opens `helper.py` (not open before) in the preview tab at line 2 (before the fix the editor stayed on caller.py). |
| `16a_hot_exit_breakpoints.txt`, `16b_…` | (post-merge QA; 16a, then `KEEP=1` 16b on the same OUTDIR) a breakpoint on `loop.py:8`, two unsaved empty lines at the top move it to 10; quit (hot exit keeps the text); the next launch restores the text and the breakpoint stays on line 10 (`total += n`); saved and run, F5 stops there with `i=0`. Before the fix the restore counted as an edit and moved the breakpoint to 12 (`return total`). |
| `17_wrapped_runto_vim_field.txt` | (post-merge QA; `IDE2_WINDOW_SIZE=900x900`) word wrap on (⌥Z), paused at `loop.py:20`: a click on the second row of the wrapped line 24 puts the caret on 24 (`cursor=24:70`) and Run to Cursor stops at `loop.py:24`; with vim mode on, a right-click at line 25's row (y 622, below line 24's three rows) and Add Conditional Breakpoint… take `t > 1` + Enter from the keyboard (`loop.py:25 if(t > 1)`). Note: the `dbg:gutter:LINE` / `dbg:hover:LINE:COL` hooks compute y without wrapping or expanded hunks; use real clicks there. |
| `18_toolbar_sticky_switcher.txt` | (post-merge QA; `IDE2_WINDOW_SIZE=900x700`) paused in `main()`, the editor scrolled: the floating toolbar (y 65–97, over the breadcrumb row) and the sticky `def tally(items):` row (y 92–112) only touch; the ⌃Tab switcher opens below the toolbar (`18_sticky.png`, `18_switcher.png`). Visual check only. |
| `19_panes_hover_bp.txt` | (qa2-nav) Paused in `hover.py:7`, a split puts `loop.py` in a focused right pane: resting on `size` in the LEFT, unfocused pane (`cmd dbg:hoverpane:0:5:6`, the pointer path with that pane's geometry) shows `STATE dbg hover=Some("pane0:size@5:5=12 (int)")` without moving the focus, the popup under the word in that pane (`19_hover_unfocused.png`; before: no value — the hover measured only the focused pane — and once drawn, clamped into the focused pane). 2×2 with the lower left focused: the floating toolbar sits on that pane's breadcrumb row (`19_toolbar_2x2.png`; before: on the top row, over the upper pane). |
| `20_narrow_condition.txt` | (qa2-nav; `IDE2_WINDOW_SIZE=900x900`) Two panes of ~300 px: Add Conditional Breakpoint… in the left one opens a band that stays in the pane with the field under the chips (`20_condition_narrow.png`; before: at least 240 px wide and no field drawn — typing went into an invisible field); `n > 4` + Enter → `loop.py:8 if(n > 4)`. A click in the RIGHT, unfocused pane's breakpoint lane (x 619, y 182) sets `hover.py:5` in that pane's file. |

Script hooks (`cmd dbg:…`, see `debug_ui::dbg_hook`): `dryrun`, `cond:LINE:EXPR`,
`hit:LINE:N`, `log:LINE:MSG`, `add|remove|enable|disable|edit:LINE`,
`gutter:LINE` (right-click the gutter), `menu:LABEL` (pick from the open
menu), `watch:EXPR`, `unwatch:N`, `expand:watch|var|hover:ROW`,
`hover:LINE:COL`, `hoverpane:G:LINE:COL` (in pane G, focused or not), `runto:LINE`, `setvar:NAME:VALUE`, `copyvar:NAME`,
`exc:FILTER`, `config:NAME`, `attach:PID`, `pickpid:PID`, `type:TEXT` (fill the
open inline field and press Enter), `point:ZONE`, `scroll:PX`. Click zones are
`Dbg(…)` (`clickzone Dbg(Tool(0))` = continue / pause).
