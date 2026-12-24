# Structural search and replace — QA scripts

Each script drives the real app (scripted input, `IDE2_SCRIPT`) against a
fresh copy of `project/` (a small JS / TS / TSX / Python / Rust / Go / C
project) and prints the `STATE ssr…` lines, buffer lines and log lines that
matter. Build first (`cargo build -p ide-app`), then from the repo root:

    qa/ssr/run.sh qa/ssr/01_search_and_preview.txt /tmp/ssr-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj`, uses a fresh
`OUT/cfg` as the config dir (never the real one; emptied first, as hot exit
would bring back a previous run's unsaved buffers), runs in the background (`IDE2_BACKGROUND=1`)
and writes screenshots to `OUT/shots/`, the full log to `OUT/log.txt`.
Afterwards `git -C OUT/proj diff` shows what was written to disk.

| Script | What it shows |
| --- | --- |
| `01_search_and_preview.txt` | ⌥⇧⌘F opens structural mode with the examples; `console.log($$$ARGS)` finds 5 calls in .js/.ts/.tsx; typing `logger.debug($$$ARGS)` shows before → after for each (comment kept). |
| `02_constraint_apply_undo.txt` | `fetch($$$ARGS)` (3) → `not inside try { $$$B } catch ($E) { $$$C }` (2) → `inside` (1); per-match Replace into the open buffer (`BUF` lines), Undo restores it and the results refresh by themselves (the match is back), Replace again. |
| `03_skip_replace_all.txt` | Skip one match, Replace All asks "Replace 4 matches in 3 files?", confirms; one undo step per open buffer; the skip survives the re-search; files on disk changed (see `git diff`). |
| `04_errors_examples_multiline.txt` | Unclosed `(` error in words; unknown `$MESSAGE` in the template; clicking an example fills the fields; a multi-line Python `def` pattern (error until its body is indented); the Rust language chip and `$A.unwrap()` → `$A?`. |
| `05_open_result_keys_mode.txt` | Clicking a result opens the file with the match selected; ↓ / Enter from the field; the `{}` button switches to text search and back. |
| `06_perf_real_codebase.txt` | Timing on a real codebase. Run it with the project folder set to a copy of `crates/` (see below); the `structural search: N matches … ms` log lines are the timings. |
| `07_palette_discovery.txt` | "Structural Search" in the command palette. |
| `08_edge_cases_timeline.txt` | (post-merge QA; run with `SSR_PROJECT=qa/ssr/project-edge`) `console.log($$$ARGS)` over JS/TS/TSX: a comment and strings untouched, nested and multi-line calls, CRLF kept, `nul.js` (a NUL byte) and `latin1.js` (not UTF-8) skipped — 10 matches in 3 files, and "2 files not searched" opens to list them with why (`STATE ssr unread:` lines); then a line-count-changing Python template on `d.py` open in a split with an unsaved line (both views show it); the Timeline (⌃⇧T) has one "Saved 3 files" event for the files written on disk. Check `git -C OUT/proj diff`. |

`06` is not run by `run.sh` (it needs a big tree):

    cp -R crates /tmp/ssr-perf && mkdir -p /tmp/ssr-perf-out/cfg
    sed 's#$OUT#/tmp/ssr-perf-out#g' qa/ssr/06_perf_real_codebase.txt > /tmp/ssr-perf-out/script.txt
    (cd /tmp/ssr-perf && IDE2_BACKGROUND=1 IDE2_CONFIG_DIR=/tmp/ssr-perf-out/cfg \
       IDE2_SCRIPT=/tmp/ssr-perf-out/script.txt timeout 120 <repo>/target/debug/ide2 .) 2>&1 | grep "structural search"

Measured on a copy of this repo's `crates/` (97 Rust files, 78k lines, 3.3 MB;
108 candidate files with the JS ones): 62–141 ms per search end to end with the
optimized `profiling` build, about 1 s with the debug build (tree-sitter's C
parser is unoptimized there).

Engine unit tests: `cargo test -p ide-app --bins ssr` (matcher, rewriter,
errors, per language). Single-thread parse/match benchmark:
`SSR_BENCH_DIR=<dir> cargo test -p ide-app --bins ssr_bench -- --ignored --nocapture`.

Harness hooks (`cmd ssr:…`, `\n` = newline in TEXT): `ssr:open`,
`ssr:mode:on|off`, `ssr:pattern:TEXT`, `ssr:constraint:TEXT`,
`ssr:rel:inside|notinside|has|nothas`, `ssr:replace:TEXT`, `ssr:lang:js|py|rust|…|all`,
`ssr:example:N`, `ssr:search`, `ssr:apply:F:M`, `ssr:skip:F:M`, `ssr:openmatch:F:M`,
`ssr:applyfile:F`, `ssr:replaceall`, `ssr:confirm`. Click zones are
`Ssr(…)` (`clickzone Ssr(Apply(0, 0))`, `clickzone Ssr(Focus(Replace))`).
