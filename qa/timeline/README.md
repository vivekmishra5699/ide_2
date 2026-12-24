# Timeline QA

Scripted runs of the real app that exercise the Timeline end to end. Build
first (`cargo build -p ide-app`), then:

```
QA_DIR=/tmp/ide2-qa-timeline qa/timeline/run_all.sh      # sessions A, B, C
QA_DIR=/tmp/ide2-qa-timeline qa/timeline/run_claude.sh   # D: one real Claude CLI prompt (optional)
```

`QA_DIR` holds the throwaway project, config dir, logs (`A.log` …) and
screenshots (`shots/`). Runs use `IDE2_BACKGROUND=1` and their own
`IDE2_CONFIG_DIR`; terminals get an empty zsh config (`ZDOTDIR`), so the
user's settings and shell history are untouched.

| Script | What it does | What to check |
|---|---|---|
| `sA.txt` (session 1) | Saves `app.py` twice, a simulated Claude turn (`cmd timeline:claude:src/util.py`: tool call, the file written as the CLI would, tool result, turn end) on a file never opened, two terminal commands (`echo hello > made.txt`, `false`), runs the active file as a task, and a genuine outside write to `notes.txt` from a background shell. | `STATE timeline ev[…]` lines: 2 saves, 1 claude (`src/util.py +1`), terminal `ok` with `made.txt`, terminal `Failed(1)`, task `Failed(1)` (the file is broken by then), external `notes.txt`. `shots/A_strip.png`. |
| `sB.txt` (session 2, after a restart) | History is still there; hover a marker; select the Claude marker; open its file's then ↔ now diff; "Before" (playhead just before Claude's change, preview tab opens); restore that one file (confirmation); make `app.py` dirty; drag the playhead to the far left; "Restore workspace to here…" (confirmation lists the dirty file) → Enter; select the restore marker → "Before" → restore again (undo by going forward). | `STATE timeline cat …` lines after each restore (util.py without Claude's line; then the initial project with `made.txt` gone; then the session-1 state back); no "changed on disk" toast; `app.py` not dirty after the restore. Screenshots `B1`…`B10`. |
| `sC.txt` (session 3) | Run after appending to `notes.txt` with the app closed. Commit, discard, stash / pop, create a branch, debug `hello.js` (Node; set `DEBUG_TOOLS=<folder with js-debug/>` so `run_all.sh` links it into the QA config dir — otherwise js-debug is downloaded there on first use). | An external "Changed while ide2 was closed" event for `notes.txt`; git events with the files they changed; a debug event with its duration. `shots/C_git_debug.png`. |
| `sD.txt` | One short prompt to the real Claude CLI in "Edit automatically" mode. | A claude event labelled with the prompt, with `notes.txt +1`. |

Hooks used (also handy by hand): `cmd ToggleTimeline`, `cmd timeline:fit`,
`cmd timeline:hover:Marker(2)`, `cmd timeline:select:-1`,
`cmd timeline:before:N` / `after:N`, `cmd timeline:diff:N:FILE`,
`cmd timeline:restorefile:FILE`, `cmd timeline:cat:FILE`,
`cmd timeline:claude:FILE`, `clickzone Timeline(RestoreAll)`,
`clickzone Timeline(ConfirmYes)`. `dump` prints `STATE timeline: …` plus the
last 14 events.

Strip coordinates in `sB.txt` (`drag 950 720 380 720`) assume a 1400×900
window and the panel height the Timeline opens with (300 px).

## Added by the QA pass after the merge

| Script | What it does | What to check |
|---|---|---|
| `restore_edges.sh` (`sE.txt`, `sF.txt`) | E: a save, then in the terminal `mv old.txt new.txt`, `rm del.txt`, a new file, a binary file changed, an untracked file appended, plus a write to `b.txt` by another process; "Restore workspace" to before the save (real clicks on `RestoreAll` + Enter), then select the restore marker → Before → restore again. F: a file with unsaved edits in its tab is restored; ⌘Z brings the edits back. | E: after the first restore `old.txt`, `del.txt` are back, `new.txt`, `created.txt` gone, `b.txt` / `untracked.txt` as committed; after the second everything as before the first (the binary file is listed as not covered in the dialog and left alone). F: the confirmation lists `a.txt` as unsaved; `BUF` after ⌘Z shows `DIRTY…` again. |
| `shell_compare.sh` | The zsh shim against a realistic user config (fake `ZDOTDIR`, fake `HOME`, an XDG-style `~/.zshenv` that sets `ZDOTDIR`), shell integration off, and bash as `$SHELL`. With `BASE=<baseline binary>` it diffs each against a build without the Timeline. | The only differences: `__ide2_precmd` / `__ide2_preexec` exist. Prompt, aliases, functions, `$ZDOTDIR`, `$HISTFILE` (the user's), `$0`, exit codes, `IDE2_USER_ZDOTDIR` unset, a nested `zsh -i` reads the user's `.zshrc` (RC=2) and has no hook. |
| `prune.sh` | 20 MB of untracked text in the workspace, `timeline_max_mb` 16, three saves, restart; then the oldest event aged 3 days with `timeline_retention_days` 1. | 3 events after the restart (before the fix: 1 — the workspace snapshot counted against the limit and the history was dropped); 2 after aging. |

Settings take effect at once (QA fix): shell integration for the next
terminal; on/off, retention and size restart the recorder (which prunes to
the new limits).
| `attribution.sh` | Terminal commands that write just before they end keep their files; another program's write 1 s after a command ended is "changed outside the editor". `IDE2_LOG=debug` logs when each change arrived after the end mark. | Measured: 184–216 ms (watcher's 180 ms quiet time + FSEvents), up to ~390 ms under load; the window after a command is 600 ms (was 2 s). |
