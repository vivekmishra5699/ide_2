# Resource Meter QA

`run.sh SCRATCH_DIR [NN_name.txt…]` sets up a TypeScript + Python project and
config folders in `SCRATCH_DIR` (language servers are linked from the real
config folder, never installed), then drives the real app (background window,
`IDE2_CONFIG_DIR` = the scratch config) with each script. For every `dump` it
prints the meter's `STATE resources` / `STATE res-row` / `STATE res-group`
lines next to what `footprint` and `ps` report for the same pids, and
`process gone (ps)` / `STILL RUNNING` for every pid that left the meter.
Build first: `…/bin/cb build -p ide-app`.

| script | what it shows |
|---|---|
| 01_meter | TS + Python servers, a terminal running `node server.js`: rows, footprints equal to `footprint`'s, the TS server's tsserver children |
| 02_sleep_wake | clicks **Sleep** on the TypeScript row (its 4 processes gone), focuses `app.ts` (wakes: new pids), then hover (`(parameter) user: User`) and completion after `console.` work, and new diagnostics arrive |
| 03_hibernate | `IDE2_HIBERNATE_SECS=8`: the hidden TS server falls asleep by itself, the visible Python one doesn't; Python slept by hand shows `pyright · asleep` (state 3) in the status bar; typing in `main.py` wakes it |
| 04_extensions | two fixture extensions (`costly`, `quiet`) in the host: per-extension rows with measured CPU, call counts and the ≈ load estimate; **Disable** on `quiet` |
| 05_browser | browser panel on the local server: the WebKit content process (`_webProcessIdentifier`) and the GPU / Networking helpers (process pool / data store) |
| 06_actions | **Restart** Python (new pid), **Stop** the dev server under the terminal, **Close** the terminal, **Sleep idle servers** |
| 07_debug | Python debugging (debugpy from `$DEBUG_TOOLS`, default the real config's `tools/`, linked as the scratch config's `tools`; skipped without it — a test never installs one): the adapter row and the debuggee under its terminal; **Stop** |
| 08_claude | opens the Claude panel (the CLI starts, no message is sent), **Sleep** it, reopen the panel (it starts again) |
| 09_intro_light | first-run explanation (Ctrl+Shift+M), **Got it**, light theme |

Idle cost: `python3 idle_measure.py BIN PROJECT CFG idle_closed.txt LOG` (and
`idle_open.txt`, `idle_asleep.txt` — both servers asleep, the asleep server's
file on screen) prints CPU (ps and `proc_pid_rusage`) and wake-ups over a 20 s
idle window, and the frames drawn (`IDE2_PERF=1`). With `IDE2_LOG=info` every
wake is logged with its cause: `resources: waking pyright (asleep 2m, Hover,
from crates/app/src/main.rs:…)`.

Harness hooks (`cmd res:…`): `show`, `sample`, `hibernate`, `sleep-idle`,
`sleep:KEY`, `wake:KEY`, `restart:KEY` (KEY = `typescript`, `python`, … or
`claude`), `act:ROWKEY:Action`, `toggle:ROWKEY`, `auto:MINUTES`. Click zones
print as `Resource(Act(lsp:typescript, Sleep))`, so `clickzone` can press any
row's button. `dump` prints `STATE resources:` plus one `STATE res-row` per row
and one `STATE res-group` per measured group (pid:name:footprint KB).

## Added by the QA pass after the merge

| script | what it shows |
|---|---|
| 10_sleep_users | TypeScript put to sleep before each of: typing `con` (completion list arrives once the server is up — retried), hover, F12, ⌘-click (pointer moves, then clicks), ⇧F12 references, F2 rename, code actions, ⌘⇧O symbols, an edit that fixes an error (diagnostics update). Each line `resources: waking … (cause, from file:line)` names what woke it. |
| 11_host_restart | (cfg-ext) Python asleep with `main.py` not on screen; **Restart Extension Host** must leave it asleep (it used to start every server of every open file); bringing `main.py` to the front wakes it. |

`verify.py` now also reads the log (stdout: `resources: waking … (cause, from file:line)`) and prints `STATE completion /
hover / actions / popups / editor` and the wake lines.
| `lookup_after_wake.sh SCRATCH [N]` | Code Canvas fixture: TypeScript asleep, then F12 on `perimeter` (must land in `shapes.ts:38`) and canvas ⌘-click on `area` (card `shapes.ts:17`), N times; and N times awake (no retry, no delay). A freshly woken server answers from the file alone (the import line) until its project loads: the app asks again (300 ms, 0.7 s, 1.5 s, 3 s) while the caret / canvas stays. Then `context_menu_asleep.txt`: right-click with the server asleep — Go to Definition, Find All References, Rename Symbol, Format Document, Code Actions → "Move to a new file" — each wakes it and completes. |
| `strip_overflow.sh SCRATCH` | 1000×700 with sidebar, browser and Claude open, Terminal active: the strip's "…" button (tooltip "More panels") lists the tabs left out; each is reached by clicking "…" and its row. |

Closed meter: one sample every 30 s, in-process (`proc_pid_rusage`,
`proc_listchildpids`, `proc_pidinfo`; no `ps` / `footprint` processes): 0.35–1.5 ms
on the worker thread, 0.3–0.6 ms on the UI thread (debug build; `IDE2_LOG=debug`
logs `resources: sample taken in … µs`).
