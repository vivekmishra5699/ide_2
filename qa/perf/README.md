# Speed on large inputs — measurement scripts

Everything here drives the optimised build (`target/profiling/ide2`, build it with
`…/work/bin/cb build --profile profiling -p ide-app`) through `IDE2_SCRIPT`, in background
windows with an isolated config dir and no language servers (none installed, none on PATH)
unless a scenario says otherwise. Timings are noisy on a shared machine: use `--runs 3` and
compare medians, back to back with the binary you compare against (`--bin`).

## Inputs (deterministic)

```
IN=/some/scratch/dir
python3 qa/perf/gen.py files   $IN/files        # rust/ts/py at 1k, 20k, 200k lines; minified.js (5 × 200 KB
                                                #   lines); big.json (4 × 120 KB lines); 300 MB log; paste10k.txt
python3 qa/perf/gen.py project $IN/proj1k 1000  # source tree + ignored node_modules + .gitignore + a 10,000-entry
python3 qa/perf/gen.py project $IN/proj20k 20000#   folder (`wide/`, n/2 entries for small projects)
python3 qa/perf/gen.py project $IN/proj200k 200000
python3 qa/perf/gen.py gitrepo $IN/gitrepo      # 3,000 files, 2,000 modified + 2,000 untracked, big.py edited
```

## Runs

```
python3 qa/perf/bench.py $IN $OUT [--only NAME,…] [--runs N] [--bin PATH]
qa/perf/startup.sh PROJECT [BIN] [TABS_DIR N]     # first frame, startup marks, scan, stalls, peak footprint
qa/perf/run.sh SCRIPT.txt PROJECT [OUT]           # one ad-hoc script (`@IN@`, `@OUT@` substituted)
```

`bench.py` scenarios (`--only` takes substrings): `file:<name>` (open, type at start/middle/end,
wheel, end/start, scrollbar drag, go to line, find typing, fold/unfold all, minimap toggle,
select all + indent and undo, paste 10k lines + undo/redo, 1,000 cursors, 5,000 diagnostics
published + typing with them, split view + typing) for each generated code file; `typing:<name>`
(the keystroke path alone, fresh state: plain, 1,000 cursors, split); `longlines`; `log300`;
`project:proj1k|proj20k|proj200k` (startup idle, file finder open + per keystroke, command palette,
project search per keystroke + time to results, explorer); `git`; `panels` (Problems with 50,000
diagnostics: publish, open, scroll, typing; 50 tabs; tab switching); `terminal`.

Each row prints `busy` per frame — all UI-thread work between two frames (input handling, worker
results, timers) plus the frame, minus the wait for a drawable — as p50 / p95 / max ms, and the worst
`stall` (one handler over 50 ms) with what it was. The `file:` scenarios run their steps in one
session, so later rows carry the state of earlier ones (a pasted block, a selection); `typing:` rows
start fresh.

## Functional checks (real input, compare with a build before a change)

* `scenarios/highlight_edits.txt` — block comment opened and closed above the visible code,
  strings with multi-byte text, undo/redo, 200 cursors, a 10,000-line paste and its undo, select
  all + indent and its undo, a minified file: after each step `STATE hlcheck: … mismatches=0`
  (the colours on screen equal a fresh parse of the text).
* `scenarios/long_lines.txt` — horizontal scroll far into a 200 KB line, typing at column
  100,000, word wrap: look at the screenshots.
* `scenarios/lsp_sync.txt` (with `LSP=1`, pyright) — bursts of edits with emoji / accents /
  CJK before undefined names: the `STATE diag` positions (expected values in the file).

## What the app reports (also outside these scripts)

* `IDE2_PERF=1`: `perf[LABEL]` (renderer only, as before), `busy[LABEL]` (see above) on
  `cmd perf:report:LABEL`; `stall[…]` lines for any handler over `IDE2_STALL_MS` (default 50).
  Without `IDE2_PERF`, a handler over 100 ms is logged as a warning (`UI thread blocked …`).
* `search "q": N results in T ms over F files` (info log) when a project search completes.
* `slow highlight …` (warn) when highlighting takes over 16 ms in a frame.

## Hooks (`cmd perfh:…`, `perf_probe.rs`)

`perfh:paste:PATH` (paste a file's text as ⌘V would, without the system clipboard),
`perfh:diags:N` (N diagnostics for the active file through the real publish path),
`perfh:cursors:N` (N cursors on consecutive lines), `perfh:mark:LABEL` (`TIMING LABEL at T ms`),
`perfh:resize:WxH`, `perfh:tabs:DIR:N` (open N files of DIR), `perfh:hlcheck` (on-screen colours
against a fresh parse: `STATE hlcheck: lines=N mismatches=M first_bad_line=…`).
