# Project search, find bar and quick finder — QA scripts

Each script drives the real app (scripted input, `IDE2_SCRIPT`) against a
fresh copy of `project/` (a small JS / Python / Rust / Markdown project with a
`.gitignore`d `build/` folder) and prints the `STATE search…`,
`STATE findbar…`, `STATE quick…` lines, buffer lines and log lines that
matter. Build first (`cargo build -p ide-app`), then from the repo root:

    qa/search/run.sh qa/search/01_options_globs_ignored.txt /tmp/search-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj` (a fresh git repo),
uses `OUT/cfg` as the config dir (never the real one; only its search history,
`search-history.json`, is kept between runs — hot exit would otherwise bring
back the last run's unsaved buffers), runs in the background
(`IDE2_BACKGROUND=1`) and writes screenshots to `OUT/shots/`, the full log to
`OUT/log.txt`. Afterwards `git -C OUT/proj diff` shows what was written to
disk.

| Script | What it shows |
| --- | --- |
| `01_options_globs_ignored.txt` | `cursor` → 24 matches in 6 files (any case); ⌥⌘C case → 22 in 5; ⌥⌘W whole word → 14; ⌥⌘R regex with `curs(or` → "Invalid regular expression: unclosed group" (field framed red, nothing searched); `cursor_\w` → 6; include `src` (4 files searched), exclude `*.py, tests` → 17 in 4; include `./docs` → 1; `fetchData` 5 in 3 → "Search ignored files too" → 6 in 4 (`build/gen.js`); a bad glob `src/{a` explained. |
| `02_unsaved_buffers.txt` | A line typed into `src/api.js` and not saved is found (disk does not have it); with `CURSOR_LIMIT` listed, deleting that line in the editor drops the result by itself (~0.3 s later) and Undo brings it back. |
| `03_result_limit_list.txt` | Run with `SEARCH_BIG=1` (adds 40 files × 400 matching lines). Stops at exactly 10,000 matches with the limit stated in words; fold all (25 rows), unfold one (425), scroll to the end, wheel; ⌘↓ into the list, ↓↓, ⌫ dismisses one (9,999, count 399), Enter opens it with the match selected; F4 goes to the next result. |
| `04_replace_captures.txt` | Find bar, regex `(\w+)_width = (\d+)` → `${1}_size = $2\t# was $1`: Replace All (one undo step) and Replace one. Project replace, regex `fetchData\((\w+)\)` → `loadData($1, { retry: true })`: preview in the list, the confirmation says "Replace 4 matches in 3 files … 2 files are not open: written on disk", the open `app.js` changes in its buffer (one undo step, Redo), `api.js` and `docs/notes.md` on disk (`git -C OUT/proj diff`), one Timeline event "Saved notes.md, api.js". |
| `05a_history.txt` then `05b_history_after_restart.txt` | Run both with the same `OUT`. ↑ / ↓ in the query field walk `beta`, `alpha` and back to what was typed; the include field has its own history; the find bar's ↑ gives `draw`, `cursor`. The second run (a restart) still has them (`OUT/cfg/search-history.json`). |
| `06_find_in_selection.txt` | ⌘F over a 4-line selection searches only in it (7 of 12 matches, the range tinted); the toggle turns it off (12); Replace All with the toggle on changes only those lines; ⌘E takes the word at the caret (`fetchData`) and ⌘G goes through its occurrences. |
| `07_find_in_folder.txt` | Right-click `docs` in the explorer → "Find in Folder…" → the Search view with include `./docs`; `cursor` → 1 result. |
| `08_perf_crates.txt` | Timing on a real tree: run with `SEARCH_PROJECT=<copy of crates/>` and `IDE2_PERF=1` (see below). |
| `10_cross_explorer.txt` | (post-merge QA; `.setup.sh` adds `app/[slug]/page.js`, `my docs/deep folder/note.md`, a CRLF `legacy/old.js`) Find in Folder on `[slug]` → include `./app/[[]slug[]]` (escaped like VS Code; it used to find nothing, the brackets read as a glob class), on the compact row `my docs/deep folder`, on a file row (`./src`); a result's closed file cut / pasted into `docs` while results show — the list follows; Replace All over the open unsaved `app.js` (buffer), closed `api.js`, `notes.md` and CRLF `old.js` (disk, CRLF kept), Undo in `app.js`. Has `#!` checks. |
| `09_quick_finder_smart_case.txt` | ⌃⇧F opens the quick finder: `cursor` → 24 in 6 files grouped by file; ↓↓↓ + Enter opens `app.js` line 4 with the match selected; ⌃⇧F again (seeded with the selection), ⌘↵ moves the query to the Search view. Smart case off: `Cursor` → 24; on (settings page shows "Search: smart case"): `Cursor` → 1, `cursor` → 24. |

`SCRIPT.setup.sh` (optional) adds files to the project copy before its first
commit (it gets `PROJ`). Scripts may carry checks, verified after the run:
`#! log TEXT`, `#! nolog TEXT`, `#! contains REL|TEXT`, `#! lacks REL|TEXT`,
`#! exists REL`, `#! missing REL`.

`08` searches a copy of this repository's `crates/` in place:

    cp -R crates /tmp/search-perf-crates
    IDE2_PERF=1 SEARCH_PROJECT=/tmp/search-perf-crates qa/search/run.sh qa/search/08_perf_crates.txt /tmp/search-perf-out

Measured (debug build, 160 files, 5.6 MB): each keystroke of `self.search`
starts a new search and stops the previous one; each finished in 14–41 ms
(the `search "…": N results in F files in T ms` log lines), frames while
typing p50 3.8 ms, p95 4.8 ms, max 6.9 ms; `fn` → 4,261 matches in 17 ms;
`e` → 10,000 (the limit) in 12 ms; scrolling the 10,000-row list p50 4.3 ms
per frame (only the rows on screen are laid out).

Engine unit tests: `cargo test -p ide-app --bins search` (options, globs,
capture-group replacement, history walk, the streamed job against a plain
per-line scan, open buffers winning over the disk, the limit).

Harness hooks (`cmd search:…`, `\n` = newline in TEXT):
`search:query:TEXT`, `search:replace:TEXT`, `search:include:GLOBS`,
`search:exclude:GLOBS`, `search:case`, `search:word`, `search:regex`,
`search:ignored`, `search:filters`, `search:focus:query|replace|include|exclude|results`,
`search:open:F:M`, `search:dismiss:F:M`, `search:dismissfile:F`, `search:fold:F`,
`search:collapseall`, `search:expandall`, `search:replaceall`, `search:confirm`,
`search:folder:REL`, `search:scroll:PX`, `search:smartcase:on|off`, `search:quick`.
Click zones are `Search(…)` (`clickzone Search(ToggleIgnored)`,
`clickzone Search(Open(0, 1))`), `Quick(…)` and `FindToggleSelection`.
