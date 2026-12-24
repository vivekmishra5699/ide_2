# Running tests from the editor — QA scripts

Each `.txt` script drives the real app (`IDE2_SCRIPT`) against a fresh copy
of `project/` (a node:test file, a unittest file, a Go package, a Rust crate,
`src/calc.js` for coverage, a recorded `lcov.info`, `.ide2/tasks.json`) and
prints the `STATE tests…` lines (`tests_state_lines` in `test_ui.rs`: gutter
marks per line with their state, results with message and line, line notes,
Problems entries, explorer rows, coverage) plus `TERM` (the Tests terminal).
Build first (`cargo build -p ide-app`), then from the repo root:

    RUNSLOT=…/runslot qa/tests/run.sh qa/tests/01_gutter_node.txt /tmp/tests-qa/01

`run.sh SCRIPT OUT` copies the project to `OUT/proj`, uses `OUT/cfg` as the
config dir and an empty `OUT/zdot` as `ZDOTDIR`, runs invisibly
(`IDE2_BACKGROUND=1`), writes screenshots to `OUT/shots/` and the log to
`OUT/log.txt`. Extras: `TESTS_PROJECT` (another project), `QA_SETUP` (a
command run in the copy first), `QA_SETTINGS`, `QA_ENV`, `DEBUG_TOOLS`
(linked as `cfg/tools`: `py/` with debugpy, `js-debug/`).

What is installed decides what runs for real: node 25 (`node --test`),
python 3.14 (unittest; pytest only in a venv made offline from uv's cache),
go 1.27, cargo, bun. Not installed here, so built and unit-tested against
recorded output only: vitest, jest, mocha, dart / flutter test, coverage.py.

| Script | What it shows |
| --- | --- |
| `01_gutter_node.txt` | Marks on every test / suite of `math.test.js` (8 marks). A click on `adds`'s mark runs `node --test … --test-name-pattern='^math adds$' math.test.js` in the Tests terminal; only it turns passed. The `math` suite's mark runs `'^math( \|$)'`: 3 pass, `fails on purpose` fails with `one plus one · 2 !== 3` at line 16 (line note, Problems entry); the suite mark shows failed, `nested` passed; untouched tests stay idle. |
| `02_python_unittest.txt` | No pytest: ⌃⌘T in `test_broken` runs `python3 -m unittest pyapp.test_unit.TestCalc.test_broken -v` (tee'd); failed, `AssertionError: 2 != 3 : one plus one` at line 15. ⌃⌘U runs the file: add / divide passed, later skipped; the Problems panel lists the failure. |
| `03_pytest.txt` | With `QA_SETUP="uv venv --offline -q .venv --python /opt/homebrew/bin/python3 && uv pip install --offline -q -p .venv/bin/python pytest"`: the mark runs `.venv/bin/python -m pytest pyapp/test_unit.py::TestCalc::test_broken --junitxml=…`, then the class: 2 passed, 1 failed, 1 skipped. |
| `04_debug_python.txt` | `DEBUG_TOOLS=…`: a breakpoint at line 9 of `test_add`, ⌃⇧⌘T: debugpy runs `-m unittest pyapp.test_unit.TestCalc.test_add`, `STATE debug: … state=Stopped stopped_at=test_unit.py:9 … total=5`. |
| `05_debug_node.txt` | `DEBUG_TOOLS=…`: a breakpoint at line 8, right-click on `adds`'s mark → Debug Test: js-debug runs `math.test.js` with `--test-name-pattern=^math adds$`, stopped at `math.test.js:8` with `sum=3`. |
| `06_explorer_300.txt` | `python3 qa/tests/gen_big.py OUT/big` then `TESTS_PROJECT=OUT/big`: the explorer finds 30 files / 300 tests (scan ~0.8 s, off the UI thread); Run All: 270 passed, 30 failed, each with its message at line 11; `file07` filters to 13 rows, "failed only" to 4; the selected failure's output under the tree. |
| `07_coverage_run.txt` | Right-click on `math` → Run with Coverage (`--experimental-test-coverage`, lcov): `src/calc.js` 11 of 16 lines covered, 7–8 and 12–14 tinted red; the explorer's COVERAGE section shows 68.8 %; Show / Hide Coverage hides it. |
| `08_coverage_file.txt` | Load Coverage File… lists `lcov.info`; Enter loads it: `src/calc.js` 8 of 10 lines covered, 7 and 13 red. |
| `09_go_rust.txt` | `QA_ENV="IDE2_DEBUG_DRYRUN=1"`: `go test -v -run '^(TestSubWrong)$' ./` fails with `Sub(5, 3) = 2, want 3` at line 13; `cargo test -p calc --lib -- tests::fails --exact` fails with the assertion at line 16. Debug Test on `TestAdd` / `adds` stops at the launch decision: `WOULD-LAUNCH Delve launch {mode: test, args: [-test.run, ^TestAdd$]}` and (after `cargo test --no-run`) `WOULD-LAUNCH lldb launch {program: …/deps/calc-…, args: [tests::adds, --exact, --nocapture]}`. |
| `10_tasks.txt` | `.ide2/tasks.json`: "where am I" expands to `at=math.test.js:7:14 sel=um sym=adds zed=math.test.js`, runs in `src/` with its env; "greet" (`use_new_terminal`) runs in `pyapp/`; a typed `echo oneshot-$((40+2)) …` runs as a one-shot task; `cfg/task-history.json` lists the three, most recent first (the picker's order). |
| `11_stop_watch.txt` | A 20 s test runs (chip: running); Stop Test Run ends it in about a second; Watch Tests in File on `math.test.js`, an edit and a save run its tests again (`tests-log: run …` for `watch math.test.js`). |

| `12_gutter_slots.txt` | The gutter's slots on `adds`'s row: x 311 sets a breakpoint (no run), x 296 runs the test (the breakpoint stays), ⌃⌘L runs it again, x 345 on line 5 folds `describe` (`folds=[5]`). |
| `14_panes.txt` | Two panes (math.test.js left, test_unit.py right and focused): both gutters show their marks; a click on line 15's mark in the left pane focuses it and runs `fails on purpose`; the left pane's marks show the result. |
| `13_bun.txt` | bun (installed here): the `sum` suite's mark runs `bun test bun/sum.test.ts -t '^sum( \|$)' --reporter=junit … \| tee …`; `adds` passes, `breaks` fails with `error: expect(received).toBe(expected) · Expected: 3 · Received: 2` at line 10 (bun's JUnit has no message: it is read from its output). |
| `15_outline_marks_symbol.txt` | (qa2-nav) The Outline view shows each test / suite row's run state, the same as its gutter mark (`STATE outline_marks`: all `idle`, then after Run Tests in File `passed` / `failed` / `skipped`, the `describe` failed; `15_outline_marks.png`). `${symbol}` outside a test is the outline's innermost symbol when the outline is for this text: line 7 of `src/calc.js` gives `sym=divide` (before: the word at the caret, `throw`). |
| `16_run_test_save_all.txt` | (qa2-nav; `QA_SETTINGS='{"format_on_save": true}'`) Run Test waits for Save All like ⌘R / F5: two dirty files (math.test.js line 16 now `add(1, 2)`, src/calc.js), a click on line 15's mark formats and writes both before node runs: `fails on purpose = Passed`, the tabs clean. |
| `17_gutter_everything.txt` | (qa2-nav; `DEBUG_TOOLS`, `QA_SETTINGS='{"inline_blame": true, "word_wrap": "on"}'`, `QA_SETUP="python3 …/qa/tests/qa_setup_17.py"`) Line 16 of test_unit.py with a run mark (failed), the failure as a line note, Pyright's inline problem, a breakpoint, the debugger's inline values while paused there, an expanded git hunk below, two panes, word wrap (`17_everything.png`). Fixed here: the debugger's values stay inside `test_broken` (before: `total = 2` on line 8 of `test_add`, another function's variable), and the failed test's message comes before the muted values on its line (before: values first, the message cut). |
| `18_coverage_heat_diff.txt` | (qa2-nav; `QA_SETUP="python3 …/qa/tests/qa_setup_18.py"`) The profiler's heat and coverage on src/calc.js: they share the gutter strip, coverage is drawn over it and a toast says so once (`18_cov_heat.png`); Git: Open Changes: the diff tab has no run marks, coverage or heat (`18_diff.png`; before: the file's marks / coverage were drawn on the diff tab's rows). |
| `19_big_project_typing.txt` | (qa2-nav; `QA_ENV="IDE2_PERF=1"`, `TESTS_PROJECT=OUT/big` made by `gen_big.py` + `gen_big20k.py`) 300 tests run once, `src/big.ts` (20,000 lines) in two panes, 60 keys typed with the Explorer shown and with the Outline view shown: `perf[type-explorer]` / `perf[type-outline]` in the log; the outline's walk runs after pauses, not per key. |
| `20_tests_terminal_links_find.txt` | (qa2-nav) The Tests terminal is a terminal like the others: ⌘F finds `strictEqual` in the failure output; finding `math.test.js:16` scrolls back to node's stack line, and ⌘-click on it opens `math.test.js` at 16:12 (the assertion). |
| `21_status_bar_900.txt` | (qa2-nav; `IDE2_WINDOW_SIZE=900x700`, `DEBUG_TOOLS`) The status bar at 900 px with the Tests chip, the problem counts, the debugger's Paused segment, paused in a Debug Test: `zones` (y ≥ 676) do not overlap (branch 8–72, sync 72–142, Timeline 371–407, Tests chip 416–513, server 549–720, language 734–805, memory 813–888); the server name is cut with `…`, the caret's problem message drops out first (`21_status_900.png`). The conversations chip (threads) was not on. |
| `22_debug_test_launch_json.txt` | (qa2-nav; `DEBUG_TOOLS`, `QA_SETUP="python3 …/qa/tests/qa_setup_22.py"`) A `.vscode/launch.json` whose first configuration runs `calc.py`: Debug Test (⌃⇧⌘T in `test_add`) still debugs the test — unittest under debugpy, stopped at `test_unit.py:9` with `total=5` (F5's first-configuration rule does not apply to Debug Test). |

Idle: `qa/app/idle.py OUT tests` (a scenario added to the shared script):
300 tests, the explorer open, a run of all of them done, marks in the
gutter, then 20 s idle — 0 frames, 0.0 ms/s CPU, 0 process wake-ups/s,
2.15 event-loop wake-ups/s (the empty window: 2.0). Sweep:
`qa/app/sweep.py OUT --only RunTestAtCursor,…` over the 14 new commands
and Run Task: no panic, hang, error log or error toast in any of the nine
states.

Unit tests: `cargo test -p ide-app --bins -- runnables:: test_report::
coverage:: tasks:: launch::` (detection per language, commands per runner,
JUnit / Jest / cargo / go / unittest / Dart parsers, lcov / coverage.py /
Cobertura / Go profile, task variables, tasks files).
