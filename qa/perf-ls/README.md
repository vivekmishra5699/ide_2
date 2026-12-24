# Language-server memory and lifecycle QA (perf pass, `perf-ls`)

`run.sh SCRATCH_DIR [WEB_PROJECT] [NN_script.txt…]` copies a Vite + React
project on TypeScript 7 (with `node_modules` installed and a
`scripts/work.py`; default: the perf pass's `proj-web`) into `SCRATCH_DIR`
and drives the debug build with each script (background window, a fresh
config folder per script with the language servers linked from the real
one, never installed). Header lines in a script: `#settings {…}` (its
settings.json), `#env K=V`, `#cfg NAME` (scripts sharing a config folder
see each other's session), `#keep` (don't wipe it). It prints the meter's
`STATE resources` / `res-row` lines, `STATE lsp / diag / completion / hover`,
and the log's `resources: starting … (held …)`, `waking …`, `… asleep`
lines. Screenshots land in `SCRATCH_DIR/shots`. Build first:
`…/bin/cb build -p ide-app`.

| script | what it shows |
|---|---|
| 01_lazy_start | README (default tab) + App.tsx + work.py: TypeScript (native, the project is on TS 7) and Pyright start as their files are shown; Markdown and Emmet are listed "not started: starts on first use" with a **Start** button; the pointer resting on README starts nothing; ⌘⇧O in README starts marksman and shows its symbols; typing in App.tsx starts Emmet (and the completion list arrives) |
| 02_session_a + 02_session_b_restore | quit with three tabs, reopen: only the active tab's server starts (`resources: held until shown or used: [… python:Hidden]`); the **Start** button on the Markdown row starts marksman; bringing work.py to the front starts Pyright |
| 03_pressure | `res:pressure:2,40` (pretend macOS reports memory pressure) with `IDE2_PRESSURE_SECS=3,5`: the hidden Pyright is put to sleep, the visible TypeScript server is not; the header says "memory short: idle servers sleep after 1 min" |
| 04_backoff | `IDE2_HIBERNATE_SECS=6`: a server woken again sooner than its threshold after auto-sleep gets twice as long (`backoff={"typescript": 1}`, log: `woken 2s after falling asleep: it now sleeps after 12s idle`) |
| 05_tsserver | `typescript_server: tsserver`: typescript-language-server plus one tsserver (no syntax server, no typings installer for a tsconfig project), hover and completion work |
| install_native.sh SCRATCH | `typescript_server: native` in a plain TS project with an empty language-server folder: the IDE installs `@typescript/typescript-darwin-arm64` into it and serves the file (diagnostics, hover) |

Feature check of the native TypeScript server (what the editor uses):
`python3 features.py native|tsserver WEB_PROJECT` drives each server
directly with the editor's capabilities and settings (diagnostics, completion with
auto-import resolve, hover, definition, references, rename, formatting,
code actions, organize imports, inlay hints, signature help, symbols,
highlights, an edit that fixes an error). Native lacks the refactorings
(extract, move to a new file, inline) and a few quick fixes ("add missing
function declaration"); everything else matches.

Harness hooks added: `res:pressure:LEVEL,AVAIL` (empty: real reading),
`res:start:KEY`, `res:act:lsp:KEY:Start`. `STATE resources:` now ends with
`held=[key:Hidden|FirstUse…] pressure=Some((level, available%))(short)
backoff={…}`; held servers are `res-row` lines with
`state=inactive(not started)` and `actions=[Start]`.

## Measuring a server on its own

`lspdrive.py CONFIG.json` starts one language server the way the editor
does (its `caps.json` capabilities, the settings and initialization options
from `webdev.rs`), opens a file, times the first diagnostics / hover /
completion / definition, waits `settle` seconds and prints the physical
footprint of the server's whole process tree (what Activity Monitor shows);
`repeat: N` then asks for completion and hover N times and prints their
median / p90 and the footprint after that work; `track: S` samples the
footprint every S seconds. CONFIG keys: `cmd` (argv), `env`, `root`,
`file`, `lang`, `init`, `settings`, `push`, `at: {hover|complete|define:
[line, col]}`, `settle`, `after`, `repeat`, `track`, `label`. The numbers
in the perf-ls report (tsserver variants, native TypeScript, Pyright modes,
rust-analyzer settings, Bun) came from it.
