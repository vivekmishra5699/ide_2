# Acceptance checks for the speed-and-memory pass (idle draws nothing × lazy servers × large inputs)

Driver: `OUT=/scratch/dir qa/perf-accept/run.sh NAME PROJECT SCRIPT [SETTINGS_JSON]` runs the dev build
(`BIN=` to override; `NOSRV=1` = no language servers) in a background window with a fresh config dir,
`IDE2_EVENT_TRACE=1 IDE2_GPU_TRACE=1`, and leaves `$OUT/runs/NAME/log.txt`. Replace `@PASTE@` / `@SHOTS@`
in the scripts first. Projects: a copy of the perf pass's `proj-web` (Vite + React, TypeScript 7) with
`git init`, plus `src/sync.ts`, `src/crlf.ts` (CRLF), `scripts/sync.py` (see the brief's report for how
they were generated: 39 lines `export const vN: number = N;` / `vN = N`).

Hooks added for this: env `IDE2_EVENT_TRACE=1` prints `EVT <worker result> redraw=<frames asked> at <ms>`,
`INPUT <kind> at <ms>` for real (non-script) pointer/key/focus events, and `AT <ms>` after each script
step; `STATE caret: visible= focused=` in `dump`; `cmd focus:on|off` now holds against real focus events.

* `python3 an.py LOG [-t]` — frames per `wait` window (with frame offsets), results that asked for no
  frame, results never followed by a frame; flags windows that saw real input (the owner moving the
  mouse over a test window), which must be rerun.
* `python3 synccheck.py LOG` — after each `dump` + `buf`, every `nopeN` in the buffer must have exactly
  one "cannot find / not defined" diagnostic at its line and char columns (LSP view == buffer).
* `python3 imgdiff.py A.png B.png` — row bands where two screenshots differ (before/after builds).

| script | expect |
|---|---|
| idle_web, idle_panels | 0 frames per 20 s idle with focus off (Resource Meter open: one frame per 2 s sample) |
| blink (`cursor_blink_idle_secs: 5`) | focused: 10 frames in the first 5 s, then none; resumes after key / scroll / click; `caret: visible=true` |
| blink0 | idle 0: blinks for the whole 30 s; with `cursor_blink: false`: ≤1 frame |
| vimmsg | after a vim message expires: one frame, then 0 frames and ~0 % CPU (was: message stayed on screen and the loop spun at 100 % CPU) |
| mini2 (minified 1 MB .js in a TS project) | no `UI thread blocked` lines (was: 3 s per frame once inlay hints arrived) |
| sync_ts / sync_race_ts / sync_race_py / split_sync (+ `typescript_server: tsserver`) | `synccheck.py`: ALL OK (non-nope errors on a deliberately broken line are expected) |
| sessA then sessB (same config dir) | restored hidden `sync.py` edited by Replace All, then shown: pyright starts, `nope12` at 15:6-15:12 |
| a_web | every worker result (diagnostics, hover, completion, signature, terminal, git, fs change) is followed by a frame |
