# Terminal and command line — QA scripts

Each `.txt` script drives the real app (`IDE2_SCRIPT`) against a fresh copy
of `project/` and prints the `TERM` (screen), `TERMLINK`, `STATE termlink`,
`STATE termfind`, `STATE editor`, `STATE external`, `STATE cli` … lines that
matter. Build first (`cargo build -p ide-app`), then from the repo root:

    qa/terminal/run.sh qa/terminal/01_links.txt /tmp/term-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj`, uses `OUT/cfg` as the
config dir and an empty `OUT/zdot` as `ZDOTDIR` (typed commands never reach
your shell history), runs invisibly (`IDE2_BACKGROUND=1`), and writes
screenshots to `OUT/shots/` and the log to `OUT/log.txt`. `$OUT` and `$PROJ`
in a script are replaced first. Extras: `QA_SETUP` (a command run in the
project before the launch), `QA_SETTINGS` (settings.json for the run),
`QA_ENV` ("NAME=value …" for the app).

| Script | What it shows |
| --- | --- |
| `01_links.txt` | (With a long OUT path the README path wraps inside `README` and the `hovertext:README` / `clicktext:README` steps find nothing: use a short OUT.) `print_links.sh` prints one link kind per line. ⌘-hover underlines `http://localhost:59173/` and a path wrapped over two rows (hover spans `6:0-7:2`); `missing.ts:4:1` is not underlined. ⌘-click opens (in the preview tab, which each next file replaces) `src/a.ts` at 12:5, the traceback's `x.py` at 3, `--> src/main.rs:5:13`, `./sub/y.py:2`, the absolute README path; `https://example.com/docs` goes to the system browser (`STATE external: open …`, only recorded in a test); localhost and the OSC 8 link (`127.0.0.1:59800`) open in the browser panel. |
| `02_find.txt` | `many_lines.sh` prints 300 lines; ⌘F, `needle` → "31 of 31" (most in the scrollback); Enter wraps to the oldest and scrolls back 285 lines to it; ⇧Enter back; Aa → 1; `.*` with `line \d+0 N` → 30, `line (` → "Bad regex"; Esc closes the bar and the next keys reach the shell. |
| `03_cwd.txt` | After `cd sub`, `y.py:2:1` resolves in `sub/` (the shell's directory, read from the process); after an OSC 7 report naming `src/`, `a.ts:3` resolves there. |
| `04_venv.txt` | With `QA_SETUP="python3 -m venv .venv"`: the first screen is just `(.venv) …%`, `which python` is `.venv/bin/python`, `$VIRTUAL_ENV` is set — in zsh, in bash (`QA_ENV="SHELL=/bin/bash"` or `QA_SETTINGS='{"terminal_shell":"/bin/bash"}'`), and with the Timeline's shell hooks off (`QA_SETTINGS='{"timeline_shell_integration":false}'`). Without the setup (or with `terminal_activate_env` off): nothing activated, nothing printed. |
| `05_cli.sh` | (a shell script) `ide2 . src/a.ts:12:5 x.py` opens both, a.ts at 12:5; a second `ide2 sub/y.py:2 --wait` is handed to it, opens at line 2 and returns only when that tab is closed; the same with another `IDE2_CONFIG_DIR` starts its own window; a file outside the folder is declined; `-n` always starts a new window; the real config folder gets no socket. |
| `06_install_command.txt` | With `QA_ENV="IDE2_CLI_INSTALL_DIR=$OUT/bin"`: the palette finds "Install 'ide2' Command in PATH"; Enter makes `OUT/bin/ide2` → the binary, and the toast says to add the folder to PATH. |
| `07_keys_drop.txt` | With `QA_SETTINGS='{"terminal_option_as_meta":true}'`: ⌘← / ⌘→ move to the line's start / end, ⌘⌫ deletes the line, ⌥B moves back a word, and a file dropped on the terminal is typed as its path. |
| `08_ctrl_keys.txt` | (post-merge QA) ⌃ keys reach the shell while the terminal has the keyboard, although the editor binds them: ⌃K kills to the line end (`echo kept`), ⌃T transposes (`echo ba`), ⌃J runs the line, ⌃G aborts it, ⌃R opens `bck-i-search`, ⌃L clears the screen; ⌥⌫ deletes a word in the shell; ⌘Z / ⌘⇧K / ⌘/ leave the file behind the terminal alone (`STATE tabs: *README.md`, not `(modified)`). Before the fix they edited README.md unseen. |
| `09_links_cjk_spaces.txt` | (post-merge QA) `print_links2.sh`: `docs/日本語.ts:3:14` after CJK text (wide cells) opens at 3:14; a traceback's `"my dir/file name.py", line 2` opens at line 2; both in the preview tab (`preview:` in `STATE tabstrip`). A quoted `'my dir/file name.py:3'` opens at line 3 (polish track). |
| `10_find_big_scrollback.txt` | (post-merge QA) 12,000 printed rows (the 10,000-line scrollback full): `ms=` in `STATE termfind` is each search's time (debug build: ~6 ms for `d`, ~30 ms for a rare word, ~66 ms when nothing matches); once a search took over 12 ms, keys typed quickly wait for a 90 ms pause (one search for `olor`, not four); with over 5000 matches the newest are kept, so the current match is next to the prompt (`at=10:8`), not in the middle of the scrollback as before the fix (`at=-7501:110`). |
| `11_venv_run_debug.txt` | (post-merge QA) With `QA_SETUP="python3 -m venv .venv && printf 'import sys\nprint(\"EXE\", sys.executable)\n' > exe.py && ln -sfn $DEBUG_TOOLS ../cfg/tools"` and `QA_ENV="IDE2_DEBUG_DRYRUN=1"`: ⌘R runs `exe.py` with `.venv/bin/python` in an activated terminal (`(.venv)` prompt, `EXE …/.venv/bin/python`); F5 runs debugpy's launcher with `.venv/bin/python` in the debug terminal (activated too). |
| `12_cli_session.sh` | (post-merge QA; a shell script, `qa/terminal/12_cli_session.sh OUT`) a first launch leaves `README.md a.ts y.py` open; a second `ide2 . x.py:3` brings those tabs back and opens `x.py` at line 3 in front (`g0[README.md a.ts y.py >x.py]`). Before the fix a file named on the command line skipped the session: only `x.py` came up, and the next save of the session lost the other tabs. |
| `14_commands_from_terminal.txt` | (acceptance pass) the app shortcuts on the terminal's allow-list still run while it has the keyboard: ⌘P (`mode=Files`), ⇧⌘P (`mode=Commands`), ⌘B (`sidebar=false`), ⌃` hides and shows it again focused, ⇧⌃` a second terminal and ⇧⌘[ back to the first, ⌘F its find bar (`query="after"`), ⌘W closes the editor tab behind it (`g0[>untitled]`); typed lines keep reaching the shell (`after-toggle`, `still-typing` in the first terminal). ⌘C / ⌘V are not scripted (the real clipboard). |
| `13_explorer_open_terminal.txt` | (post-merge QA; `QA_SETUP="python3 -m venv .venv"`) the explorer's right-click → Open in Integrated Terminal (`CtxItem(17)` since the diff track added Select for Compare; was 16) on `sub`: a new terminal in `sub/` (`pwd`), the project's `.venv` activated (`(.venv)` prompt, `VIRTUAL_ENV`, `activated=Some(Venv(…))`). |

Unit tests: `cargo test -p ide-app --bins term` (link detection, OSC 7 / OSC 8,
scrollback search, environment detection incl. Poetry and conda, shell keys)
and `cargo test -p ide-app --bins cli::` (path:line:col, a socket under a
path longer than `sockaddr_un` allows, the install link).

Harness hooks (`cmd term:…`): `term:hovertext:TEXT` / `term:clicktext:TEXT`
(⌘-hover / ⌘-click the first TEXT on screen through the normal mouse path),
`term:hovercell:R:C`, `term:clickcell:R:C`, `term:mods:none` (release ⌘),
`term:links` (print every link on screen), `term:find:QUERY`,
`term:drop:PATH`, `term:print:TEXT`. Click zones: `TermFind(Field|Case|Word|Regex|Prev|Next|Close)`.
