# Claude inside the editor — QA

Two features, both on the local `claude` CLI (never an API key):

* **Per-hunk review of Claude's edits** (`crates/app/src/agent_review.rs`):
  each change Claude made in the conversation shows in the file as an
  expanded hunk (removed lines above, added lines tinted) with Keep /
  Reject, ↑ / ↓, Keep all / Reject all. Keys: ⌥⌘↩ keep, ⌥⌘⌫ reject (at the
  caret), ⇧⌥⌘↩ / ⇧⌥⌘⌫ the whole file, ⌥F5 / ⇧⌥F5 next / previous. Reject is
  one undo step, works on a dirty buffer and leaves the user's own edits
  alone; the Claude panel's edited-files bar counts the same hunks ("n of m
  reviewed") and its per-file Reject rejects the remaining hunks. Setting
  `claude_review_in_editor`.
* **Inline assistant** (`inline_assist.rs`, drawing in `assist_view.rs`):
  ⌘I on a selection / the enclosing function / the caret line (an empty
  line: write there) opens a prompt field; Enter runs a one-shot
  `claude -p` (tools off); the answer streams into the buffer as a diff;
  Accept (Enter / ⌘↩) is one undo step, Reject (Esc) leaves no trace,
  Retry and the answers so far, "What was sent" (Output › Claude Inline),
  Esc mid-stream stops. In a focused terminal ⌘I asks for a shell command,
  typed at the prompt and not run. "Explain / Fix with Claude" in the
  editor's right-click menu and on a problem's hover. Files matching
  `inline_completions_disabled_globs` are refused. Setting
  `inline_assist_model`.

Every script runs the real app in the background against a fresh copy of
`project/` with **`qa/claude/stub_claude.py` standing in for `claude`**:
the panel's turns (`[[multi FILE]]` changes a file in three places, see
the stub's header) and the one-shot runs (markers in the instruction:
`[[slow]]`, `[[fence]]`, `[[refuse]]`, `[[error]]`, `[[alt]]`). Everything
sent is in `OUT/stub.jsonl` (one-shot runs as `"dir": "oneshot"` with their
stdin).

    qa/assist/run.sh qa/assist/01_review_keep_reject.txt   # OUT defaults to $W/tmp/assist/qa-01_…
    SETTINGS='{"inline_assist_model": "haiku"}' CLAUDE_BIN=$(which claude) qa/assist/run.sh qa/assist/09_real_cli_rewrite.txt

`run.sh` takes a test slot itself (`$W/bin/runslot`, unless `RUNSLOT=` is set to
another wrapper): do not wrap it in `runslot` again — nested slots deadlock
the shared semaphore.

| Script | What it checks (assert on `STATE review` / `STATE assist` / `BUF`) |
|---|---|
| `01_review_keep_reject.txt` | Claude changes app.py in three places → three `claude@` blocks; the user types on another line (unsaved); Reject of hunk 1 (button) puts back only line 2, the user's line stays; ⌘Z brings Claude's line back in one step (user's edit still there); ⌥⌘↩ keeps the hunk at the caret; ⌥F5 + ⌥⌘⌫ rejects the last; the file leaves the bar; buffer = original + kept line + the user's edit, still unsaved |
| `02_bar_counts_reject_dirty.txt` | Bar counts come from the hunks: `app.py +2 -1` and "1 of 3 reviewed" after one Keep (`02_bar.png`); the bar's Reject on the dirty app.py rejects the two remaining hunks only (kept hunk and the user's typing stay, buffer still unsaved); the bar's Reject on util.py (not open) rewrites it on disk without Claude's line |
| `03_git_wrap_fold_split.txt` | An expanded git hunk on the same line as Claude's (`claude@2` and `git@2`, `03_git_and_claude.png`); fold + soft wrap; a split shows the blocks in the focused group (`blocks=3/3`); ⌥⌘⌫ there |
| `04_assist_rewrite.txt` | ⌘I inside a function → the field over it (`region=(5, 10)`, `04_01_field.png`); Enter → the stub's answer as a diff (`04_02_diff.png`); ⌘↩ accepts; one ⌘Z takes the whole answer back, ⇧⌘Z redoes it; `[[slow]]` mid-stream (`04_03_streaming.png`), Esc stops and the original is back with no undo step added, Esc again closes |
| `05_assist_errors_alts.txt` | `[[error]]` and `[[refuse]]`: buffer untouched, the message in the field; `[[fence]]`: the fences are taken off; Esc after an answer: original back, undo history as before; `[[alt]]` + Retry: two answers, cycled; "What was sent" opens Output › Claude Inline; an empty line → "write here" (`generate=true`), Enter accepts; `.env` refused with a toast |
| `06_terminal_untitled.txt` | ⌘I in the focused terminal: the field over it; the command is typed at the prompt and not run (`TERM` shows it after the prompt, no output); a refusal shows in the field; ⌘I in an untitled buffer |
| `07_explain_fix.txt` | The right-click menu's Inline Assist… / Explain / Fix with Claude (`07_01_menu.png`); "Fix with Claude" (sparkle) on a problem's hover fills the field with the problem's message; Explain from the palette |
| `10_assist_contexts.txt` | (`10_03_vim_visual.png`: the field above a region inside a function is no longer hidden under the sticky-scroll band.) ⌘I where it should not or cannot run: two cursors → refused with a toast ("works on one selection"); `readonly.py` (the runner makes it read-only) → refused ("read-only on disk"); in the focused Claude prompt (`10_01_cmdi_in_prompt.png`), in the Keyboard Shortcuts editor (`10_02_…`); vim normal mode (the field opens, typing goes to it, Enter sends) and visual line mode (`V j`: the region is the two lines, `10_03_vim_visual.png`); a working-tree diff tab (its right side is the file): the field opens in the file's own tab (`10_04_…`) |
| `11_assist_pending.txt` | An answer waiting for Accept in app.py: ⌘I in util.py and in the other view of a split of app.py are refused with a toast naming the open one (it used to be accepted silently, half-written if it was still streaming); switching tabs and back keeps it, ⌘↩ accepts; closing the tab while an answer streams puts the original back first (the tab closes clean, reopened app.py has the original lines); quitting with an answer pending: hot exit keeps the file as the user left it, not Claude's proposal (no copy of app.py is kept; while the answer waits, the periodic copy has the original lines too, `STATE hotexit … backups=[…]`) |
| `12_review_typing_perf.txt` / `perf.sh` | Typing in a 14,000-line `big.py` (`BIG=14000` makes it) with 20 of Claude's hunks under review (`[[spread big.py 20]]`), then the same after Keep all: the two `perf[…]` frame-time lines (debug build: compare them with each other, not with the baseline) |
| `08_real_cli.txt`, `09_real_cli_rewrite.txt` | **Real CLI** (Haiku): a rewrite (09: a docstring added, Esc puts the original back) and a terminal command (08). Each sends a small prompt on the owner's subscription — run only on purpose |

Not covered: a real rate limit; the twin view of a split does not show the
pending answer's field or diff (it shows the text as it streams; ⌘I there is
refused while the answer is open).
